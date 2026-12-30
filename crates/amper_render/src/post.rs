//! Colour grading, camera effects and full-screen compositing.

use std::borrow::Cow;

use amper_client_core::Error;
use wgpu::{util::DeviceExt, *};

use crate::{
    GpuCx, Preset,
    geometry::{entry, texture, uniform, view_entry, write_image},
    renderer::extent,
};

/// All fields default to zero. Negative rates hold the initial pattern.
/// Monochrome noise at presentation resolution. Preview targets stay clean.
#[derive(Clone, Copy, Debug, Default)]
pub struct FilmGrain {
    /// Amount from zero (off) to one (up to 0.1 per channel at middle grey).
    pub strength: f32,
    /// Pattern changes per second of presentation time. Zero holds one pattern.
    pub rate_hz: f32,
    /// Selects a repeatable sequence of patterns.
    pub seed: u32,
}

/// Tints image edges according to their distance from a focal point.
#[derive(Clone, Copy, Debug)]
pub struct Vignette {
    /// Normalized image coordinates of the focus, defaulting to the midpoint.
    pub center: [f32; 2],
    /// Strength of the edge effect, with zero disabling it.
    pub intensity: f32,
    /// Controls the exponent of the transition from centre to edge.
    pub smoothness: f32,
    /// RGB tint approached at the edges, black by default.
    pub color: [f32; 3],
}

impl Default for Vignette {
    fn default() -> Self {
        Self {
            center: [0.5; 2],
            intensity: 0.0,
            smoothness: 0.62,
            color: [0.0; 3],
        }
    }
}

pub use amper_assets::GradeLut;

/// Curve used to fit rendered brightness into the display range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tonemapper {
    /// Preserve the original linear output or authored LUT.
    #[default]
    Legacy,
    /// Apply the Narkowicz approximation of the ACES filmic curve.
    Aces,
    /// Apply the neutral AgX approximation in linear sRGB.
    AgX,
}

/// Encoding supplied by the scene shader before post-processing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PostInput {
    /// Preserve authored display values and the legacy blur mix.
    #[default]
    LegacyDisplay,
    /// Scene-linear RGB. Add only the glow above reference white's 75% level.
    Linear,
}

/// Image effects and colour transforms applied to rendered scenes.
#[derive(Clone, Debug)]
pub struct PostProcess {
    /// Encoding of the colour supplied by the scene shader before grading and bloom.
    pub input: PostInput,
    /// Transfer curve for mapping scene values into the display range.
    pub tonemapper: Tonemapper,
    /// Meter the main scene on High and Medium. Manual EV adds compensation.
    pub auto_exposure: Option<crate::AutoExposure>,
    /// Manual compensation in stops, with positive values brightening the image. Medium and Mobile
    /// ignore it with legacy display input and legacy tone mapping unless automatic exposure is active.
    pub exposure_ev: f32,
    /// High-tier edge tint and falloff around a chosen image centre.
    pub vignette: Vignette,
    /// Optional High-tier grading cube stored as a strip with edge length 2 through 32.
    pub lut: Option<GradeLut>,
    /// Optional glow filter mixed into the final colour.
    pub bloom: Option<crate::BloomSettings>,
    /// Ssao preserves the legacy opt-in through ssao. Gtao supplies defaults when absent.
    pub ao: crate::Ao,
    /// Gather a short diffuse bounce with GTAO.
    pub ssgi: bool,
    /// Occlusion sampling settings, required to opt into the legacy algorithm without host
    /// overrides.
    pub ssao: Option<crate::SsaoSettings>,
    /// Average the noise out of ambient occlusion with a depth-aware filter at half resolution.
    /// It also clears the ragged fringe of contact shading. Off by default.
    pub smooth_ao: bool,
    /// Smooth jagged edges of the main view while it is graded, before the UI is drawn. It needs
    /// no motion vectors, history or extra target, so it suits the tiers without multisampling.
    /// On High it helps drawn outlines and glowing shapes. Off by default.
    pub smooth_edges: bool,
    /// Add noise of one 8-bit step to the main view so dark gradients show no rings. Black and
    /// white stay clean. Meant for High, whose scene keeps more than eight bits. Off by default.
    pub dither: bool,
    /// WGSL function `game_grade(color: vec3<f32>, uv: vec2<f32>) -> vec3<f32>`.
    pub ldr_grade: Option<Cow<'static, str>>,
}

impl PostProcess {
    /// Assembles the post-process shader with the LDR grade for offline validation.
    pub fn wgsl_source(&self, preset: Preset) -> String {
        self.source_for(preset, true)
    }

    /// `encodes` tells whether the output format turns linear colour into sRGB on write.
    fn source_for(&self, preset: Preset, encodes: bool) -> String {
        format!(
            "const MEDIUM: bool = {};\nconst SMOOTH_EDGES: bool = {};\nconst EDGE_STEPS: i32 = {};\nconst DITHER: bool = {};\nconst OUTPUT_ENCODES: bool = {encodes};\n{}\n{}\n{}",
            preset.reduced(),
            self.smooth_edges,
            // Phones show an edge smaller, and pay more for each lookup.
            if preset == Preset::Mobile { 5 } else { 8 },
            self.dither,
            include_str!("../shaders/fullscreen.wgsl"),
            self.ldr_grade.as_deref().unwrap_or(
                "fn game_grade(color: vec3<f32>, uv: vec2<f32>) -> vec3<f32> { return color; }"
            ),
            concat!(
                include_str!("../shaders/ev.wgsl"),
                include_str!("../shaders/post.wgsl")
            ),
        )
    }
}

impl Default for PostProcess {
    fn default() -> Self {
        Self {
            input: PostInput::LegacyDisplay,
            tonemapper: Tonemapper::Legacy,
            auto_exposure: None,
            exposure_ev: 0.0,
            vignette: Vignette::default(),
            lut: None,
            ldr_grade: None,
            bloom: None,
            ao: crate::Ao::Ssao,
            ssgi: false,
            ssao: None,
            smooth_ao: false,
            smooth_edges: false,
            dither: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PostParams {
    vignette: [f32; 4],
    tint: [f32; 4],
    exposure_lut: [f32; 4],
    strength: f32,
    seed: u32,
    pattern: u32,
    automatic: u32,
    highlights: [f32; 4],
}

struct GrainClock {
    rate: f64,
    pattern: u32,
}

impl GrainClock {
    fn advance(&mut self, now: f64) -> Option<u32> {
        if self.rate <= 0.0 {
            return None;
        }
        let pattern = (now * self.rate).floor() as u64 as u32;
        if pattern == self.pattern {
            return None;
        }
        self.pattern = pattern;
        Some(pattern)
    }
}

#[test]
fn held_grain_patterns_need_no_uniform_upload() {
    let mut clock = GrainClock {
        rate: 4.,
        pattern: 0,
    };
    assert_eq!(clock.advance(0.1), None);
    assert_eq!(clock.advance(0.25), Some(1));
    assert_eq!(clock.advance(0.49), None);
    assert_eq!(clock.advance(0.), Some(0));
}

pub(crate) struct Post {
    pub exposure: Option<crate::exposure::Exposure>,
    pub highlights: crate::Highlights,
    grain: GrainClock,
    defaults: PostParams,
    current: [f32; 4],
    pub pipeline: RenderPipeline,
    layout: BindGroupLayout,
    source: String,
    uniform: Buffer,
    sampler: Sampler,
    lut: TextureView,
}

impl Post {
    /// Builds the output pipeline and initializes grading and exposure resources.
    /// # Errors
    /// Rejects invalid active exposure settings. On High, also rejects grading strips with
    /// an edge outside `2..=32` or a component count inconsistent with the edge.
    pub fn new(
        gpu: &GpuCx<'_>,
        preset: Preset,
        output: TextureFormat,
        config: &PostProcess,
        highlights: crate::Highlights,
        grain: Option<FilmGrain>,
        bloom_enabled: bool,
    ) -> Result<Self, Error> {
        let device = gpu.device;
        let exposure = config
            .auto_exposure
            .filter(|_| !matches!(preset, Preset::Mobile))
            .map(|cfg| crate::exposure::Exposure::new(gpu, cfg))
            .transpose()?;
        let enabled = config.lut.as_ref().filter(|_| preset.is_high());
        let n = enabled.map_or(1, |lut| lut.edge);
        if !(1..=32).contains(&n)
            || enabled.is_some_and(|lut| n < 2 || lut.rgba16f.len() != (n * n * n * 4) as usize)
        {
            return Err("grading LUT strip does not match its edge length".into());
        }
        let lut_format = if enabled.is_some() {
            TextureFormat::Rgba16Float
        } else {
            TextureFormat::Rgba8Unorm
        };
        let lut = device.create_texture(&TextureDescriptor {
            label: Some("grading LUT"),
            size: extent([n * n, n]),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: lut_format,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        });
        if let Some(strip) = enabled {
            write_image(
                gpu.queue,
                &lut,
                0,
                [n * n, n],
                bytemuck::cast_slice(&strip.rgba16f),
                8,
            );
        } else {
            write_image(gpu.queue, &lut, 0, [1, 1], &[0; 4], 4);
        }
        let sampler = device.create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        let v = config.vignette;
        let entry_point = if grain.is_some() {
            "present_grain"
        } else {
            "present"
        };
        let grain = grain.unwrap_or_default();
        let data = PostParams {
            vignette: [
                v.center[0],
                v.center[1],
                v.intensity * 3.0,
                (v.smoothness * 5.0).max(0.001),
            ],
            tint: [
                v.color[0],
                v.color[1],
                v.color[2],
                f32::from(config.input == PostInput::Linear),
            ],
            exposure_lut: [
                if config.input == PostInput::LegacyDisplay
                    && preset.reduced()
                    && exposure.is_none()
                    && config.tonemapper == Tonemapper::Legacy
                {
                    1.
                } else {
                    config.exposure_ev.exp2()
                },
                n as f32,
                config
                    .bloom
                    .filter(|_| bloom_enabled)
                    .map_or(0.0, |bloom| bloom.intensity),
                match config.tonemapper {
                    Tonemapper::Legacy => 0.,
                    Tonemapper::Aces => 1.,
                    Tonemapper::AgX => 2.,
                },
            ],
            strength: grain.strength.min(1.0),
            seed: grain.seed,
            pattern: 0,
            automatic: u32::from(exposure.is_some()),
            highlights: highlights.params(None),
        };
        let params = device.create_buffer_init(&util::BufferInitDescriptor {
            label: Some("post parameters"),
            contents: bytemuck::bytes_of(&data),
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        });
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("post layout"),
            entries: &[
                texture(0, TextureSampleType::Float { filterable: true }),
                entry(
                    1,
                    ShaderStages::FRAGMENT,
                    BindingType::Sampler(SamplerBindingType::Filtering),
                ),
                texture(2, TextureSampleType::Float { filterable: true }),
                uniform(3, ShaderStages::FRAGMENT),
                texture(4, TextureSampleType::Float { filterable: true }),
                texture(5, TextureSampleType::Float { filterable: false }),
            ],
        });
        let source = gpu
            .collector
            .assemble(|| config.source_for(preset, output.is_srgb()));
        let pipeline = fullscreen(
            crate::pipeline_stats::PipelineCtx::with_cache(device, &gpu.collector, gpu.cache),
            "post",
            &source,
            entry_point,
            &layout,
            output,
        );
        Ok(Self {
            pipeline,
            layout,
            source,
            uniform: params,
            defaults: data,
            highlights,
            current: data.exposure_lut,
            exposure,
            grain: GrainClock {
                rate: f64::from(grain.rate_hz.max(0.0)),
                pattern: data.pattern,
            },
            sampler,
            lut: lut.create_view(&Default::default()),
        })
    }

    /// Replaces the active grading strip without resizing its texture.
    /// # Errors
    /// Rejects an inactive LUT, a different edge length or a mismatched component count.
    pub fn update_lut(&self, queue: &Queue, strip: &GradeLut) -> Result<(), Error> {
        let n = self.lut.texture().height();
        if n < 2 || strip.edge != n || strip.rgba16f.len() != (4 * n * n * n) as usize {
            return Err(format!(
                "expected active {n}³ LUT, got edge {} with {} components",
                strip.edge,
                strip.rgba16f.len()
            )
            .into());
        }
        write_image(
            queue,
            self.lut.texture(),
            0,
            [n * n, n],
            bytemuck::cast_slice(&strip.rgba16f),
            8,
        );
        Ok(())
    }

    /// Sets the local exposure bounds in stops or restores the configured bounds with None.
    pub fn area(&mut self, queue: &Queue, area: Option<[f32; 2]>) {
        let next = self.highlights.params(area);
        if self.defaults.highlights != next {
            self.defaults.highlights = next;
            queue.write_buffer(
                &self.uniform,
                std::mem::offset_of!(PostParams, highlights) as u64,
                bytemuck::bytes_of(&next),
            );
        }
    }

    fn values(&self, effects: Option<crate::environment::Effects>) -> [f32; 4] {
        let mut values = self.defaults.exposure_lut;
        if let Some(e) = effects {
            values[0] = e.exposure_ev.clamp(-16., 16.).exp2() * e.brightness.clamp(0., 4.);
            values[2] = e.glow;
            values[3] = match e.tonemapper {
                Tonemapper::Legacy => 0.,
                Tonemapper::Aces => 1.,
                Tonemapper::AgX => 2.,
            };
        }
        values
    }

    // Target commands can share a submission with the main view. Each needs
    // its own uniform because queue writes occur before the entire submission.
    /// Writes per-camera grading parameters without changing the main view’s uniform.
    pub fn target_environment(
        &self,
        queue: &Queue,
        buffer: &Buffer,
        effects: Option<crate::environment::Effects>,
    ) {
        let mut data = self.defaults;
        data.highlights = self.highlights.params(None);
        data.exposure_lut = self.values(effects);
        queue.write_buffer(buffer, 0, bytemuck::bytes_of(&data));
    }

    /// Turns automatic exposure on or off without rebuilding the pass.
    pub fn set_exposure(&mut self, queue: &Queue, exposure: Option<crate::exposure::Exposure>) {
        self.exposure = exposure;
        self.defaults.automatic = u32::from(self.exposure.is_some());
        queue.write_buffer(
            &self.uniform,
            std::mem::offset_of!(PostParams, automatic) as u64,
            bytemuck::bytes_of(&self.defaults.automatic),
        );
    }

    /// Writes changed exposure and tone mapping parameters for the main view.
    pub fn environment(
        &mut self,
        queue: &Queue,
        effects: Option<crate::environment::Effects>,
        bloom_pending: bool,
    ) {
        let mut values = self.values(effects);
        if bloom_pending {
            // The placeholder binding is scene colour. Adding it would brighten linear input.
            values[2] = 0.;
        }
        if self.current != values {
            queue.write_buffer(
                &self.uniform,
                std::mem::offset_of!(PostParams, exposure_lut) as u64,
                bytemuck::bytes_of(&values),
            );
            self.current = values;
        }
    }

    /// Advances the film grain pattern at the supplied time in seconds and uploads any change.
    pub fn update_grain(&mut self, queue: &Queue, now: f64) {
        if let Some(pattern) = self.grain.advance(now) {
            queue.write_buffer(
                &self.uniform,
                std::mem::offset_of!(PostParams, pattern) as u64,
                bytemuck::bytes_of(&pattern),
            );
        }
    }

    /// Builds the sRGB output pipeline for off-screen cameras.
    pub fn target_pipeline(
        &self,
        device: &Device,
        collector: &crate::pipeline_stats::PipelineCollector,
        cache: Option<&PipelineCache>,
    ) -> RenderPipeline {
        fullscreen(
            crate::pipeline_stats::PipelineCtx::with_cache(device, collector, cache),
            "target post",
            &self.source,
            "present_target",
            &self.layout,
            TextureFormat::Rgba8UnormSrgb,
        )
    }

    /// Binds main-view colour, optional glow and the shared grading uniform.
    pub fn bind(
        &self,
        device: &Device,
        color: &TextureView,
        bloom: Option<&TextureView>,
    ) -> BindGroup {
        let exposure = self.exposure.as_ref().map_or(&self.lut, |e| &e.output);
        self.bind_uniform(device, color, bloom, exposure, &self.uniform)
    }

    /// Binds off-screen colour with an independent uniform buffer for this camera.
    pub fn bind_target(&self, device: &Device, color: &TextureView) -> (BindGroup, Buffer) {
        let uniform = device.create_buffer(&BufferDescriptor {
            label: Some("camera post parameters"),
            size: size_of::<PostParams>() as u64,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // A preview never meters. Its bind group can outlive the main view's meter.
        (
            self.bind_uniform(device, color, None, &self.lut, &uniform),
            uniform,
        )
    }

    fn bind_uniform(
        &self,
        device: &Device,
        color: &TextureView,
        bloom: Option<&TextureView>,
        exposure: &TextureView,
        params: &Buffer,
    ) -> BindGroup {
        device.create_bind_group(&BindGroupDescriptor {
            label: Some("post inputs"),
            layout: &self.layout,
            entries: &[
                view_entry(0, color),
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Sampler(&self.sampler),
                },
                view_entry(2, &self.lut),
                BindGroupEntry {
                    binding: 3,
                    resource: params.as_entire_binding(),
                },
                view_entry(4, bloom.unwrap_or(color)),
                view_entry(5, exposure),
            ],
        })
    }
}

/// Resolves the MSAA opaque depth into a single-sample copy.
pub(crate) const DEPTH_COPY_WGSL: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    "@group(0) @binding(0) var opaque_depth: texture_depth_multisampled_2d;
            @fragment fn copy(v: Screen) -> @location(0) f32 {
                return textureLoad(opaque_depth, vec2<i32>(v.position.xy), 0);
            }",
);
/// Resolves the MSAA opaque depth of a tier that stores it packed, as `DEPTH_PACK_WGSL` does.
pub(crate) const DEPTH_RESOLVE_PACK_WGSL: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    "@group(0) @binding(0) var opaque_depth: texture_depth_multisampled_2d;
            @fragment fn copy(v: Screen) -> @location(0) vec4<f32> {
                let depth = textureLoad(opaque_depth, vec2<i32>(v.position.xy), 0);
                let n = u32(round(clamp(depth, 0.0, 1.0) * 16777215.0));
                return vec4(vec3<f32>(vec3<u32>(n >> 16u, (n >> 8u) & 255u, n & 255u)) / 255.0, 1.0);
            }",
);
/// Packs the opaque depth of a tier without MSAA as `amper_depth_color` does. Read through a
/// nearest sampler: WebGL2 has no texel fetch from a depth texture whose own filter is linear.
pub(crate) const DEPTH_PACK_WGSL: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    "@group(0) @binding(0) var opaque_depth: texture_2d<f32>;
            @group(0) @binding(1) var nearest: sampler;
            @fragment fn copy(v: Screen) -> @location(0) vec4<f32> {
                let uv = v.position.xy / vec2<f32>(textureDimensions(opaque_depth));
                let depth = textureSampleLevel(opaque_depth, nearest, uv, 0.0).r;
                let n = u32(round(clamp(depth, 0.0, 1.0) * 16777215.0));
                return vec4(vec3<f32>(vec3<u32>(n >> 16u, (n >> 8u) & 255u, n & 255u)) / 255.0, 1.0);
            }",
);
pub(crate) const SCENE_MULTIPLY_WGSL: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    include_str!("../shaders/frame_effects.wgsl"),
    include_str!("../shaders/scene_multiply.wgsl"),
);
pub(crate) const MULTIPLY_WGSL: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    include_str!("../shaders/frame_effects.wgsl"),
    include_str!("../shaders/multiply.wgsl"),
);

pub(crate) fn fullscreen(
    ctx: crate::pipeline_stats::PipelineCtx<'_>,
    label: &str,
    source: &str,
    fragment: &str,
    layout: &BindGroupLayout,
    output: TextureFormat,
) -> RenderPipeline {
    fullscreen_with_state(
        ctx,
        label,
        source,
        fragment,
        layout,
        (1, None),
        ColorTargetState {
            format: output,
            blend: None,
            write_mask: ColorWrites::ALL,
        },
    )
}

pub(crate) fn fullscreen_with_state(
    ctx: crate::pipeline_stats::PipelineCtx<'_>,
    label: &str,
    source: &str,
    fragment: &str,
    layout: &BindGroupLayout,
    (samples, depth): (u32, Option<TextureFormat>),
    color: ColorTargetState,
) -> RenderPipeline {
    fullscreen_targets(
        ctx,
        label,
        source,
        fragment,
        layout,
        (samples, depth),
        &[Some(color)],
    )
}

pub(crate) fn fullscreen_targets(
    ctx: crate::pipeline_stats::PipelineCtx<'_>,
    label: &str,
    source: &str,
    fragment: &str,
    layout: &BindGroupLayout,
    (samples, depth): (u32, Option<TextureFormat>),
    targets: &[Option<ColorTargetState>],
) -> RenderPipeline {
    fullscreen_tested(
        ctx,
        label,
        source,
        ("fullscreen", fragment),
        layout,
        (
            samples,
            depth.map(|format| (format, CompareFunction::Always)),
        ),
        targets,
    )
}

/// A full-screen pass with a vertex entry of its own, which places it in depth.
pub(crate) fn fullscreen_tested(
    ctx: crate::pipeline_stats::PipelineCtx<'_>,
    label: &str,
    source: &str,
    (vertex, fragment): (&str, &str),
    layout: &BindGroupLayout,
    (samples, depth): (u32, Option<(TextureFormat, CompareFunction)>),
    targets: &[Option<ColorTargetState>],
) -> RenderPipeline {
    let device = ctx.device;
    let module = ctx.create_shader_module(ShaderModuleDescriptor {
        label: Some(label),
        source: ShaderSource::Wgsl(Cow::Borrowed(source)),
    });
    let layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    ctx.create_render_pipeline(
        crate::pipeline_stats::PipelineOrigin::Post,
        &RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&layout),
            vertex: VertexState {
                module: &module,
                entry_point: Some(vertex),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(FragmentState {
                module: &module,
                entry_point: Some(fragment),
                targets,
                compilation_options: Default::default(),
            }),
            primitive: PrimitiveState::default(),
            depth_stencil: depth.map(|(format, compare)| DepthStencilState {
                format,
                depth_write_enabled: Some(false),
                depth_compare: Some(compare),
                stencil: StencilState::default(),
                bias: DepthBiasState::default(),
            }),
            multisample: MultisampleState {
                count: samples,
                ..Default::default()
            },
            multiview_mask: None,
            cache: ctx.cache,
        },
    )
}

pub(crate) struct DepthCopy {
    pub pipeline: RenderPipeline,
    layout: BindGroupLayout,
    /// For a depth without MSAA.
    nearest: Option<Sampler>,
}

impl DepthCopy {
    /// Builds the full-screen pipeline used to copy depth into a sampleable texture of
    /// [`Preset::scene_depth_format`]. With `msaa` it takes the first sample.
    pub fn new(
        device: &Device,
        preset: Preset,
        msaa: bool,
        collector: &crate::pipeline_stats::PipelineCollector,
        cache: Option<&PipelineCache>,
    ) -> Self {
        let entries = [
            entry(
                0,
                ShaderStages::FRAGMENT,
                BindingType::Texture {
                    sample_type: if msaa {
                        TextureSampleType::Depth
                    } else {
                        TextureSampleType::Float { filterable: false }
                    },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: msaa,
                },
            ),
            entry(
                1,
                ShaderStages::FRAGMENT,
                BindingType::Sampler(SamplerBindingType::NonFiltering),
            ),
        ];
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("depth copy layout"),
            entries: &entries[..if msaa { 1 } else { 2 }],
        });
        let pipeline = fullscreen(
            crate::pipeline_stats::PipelineCtx::with_cache(device, collector, cache),
            "scene depth copy",
            match (msaa, preset.reduced()) {
                (true, false) => DEPTH_COPY_WGSL,
                (true, true) => DEPTH_RESOLVE_PACK_WGSL,
                (false, _) => DEPTH_PACK_WGSL,
            },
            "copy",
            &layout,
            preset.scene_depth_format(),
        );
        let nearest = (!msaa).then(|| {
            device.create_sampler(&SamplerDescriptor {
                label: Some("opaque depth"),
                ..Default::default()
            })
        });
        Self {
            pipeline,
            layout,
            nearest,
        }
    }

    /// Binds scene depth as the source for the copy pass.
    pub fn bind(&self, device: &Device, depth: &TextureView) -> BindGroup {
        let mut entries = vec![view_entry(0, depth)];
        entries.extend(self.nearest.as_ref().map(|nearest| BindGroupEntry {
            binding: 1,
            resource: BindingResource::Sampler(nearest),
        }));
        device.create_bind_group(&BindGroupDescriptor {
            label: Some("opaque depth"),
            layout: &self.layout,
            entries: &entries,
        })
    }
}

/// A mask registered in the renderer's setup. Coverage is sampled from the red channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MultiplyMaskId(pub(crate) usize);

/// Full-screen linear RGB multiply applied after VFX and before UI.
#[derive(Clone, Copy, Debug)]
pub struct ScreenMultiply {
    /// RGB multiplier, with white preserving the image.
    pub color: [f32; 3],
    /// Blend weight from 0 (unchanged) to 1 (full tint).
    pub alpha: f32,
    /// Optional registered texture that limits the effect across the screen.
    pub mask: Option<MultiplyMaskId>,
    /// Mask UV transform as `[scale_x, scale_y, offset_x, offset_y]`, with edge clamping.
    pub mask_uv: [f32; 4],
}

impl Default for ScreenMultiply {
    fn default() -> Self {
        Self {
            color: [1.0; 3],
            alpha: 0.0,
            mask: None,
            mask_uv: [1.0, 1.0, 0.0, 0.0],
        }
    }
}

/// Full-screen linear RGB multiply composited with scene transparents before post-processing.
#[derive(Clone, Copy, Debug)]
pub struct SceneMultiply {
    /// Position among transparent draws, with lower queues processed first.
    pub queue: i32,
    /// Focus in viewport coordinates from the top left.
    pub focus: [f32; 2],
    /// Inner and outer smoothstep radii in viewport-height units.
    pub rim: [f32; 2],
    /// Fraction of the edge strength applied inside the inner radius.
    pub center_weight: f32,
    /// Amount of multiplication at the outer rim, scaled inside by the centre weight.
    pub strength: f32,
    /// Linear RGB multiplier at full strength.
    pub tint: [f32; 3],
}

pub(crate) struct SceneMultiplyPass {
    pipeline: RenderPipeline,
    inputs: BindGroup,
}

impl SceneMultiplyPass {
    /// Builds the multiply pipeline used within transparent rendering.
    pub fn new(
        device: &Device,
        format: &crate::geometry::GeometryFormat,
        effects: BindingResource<'_>,
        collector: &crate::pipeline_stats::PipelineCollector,
        cache: Option<&PipelineCache>,
    ) -> Self {
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("scene multiply inputs"),
            entries: &[uniform(3, ShaderStages::FRAGMENT)],
        });
        let inputs = device.create_bind_group(&BindGroupDescriptor {
            label: Some("scene multiply inputs"),
            layout: &layout,
            entries: &[BindGroupEntry {
                binding: 3,
                resource: effects,
            }],
        });
        let pipeline = fullscreen_with_state(
            crate::pipeline_stats::PipelineCtx::with_cache(device, collector, cache),
            "scene multiply",
            SCENE_MULTIPLY_WGSL,
            "scene_multiply",
            &layout,
            (format.samples, Some(format.depth)),
            multiply_color_target(format.preset.color_format()),
        );
        Self { pipeline, inputs }
    }

    /// Records the full-screen triangle that multiplies scene colour.
    pub fn draw(&self, pass: &mut crate::pipeline_stats::FramePass<'_, '_>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.inputs, &[]);
        pass.draw(0..3, 0..1);
    }
}

pub(crate) struct MaskImage {
    pub size: [u32; 2],
    pub coverage: Vec<u8>,
}

pub(crate) struct Multiply {
    pipeline: RenderPipeline,
    unmasked: BindGroup,
    masks: Vec<BindGroup>,
}

impl Multiply {
    /// Builds the multiply pipeline and uploads its masks.
    /// # Errors
    /// Rejects mask dimensions exceeding the adapter texture limit.
    pub fn new(
        gpu: &GpuCx<'_>,
        output: TextureFormat,
        effects: BindingResource<'_>,
        images: &[MaskImage],
    ) -> Result<Self, Error> {
        let device = gpu.device;
        let max = device.limits().max_texture_dimension_2d;
        if images
            .iter()
            .any(|image| image.size.into_iter().any(|edge| edge > max))
        {
            return Err("screen multiply mask exceeds the adapter texture size limit".into());
        }
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("screen multiply inputs"),
            entries: &[
                texture(0, TextureSampleType::Float { filterable: false }),
                uniform(3, ShaderStages::FRAGMENT),
            ],
        });
        let pipeline = fullscreen_with_state(
            crate::pipeline_stats::PipelineCtx::with_cache(device, &gpu.collector, gpu.cache),
            "screen multiply",
            MULTIPLY_WGSL,
            "multiply",
            &layout,
            (1, None),
            multiply_color_target(output),
        );
        let bind = |size, coverage| {
            let mask = device.create_texture(&TextureDescriptor {
                label: Some("screen multiply mask"),
                size: extent(size),
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::R8Unorm,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                view_formats: &[],
            });
            write_image(gpu.queue, &mask, 0, size, coverage, 1);
            let view = mask.create_view(&TextureViewDescriptor::default());
            device.create_bind_group(&BindGroupDescriptor {
                label: Some("screen multiply inputs"),
                layout: &layout,
                entries: &[
                    view_entry(0, &view),
                    BindGroupEntry {
                        binding: 3,
                        resource: effects.clone(),
                    },
                ],
            })
        };
        Ok(Self {
            pipeline,
            unmasked: bind([1, 1], &[255]),
            masks: images
                .iter()
                .map(|image| bind(image.size, &image.coverage))
                .collect(),
        })
    }

    /// Checks that an active multiplier can bind its mask.
    /// # Errors
    /// Rejects an unknown mask when alpha is positive.
    pub fn validate(&self, effect: ScreenMultiply) -> Result<(), Error> {
        if effect.alpha > 0.0 && effect.mask.is_some_and(|mask| mask.0 >= self.masks.len()) {
            return Err("screen multiply mask is missing from renderer setup".into());
        }
        Ok(())
    }

    /// Draws the full-screen multiplier with an optional registered mask.
    /// # Panics
    /// Panics if the supplied mask index is missing.
    pub fn draw(
        &self,
        pass: &mut crate::pipeline_stats::FramePass<'_, '_>,
        mask: Option<MultiplyMaskId>,
    ) {
        let group = mask.map_or(&self.unmasked, |id| &self.masks[id.0]);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.draw(0..3, 0..1);
    }
}

pub(crate) fn multiply_color_target(format: TextureFormat) -> ColorTargetState {
    ColorTargetState {
        format,
        blend: Some(BlendState {
            color: BlendComponent {
                src_factor: BlendFactor::Dst,
                dst_factor: BlendFactor::Zero,
                operation: BlendOperation::Add,
            },
            alpha: BlendComponent::REPLACE,
        }),
        write_mask: ColorWrites::COLOR,
    }
}

/// Thin lens with distances in metres and focal length in millimetres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthOfField {
    /// Distance to the focal plane in metres, kept at least one millimetre beyond the focal
    /// length.
    pub focus_distance: f32,
    /// Lens f-number, limited to at least 0.1. Lower values increase defocus.
    pub aperture_f_number: f32,
    /// Focal length in millimetres, clamped to 1 through 500.
    pub focal_length_mm: f32,
    /// Sample budget, capped by the renderer preset.
    pub bokeh_quality: Preset,
}
impl Default for DepthOfField {
    fn default() -> Self {
        Self {
            focus_distance: 4.,
            aperture_f_number: 2.8,
            focal_length_mm: 50.,
            bokeh_quality: Preset::High,
        }
    }
}

/// Main view only. All effects are off by default.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CameraEffects {
    /// Optional thin-lens settings for blurring surfaces outside the focal plane.
    pub dof: Option<DepthOfField>,
    /// Fraction of a frame exposed, in degrees (0 to 360).
    pub shutter_angle: f32,
    /// Request temporal antialiasing with camera jitter on supported backends.
    pub taa: bool,
    /// Contrast sharpening from zero to one.
    pub sharpening: f32,
    /// Reconstruct the scene at output resolution when rendering at a different size.
    pub spatial_upscale: bool,
    /// Blur only draws inside [`Scene::with_motion_id`](crate::Scene::with_motion_id). A camera
    /// move, and anything without an identity, then stays sharp.
    pub object_blur_only: bool,
}

/// A High-only resolve of direct diffuse lighting. Run before AO, fog and
/// transparency so those passes see ordinary opaque colour and coverage.
pub(crate) struct Diffusion {
    pub temp: TextureView,
    pub view: TextureView,
    pub pipelines: DiffusionPipelines,
    pub inputs: Option<[BindGroup; 2]>,
    /// Frames since something last scattered light.
    idle: u32,
}

/// The two directional blur passes. They do not depend on the size, so a renderer makes them
/// once, when something first scatters light.
#[derive(Clone)]
pub(crate) struct DiffusionPipelines {
    layout: BindGroupLayout,
    vertical_layout: BindGroupLayout,
    pub horizontal: RenderPipeline,
    pub vertical: RenderPipeline,
}

impl Diffusion {
    pub(crate) fn views(&self) -> [&TextureView; 2] {
        [&self.temp, &self.view]
    }

    /// Creates the High-tier diffuse lighting targets for a view of this size.
    pub fn new(device: &Device, size: [u32; 2], pipelines: &DiffusionPipelines) -> Self {
        let preset = Preset::High;
        let view = crate::renderer::target(
            device,
            "diffuse lighting",
            size,
            preset.color_format(),
            1,
            TextureUsages::TEXTURE_BINDING,
        );
        let temp = crate::renderer::target(
            device,
            "horizontal diffusion",
            size,
            preset.color_format(),
            1,
            TextureUsages::TEXTURE_BINDING,
        );
        Self {
            temp,
            view,
            pipelines: pipelines.clone(),
            inputs: None,
            idle: 0,
        }
    }

    /// Notes whether this frame scatters light. False once enough frames did not, when the
    /// targets are only in the way.
    pub fn in_use(&mut self, scatters: bool) -> bool {
        const REST_FRAMES: u32 = 60;
        self.idle = if scatters { 0 } else { self.idle + 1 };
        self.idle < REST_FRAMES
    }

    /// Binds the scene's colour, samples and depth again after one of them changed.
    pub fn bind(
        &mut self,
        device: &Device,
        color: &TextureView,
        samples: &TextureView,
        depth: &TextureView,
        frame: BindingResource,
    ) {
        let bind = device.create_bind_group(&BindGroupDescriptor {
            label: Some("diffusion inputs"),
            layout: &self.pipelines.layout,
            entries: &[
                view_entry(0, color),
                view_entry(5, samples),
                view_entry(1, &self.view),
                view_entry(3, depth),
                BindGroupEntry {
                    binding: 4,
                    resource: frame.clone(),
                },
            ],
        });
        let vertical_bind = device.create_bind_group(&BindGroupDescriptor {
            label: Some("vertical diffusion"),
            layout: &self.pipelines.vertical_layout,
            entries: &[
                view_entry(0, color),
                view_entry(1, &self.view),
                view_entry(2, &self.temp),
                view_entry(3, depth),
                BindGroupEntry {
                    binding: 4,
                    resource: frame,
                },
            ],
        });
        self.inputs = Some([bind, vertical_bind]);
    }
}

impl DiffusionPipelines {
    /// Compiles both passes. With `preserve_tags` the second leaves the alpha channel alone,
    /// where the samples carry reflection tags.
    pub fn new(ctx: crate::pipeline_stats::PipelineCtx<'_>, preserve_tags: bool) -> Self {
        let device = ctx.device;
        let preset = Preset::High;
        let depth_entry = entry(
            3,
            ShaderStages::FRAGMENT,
            BindingType::Texture {
                sample_type: TextureSampleType::Depth,
                view_dimension: TextureViewDimension::D2,
                multisampled: true,
            },
        );
        let camera = uniform(4, ShaderStages::FRAGMENT);
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("diffusion inputs"),
            entries: &[
                texture(0, TextureSampleType::Float { filterable: false }),
                texture(1, TextureSampleType::Float { filterable: false }),
                depth_entry,
                camera,
                entry(
                    5,
                    ShaderStages::FRAGMENT,
                    BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: false },
                        view_dimension: TextureViewDimension::D2,
                        multisampled: true,
                    },
                ),
            ],
        });
        let vertical_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("vertical diffusion"),
            entries: &[
                texture(0, TextureSampleType::Float { filterable: false }),
                texture(1, TextureSampleType::Float { filterable: false }),
                texture(2, TextureSampleType::Float { filterable: false }),
                depth_entry,
                camera,
            ],
        });
        let filter = |fragment, layout: &BindGroupLayout, samples| {
            fullscreen_with_state(
                ctx,
                "diffusion",
                concat!(
                    include_str!("../shaders/fullscreen.wgsl"),
                    include_str!("../shaders/sss.wgsl")
                ),
                fragment,
                layout,
                (samples, None),
                ColorTargetState {
                    format: preset.color_format(),
                    blend: None,
                    write_mask: if samples > 1 && preserve_tags {
                        ColorWrites::COLOR
                    } else {
                        ColorWrites::ALL
                    },
                },
            )
        };
        Self {
            horizontal: filter("horizontal_scene", &layout, 1),
            vertical: filter("diffuse_scene", &vertical_layout, preset.samples()),
            layout,
            vertical_layout,
        }
    }
}
