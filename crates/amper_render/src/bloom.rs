//! Multiresolution filtering for scene glow.

use crate::pipeline_stats::{FrameStage, FrameStats};
use wgpu::{util::DeviceExt, *};

use crate::{
    geometry::{entry, texture, uniform, view_entry},
    post::fullscreen,
    renderer::{blit, target},
};

/// Controls the resolution, spread and contribution of scene glow.
#[derive(Clone, Copy, Debug)]
pub struct BloomSettings {
    /// Controls the upsampling radius. Linear input uses a separate, fixed highlight threshold of 0.75.
    pub threshold: f32,
    /// Strength of the filtered glow in the final image.
    pub intensity: f32,
    /// Weight of coarser levels during reconstruction, clamped to 0 through 1.
    pub scatter: f32,
    /// Nonnegative upper bound on highlight energy entering the linear filter.
    pub clamp: f32,
    /// Requested pyramid depth from 1 through 8, capped at three on reduced tiers.
    pub iterations: u32,
    /// Start at a quarter of each image dimension instead of half, forced on reduced tiers.
    pub quarter_resolution: bool,
}

impl BloomSettings {
    fn resolve_format(&mut self, reduced: bool) -> TextureFormat {
        if reduced {
            self.quarter_resolution = true;
            self.iterations = self.iterations.min(3);
            TextureFormat::Rgba8Unorm
        } else {
            TextureFormat::Rgba16Float
        }
    }

    /// Upsample radius in coarse texels, stored via the legacy threshold field.
    pub fn radius(self) -> f32 {
        (self.threshold / 1.68).clamp(0.5, 2.0)
    }

    /// Set the upsample radius without changing the legacy settings layout.
    pub fn with_radius(mut self, radius: f32) -> Self {
        self.threshold = radius.clamp(0.5, 2.0) * 1.68;
        self
    }
}

impl Default for BloomSettings {
    fn default() -> Self {
        Self {
            threshold: 1.68,
            intensity: 0.19,
            scatter: 0.482,
            clamp: 65472.0,
            iterations: 3,
            quarter_resolution: false,
        }
    }
}

pub(crate) struct Bloom {
    settings: BloomSettings,
    layout: BindGroupLayout,
    sampler: Sampler,
    settings_buffer: Buffer,
    format: TextureFormat,
    pipelines: Vec<RenderPipeline>,
}

pub(crate) struct BloomTargets {
    levels: Vec<Level>,
    pub result: TextureView,
}

impl BloomTargets {
    /// The result is the last level.
    pub(crate) fn views(&self) -> impl Iterator<Item = &TextureView> {
        self.levels.iter().map(|level| &level.target)
    }
}

struct Level {
    target: TextureView,
    bindings: BindGroup,
    pipeline: usize,
}

pub(crate) const BLOOM_WGSL: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    "\n",
    include_str!("../shaders/bloom.wgsl")
);

impl Bloom {
    /// Builds glow filters for the scene encoding and selects lower precision on reduced tiers.
    pub fn new(
        device: &Device,
        mut settings: BloomSettings,
        reduced: bool,
        input: crate::PostInput,
        selective: bool,
        collector: &crate::pipeline_stats::PipelineCollector,
        cache: Option<&PipelineCache>,
    ) -> Self {
        let format = settings.resolve_format(reduced);
        let values = [
            settings.radius(),
            if settings.quarter_resolution {
                2.0
            } else {
                1.0
            },
            settings.scatter.clamp(0.0, 1.0),
            settings.clamp.max(0.0),
        ];
        let settings_buffer = amper_client_core::heap_scope!(
            Wgpu,
            device.create_buffer_init(&util::BufferInitDescriptor {
                label: Some("bloom parameters"),
                contents: bytemuck::cast_slice(&values),
                usage: BufferUsages::UNIFORM,
            })
        );
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("bloom inputs"),
            entries: &[
                texture(0, TextureSampleType::Float { filterable: true }),
                entry(
                    1,
                    ShaderStages::FRAGMENT,
                    BindingType::Sampler(SamplerBindingType::Filtering),
                ),
                texture(2, TextureSampleType::Float { filterable: true }),
                uniform(3, ShaderStages::FRAGMENT),
            ],
        });
        let sampler = device.create_sampler(&SamplerDescriptor {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..Default::default()
        });
        let pipelines = ["downsample", "upsample"]
            .into_iter()
            .chain((input == crate::PostInput::Linear).then_some(if selective {
                "extract_weighted"
            } else {
                "extract"
            }))
            .map(|label| {
                fullscreen(
                    crate::pipeline_stats::PipelineCtx::with_cache(device, collector, cache),
                    label,
                    BLOOM_WGSL,
                    label,
                    &layout,
                    format,
                )
            })
            .collect();
        Self {
            settings,
            layout,
            sampler,
            settings_buffer,
            format,
            pipelines,
        }
    }

    fn bind(&self, device: &Device, source: &TextureView, spread: &TextureView) -> BindGroup {
        device.create_bind_group(&BindGroupDescriptor {
            label: Some("bloom inputs"),
            layout: &self.layout,
            entries: &[
                view_entry(0, source),
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Sampler(&self.sampler),
                },
                view_entry(2, spread),
                BindGroupEntry {
                    binding: 3,
                    resource: self.settings_buffer.as_entire_binding(),
                },
            ],
        })
    }

    /// Allocates the filter pyramid and binds its levels to the source image.
    pub fn targets(
        &self,
        device: &Device,
        color: &TextureView,
        size: [u32; 2],
        warmup: bool,
    ) -> BloomTargets {
        let mut passes = Vec::new();
        let mut add = |size, source: &TextureView, spread: &TextureView, pipeline| {
            let target = target(
                device,
                "bloom level",
                size,
                self.format,
                1,
                TextureUsages::TEXTURE_BINDING,
            );
            let bindings = self.bind(device, source, spread);
            passes.push(Level {
                target: target.clone(),
                bindings,
                pipeline,
            });
            target
        };
        let mut sizes = mip_sizes(size, self.settings, warmup);
        let mut size = sizes.next().unwrap();
        let mut low = add(
            size,
            color,
            color,
            if self.pipelines.len() == 3 { 2 } else { 0 },
        );
        let mut down = Vec::new();
        for next in sizes {
            down.push((size, low.clone()));
            size = next;
            low = add(size, &low, &low, 0);
        }
        for (size, high) in down.iter().rev() {
            low = add(*size, high, &low, 1);
        }
        BloomTargets {
            levels: passes,
            result: low,
        }
    }

    /// Records the downsample and upsample passes and counts the work encoded.
    pub fn encode(
        &self,
        encoder: &mut CommandEncoder,
        targets: &BloomTargets,
        timing: Option<RenderPassTimestampWrites<'_>>,
        stats: &mut FrameStats,
    ) -> usize {
        for (index, level) in targets.levels.iter().enumerate() {
            let last = index + 1 == targets.levels.len();
            let time = timing.as_ref().and_then(|time| {
                (index == 0 || last).then_some(RenderPassTimestampWrites {
                    query_set: time.query_set,
                    beginning_of_pass_write_index: if index == 0 {
                        time.beginning_of_pass_write_index
                    } else {
                        None
                    },
                    end_of_pass_write_index: if last {
                        time.end_of_pass_write_index
                    } else {
                        None
                    },
                })
            });
            blit(
                encoder,
                "bloom",
                &level.target,
                &self.pipelines[level.pipeline],
                &level.bindings,
                time,
                (stats, FrameStage::Post),
            );
        }
        targets.levels.len()
    }
}

fn mip_sizes(
    size: [u32; 2],
    settings: BloomSettings,
    warmup: bool,
) -> impl Iterator<Item = [u32; 2]> {
    let divider = if settings.quarter_resolution { 4 } else { 2 };
    let first = size.map(|x| x.div_ceil(divider).max(1));
    let count = if warmup {
        2
    } else {
        settings.iterations.clamp(1, 8)
    };
    std::iter::successors(Some(first), |s| {
        (*s != [1, 1]).then(|| s.map(|x| x.div_ceil(2)))
    })
    .take(count as usize)
}

#[test]
fn odd_bloom_mips() {
    let mut b = BloomSettings {
        iterations: 8,
        ..Default::default()
    };
    assert_eq!(
        mip_sizes([17, 5], b, false).collect::<Vec<_>>(),
        [[9, 3], [5, 2], [3, 1], [2, 1], [1, 1]]
    );
    b.quarter_resolution = true;
    assert_eq!(
        mip_sizes([1, 9], b, false).collect::<Vec<_>>(),
        [[1, 3], [1, 2], [1, 1]]
    );
}

#[test]
fn reduced_bloom_budget() {
    let mut settings = BloomSettings {
        iterations: 8,
        ..Default::default()
    };
    let format = settings.resolve_format(true);
    let levels = mip_sizes([1920, 1080], settings, false).collect::<Vec<_>>();
    assert_eq!(levels, [[480, 270], [240, 135], [120, 68]]);
    let bytes = levels
        .iter()
        .chain(levels.iter().rev().skip(1))
        .map(|[w, h]| w * h * format.block_copy_size(None).unwrap())
        .sum::<u32>();
    assert!(bytes < 1_400_000);
}
