//! Camera-aligned participating media. All distances are in world metres.
use crate::{
    Preset,
    geometry::{entry, texture, uniform, view_entry},
    pipeline_stats::{FrameStage, FrameStats, PipelineCtx},
    post::fullscreen_with_state,
    renderer::attachment,
};
use glam::{Mat4, Vec3};
use wgpu::*;

/// Boundary used to evaluate a local fog volume.
#[derive(Debug, Clone, Copy)]
pub enum FogShape {
    /// Axis-aligned box around the volume centre.
    Box {
        /// Distance from the centre to each pair of faces in metres.
        half_extents: Vec3,
    },
    /// Round volume with equal reach in every direction.
    Sphere {
        /// Distance from the centre to the boundary in metres.
        radius: f32,
    },
}

/// Local contribution to the density of a fog grid.
#[derive(Debug, Clone, Copy)]
pub struct FogVolume {
    /// World-space centre in metres.
    pub center: Vec3,
    /// Geometry and dimensions relative to the centre.
    pub shape: FogShape,
    /// Local extinction per metre, clamped to 0 through 10.
    pub density: f32,
    /// Fraction of the radius over which density fades to zero.
    pub falloff: f32,
    /// Modulation amplitude (0..1) and spatial frequency (radians per metre).
    pub noise: f32,
    /// Spatial noise frequency in radians per metre, limited to 0 through 100.
    pub frequency: f32,
}

/// Global height fog and local volumes evaluated on a camera-aligned grid.
#[derive(Debug, Clone)]
pub struct FogSettings {
    /// Extinction per metre at base height.
    pub density: f32,
    /// World height in metres at which the authored density applies.
    pub base_height: f32,
    /// Inverse scale height. Zero gives a uniform medium.
    pub height_falloff: f32,
    /// Grid reach in metres, limited to 0.1 through 2000.
    pub distance: f32,
    /// Ambient in-scattering colour in linear RGB.
    pub ambient: Vec3,
    /// Strength of directional light shafts in the medium.
    pub shafts: f32,
    /// Maximum history contribution, clamped to 0 through 0.95. Changes in density or
    /// lighting reduce it to suppress trails.
    pub history_weight: f32,
    /// The grid evaluates the first eight volumes.
    pub volumes: Vec<FogVolume>,
}

impl Default for FogSettings {
    fn default() -> Self {
        Self {
            density: 0.035,
            base_height: 0.,
            height_falloff: 0.18,
            distance: 60.,
            ambient: Vec3::new(0.18, 0.23, 0.32),
            shafts: 1.,
            history_weight: 0.85,
            volumes: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct Params {
    previous: Mat4,
    inverse: Mat4,
    height: [f32; 4],
    ambient: [f32; 4],
    control: [f32; 4],
    volumes: [[[f32; 4]; 3]; 8],
}

fn bounded(v: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min, max)
    } else {
        min
    }
}

impl FogSettings {
    fn params(&self, preset: Preset) -> Params {
        let mut p = Params {
            previous: Mat4::IDENTITY,
            inverse: Mat4::IDENTITY,
            height: [
                bounded(self.density, 0., 10.),
                if self.base_height.is_finite() {
                    self.base_height
                } else {
                    0.
                },
                bounded(self.height_falloff, 0., 10.),
                bounded(self.distance, 0.1, 2000.),
            ],
            ambient: self
                .ambient
                .extend(self.shafts)
                .to_array()
                .map(|x| bounded(x, 0., 32.)),
            control: [
                f32::from(preset.reduced()),
                0.,
                0.,
                self.volumes.len().min(8) as f32,
            ],
            volumes: [[[0.; 4]; 3]; 8],
        };
        for (out, v) in p.volumes.iter_mut().zip(&self.volumes) {
            let (extent, sphere) = match v.shape {
                FogShape::Box { half_extents } => (half_extents, 0.),
                FogShape::Sphere { radius } => (Vec3::splat(radius), 1.),
            };
            if !v.center.is_finite() || !extent.is_finite() || extent.min_element() <= 0. {
                out[1] = [1.; 4];
                out[2][0] = 1.;
                continue;
            }
            *out = [
                v.center.extend(bounded(v.density, 0., 10.)).to_array(),
                extent.extend(sphere).to_array(),
                [
                    bounded(v.falloff, 0.001, 1.),
                    bounded(v.noise, 0., 1.),
                    bounded(v.frequency, 0., 100.),
                    0.,
                ],
            ];
        }
        p
    }
}

pub(crate) struct Fog {
    params: Params,
    /// The bytes `buffer` holds.
    sent: Vec<u8>,
    buffer: Buffer,
    pipeline: RenderPipeline,
    layout: BindGroupLayout,
    compute: Option<ComputePipeline>,
    weight: f32,
    frame: u32,
}

pub(crate) struct Inputs {
    apply: BindGroup,
    grid: Option<([BindGroup; 2], [u32; 2])>,
    volumes: Vec<TextureView>,
}

impl Inputs {
    pub(crate) fn views(&self) -> impl Iterator<Item = &TextureView> {
        self.volumes.iter()
    }
}

// Reuse the material frame ABI and the exact atlas addressing and fade rules.
pub(crate) fn sources() -> (String, String) {
    let frame = include_str!("../shaders/frame.wgsl");
    let shadow = include_str!("../shaders/shadow_visibility.wgsl");
    let common = include_str!("../shaders/fog.wgsl");
    (
        [
            frame,
            common,
            include_str!("../shaders/fullscreen.wgsl"),
            include_str!("../shaders/fog_apply.wgsl"),
        ]
        .join("\n"),
        [
            frame,
            common,
            include_str!("../shaders/fog_grid.wgsl"),
            shadow,
        ]
        .join("\n"),
    )
}

impl Fog {
    pub(crate) fn supports_grid(device: &Device, preset: Preset) -> bool {
        let limits = device.limits();
        preset.is_high()
            && limits.max_storage_textures_per_shader_stage >= 2
            && limits.max_compute_invocations_per_workgroup >= 64
            && limits.max_storage_buffers_per_shader_stage > 0
    }

    /// Creates the fog composite and, on capable High-tier devices, the requested compute pass.
    /// View binding allocates the history textures.
    pub fn new(
        ctx: PipelineCtx<'_>,
        preset: Preset,
        settings: &FogSettings,
        volumetric: bool,
    ) -> Self {
        let d = ctx.device;
        let grid = volumetric && Self::supports_grid(d, preset);
        let (apply, march) = sources();
        let compute = grid.then(|| {
            let module = ctx.create_shader_module(ShaderModuleDescriptor {
                label: Some("froxel lighting"),
                source: ShaderSource::Wgsl(march.into()),
            });
            ctx.create_compute_pipeline(&ComputePipelineDescriptor {
                label: Some("froxel integration"),
                layout: None,
                module: &module,
                entry_point: Some("march"),
                compilation_options: Default::default(),
                cache: ctx.cache,
            })
        });
        let f = ShaderStages::FRAGMENT;
        let entries = [
            uniform(0, f),
            uniform(1, f),
            texture(2, TextureSampleType::Float { filterable: false }),
            entry(
                3,
                f,
                BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::D3,
                    multisampled: false,
                },
            ),
            entry(4, f, BindingType::Sampler(SamplerBindingType::Filtering)),
        ];
        let layout = d.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("fog"),
            entries: &entries[..if grid { 5 } else { 3 }],
        });
        let pipeline = fullscreen_with_state(
            ctx,
            "fog",
            &apply,
            if grid { "resolve_grid" } else { "analytic" },
            &layout,
            (preset.samples(), None),
            ColorTargetState {
                format: preset.color_format(),
                blend: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: ColorWrites::COLOR,
            },
        );
        let buffer = d.create_buffer(&BufferDescriptor {
            label: Some("fog"),
            size: size_of::<Params>() as u64,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            params: settings.params(preset),
            sent: Vec::new(),
            buffer,
            pipeline,
            layout,
            compute,
            weight: bounded(settings.history_weight, 0., 0.95),
            frame: 0,
        }
    }

    /// Binds view resources used to integrate and composite the medium.
    pub fn bind(
        &self,
        d: &Device,
        size: [u32; 2],
        frame: BindingResource<'_>,
        depth: &TextureView,
        shadow: &TextureView,
        comparison: &Sampler,
    ) -> Inputs {
        let shared = [
            BindGroupEntry {
                binding: 0,
                resource: frame,
            },
            BindGroupEntry {
                binding: 1,
                resource: self.buffer.as_entire_binding(),
            },
        ];
        let group = |layout: &BindGroupLayout, extra: &[BindGroupEntry<'_>]| {
            d.create_bind_group(&BindGroupDescriptor {
                label: Some("fog"),
                layout,
                entries: &[&shared[..], extra].concat(),
            })
        };
        let layout = &self.layout;
        let Some(compute) = &self.compute else {
            return Inputs {
                apply: group(layout, &[view_entry(2, depth)]),
                grid: None,
                volumes: Vec::new(),
            };
        };
        let (tile, n) = (8, 64);
        let [width, height] =
            size.map(|x| x.div_ceil(tile).min(d.limits().max_texture_dimension_3d));
        let volume = |depth_or_array_layers| {
            d.create_texture(&TextureDescriptor {
                label: Some("froxel grid"),
                size: Extent3d {
                    width,
                    height,
                    depth_or_array_layers,
                },
                dimension: TextureDimension::D3,
                format: TextureFormat::Rgba16Float,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::STORAGE_BINDING,
                mip_level_count: 1,
                sample_count: 1,
                view_formats: &[],
            })
            .create_view(&Default::default())
        };
        let history = [volume(n), volume(n)];
        let sum = volume(n + 1);
        let sampler = d.create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        let linear = BindGroupEntry {
            binding: 5,
            resource: BindingResource::Sampler(&sampler),
        };
        let groups = [0, 1].map(|i| {
            group(
                &compute.get_bind_group_layout(0),
                &[
                    view_entry(2, shadow),
                    BindGroupEntry {
                        binding: 3,
                        resource: BindingResource::Sampler(comparison),
                    },
                    view_entry(4, &history[i]),
                    linear.clone(),
                    view_entry(6, &history[1 - i]),
                    view_entry(7, &sum),
                ],
            )
        });
        Inputs {
            apply: group(
                layout,
                &[
                    view_entry(2, depth),
                    view_entry(3, &sum),
                    BindGroupEntry {
                        binding: 4,
                        ..linear
                    },
                ],
            ),
            grid: Some((groups, [width.div_ceil(8), height.div_ceil(8)])),
            volumes: history.into_iter().chain([sum]).collect(),
        }
    }

    /// Records fog composition for the camera, updating the volumetric grid when enabled.
    pub fn encode(
        &mut self,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        inputs: &Inputs,
        color: &TextureView,
        vp: Mat4,
        stats: &mut FrameStats,
    ) {
        self.params.control[1] = if self.frame == 0 { 0. } else { self.weight };
        self.params.control[2] = ((self.frame % 256) as f32 * 0.618034).fract();
        // Without the volumetric grid nothing in here follows the camera.
        let params = bytemuck::bytes_of(&self.params);
        if self.sent != params {
            queue.write_buffer(&self.buffer, 0, params);
            self.sent.clear();
            self.sent.extend_from_slice(params);
        }
        if let Some((compute, (groups, [x, y]))) = self.compute.as_ref().zip(inputs.grid.as_ref()) {
            let mut pass = encoder.begin_compute_pass(&ComputePassDescriptor {
                label: Some("froxel lighting"),
                ..Default::default()
            });
            pass.set_pipeline(compute);
            pass.set_bind_group(0, &groups[self.frame as usize % 2], &[]);
            pass.dispatch_workgroups(*x, *y, 1);
            self.params.previous = vp;
            self.params.inverse = vp.inverse();
            self.frame = self.frame.wrapping_add(1);
        }
        let desc = RenderPassDescriptor {
            label: Some("fog"),
            color_attachments: &[attachment(color, None, LoadOp::Load)],
            ..Default::default()
        };
        let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Post);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &inputs.apply, &[]);
        pass.draw(0..3, 0..1);
    }
    pub(crate) fn medium(&self) -> (f32, [f32; 3]) {
        (
            self.params.height[0],
            std::array::from_fn(|i| self.params.ambient[i]),
        )
    }
    pub(crate) fn swap_medium(&mut self, (density, ambient): (f32, [f32; 3])) -> (f32, [f32; 3]) {
        let previous = (
            self.params.height[0],
            [
                self.params.ambient[0],
                self.params.ambient[1],
                self.params.ambient[2],
            ],
        );
        self.params.height[0] = bounded(density, 0., 10.);
        self.params.ambient[..3].copy_from_slice(&ambient.map(|v| bounded(v, 0., 32.)));
        previous
    }

    /// Restarts the temporal sequence so the next frame ignores prior history.
    pub fn reset(&mut self) {
        self.frame = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_settings_and_disables_invalid_volumes() {
        let settings = FogSettings {
            density: -1.,
            distance: f32::NAN,
            shafts: 100.,
            height_falloff: f32::INFINITY,
            volumes: vec![
                FogVolume {
                    center: Vec3::ZERO,
                    shape: FogShape::Sphere { radius: -1. },
                    density: 1.,
                    falloff: 1.,
                    noise: 0.,
                    frequency: 1.
                };
                12
            ],
            ..Default::default()
        };
        let p = settings.params(Preset::Mobile);
        assert_eq!(p.height, [0., 0., 0., 0.1]);
        assert_eq!(p.ambient[3], 32.);
        assert_eq!(p.control, [1., 0., 0., 8.]);
        assert_eq!(p.volumes[0][0][3], 0.);
        assert!(crate::RenderSetup::default().fog.is_none());
    }

    #[test]
    fn validate_both_shader_paths() {
        let (apply, march) = sources();
        for shader in [apply, march] {
            let module = naga::front::wgsl::parse_str(&shader).unwrap();
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::empty(),
            )
            .validate(&module)
            .unwrap();
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn froxel_slices_density_and_reprojection_weights() -> Result<(), amper_client_core::Error> {
        use wgpu::util::DeviceExt;
        let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
        desc.backends = Backends::VULKAN;
        let instance = Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        }))?;
        let (d, q) = pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
        let sphere = FogVolume {
            center: Vec3::ZERO,
            shape: FogShape::Sphere { radius: 1. },
            density: 2.,
            falloff: 0.5,
            noise: 0.,
            frequency: 1.,
        };
        let mut params = FogSettings {
            density: 1.,
            height_falloff: 1.,
            distance: 64.,
            volumes: vec![
                sphere,
                FogVolume {
                    center: Vec3::X * 4.,
                    shape: FogShape::Box {
                        half_extents: Vec3::ONE,
                    },
                    ..sphere
                },
            ],
            ..Default::default()
        }
        .params(Preset::High);
        params.control[1] = 0.8;
        let uniform = d.create_buffer_init(&util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::bytes_of(&params),
            usage: BufferUsages::UNIFORM,
        });
        let source = sources().1
            + r"
@group(0) @binding(8) var<storage,read_write> result: array<f32,12>;
@compute @workgroup_size(1) fn probe(){
    result[0]=slice_distance(0.0,64.0);
    result[1]=slice_distance(32.0,64.0);
    result[2]=slice_distance(64.0,64.0);
    result[3]=height_density(1.0);
    result[4]=density(vec3(0.0));
    result[5]=density(vec3(0.75,0.0,0.0));
    result[6]=density(vec3(0.75,0.0,0.75));
    result[7]=density(vec3(4.75,0.0,0.75));
    result[8]=history_weight(1.0,1.0);
    result[9]=history_weight(0.0,1.0);
    result[10]=mean_density(-12.0,-4.0)/exp(10.0);
    result[11]=mean_density(-11.0,2.0)/exp(10.0);
}";
        let module = d.create_shader_module(ShaderModuleDescriptor {
            label: None,
            source: ShaderSource::Wgsl(source.into()),
        });
        let pipeline = d.create_compute_pipeline(&ComputePipelineDescriptor {
            label: None,
            layout: None,
            module: &module,
            entry_point: Some("probe"),
            compilation_options: Default::default(),
            cache: None,
        });
        let buffer = |usage| {
            d.create_buffer(&BufferDescriptor {
                label: None,
                size: 48,
                usage,
                mapped_at_creation: false,
            })
        };
        let output = buffer(BufferUsages::STORAGE | BufferUsages::COPY_SRC);
        let readback = buffer(BufferUsages::MAP_READ | BufferUsages::COPY_DST);
        let group = d.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry {
                    binding: 1,
                    resource: uniform.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 8,
                    resource: output.as_entire_binding(),
                },
            ],
        });
        let mut encoder = d.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, 48);
        q.submit([encoder.finish()]);
        let slice = readback.slice(..);
        slice.map_async(MapMode::Read, |r| r.unwrap());
        d.poll(PollType::wait_indefinitely())?;
        let bytes = slice.get_mapped_range()?;
        let values: &[f32] = bytemuck::cast_slice(&bytes);
        for (actual, expected) in values.iter().zip([
            0.,
            16.,
            64.,
            (-1f32).exp(),
            3.,
            2.,
            1.,
            2.,
            0.8,
            0.,
            1.,
            1. - 0.5 * (-1f32).exp(),
        ]) {
            assert!((actual - expected).abs() < 0.0001, "{actual} vs {expected}");
        }
        Ok(())
    }
}
