//! Automatic scene metering and temporal exposure adaptation.

use crate::{
    GpuCx,
    geometry::{texture, uniform, view_entry},
    pipeline_stats::{FrameStage, FrameStats, PipelineCtx},
    post::fullscreen,
    renderer::{blit, extent, target},
};
use wgpu::*;

/// Adapts scene exposure to measured brightness before manual compensation.
#[derive(Clone, Copy, Debug)]
pub struct AutoExposure {
    /// Stops applied to the scene before manual compensation. Range -16..=16.
    pub min_ev: f32,
    /// Upper limit in stops, from the configured minimum through 16.
    pub max_ev: f32,
    /// Exponential response in inverse seconds. Zero holds the first reading.
    pub speed: f32,
}

impl Default for AutoExposure {
    fn default() -> Self {
        Self {
            min_ev: -4.,
            max_ev: 4.,
            speed: 2.,
        }
    }
}

fn response(speed: f32, dt: f32) -> f32 {
    -(-speed * dt.max(0.)).exp_m1()
}

const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;
const COMPUTE: &str = concat!(
    include_str!("../shaders/ev.wgsl"),
    include_str!("../shaders/exposure.wgsl"),
    include_str!("../shaders/meter.wgsl")
);
const FRAGMENT: &str = concat!(
    include_str!("../shaders/fullscreen.wgsl"),
    include_str!("../shaders/ev.wgsl"),
    include_str!("../shaders/exposure.wgsl"),
    include_str!("../shaders/meter_gl.wgsl")
);

enum Meter {
    Compute(ComputePipeline),
    Mips([RenderPipeline; 2]),
}

pub(crate) struct Exposure {
    meter: Meter,
    layout: BindGroupLayout,
    previous: TextureView,
    pub output: TextureView,
    params: Buffer,
    config: AutoExposure,
    last: Option<f64>,
}

pub(crate) struct MeterInputs {
    first: BindGroup,
    mip: Option<(TextureView, BindGroup)>,
}

impl MeterInputs {
    pub(crate) fn views(&self) -> impl Iterator<Item = &TextureView> {
        self.mip.iter().map(|(view, _)| view)
    }
}

impl Exposure {
    /// Creates the exposure meter and its history textures.
    /// # Errors
    /// Rejects limits outside the allowed −16 to 16 stop range, reversed limits and negative or
    /// nonfinite speed.
    pub fn new(gpu: &GpuCx<'_>, config: AutoExposure) -> Result<Self, amper_client_core::Error> {
        if !(-16.0..=16.0).contains(&config.min_ev)
            || !(config.min_ev..=16.).contains(&config.max_ev)
            || !config.speed.is_finite()
            || config.speed < 0.
        {
            return Err(
                "auto exposure requires -16 <= min_ev <= max_ev <= 16 and finite nonnegative speed"
                    .into(),
            );
        }
        let d = gpu.device;
        let ctx = PipelineCtx::with_cache(d, &gpu.collector, gpu.cache);
        let (meter, layout, usage) = if d.limits().max_compute_invocations_per_workgroup >= 256
            && d.limits().max_storage_textures_per_shader_stage > 0
        {
            let module = ctx.create_shader_module(ShaderModuleDescriptor {
                label: Some("exposure"),
                source: ShaderSource::Wgsl(COMPUTE.into()),
            });
            let pipeline = d.create_compute_pipeline(&ComputePipelineDescriptor {
                label: Some("exposure"),
                layout: None,
                module: &module,
                entry_point: Some("meter"),
                compilation_options: Default::default(),
                cache: gpu.cache,
            });
            let layout = pipeline.get_bind_group_layout(0);
            (
                Meter::Compute(pipeline),
                layout,
                TextureUsages::STORAGE_BINDING,
            )
        } else {
            let sample = TextureSampleType::Float { filterable: false };
            let layout = d.create_bind_group_layout(&BindGroupLayoutDescriptor {
                label: Some("exposure"),
                entries: &[
                    texture(0, sample),
                    texture(1, sample),
                    uniform(2, ShaderStages::FRAGMENT),
                ],
            });
            let pipelines = ["sample_log", "finish_log"]
                .map(|name| fullscreen(ctx, name, FRAGMENT, name, &layout, FORMAT));
            (Meter::Mips(pipelines), layout, TextureUsages::empty())
        };
        let previous = target(
            d,
            "previous EV",
            [1; 2],
            FORMAT,
            1,
            TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        );
        let output = target(
            d,
            "current EV",
            [1; 2],
            FORMAT,
            1,
            TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_SRC | usage,
        );
        let params = d.create_buffer(&BufferDescriptor {
            label: Some("exposure settings"),
            size: 32,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Ok(Self {
            meter,
            layout,
            previous,
            output,
            params,
            config,
            last: None,
        })
    }

    /// Binds the scene colour and previous exposure for metering.
    pub fn bind(&self, d: &Device, scene: &TextureView) -> MeterInputs {
        let bind = |src: &TextureView| {
            let mut entries = vec![
                view_entry(0, src),
                view_entry(1, &self.previous),
                BindGroupEntry {
                    binding: 2,
                    resource: self.params.as_entire_binding(),
                },
            ];
            if matches!(self.meter, Meter::Compute(_)) {
                entries.push(view_entry(3, &self.output));
            }
            d.create_bind_group(&BindGroupDescriptor {
                label: Some("exposure"),
                layout: &self.layout,
                entries: &entries,
            })
        };
        let mip = matches!(self.meter, Meter::Mips(_)).then(|| {
            let view = target(
                d,
                "log luminance",
                [4; 2],
                FORMAT,
                1,
                TextureUsages::TEXTURE_BINDING,
            );
            let next = bind(&view);
            (view, next)
        });
        MeterInputs {
            first: bind(scene),
            mip,
        }
    }

    /// Records luminance measurement and temporal adaptation for this frame. The meter reads
    /// `area` of the scene, given as left, top, width and height in pixels.
    pub fn encode(
        &mut self,
        encoder: &mut CommandEncoder,
        queue: &Queue,
        (inputs, area): (&MeterInputs, [u32; 4]),
        now: f64,
        stats: &mut FrameStats,
    ) -> usize {
        let a = self.config;
        let weight = self
            .last
            .replace(now)
            .filter(|t| now >= *t)
            .map_or(1., |t| response(a.speed, (now - t) as f32));
        let limits = [a.min_ev, a.max_ev, weight, 0.];
        let settings = [limits, area.map(|v| v as f32)];
        queue.write_buffer(&self.params, 0, bytemuck::cast_slice(&settings));
        let draws = match &self.meter {
            Meter::Compute(pipeline) => {
                let mut pass = encoder.begin_compute_pass(&ComputePassDescriptor {
                    label: Some("exposure"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &inputs.first, &[]);
                pass.dispatch_workgroups(1, 1, 1);
                0
            }
            Meter::Mips(pipelines) => {
                let (view, next) = inputs.mip.as_ref().unwrap();
                blit(
                    encoder,
                    "log luminance",
                    view,
                    &pipelines[0],
                    &inputs.first,
                    None,
                    (stats, FrameStage::Post),
                );
                blit(
                    encoder,
                    "exposure",
                    &self.output,
                    &pipelines[1],
                    next,
                    None,
                    (stats, FrameStage::Post),
                );
                2
            }
        };
        encoder.copy_texture_to_texture(
            self.output.texture().as_image_copy(),
            self.previous.texture().as_image_copy(),
            extent([1; 2]),
        );
        draws
    }
}

#[test]
fn exposure_response_is_frame_rate_independent() {
    assert_eq!(response(0., 1.), 0.);
    assert_eq!(response(2., -1.), 0.);
    assert!((response(2., 0.5) - 0.63212055).abs() < 1e-6);
    assert!(((1. - response(2., 1. / 60.)).powi(60) - (1. - response(2., 1.))).abs() < 1e-6);
}
