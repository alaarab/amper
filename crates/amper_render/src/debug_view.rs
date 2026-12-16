//! Diagnostic views of material, lighting and shadow data.

use serde::{Deserialize, Serialize};
use wgpu::{util::DeviceExt, *};

use crate::{
    ShadowSettings,
    geometry::{entry, texture, uniform, view_entry},
    pipeline_stats::PipelineCtx,
    post::fullscreen,
};

/// Main-view diagnostic, selected per frame. Cascade numbers are zero-based.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u32)]
pub enum DebugView {
    /// Render the ordinary scene without a diagnostic override.
    #[default]
    Off = 0,
    /// Show surface colour before lighting.
    Albedo = 1,
    /// Visualize world-space surface normals as colours.
    WorldNormal = 2,
    /// Show the attenuation applied by shadows.
    ShadowFactor = 3,
    /// Isolate diffuse shading from direct lights.
    DirectDiffuse = 4,
    /// Isolate specular highlights from direct lights.
    DirectSpecular = 5,
    /// Isolate the ambient lighting contribution.
    Ambient = 6,
    /// Show light emitted by surfaces.
    Emission = 7,
    /// Visualize ambient occlusion across the view.
    Ao = 8,
    /// Inspect depth in the first shadow cascade.
    ShadowMap0 = 9,
    /// Inspect depth in the second shadow cascade.
    ShadowMap1 = 10,
    /// Inspect depth in the third shadow cascade.
    ShadowMap2 = 11,
    /// Inspect depth in the fourth shadow cascade.
    ShadowMap3 = 12,
    /// Colour geometry by the mesh detail level selected for this view.
    Lod = 13,
}

impl DebugView {
    /// Comma-separated spellings accepted by the debug view parser.
    pub const NAMES: &str = "off, albedo, world-normal, shadow-factor, direct-diffuse, direct-specular, ambient, emission, ao, shadow-map-0, shadow-map-1, shadow-map-2, shadow-map-3, lod";

    /// Stable kebab-case spelling accepted by the debug view parser.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Albedo => "albedo",
            Self::WorldNormal => "world-normal",
            Self::ShadowFactor => "shadow-factor",
            Self::DirectDiffuse => "direct-diffuse",
            Self::DirectSpecular => "direct-specular",
            Self::Ambient => "ambient",
            Self::Emission => "emission",
            Self::Ao => "ao",
            Self::ShadowMap0 => "shadow-map-0",
            Self::ShadowMap1 => "shadow-map-1",
            Self::ShadowMap2 => "shadow-map-2",
            Self::ShadowMap3 => "shadow-map-3",
            Self::Lod => "lod",
        }
    }

    pub(crate) fn cascade(self) -> Option<usize> {
        match self {
            Self::ShadowMap0 => Some(0),
            Self::ShadowMap1 => Some(1),
            Self::ShadowMap2 => Some(2),
            Self::ShadowMap3 => Some(3),
            _ => None,
        }
    }
}

impl std::str::FromStr for DebugView {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        [
            Self::Off,
            Self::Albedo,
            Self::WorldNormal,
            Self::ShadowFactor,
            Self::DirectDiffuse,
            Self::DirectSpecular,
            Self::Ambient,
            Self::Emission,
            Self::Ao,
            Self::ShadowMap0,
            Self::ShadowMap1,
            Self::ShadowMap2,
            Self::ShadowMap3,
            Self::Lod,
        ]
        .into_iter()
        .find(|view| view.name() == name)
        .ok_or_else(|| format!("unknown debug view {name:?}; expected {}", Self::NAMES))
    }
}

pub(crate) const DEBUG_PRESENT_WGSL: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    r"
@group(0) @binding(0) var color: texture_2d<f32>;
@group(0) @binding(1) var bilinear: sampler;

@fragment fn present(v: Screen) -> @location(0) vec4<f32> {
    return vec4(textureSample(color, bilinear, v.uv).rgb, 1.0);
}
",
);
pub(crate) const SHADOW_DEBUG_WGSL: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    include_str!("../shaders/shadow_debug.wgsl"),
);

pub(crate) struct DebugPresent {
    layout: BindGroupLayout,
    pub pipeline: RenderPipeline,
    sampler: Sampler,
}

impl DebugPresent {
    /// Builds a diagnostic presentation pipeline for the output format.
    pub fn new(ctx: PipelineCtx<'_>, output: TextureFormat) -> Self {
        let device = ctx.device;
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("debug view inputs"),
            entries: &[
                texture(0, TextureSampleType::Float { filterable: true }),
                entry(
                    1,
                    ShaderStages::FRAGMENT,
                    BindingType::Sampler(SamplerBindingType::Filtering),
                ),
            ],
        });
        let pipeline = fullscreen(
            ctx,
            "debug view present",
            DEBUG_PRESENT_WGSL,
            "present",
            &layout,
            output,
        );
        let sampler = device.create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        Self {
            layout,
            pipeline,
            sampler,
        }
    }

    /// Binds the diagnostic colour texture for full-screen presentation.
    pub fn bind(&self, device: &Device, color: &TextureView) -> BindGroup {
        device.create_bind_group(&BindGroupDescriptor {
            label: Some("debug view inputs"),
            layout: &self.layout,
            entries: &[
                view_entry(0, color),
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }
}

pub(crate) struct ShadowDebug {
    pub pipeline: RenderPipeline,
    pub cascades: Vec<BindGroup>,
}

impl ShadowDebug {
    /// Builds the atlas viewer using the active cascade layout.
    pub fn new(
        ctx: PipelineCtx<'_>,
        output: TextureFormat,
        atlas: &TextureView,
        settings: ShadowSettings,
    ) -> Self {
        let device = ctx.device;
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("shadow debug inputs"),
            entries: &[
                texture(0, TextureSampleType::Depth),
                entry(
                    1,
                    ShaderStages::FRAGMENT,
                    BindingType::Sampler(SamplerBindingType::Comparison),
                ),
                uniform(2, ShaderStages::FRAGMENT),
            ],
        });
        let sampler = device.create_sampler(&SamplerDescriptor {
            label: Some("shadow debug nearest comparison"),
            compare: Some(CompareFunction::LessEqual),
            ..Default::default()
        });
        let cascades = (0..settings.count)
            .map(|index| {
                let tile = settings.tile();
                let params = [index as u32 * tile, tile, settings.atlas_size, 0];
                let buffer = device.create_buffer_init(&util::BufferInitDescriptor {
                    label: Some("shadow debug cascade"),
                    contents: bytemuck::bytes_of(&params),
                    usage: BufferUsages::UNIFORM,
                });
                device.create_bind_group(&BindGroupDescriptor {
                    label: Some("shadow debug cascade"),
                    layout: &layout,
                    entries: &[
                        view_entry(0, atlas),
                        BindGroupEntry {
                            binding: 1,
                            resource: BindingResource::Sampler(&sampler),
                        },
                        BindGroupEntry {
                            binding: 2,
                            resource: buffer.as_entire_binding(),
                        },
                    ],
                })
            })
            .collect();
        let pipeline = fullscreen(
            ctx,
            "shadow debug present",
            SHADOW_DEBUG_WGSL,
            "present",
            &layout,
            output,
        );
        Self { pipeline, cascades }
    }
}
