//! Local reflection probes and screen-space tracing for opaque surfaces.

use crate::{
    GpuCx, Preset, ReflectionProbe,
    geometry::{entry, texture, uniform, view_entry},
    pipeline_stats::{FrameStage, FrameStats, PipelineCtx},
    post::{fullscreen, fullscreen_with_state},
    renderer::{attachment, blit, extent, target},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use wgpu::{
    util::{BufferInitDescriptor, DeviceExt, TextureDataOrder},
    *,
};

/// Main-view opaque reflections. Screen tracing automatically uses stock and graph PBR roughness.
/// Custom opaque shaders may write perceptual roughness * (254/255) in alpha.
/// Alpha one selects the view fallback. Transparent passes retain coverage.
#[derive(Clone, Debug)]
pub struct Reflections {
    /// Up to four local cubemaps used for reflections in their influence boxes.
    pub probes: [Option<ReflectionProbe>; 4],
    /// Linear radiance outside the influence boxes. Left out while
    /// [`Effects::reflected_light`](crate::environment::Effects::reflected_light) is off.
    pub sky: [f32; 3],
    /// Nonnegative multiplier on reflected radiance, with negative values treated as zero.
    pub strength: f32,
    /// Probe-only roughness and fallback for untagged opaque pixels.
    pub roughness: f32,
    /// Enable hierarchical tracing on non-GL backends.
    pub screen_space: bool,
    /// Maximum distance behind a visible surface for a screen hit, in metres.
    pub thickness: f32,
}
impl Reflections {
    /// Also available for custom extensions of the default material.
    /// The renderer already applies this to stock and graph passes.
    pub fn stock_material(
        &self,
        device: &Device,
    ) -> Option<fn(crate::MaterialModule) -> crate::MaterialModule> {
        (self.screen_space && device.adapter_info().backend != Backend::Gl)
            .then_some(Self::tag_opaque)
    }

    pub(crate) fn tag_opaque(mut module: crate::MaterialModule) -> crate::MaterialModule {
        if module
            .passes
            .iter()
            .any(|p| p.phase == crate::MaterialPhase::Opaque)
        {
            module.source = module
                .source
                .replace("const SSR_RECEIVER = false;", "const SSR_RECEIVER = true;")
                .into();
        }
        module
    }

    /// Register another influence box, returning an error if all four slots are occupied.
    pub fn add_probe(&mut self, probe: ReflectionProbe) -> Result<(), String> {
        let slot = self
            .probes
            .iter_mut()
            .find(|slot| slot.is_none())
            .ok_or("at most four reflection probes per view")?;
        *slot = Some(probe);
        Ok(())
    }
}
impl Default for Reflections {
    fn default() -> Self {
        Self {
            probes: Default::default(),
            sky: [0.02, 0.025, 0.04],
            strength: 0.2,
            roughness: 0.15,
            screen_space: false,
            thickness: 0.1,
        }
    }
}

const COMMON: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    include_str!("../shaders/frame_effects.wgsl"),
    include_str!("../shaders/depth_reconstruct.wgsl")
);
pub(crate) fn sources(ssr: bool, msaa: bool) -> (String, String) {
    const LOAD: &str = include_str!("../shaders/depth_load.wgsl");
    const MSAA: &str = include_str!("../shaders/reflection_samples.wgsl");
    let mut source = [
        COMMON,
        if msaa { MSAA } else { LOAD },
        include_str!("../shaders/reflections.wgsl"),
    ]
    .concat();
    if ssr {
        // Both the trace and its fallback must use the receiver's roughness.
        source = source.replace(
            "settings.params.x * probe.center_lod.w",
            "receiver_roughness * probe.center_lod.w",
        );
        source.push_str(include_str!("../shaders/ssr.wgsl"));
        source.push_str(if msaa {
            "@group(0) @binding(10) var receivers: texture_2d<f32>;
            fn receiver_tag(p: vec2<i32>) -> f32 {
                return textureLoad(receivers,p,0)[coverage_sample];
            }"
        } else {
            "fn receiver_tag(p: vec2<i32>) -> f32 { return textureLoad(opaque,p,0).a; }"
        });
    }
    if msaa {
        let entry = if ssr { "screen_reflections" } else { "probes" };
        source.push_str(&format!("@fragment fn per_sample(v: Screen, @builtin(sample_index) sample: u32) -> @location(0) vec4<f32> {{
            coverage_sample = sample;
            return {entry}_color(v);
        }}"));
    }
    (
        source,
        [COMMON, LOAD, include_str!("../shaders/hiz.wgsl")].concat(),
    )
}

struct Pyramid {
    msaa_layout: Option<BindGroupLayout>,
    nearest_color: Option<RenderPipeline>,
    layout: BindGroupLayout,
    base: RenderPipeline,
    reduce: RenderPipeline,
}
// Each renderer tracks its own resident generation. Record all copies before
// any draw reads the cube, including when multiple frames are in flight.
struct LiveCube {
    probe: ReflectionProbe,
    resident: Mutex<Arc<[u8]>>,
}

pub(crate) struct Pass {
    live: Vec<LiveCube>,
    device: Device,
    queue: Queue,
    layout: BindGroupLayout,
    pipeline: RenderPipeline,
    params: Buffer,
    sky: [f32; 3],
    // Whether `params` holds the sky or black.
    lit: AtomicBool,
    cubes: Vec<TextureView>,
    sampler: Sampler,
    pyramid: Option<Pyramid>,
    preset: Preset,
}
pub(crate) struct Inputs {
    group: BindGroup,
    levels: Vec<(TextureView, BindGroup)>,
    snapshot: Option<TextureView>,
    receivers: Option<TextureView>,
}
impl Inputs {
    /// The levels are views of one texture.
    pub(crate) fn views(&self) -> impl Iterator<Item = &TextureView> {
        self.snapshot
            .iter()
            .chain(&self.receivers)
            .chain(self.levels.first().map(|(view, _)| view))
    }

    pub(crate) fn texture_bytes(&self) -> u64 {
        self.views()
            .map(|view| {
                let texture = view.texture();
                let bytes = u64::from(texture.format().block_copy_size(None).unwrap());
                (0..texture.mip_level_count())
                    .map(|level| {
                        let w = (texture.width() >> level).max(1);
                        let h = (texture.height() >> level).max(1);
                        u64::from(w) * u64::from(h) * bytes
                    })
                    .sum::<u64>()
            })
            .sum()
    }
}

fn cube(device: &Device, queue: &Queue, size: u32, data: &[u8]) -> TextureView {
    device
        .create_texture_with_data(
            queue,
            &TextureDescriptor {
                label: Some("reflection probe"),
                size: Extent3d {
                    width: size,
                    height: size,
                    depth_or_array_layers: 6,
                },
                mip_level_count: size.ilog2() + 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba16Float,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_SRC,
                view_formats: &[],
            },
            TextureDataOrder::MipMajor,
            data,
        )
        .create_view(&TextureViewDescriptor {
            dimension: Some(TextureViewDimension::Cube),
            ..Default::default()
        })
}

impl Pass {
    /// Prepares probe textures and the tracing pipelines supported by the device and tier.
    pub fn new(gpu: &GpuCx<'_>, (preset, samples): (Preset, u32), config: &Reflections) -> Self {
        let device = gpu.device;
        let ctx = PipelineCtx::with_cache(device, &gpu.collector, gpu.cache);
        let ssr = config.screen_space && device.adapter_info().backend != Backend::Gl;
        let (source, hiz) = sources(ssr, preset.is_high());
        let float = TextureSampleType::Float { filterable: false };
        let frag = ShaderStages::FRAGMENT;
        let layout_for = |entries: &[BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&BindGroupLayoutDescriptor {
                label: Some("reflection inputs"),
                entries,
            })
        };
        let pyramid = ssr.then(|| {
            let layout = layout_for(&[texture(1, float), uniform(3, frag)]);
            let msaa_layout = preset.is_high().then(|| {
                layout_for(&[
                    entry(
                        4,
                        frag,
                        BindingType::Texture {
                            sample_type: TextureSampleType::Depth,
                            view_dimension: TextureViewDimension::D2,
                            multisampled: true,
                        },
                    ),
                    entry(
                        5,
                        frag,
                        BindingType::Texture {
                            sample_type: float,
                            view_dimension: TextureViewDimension::D2,
                            multisampled: true,
                        },
                    ),
                ])
            });
            let make = |name, layout: &BindGroupLayout| {
                fullscreen(
                    ctx,
                    "hierarchical depth",
                    &hiz,
                    name,
                    layout,
                    TextureFormat::R32Float,
                )
            };
            Pyramid {
                base: match &msaa_layout {
                    Some(l) => make("base_msaa", l),
                    None => make("base", &layout),
                },
                reduce: make("reduce", &layout),
                nearest_color: msaa_layout.as_ref().map(|l| {
                    crate::post::fullscreen_targets(
                        ctx,
                        "nearest opaque color",
                        &hiz,
                        "nearest_color",
                        l,
                        (1, None),
                        &[
                            Some(preset.color_format().into()),
                            Some(TextureFormat::Rgba8Unorm.into()),
                        ],
                    )
                }),
                msaa_layout,
                layout,
            }
        });
        let mut entries = vec![
            uniform(0, frag),
            texture(1, float),
            entry(2, frag, BindingType::Sampler(SamplerBindingType::Filtering)),
            uniform(3, frag),
        ];
        if preset.is_high() {
            entries[1] = entry(
                1,
                frag,
                BindingType::Texture {
                    sample_type: TextureSampleType::Depth,
                    view_dimension: TextureViewDimension::D2,
                    multisampled: true,
                },
            );
        }
        for i in 4..8 {
            entries.push(entry(
                i,
                frag,
                BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::Cube,
                    multisampled: false,
                },
            ));
        }
        if ssr {
            entries.extend([texture(8, float), texture(9, float)]);
            if preset.is_high() {
                entries.push(texture(10, float));
            }
        }
        let layout = layout_for(&entries);
        let pipeline = fullscreen_with_state(
            ctx,
            "reflections",
            &source,
            if preset.is_high() {
                "per_sample"
            } else if ssr {
                "screen_reflections"
            } else {
                "probes"
            },
            &layout,
            (samples, None),
            ColorTargetState {
                format: preset.color_format(),
                blend: Some(BlendState {
                    color: BlendComponent {
                        src_factor: BlendFactor::One,
                        dst_factor: BlendFactor::One,
                        operation: BlendOperation::Add,
                    },
                    alpha: BlendComponent::REPLACE,
                }),
                // Restore opaque coverage after consuming the temporary tag.
                // Sky fragments discard and keep their original clear alpha.
                write_mask: if ssr {
                    ColorWrites::ALL
                } else {
                    ColorWrites::COLOR
                },
            },
        );
        let mut values = [[0f32; 4]; 10];
        let [r, g, b] = config.sky;
        values[0] = [r, g, b, config.strength.max(0.)];
        let mut cubes = Vec::new();
        let mut live = Vec::new();
        for (i, p) in config.probes.iter().flatten().enumerate() {
            let b = p.bounds;
            values[2 + i * 2] = b.center.extend(b.resolution.ilog2() as f32).to_array();
            values[3 + i * 2] = b.half_extent.extend(b.blend).to_array();
            let data = if device.adapter_info().backend == Backend::Gl {
                p.faces.clone()
            } else {
                let current = p.current();
                live.push(LiveCube {
                    probe: p.clone(),
                    resident: Mutex::new(current.clone()),
                });
                current
            };
            cubes.push(cube(device, gpu.queue, b.resolution, &data));
        }
        values[1] = [
            config.roughness.clamp(0., 1.),
            cubes.len() as f32,
            config.thickness.max(0.),
            0.,
        ];
        if cubes.is_empty() {
            cubes.push(cube(device, gpu.queue, 1, &[0; 48]));
        }
        let params = device.create_buffer_init(&BufferInitDescriptor {
            label: Some("probe boxes"),
            contents: bytemuck::cast_slice(&values),
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        });
        let sampler = device.create_sampler(&SamplerDescriptor {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mipmap_filter: MipmapFilterMode::Linear,
            ..Default::default()
        });
        Self {
            layout,
            pipeline,
            params,
            sky: config.sky,
            lit: AtomicBool::new(true),
            cubes,
            live,
            device: device.clone(),
            queue: gpu.queue.clone(),
            sampler,
            pyramid,
            preset,
        }
    }

    /// Whether High screen tracing requires a multisampled colour input.
    pub fn samples_msaa(&self) -> bool {
        self.pyramid.is_some() && self.preset.is_high()
    }

    /// Binds colour and depth for probe sampling and optional screen tracing.
    /// # Panics
    /// Panics if screen tracing receives a `[0, 0]` view or lacks multisampled colour on High.
    pub fn bind(
        &self,
        device: &Device,
        size: [u32; 2],
        depth: &TextureView,
        opaque_depth: &Texture,
        msaa: Option<&TextureView>,
        effects: BindingResource<'_>,
    ) -> Inputs {
        let frame = BindGroupEntry {
            binding: 3,
            resource: effects,
        };
        let mut levels = Vec::new();
        let snapshot = self.pyramid.as_ref().map(|_| {
            target(
                device,
                "opaque snapshot",
                size,
                self.preset.color_format(),
                1,
                TextureUsages::TEXTURE_BINDING
                    | TextureUsages::COPY_DST
                    | TextureUsages::RENDER_ATTACHMENT,
            )
        });
        // Keep the four receiver tags separate from the nearest ray-hit color.
        let receivers = self.samples_msaa().then(|| {
            target(
                device,
                "SSR receiver roughness",
                size,
                TextureFormat::Rgba8Unorm,
                1,
                TextureUsages::TEXTURE_BINDING,
            )
        });
        let multisampled = self.preset.is_high().then(|| {
            opaque_depth.create_view(&TextureViewDescriptor {
                aspect: TextureAspect::DepthOnly,
                ..Default::default()
            })
        });
        let hierarchy = self.pyramid.as_ref().map(|p| {
            let count = size[0].max(size[1]).ilog2() + 1;
            let image = device.create_texture(&TextureDescriptor {
                label: Some("hierarchical Z"),
                size: extent(size),
                mip_level_count: count,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::R32Float,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            for mip in 0..count {
                let view = image.create_view(&TextureViewDescriptor {
                    base_mip_level: mip,
                    mip_level_count: Some(1),
                    ..Default::default()
                });
                let input = levels.last().map_or(depth, |(v, _)| v);
                let group = if mip == 0
                    && let Some((layout, view)) = p.msaa_layout.as_ref().zip(multisampled.as_ref())
                {
                    device.create_bind_group(&BindGroupDescriptor {
                        label: Some("minimum sample depth"),
                        layout,
                        entries: &[
                            view_entry(4, view),
                            view_entry(5, msaa.expect("High uses multisampled color")),
                        ],
                    })
                } else {
                    device.create_bind_group(&BindGroupDescriptor {
                        label: Some("depth reduction"),
                        layout: &p.layout,
                        entries: &[view_entry(1, input), frame.clone()],
                    })
                };
                levels.push((view, group));
            }
            image.create_view(&Default::default())
        });
        let mut entries = vec![
            BindGroupEntry {
                binding: 0,
                resource: self.params.as_entire_binding(),
            },
            view_entry(1, multisampled.as_ref().unwrap_or(depth)),
            BindGroupEntry {
                binding: 2,
                resource: BindingResource::Sampler(&self.sampler),
            },
            frame,
        ];
        for i in 0..4 {
            entries.push(view_entry(
                4 + i as u32,
                self.cubes.get(i).unwrap_or(&self.cubes[0]),
            ));
        }
        if let Some((h, s)) = hierarchy.as_ref().zip(snapshot.as_ref()) {
            entries.extend([view_entry(8, h), view_entry(9, s)]);
            if let Some(tags) = &receivers {
                entries.push(view_entry(10, tags));
            }
        }
        let group = device.create_bind_group(&BindGroupDescriptor {
            label: Some("reflections"),
            layout: &self.layout,
            entries: &entries,
        });
        Inputs {
            group,
            levels,
            receivers,
            snapshot,
        }
    }
    /// Records the reflection passes for the current view, with the sky only when `lit`.
    /// # Panics
    /// Panics if High screen tracing lacks receiver tags.
    pub fn draw(
        &self,
        encoder: &mut CommandEncoder,
        inputs: &Inputs,
        color: &TextureView,
        lit: bool,
        stats: &mut FrameStats,
    ) -> usize {
        if self.lit.swap(lit, Ordering::Relaxed) != lit {
            let sky = if lit { self.sky } else { [0.; 3] };
            self.queue
                .write_buffer(&self.params, 0, bytemuck::cast_slice(&sky));
        }
        for (live, dst) in self.live.iter().zip(&self.cubes) {
            let current = live.probe.current();
            let mut resident = live.resident.lock().unwrap();
            if Arc::ptr_eq(&current, &resident) {
                continue;
            }
            let size = live.probe.bounds.resolution;
            let src = cube(&self.device, &self.queue, size, &current);
            // Commit independently of the caller's encoder, which may be discarded.
            let mut upload = self.device.create_command_encoder(&Default::default());
            for mip_level in 0..=size.ilog2() {
                let side = size >> mip_level;
                upload.copy_texture_to_texture(
                    TexelCopyTextureInfo {
                        mip_level,
                        ..src.texture().as_image_copy()
                    },
                    TexelCopyTextureInfo {
                        mip_level,
                        ..dst.texture().as_image_copy()
                    },
                    Extent3d {
                        width: side,
                        height: side,
                        depth_or_array_layers: 6,
                    },
                );
            }
            self.queue.submit([upload.finish()]);
            *resident = current;
        }
        if let Some((p, snapshot)) = self.pyramid.as_ref().zip(inputs.snapshot.as_ref()) {
            if let Some(resolve) = &p.nearest_color {
                let tags = inputs.receivers.as_ref().expect("High SSR receiver tags");
                let mut pass = stats.begin_pass(
                    encoder,
                    &RenderPassDescriptor {
                        label: Some("nearest opaque color"),
                        color_attachments: &[
                            attachment(snapshot, None, LoadOp::Clear(Color::BLACK)),
                            attachment(tags, None, LoadOp::Clear(Color::BLACK)),
                        ],
                        ..Default::default()
                    },
                    FrameStage::Opaque,
                );
                pass.set_pipeline(resolve);
                pass.set_bind_group(0, &inputs.levels[0].1, &[]);
                pass.draw(0..3, 0..1);
            } else if color.texture().sample_count() > 1 {
                let desc = RenderPassDescriptor {
                    label: Some("resolve opaque colour for reflections"),
                    color_attachments: &[attachment(color, Some(snapshot), LoadOp::Load)],
                    ..Default::default()
                };
                drop(stats.begin_pass(encoder, &desc, FrameStage::Opaque));
            } else {
                encoder.copy_texture_to_texture(
                    color.texture().as_image_copy(),
                    snapshot.texture().as_image_copy(),
                    color.texture().size(),
                );
            }
            for (i, (view, bind)) in inputs.levels.iter().enumerate() {
                blit(
                    encoder,
                    "hierarchical depth",
                    view,
                    if i == 0 { &p.base } else { &p.reduce },
                    bind,
                    None,
                    (stats, FrameStage::Opaque),
                );
            }
        }
        let mut pass = stats.begin_pass(
            encoder,
            &RenderPassDescriptor {
                label: Some("reflections"),
                color_attachments: &[attachment(color, None, LoadOp::Load)],
                ..Default::default()
            },
            FrameStage::Opaque,
        );
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &inputs.group, &[]);
        pass.draw(0..3, 0..1);
        inputs.levels.len() + 1 + usize::from(self.samples_msaa())
    }
}
