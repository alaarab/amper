//! Screen-space ambient occlusion and normal reconstruction.

use crate::pipeline_stats::{FramePass, FrameStage, FrameStats};
use wgpu::*;

use crate::{
    geometry::{texture, uniform, view_entry},
    post::{fullscreen, fullscreen_with_state, multiply_color_target},
    renderer::{blit, target},
};

/// Ambient occlusion algorithm. The legacy SSAO path requires authored settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ao {
    /// Disable screen-space ambient occlusion.
    Off,
    /// Estimate local occlusion from nearby depth and normal samples using the legacy algorithm.
    #[default]
    Ssao,
    /// Uses SSAO on WebGL2.
    Gtao,
}

/// Sampling controls for screen-space ambient occlusion.
#[derive(Clone, Copy, Debug)]
pub struct SsaoSettings {
    /// Neighbourhood radius in world units around each surface sample.
    pub radius: f32,
    /// Multiplier on estimated occlusion before saturation.
    pub intensity: f32,
    /// View depth in metres where the legacy occlusion contribution fades to zero.
    pub falloff: f32,
    /// SSAO uses 1–20 samples. GTAO clamps to 8–32 and rounds down
    /// to a multiple of four (two sides of each of two slices).
    pub samples: u32,
}

impl Default for SsaoSettings {
    fn default() -> Self {
        Self {
            radius: 0.32,
            intensity: 1.15,
            falloff: 40.0,
            samples: 8,
        }
    }
}

/// Short-range screen shading. Both distances are in world units.
/// Replaces legacy contact and AO (including GI history) when active.
#[derive(Clone, Copy, Debug)]
pub struct ContactSettings {
    /// Sunward reach. Zero disables the ray.
    pub length: f32,
    /// Neighbourhood radius. Zero disables ambient occlusion.
    pub radius: f32,
    /// Ambient occlusion gain.
    pub gain: f32,
    /// Maximum combined loss of lit colour, clamped to 0–0.8.
    pub cap: f32,
}

impl ContactSettings {
    /// Start with one base radius of reach. Medium uses four taps instead
    /// of eight and lighter shading. Mobile skips the pass.
    pub fn for_preset(preset: crate::Preset, base_radius: f32) -> Self {
        let high = preset.is_high();
        Self {
            length: base_radius,
            radius: base_radius,
            gain: if high { 1.35 } else { 1.0 },
            cap: if high { 0.32 } else { 0.24 },
        }
    }

    pub(crate) fn active(mut self) -> Option<Self> {
        self.radius = self.radius.max(0.0);
        self.length = self.length.max(0.0);
        self.cap = self.cap.min(0.8);
        (self.cap > 0.0
            && self.radius.max(self.length) > 0.0
            && [self.radius, self.length, self.gain, self.cap]
                .into_iter()
                .all(f32::is_finite))
        .then_some(self)
    }
}

/// Source of the world-space normals used by ambient occlusion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SsaoNormals {
    /// Read world normals rendered in a separate geometry pass.
    #[default]
    Prepass,
    /// One depth lookup per fragment, with screen-space derivatives.
    DepthLow,
    /// Five taps, choosing each derivative on the side closest in depth.
    DepthMedium,
    /// Nine taps, checking the extrapolated depth on each side.
    DepthHigh,
    /// [`Prepass`](Self::Prepass) on High and [`DepthMedium`](Self::DepthMedium) below it. Unlike
    /// `Prepass`, it keeps [`Ao::Ssao`](crate::Ao::Ssao) on at Medium and Low. Mobile has none.
    PrepassOnHigh,
}

impl SsaoNormals {
    pub(crate) fn quality(self) -> u32 {
        match self {
            Self::Prepass | Self::PrepassOnHigh => 0,
            Self::DepthLow => 1,
            Self::DepthMedium => 2,
            Self::DepthHigh => 3,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Horizon {
    pub ssgi: bool,
}

/// Resolve scene opt-ins, host overrides and backend limits together.
pub(crate) fn resolve(
    setup: &crate::RenderSetup,
    quality: Option<crate::RenderQuality>,
    preset: crate::Preset,
    fallback: bool,
) -> (Option<SsaoSettings>, SsaoNormals, Option<Horizon>) {
    resolve_options(
        setup.ssao_normals,
        setup.post.ao,
        setup.post.ssao,
        setup.post.ssgi,
        quality,
        preset,
        fallback,
    )
}

pub(crate) fn resolve_options(
    source: SsaoNormals,
    requested: Ao,
    settings: Option<SsaoSettings>,
    bounce: bool,
    quality: Option<crate::RenderQuality>,
    preset: crate::Preset,
    fallback: bool,
) -> (Option<SsaoSettings>, SsaoNormals, Option<Horizon>) {
    let override_ao = quality.and_then(|q| q.ao);
    let ao = override_ao.unwrap_or(requested);
    let explicit = override_ao.is_some() || ao == Ao::Gtao;
    let mut normals = match source {
        SsaoNormals::PrepassOnHigh if preset.is_high() => SsaoNormals::Prepass,
        SsaoNormals::PrepassOnHigh => SsaoNormals::DepthMedium,
        normals => normals,
    };
    if preset == crate::Preset::Mobile || ao == Ao::Off {
        return (None, normals, None);
    }
    if !preset.is_high() && normals == SsaoNormals::Prepass {
        if !explicit {
            return (None, normals, None);
        }
        normals = SsaoNormals::DepthMedium;
    }
    let settings = settings.or_else(|| explicit.then(SsaoSettings::default));
    let horizon = (ao == Ao::Gtao && !fallback).then_some(Horizon {
        ssgi: quality
            .filter(|q| q.ao.is_some())
            .map_or(bounce, |q| q.ssgi),
    });
    (settings, normals, horizon)
}

struct History {
    previous: TextureView,
    depth: TextureView,
    scene_depth: TextureView,
    opaque: Option<TextureView>,
}

pub(crate) struct Ssao {
    pub horizon: Option<Horizon>,
    normals: SsaoNormals,
    estimate_layout: BindGroupLayout,
    composite_layout: BindGroupLayout,
    estimate: RenderPipeline,
    /// Averages the noise out of the estimate before the composite, when the setup asks for it.
    smooth: Option<RenderPipeline>,
    composite: RenderPipeline,
}

pub(crate) struct SsaoTargets {
    pub prepass: Option<NormalsTargets>,
    estimate: BindGroup,
    ao: TextureView,
    smooth: Option<(TextureView, BindGroup)>,
    history: Option<History>,
    composite: BindGroup,
}

impl SsaoTargets {
    /// Without the scene depth, which the history only borrows.
    pub(crate) fn views(&self) -> impl Iterator<Item = &TextureView> {
        let prepass = self.prepass.iter().flat_map(|p| [&p.normals, &p.depth]);
        let history = self
            .history
            .iter()
            .flat_map(|h| [&h.previous, &h.depth].into_iter().chain(&h.opaque));
        let smooth = self.smooth.iter().map(|(view, _)| view);
        prepass.chain([&self.ao]).chain(smooth).chain(history)
    }
}

pub(crate) struct NormalsTargets {
    pub normals: TextureView,
    pub depth: TextureView,
}

pub(crate) const SSAO_WGSL: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    "\n",
    include_str!("../shaders/frame_effects.wgsl"),
    include_str!("../shaders/depth_reconstruct.wgsl"),
    include_str!("../shaders/depth_load.wgsl"),
    include_str!("../shaders/ssao.wgsl")
);

pub(crate) const GTAO_WGSL: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    include_str!("../shaders/frame_effects.wgsl"),
    include_str!("../shaders/depth_reconstruct.wgsl"),
    include_str!("../shaders/depth_load.wgsl"),
    include_str!("../shaders/ssao.wgsl"),
    include_str!("../shaders/gtao.wgsl")
);

impl Ssao {
    /// Builds the estimation and composite pipelines for the selected normal source and algorithm.
    pub fn new(
        device: &Device,
        normals: SsaoNormals,
        (horizon, smooth): (Option<Horizon>, bool),
        color: TextureFormat,
        (samples, depth_format): (u32, TextureFormat),
        collector: &crate::pipeline_stats::PipelineCollector,
        cache: Option<&PipelineCache>,
    ) -> Self {
        let layouts = |entries: &[BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&BindGroupLayoutDescriptor {
                label: Some("ambient occlusion inputs"),
                entries,
            })
        };
        let depth = texture(1, TextureSampleType::Float { filterable: false });
        let uniform = uniform(3, ShaderStages::FRAGMENT);
        let prepass = normals == SsaoNormals::Prepass;
        let estimate_entries = [
            depth,
            uniform,
            texture(0, TextureSampleType::Float { filterable: false }),
        ];
        let mut entries = estimate_entries[..if prepass { 3 } else { 2 }].to_vec();
        let gtao = horizon.is_some();
        if gtao {
            entries.extend(
                (4..=6).map(|i| texture(i, TextureSampleType::Float { filterable: false })),
            );
        }
        let estimate_layout = layouts(&entries);
        let mut composite_entries = vec![
            depth,
            texture(2, TextureSampleType::Float { filterable: false }),
            uniform,
        ];
        if gtao {
            composite_entries.push(texture(6, TextureSampleType::Float { filterable: false }));
        }
        let composite_layout = layouts(&composite_entries);
        let estimate = fullscreen(
            crate::pipeline_stats::PipelineCtx::with_cache(device, collector, cache),
            if gtao {
                "GTAO estimate"
            } else {
                "SSAO estimate"
            },
            if gtao { GTAO_WGSL } else { SSAO_WGSL },
            if gtao {
                if prepass {
                    "gtao_normals"
                } else {
                    "gtao_depth"
                }
            } else if prepass {
                "estimate_normals"
            } else {
                "estimate_depth"
            },
            &estimate_layout,
            if gtao {
                TextureFormat::Rgba16Float
            } else {
                TextureFormat::Rgba8Unorm
            },
        );
        let smooth_pipeline = smooth.then(|| {
            fullscreen(
                crate::pipeline_stats::PipelineCtx::with_cache(device, collector, cache),
                "occlusion smoothing",
                if gtao { GTAO_WGSL } else { SSAO_WGSL },
                if gtao {
                    "gtao_smooth"
                } else {
                    "smooth_estimate"
                },
                &composite_layout,
                if gtao {
                    TextureFormat::Rgba16Float
                } else {
                    TextureFormat::Rgba8Unorm
                },
            )
        });
        let mut output = multiply_color_target(color);
        if gtao {
            // RGB is additive bounce, alpha attenuates the existing scene.
            output.blend.as_mut().unwrap().color = BlendComponent {
                src_factor: BlendFactor::One,
                dst_factor: BlendFactor::SrcAlpha,
                operation: BlendOperation::Add,
            };
        }
        let composite = fullscreen_with_state(
            crate::pipeline_stats::PipelineCtx::with_cache(device, collector, cache),
            if gtao {
                "GTAO composite"
            } else {
                "SSAO composite"
            },
            if gtao { GTAO_WGSL } else { SSAO_WGSL },
            match (gtao, smooth) {
                (true, true) => "gtao_composite_smooth",
                (true, false) => "gtao_composite",
                (false, _) => "composite",
            },
            &composite_layout,
            (samples, Some(depth_format)),
            output,
        );
        Self {
            normals,
            horizon,
            estimate_layout,
            composite_layout,
            estimate,
            smooth: smooth_pipeline,
            composite,
        }
    }

    /// Allocates per-view occlusion buffers and binds the input textures.
    pub fn targets(
        &self,
        device: &Device,
        size: [u32; 2],
        scene_depth: &TextureView,
        color: &TextureView,
        depth_format: TextureFormat,
        effects: BindingResource<'_>,
    ) -> SsaoTargets {
        let prepass = (self.normals == SsaoNormals::Prepass).then(|| NormalsTargets {
            normals: target(
                device,
                "depth normals",
                size,
                TextureFormat::Rgba8Unorm,
                1,
                TextureUsages::TEXTURE_BINDING,
            ),
            depth: target(
                device,
                "SSAO prepass depth",
                size,
                depth_format,
                1,
                TextureUsages::empty(),
            ),
        });
        let half_size = size.map(|edge| edge.div_ceil(2));
        let ao = target(
            device,
            "half-resolution occlusion",
            half_size,
            if self.horizon.is_some() {
                TextureFormat::Rgba16Float
            } else {
                TextureFormat::Rgba8Unorm
            },
            1,
            TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_SRC,
        );
        let history = self.horizon.map(|_| {
            let copy = |name, view: &TextureView, size| {
                target(
                    device,
                    name,
                    size,
                    view.texture().format(),
                    1,
                    TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING,
                )
            };
            History {
                previous: copy("previous GTAO", &ao, half_size),
                depth: copy("previous depth", scene_depth, size),
                scene_depth: scene_depth.clone(),
                opaque: None,
            }
        });
        self.bind_targets(device, scene_depth, color, effects, (prepass, ao, history))
    }

    /// SSIL changes only the opaque copy. Keep the normal, visibility and history
    /// allocations, with the renderer resetting the history index for the new mode.
    pub fn switch_bounce(
        &self,
        device: &Device,
        targets: SsaoTargets,
        color: &TextureView,
        effects: BindingResource<'_>,
    ) -> SsaoTargets {
        let history = targets.history.expect("GTAO history");
        let depth = history.scene_depth.clone();
        self.bind_targets(
            device,
            &depth,
            color,
            effects,
            (targets.prepass, targets.ao, Some(history)),
        )
    }

    fn bind_targets(
        &self,
        device: &Device,
        scene_depth: &TextureView,
        color: &TextureView,
        effects: BindingResource<'_>,
        (prepass, ao, mut history): (Option<NormalsTargets>, TextureView, Option<History>),
    ) -> SsaoTargets {
        if let Some(h) = &mut history {
            h.opaque = self.horizon.is_some_and(|mode| mode.ssgi).then(|| {
                let image = color.texture();
                target(
                    device,
                    "opaque diffuse input",
                    [image.width(), image.height()],
                    image.format(),
                    1,
                    TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING,
                )
            });
        }
        let params = BindGroupEntry {
            binding: 3,
            resource: effects,
        };
        let bind = |layout, entries: &[BindGroupEntry<'_>]| {
            device.create_bind_group(&BindGroupDescriptor {
                label: Some("ambient occlusion inputs"),
                layout,
                entries,
            })
        };
        let mut entries = vec![view_entry(1, scene_depth), params.clone()];
        if let Some(prepass) = &prepass {
            entries.push(view_entry(0, &prepass.normals));
        }
        if let Some(h) = &history {
            entries.extend([
                view_entry(4, &h.previous),
                view_entry(5, &h.depth),
                view_entry(6, h.opaque.as_ref().unwrap_or(scene_depth)),
            ]);
        }
        let estimate = bind(&self.estimate_layout, &entries);
        let read = |ao: &TextureView| {
            let mut entries = vec![
                view_entry(1, scene_depth),
                view_entry(2, ao),
                params.clone(),
            ];
            if let Some(h) = &history {
                entries.push(view_entry(6, h.opaque.as_ref().unwrap_or(scene_depth)));
            }
            bind(&self.composite_layout, &entries)
        };
        let raw = read(&ao);
        let (smooth, composite) = if self.smooth.is_some() {
            let texture = ao.texture();
            let view = target(
                device,
                "smoothed occlusion",
                [texture.width(), texture.height()],
                texture.format(),
                1,
                TextureUsages::TEXTURE_BINDING,
            );
            let composite = read(&view);
            (Some((view, raw)), composite)
        } else {
            (None, raw)
        };
        SsaoTargets {
            prepass,
            history,
            estimate,
            ao,
            smooth,
            composite,
        }
    }

    /// Opaque colour destination for temporal processing, absent when history needs no colour copy.
    pub fn resolve(targets: &SsaoTargets) -> Option<&TextureView> {
        targets.history.as_ref()?.opaque.as_ref()
    }

    /// Fullscreen draws per frame, including the composite.
    pub fn draws(&self) -> usize {
        2 + usize::from(self.smooth.is_some())
    }

    /// Records the sampling passes that estimate visibility around each surface.
    pub fn estimate(
        &self,
        encoder: &mut CommandEncoder,
        targets: &SsaoTargets,
        color: &TextureView,
        timing: Option<RenderPassTimestampWrites<'_>>,
        stats: &mut FrameStats,
    ) {
        fn copy(encoder: &mut CommandEncoder, src: &TextureView, dst: &TextureView) {
            encoder.copy_texture_to_texture(
                src.texture().as_image_copy(),
                dst.texture().as_image_copy(),
                src.texture().size(),
            );
        }
        if color.texture().sample_count() == 1
            && let Some(input) = Self::resolve(targets)
        {
            copy(encoder, color, input);
        }
        // One pair of timestamps spans the estimate and its smoothing.
        let (first, last) = match timing {
            Some(t) if self.smooth.is_some() => (
                Some(RenderPassTimestampWrites {
                    end_of_pass_write_index: None,
                    ..t.clone()
                }),
                Some(RenderPassTimestampWrites {
                    beginning_of_pass_write_index: None,
                    ..t
                }),
            ),
            t => (t, None),
        };
        blit(
            encoder,
            if self.horizon.is_some() {
                "GTAO estimate"
            } else {
                "SSAO estimate"
            },
            &targets.ao,
            &self.estimate,
            &targets.estimate,
            first,
            (stats, FrameStage::Post),
        );
        if let Some(h) = &targets.history {
            copy(encoder, &targets.ao, &h.previous);
            copy(encoder, &h.scene_depth, &h.depth);
        }
        if let Some((pipeline, (view, inputs))) = self.smooth.as_ref().zip(targets.smooth.as_ref())
        {
            blit(
                encoder,
                "occlusion smoothing",
                view,
                pipeline,
                inputs,
                last,
                (stats, FrameStage::Post),
            );
        }
    }

    /// Applies the filtered occlusion result to scene colour. The pass has the scene's depth
    /// attached, untested.
    pub fn draw(&self, pass: &mut FramePass<'_, '_>, targets: &SsaoTargets) {
        pass.set_pipeline(&self.composite);
        pass.set_bind_group(0, &targets.composite, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Preset, RenderQuality, RenderSetup};

    #[test]
    fn legacy_occlusion_retains_its_preset_and_normal_gates() {
        let mut setup = RenderSetup::default();
        for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
            assert!(resolve(&setup, None, preset, false).0.is_none());
        }
        setup.post.ssao = Some(SsaoSettings::default());
        assert!(resolve(&setup, None, Preset::High, false).0.is_some());
        assert!(resolve(&setup, None, Preset::Medium, false).0.is_none());
        setup.ssao_normals = SsaoNormals::DepthLow;
        assert!(resolve(&setup, None, Preset::Medium, true).0.is_some());
        assert!(resolve(&setup, None, Preset::Mobile, false).0.is_none());
    }

    #[test]
    fn quality_overrides_and_webgl_fallback() {
        let mut setup = RenderSetup::default();
        setup.post.ao = Ao::Gtao;
        assert!(!resolve(&setup, None, Preset::High, false).2.unwrap().ssgi);
        let host = |ao, ssgi| {
            Some(RenderQuality {
                shadow_size: 1024,
                soft_shadows: false,
                point_lights: 8,
                bloom: false,
                ao,
                ssgi,
            })
        };
        let inherited = resolve(&setup, host(None, true), Preset::High, false);
        assert!(!inherited.2.unwrap().ssgi);
        setup.post.ssgi = true;
        let (settings, normals, horizon) = resolve(&setup, None, Preset::Medium, true);
        assert!(settings.is_some() && horizon.is_none());
        assert_eq!(normals, SsaoNormals::DepthMedium);
        let mode = |ao, ssgi| resolve(&setup, host(ao, ssgi), Preset::High, false);
        assert!(mode(None, false).2.unwrap().ssgi);
        assert!(!mode(Some(Ao::Gtao), false).2.unwrap().ssgi);
        assert!(mode(Some(Ao::Off), true).0.is_none());
        let (settings, _, horizon) = mode(Some(Ao::Ssao), true);
        assert!(settings.is_some() && horizon.is_none());
        assert!(resolve(&setup, None, Preset::Mobile, false).2.is_none());
    }
}

#[cfg(test)]
mod contact_tests {
    use super::ContactSettings;
    use crate::Preset;

    #[test]
    fn ray_and_neighbourhood_scale_together() {
        for radius in [0.3, 0.6, 1.5] {
            let c = ContactSettings::for_preset(Preset::High, radius)
                .active()
                .unwrap();
            assert_eq!((c.length, c.radius), (radius, radius));
        }
        assert!(
            ContactSettings::for_preset(Preset::High, 0.)
                .active()
                .is_none()
        );
    }

    #[test]
    fn stacks_keep_fill() {
        let mut c = ContactSettings::for_preset(Preset::High, 0.3);
        assert_eq!(c.active().unwrap().cap, 0.32);
        c.cap = 1.;
        assert_eq!(c.active().unwrap().cap, 0.8);
        c.cap = 0.;
        assert!(c.active().is_none());
    }
}
