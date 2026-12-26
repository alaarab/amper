//! Camera-relative diffuse probes over triangle voxels and optional box blockers.
use crate::{GpuCx, PointLight, Preset};
use glam::Vec3;
use std::borrow::Cow;
use wgpu::*;
mod bake;
pub use bake::{Bake, BakeRequest};
mod timing;
mod voxels;
pub(crate) use voxels::texel;

/// Region for diffuse probe updates and its per-frame work budget.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Volume {
    /// Centre of the lighting region in world space.
    pub center: Vec3,
    /// Positive distances from the centre to the faces in world units.
    pub half_extent: Vec3,
    /// Probe spacing in world units, at least 0.01.
    pub spacing: f32,
    /// Nonnegative multiplier on indirect lighting.
    pub gain: f32,
    /// Target update time per frame in microseconds.
    pub budget_us: u32,
}
impl Default for Volume {
    fn default() -> Self {
        Self {
            center: Vec3::ZERO,
            half_extent: Vec3::splat(8.),
            spacing: 1.,
            gain: 1.,
            budget_us: 1000,
        }
    }
}
/// Axis-aligned box that blocks light and contributes diffuse bounce.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Solid {
    /// Box centre in world space.
    pub center: Vec3,
    /// Positive half dimensions along each world axis.
    pub half_extent: Vec3,
    /// Linear diffuse reflectance from 0 to 1 per channel.
    pub albedo: Vec3,
}
/// Diagnostic display for indirect illumination.
#[derive(Clone, Copy, Default)]
pub enum DebugView {
    /// Keep ordinary scene shading.
    #[default]
    Off,
    /// Inspect incident diffuse lighting.
    Irradiance,
    /// Visualize probe locations.
    Probes,
}

/// Keep generated or registered geometry available to GI after GPU upload.
/// Increment revision when replacing the model. Transform changes are automatic.
pub struct StaticMesh {
    /// Shared source geometry for voxelization.
    pub model: std::sync::Arc<amper_assets::Model>,
    /// Change this value when geometry changes to invalidate cached voxels.
    pub revision: u64,
    /// Model-to-world placement used when voxelizing triangles.
    pub transform: glam::Affine3A,
}
/// Maximum number of box blockers accepted together by the probe solver.
pub const MAX_SOLIDS: usize = 24;
pub(crate) const WORDS: usize = 4 + MAX_SOLIDS * 3 + 128 * 2 + 88;
const BYTES: u64 = WORDS as u64 * 16;
const INPUT: usize = 4 + MAX_SOLIDS * 3 + 2 + 16 + 8 + 4 + 88;

#[derive(Default)]
pub(crate) struct View {
    pub eye: Vec3,
    pub sun_direction: [f32; 4],
    pub sun_color: [f32; 4],
    pub cones: [[f32; 4]; 8],
    pub widths: [f32; 8],
}

/// Two physical cache slots. An authored detail volume takes priority over
/// automatic far coverage. Bake requests always target the near field.
pub(crate) fn grids(scene: &crate::Scene) -> [Option<(Volume, DebugView)>; 2] {
    let Some((mut primary, debug)) = scene.gi_volume else {
        return [None, None];
    };
    let mut detail = scene.gi_secondary;
    if scene.gi_open_world {
        primary.center = Vec3::ZERO;
        primary.half_extent = Vec3::splat(1e7);
        if detail.is_none() && primary.budget_us >= 2 && scene.gi_capture.is_none() {
            let far_budget = (primary.budget_us / 3).max(1);
            detail = Some(Volume {
                spacing: primary.spacing * 9.,
                budget_us: far_budget,
                ..primary
            });
            primary.budget_us -= far_budget;
        }
    }
    [Some((primary, debug)), detail.map(|v| (v, debug))]
}

/// Whether the voxels take colour, holes or glow from the pixels of this texture. They cannot
/// read a compressed one.
pub(crate) fn reads(model: &amper_assets::Model, texture: u32) -> bool {
    let pixels = model.textures.get(texture as usize);
    pixels.is_some_and(|pixels| !pixels.format.is_block_compressed())
        && model.materials.iter().any(|material| {
            [material.base_color_texture, material.emissive_texture]
                .into_iter()
                .flatten()
                .any(|used| used.texture == texture)
        })
}

/// One cache per main camera. Replace moving solids before each frame.
pub struct Gi {
    pub(crate) volume: Volume,
    solids: Vec<Solid>,
    dirty: bool,
    previous_grid: Option<(Vec3, f32, [Vec3; 2])>,
    /// Diagnostic mode to use when displaying this probe cache.
    pub debug: DebugView,
    /// Estimated microseconds per updated probe. Calibrate with GPU timings.
    probe_us: u32,
    bounce: f32,
    timer: Option<timing::Timer>,
    pipeline: ComputePipeline,
    groups: [BindGroup; 2],
    field: voxels::Field,
    cells: Buffer,
    input: Buffer,
    history: [Buffer; 2],
    cursor: u32,
    phase: u32,
    side: usize,
    pub(crate) far: bool,
    pub(crate) secondary: bool,
    /// Ray budget rounded up to a power of two after limiting it to 16 through 128.
    pub rays: u32,
    /// Linear sky radiance for indirect lighting, with negative channels treated as zero.
    pub sky: Vec3,
}
impl Gi {
    /// Allocates a probe cache, returning none on Mobile, WebGL2 or devices below the compute
    /// limits.
    /// # Errors
    /// On supported devices, rejects invalid volumes or solid boxes.
    pub fn new(
        gpu: &GpuCx<'_>,
        preset: Preset,
        v: Volume,
        solids: &[Solid],
    ) -> Result<Option<Self>, String> {
        let d = gpu.device;
        let limits = d.limits();
        if preset == Preset::Mobile
            || cfg!(all(target_arch = "wasm32", feature = "webgl2"))
            || limits.max_compute_invocations_per_workgroup < 32
            || limits.max_storage_buffers_per_shader_stage < 3
        {
            return Ok(None);
        }
        v.validate()?;
        validate(solids)?;
        let module = d.create_shader_module(ShaderModuleDescriptor {
            label: Some("diffuse probes"),
            source: ShaderSource::Wgsl(include_str!("../shaders/gi.wgsl").into()),
        });
        let pipeline = d.create_compute_pipeline(&ComputePipelineDescriptor {
            label: Some("trace GI"),
            layout: None,
            module: &module,
            entry_point: Some("trace"),
            compilation_options: Default::default(),
            cache: gpu.cache,
        });
        let allocate = |size, usage| {
            d.create_buffer(&BufferDescriptor {
                label: Some("GI"),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let input = allocate(
            INPUT as u64 * 16,
            BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        );
        let history = std::array::from_fn(|_| {
            allocate(BYTES, BufferUsages::STORAGE | BufferUsages::COPY_SRC)
        });
        let cells = allocate(voxels::SIZE, BufferUsages::STORAGE | BufferUsages::COPY_DST);
        let groups = std::array::from_fn(|i| {
            d.create_bind_group(&BindGroupDescriptor {
                label: Some("GI"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &std::array::from_fn::<_, 4, _>(|j| BindGroupEntry {
                    binding: j as u32,
                    resource: [&input, &history[1 - i], &history[i], &cells][j].as_entire_binding(),
                }),
            })
        });
        let high = preset == Preset::High;
        Ok(Some(Self {
            volume: v,
            solids: solids.to_vec(),
            dirty: true,
            previous_grid: None,
            debug: DebugView::Off,
            timer: timing::Timer::new(d),
            bounce: 0.5,
            probe_us: if high { 32 } else { 16 },
            pipeline,
            groups,
            field: Default::default(),
            cells,
            input,
            history,
            cursor: 0,
            phase: 0,
            side: 0,
            far: false,
            secondary: false,
            rays: if high { 64 } else { 32 },
            sky: Vec3::ZERO,
        }))
    }
    pub(crate) fn sync(
        &mut self,
        scene: &crate::Scene,
        assets: &amper_assets::Assets,
        eye: Vec3,
        q: &Queue,
    ) {
        if self.field.update(scene, assets, eye, self.volume) {
            self.dirty = true;
            self.field.upload(q, &self.cells);
        }
    }
    /// Replaces the blockers and marks the cache dirty if they changed.
    /// # Errors
    /// Rejects more than 24 boxes, nonfinite values, nonpositive extents or albedo outside 0
    /// through 1.
    pub fn set_solids(&mut self, solids: &[Solid]) -> Result<(), String> {
        validate(solids)?;
        if solids == self.solids {
            return Ok(());
        }
        self.dirty = true;
        self.solids.clear();
        self.solids.extend_from_slice(solids);
        Ok(())
    }
    /// Most recent nonzero GPU update duration in nanoseconds, absent before a successful
    /// timing readback.
    pub fn last_update_ns(&self) -> Option<u32> {
        self.timer
            .as_ref()
            .map(timing::Timer::elapsed_ns)
            .filter(|t| *t > 0)
    }
    /// Combined bytes for voxel, input, history and optional timing buffers.
    pub fn buffer_bytes(&self) -> u64 {
        self.cells.size()
            + self.input.size()
            + 2 * self.history[0].size()
            + if self.timer.is_some() { 32 } else { 0 }
    }
    pub(crate) fn encode(
        &mut self,
        q: &Queue,
        e: &mut CommandEncoder,
        view: &View,
        lights: &[PointLight],
        (dst, offset): (&Buffer, u64),
        primary_encoded: bool,
    ) -> bool {
        let eye = view.eye;
        let v = self.volume;
        let count = 128;
        if v.budget_us == 0 || !eye.is_finite() {
            return false;
        }
        let timer = self.timer.as_ref().filter(|t| t.ready(&mut self.probe_us));
        let batch = (v.budget_us / self.probe_us).clamp(1, count);
        let mut data = [[0.; 4]; INPUT];
        data[0] = v.center.extend(v.gain).to_array();
        data[1] = v.half_extent.extend(self.debug as u32 as f32).to_array();
        data[2] = eye
            .clamp(v.center - v.half_extent, v.center + v.half_extent)
            .extend(v.spacing)
            .to_array();
        data[3] = [
            self.solids.len() as f32,
            count as f32,
            self.cursor as f32,
            batch as f32,
        ];
        for (i, s) in self.solids.iter().enumerate() {
            data[4 + i * 3] = s.center.extend(0.).to_array();
            data[5 + i * 3] = s.half_extent.extend(0.).to_array();
            data[6 + i * 3] = s.albedo.extend(0.).to_array();
        }
        let n = 4 + 3 * MAX_SOLIDS;
        data[n] = [
            lights.len().min(8) as f32,
            self.rays.clamp(16, 128).next_power_of_two() as f32,
            0.,
            0.,
        ];
        data[n][2] = f32::from(std::mem::take(&mut self.dirty));
        data[n][3] = self.bounce;
        let grid = (
            v.center,
            v.spacing,
            [1., 3.].map(|factor| {
                let spacing = v.spacing * factor;
                let radius = (v.half_extent - Vec3::splat(2. * spacing)).max(Vec3::ZERO);
                ((eye - v.center).clamp(-radius, radius) / spacing).round()
            }),
        );
        data[n + 1][0] = f32::from(self.previous_grid.replace(grid) != Some(grid));
        data[n + 1][1] = self.phase as f32;
        data[n + 1][2] = f32::from(self.far);
        self.phase = (self.phase + 1) % 4096;
        for (i, l) in lights.iter().take(8).enumerate() {
            data[n + 2 + i * 2] = l.position.extend(l.radius.max(0.001)).to_array();
            data[n + 3 + i * 2] = (Vec3::from_array(l.color) * l.intensity)
                .extend(view.widths[i])
                .to_array();
        }
        data[n + 18..n + 26].copy_from_slice(&view.cones);
        data[n + 30..].copy_from_slice(self.field.visibility());
        // Keep the column mask in W. The remaining components are sky radiance.
        data[n + 30 + 44][..3].copy_from_slice(&self.sky.max(Vec3::ZERO).to_array());
        data[n + 29] = self.field.params();
        data[n + 28] = self.sky.max(Vec3::ZERO).extend(0.).to_array();
        data[n + 26] = view.sun_direction;
        data[n + 27] = view.sun_color;
        q.write_buffer(&self.input, 0, bytemuck::cast_slice(&data));
        {
            let mut pass = e.begin_compute_pass(&ComputePassDescriptor {
                label: Some("GI"),
                timestamp_writes: timer.map(timing::Timer::writes),
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.groups[self.side], &[]);
            pass.dispatch_workgroups(count / 32, 1, 1);
        }
        if let Some(t) = timer {
            t.finish(e, q, batch);
        }
        // Both grids use the same analytic blockers. Store them only once
        // in the frame to fit local shadows and GI in a WebGL2 16 KiB block.
        let src = &self.history[self.side];
        if self.secondary {
            const HEADER: u64 = 4 * 16;
            const PROBES: u64 = HEADER + MAX_SOLIDS as u64 * 3 * 16;
            if !primary_encoded && !self.solids.is_empty() {
                e.copy_buffer_to_buffer(src, HEADER, dst, offset + HEADER, PROBES - HEADER);
            }
            let secondary = offset + BYTES;
            e.copy_buffer_to_buffer(src, 0, dst, secondary, HEADER);
            e.copy_buffer_to_buffer(src, PROBES, dst, secondary + HEADER, BYTES - PROBES);
        } else {
            e.copy_buffer_to_buffer(src, 0, dst, offset, BYTES);
        }
        self.side ^= 1;
        self.cursor = (self.cursor + batch) % count;
        true
    }
}
fn valid(s: &Solid) -> bool {
    s.center.is_finite()
        && s.half_extent.is_finite()
        && s.half_extent.min_element() > 0.
        && s.albedo.is_finite()
        && s.albedo.min_element() >= 0.
        && s.albedo.max_element() <= 1.
}
/// The boxes a frame can use: the first 24 valid ones, in order.
pub(crate) fn usable_solids(solids: &[Solid]) -> Cow<'_, [Solid]> {
    if validate(solids).is_ok() {
        return solids.into();
    }
    let valid = solids.iter().copied().filter(valid);
    valid.take(MAX_SOLIDS).collect::<Vec<_>>().into()
}
/// The region a frame can use: `wanted`, or if that is invalid the one before it.
pub(crate) fn usable_volume(wanted: Volume, before: Option<Volume>) -> Option<Volume> {
    if wanted.validate().is_ok() {
        return Some(wanted);
    }
    before.map(|before| Volume {
        budget_us: wanted.budget_us,
        ..before
    })
}
fn validate(solids: &[Solid]) -> Result<(), String> {
    if solids.len() > MAX_SOLIDS || !solids.iter().all(valid) {
        return Err(
            "expected up to 24 finite GI boxes with positive extents and linear albedo in 0..1"
                .into(),
        );
    }
    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;

impl Volume {
    /// Checks that the region and probe settings are usable.
    /// # Errors
    /// Rejects nonfinite geometry, spacing or gain, nonpositive extents, spacing below 0.01 or
    /// negative gain.
    pub fn validate(self) -> Result<(), String> {
        let v = self;
        if !v.center.is_finite()
            || !v.half_extent.is_finite()
            || v.half_extent.min_element() <= 0.
            || !v.spacing.is_finite()
            || v.spacing < 0.01
            || !v.gain.is_finite()
            || v.gain < 0.
        {
            return Err("invalid GI volume".into());
        }
        Ok(())
    }
}
