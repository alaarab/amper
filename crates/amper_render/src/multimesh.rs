//! Persistent instanced batches for indexed meshes. Mesh vertices are xyz positions.
use crate::{
    Preset,
    pipeline_stats::{PipelineCollector, PipelineCtx, PipelineOrigin},
};
use glam::{Affine3A, Mat4, Vec3};
use std::{collections::BTreeMap, ops::Range};
use wgpu::*;

/// WGSL source for solid, wind-animated and water batches.
pub const SHADER: &str = concat!(
    include_str!("scatter_time.wgsl"),
    include_str!("scatter.wgsl")
);
/// The same for [`SceneBatch`], which binds a [`SceneEnvironment`].
const SCENE_SHADER: &str = concat!(
    include_str!("scatter_scene.wgsl"),
    include_str!("scatter.wgsl")
);

/// Packed affine transform and shader inputs for one instance of a shared mesh.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Placement {
    rows: [[f32; 4]; 3],
    /// Linear RGBA tint for this placement.
    pub colour: [f32; 4],
    /// Wind reads height, phase in radians, bend amplitude and flutter amplitude. Water
    /// uses XY for the depth gradient along local XZ and W for depth at the origin.
    pub custom: [f32; 4],
}
impl Placement {
    /// Packs the first three rows of a model-to-world transform with its tint and custom
    /// values.
    pub fn new(transform: Affine3A, colour: [f32; 4], custom: [f32; 4]) -> Self {
        let [x, y, z, _] = Mat4::from(transform).transpose().to_cols_array_2d();
        Self {
            rows: [x, y, z],
            colour,
            custom,
        }
    }
    pub(crate) fn transform(self) -> Mat4 {
        Mat4::from_cols(
            self.rows[0].into(),
            self.rows[1].into(),
            self.rows[2].into(),
            glam::Vec4::W,
        )
        .transpose()
    }
}

/// Spatial group of instances culled together using a padded world-space box.
pub struct Chunk {
    /// Lower corner of the group bounds in world space.
    pub min: Vec3,
    /// Upper corner of the group bounds in world space.
    pub max: Vec3,
    pub(crate) range: Range<u32>,
    scale: f32,
}
/// Placements grouped into spatial cells for visibility and detail selection.
pub struct MultiMesh {
    pub(crate) data: Vec<Placement>,
    pub(crate) chunks: Vec<Chunk>,
}
#[test]
fn mirrored_placements_keep_blend_order_within_a_cell() {
    let mirror = Affine3A::from_scale(Vec3::new(-1., 1., 1.));
    let red = Placement::new(mirror, [1., 0., 0., 0.5], [0.; 4]);
    let blue = Placement::new(Affine3A::IDENTITY, [0., 0., 1., 0.5], [0.; 4]);
    let mesh = MultiMesh::new([red, blue], 4., 1., 0.);
    assert_eq!(mesh.chunks.len(), 1);
    assert!(mesh.data == [red, blue]);
}

impl MultiMesh {
    /// Radius is measured from the mesh origin. Include animation displacement in padding (world units).
    /// Groups placements into cubic cells of the given side length in world units.
    /// # Panics
    /// Panics for a nonpositive or nonfinite cell size or a negative or NaN radius or padding.
    pub fn new(
        items: impl IntoIterator<Item = Placement>,
        cell: f32,
        radius: f32,
        padding: f32,
    ) -> Self {
        assert!(cell.is_finite() && cell > 0. && radius >= 0. && padding >= 0.);
        let mut groups = BTreeMap::new();
        for p in items {
            let key = (p.transform().w_axis.truncate() / cell)
                .floor()
                .as_ivec3()
                .to_array();
            groups.entry(key).or_insert_with(Vec::new).push(p);
        }
        let mut data = Vec::new();
        let mut chunks = Vec::new();
        // Keep blend order within each cell. Scene draws split contiguous winding runs.
        for group in groups.into_values() {
            let start = data.len() as u32;
            let mut min = Vec3::splat(f32::INFINITY);
            let mut max = -min;
            let mut stretch = 0f32;
            for p in group {
                let m = p.transform();
                let center = m.w_axis.truncate();
                let extent = Vec3::from_array(
                    p.rows
                        .map(|[x, y, z, _]| Vec3::new(x, y, z).length() * radius + padding),
                );
                min = min.min(center - extent);
                max = max.max(center + extent);
                stretch = stretch.max(crate::renderer::stretch_squared(&m));
                data.push(p);
            }
            chunks.push(Chunk {
                min,
                max,
                range: start..data.len() as u32,
                scale: stretch.sqrt(),
            });
        }
        Self { data, chunks }
    }
    /// Use registered materials, shadows and the scene renderer's instance batching.
    /// Payload vectors contain linear tint and custom data in that order.
    pub fn submit(
        self: &std::sync::Arc<Self>,
        scene: &mut crate::Scene,
        model: crate::ModelId,
        errors: [f32; 3],
        occlusion: Option<&Occlusion<'_>>,
    ) {
        let hidden = occlusion.map(|grid| {
            (
                grid.view_projection,
                self.chunks
                    .iter()
                    .filter(|c| grid.hidden(c))
                    .map(|c| c.range.start)
                    .collect(),
            )
        });
        scene.multimeshes.push(Registered {
            mesh: self.clone(),
            model,
            errors,
            hidden,
        });
    }
    /// Byte length of the packed placement buffer, excluding shared geometry.
    pub fn gpu_bytes(&self) -> usize {
        self.data.len() * size_of::<Placement>()
    }
    /// Copies the grouped placements into a GPU vertex buffer.
    /// If the device refuses the memory, it reports that and the buffer must not be drawn.
    pub fn upload(&self, device: &Device) -> Buffer {
        let contents: &[u8] = bytemuck::cast_slice(&self.data);
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("MultiMesh"),
            size: contents.len() as u64,
            usage: BufferUsages::VERTEX,
            mapped_at_creation: !contents.is_empty(),
        });
        if !contents.is_empty()
            && let Err(error) = crate::geometry::fill_mapped(&buffer, contents)
        {
            log::error!("could not upload the placements of an instance group: {error}");
        }
        buffer
    }
    /// Errors are cumulative object-space deviations, base first. Only reject fully hidden bounds.
    /// The height supplies the pixel scale for both axes.
    pub fn visible<'a>(
        &'a self,
        vp: Mat4,
        height: u32,
        preset: Preset,
        errors: &'a [f32],
        occluded: impl FnMut(&Chunk) -> bool + 'a,
    ) -> impl Iterator<Item = (Range<u32>, usize)> + 'a {
        visibility(&self.chunks, vp, [height; 2], preset, errors, occluded)
    }
}
pub(crate) fn visibility<'a>(
    chunks: &'a [Chunk],
    vp: Mat4,
    size: [u32; 2],
    preset: Preset,
    errors: &'a [f32],
    mut occluded: impl FnMut(&Chunk) -> bool + 'a,
) -> impl Iterator<Item = (Range<u32>, usize)> + 'a {
    let t = vp.transpose();
    let (x, y, z, w) = (t.x_axis, t.y_axis, t.z_axis, t.w_axis);
    let planes = [w + x, w - x, w + y, w - y, z, w - z];
    let budget = match preset {
        Preset::High => 1.,
        Preset::Medium => 2.,
        Preset::Mobile => 4.,
    };
    let pixels = size.map(|edge| edge as f32 * 0.5);
    let fixed =
        (errors.len() <= 1 || errors.last() == Some(&0.)).then_some(errors.len().saturating_sub(1));
    chunks.iter().filter_map(move |chunk| {
        let c = ((chunk.max + chunk.min) * 0.5).extend(1.);
        let e = ((chunk.max - chunk.min) * 0.5).extend(0.);
        if planes.iter().any(|p| p.dot(c) + p.abs().dot(e) < 0.) || occluded(chunk) {
            return None;
        }
        let lod = fixed.unwrap_or_else(|| {
            let Some(scale) = crate::lod::projected_scale(vp, c.truncate(), e.truncate(), pixels)
            else {
                return 0;
            };
            let scale = scale * chunk.scale;
            errors
                .iter()
                .rposition(|err| err * scale <= budget)
                .unwrap_or(0)
        });
        Some((chunk.range.clone(), lod))
    })
}

/// One mesh detail level in a concatenated index buffer.
pub struct Level {
    /// Half-open range of index elements for this level.
    pub indices: Range<u32>,
    /// Cumulative object-space deviation from the original mesh, zero for the base level.
    pub error: f32,
}
/// Positions and concatenated u32 index levels are bound by the caller.
pub struct Batch {
    instances: Buffer,
    levels: Vec<Range<u32>>,
    errors: Vec<f32>,
    chunks: Vec<Chunk>,
}
impl MultiMesh {
    /// Uploads placements and associates each detail level with an index range.
    /// # Panics
    /// Panics for missing levels, empty ranges, nonfinite or decreasing errors, or a nonzero
    /// base error.
    pub fn bake(self, device: &Device, levels: &[Level]) -> Batch {
        assert!(!levels.is_empty() && levels[0].error == 0.);
        assert!(
            levels
                .iter()
                .all(|l| l.error.is_finite() && !l.indices.is_empty())
        );
        assert!(levels.windows(2).all(|pair| pair[0].error <= pair[1].error));
        Batch {
            instances: self.upload(device),
            levels: levels.iter().map(|l| l.indices.clone()).collect(),
            errors: levels.iter().map(|l| l.error).collect(),
            chunks: self.chunks,
        }
    }
}
impl Batch {
    /// Draws visible chunks using the view height in pixels to select detail. Bind positions
    /// and 32-bit indices first.
    pub fn draw(
        &self,
        pass: &mut RenderPass<'_>,
        vp: Mat4,
        height: u32,
        preset: Preset,
        occluded: impl FnMut(&Chunk) -> bool,
    ) {
        self.draw_in(pass, vp, [height; 2], preset, occluded);
    }

    fn draw_in(
        &self,
        pass: &mut RenderPass<'_>,
        vp: Mat4,
        size: [u32; 2],
        preset: Preset,
        occluded: impl FnMut(&Chunk) -> bool,
    ) {
        for (range, lod) in visibility(&self.chunks, vp, size, preset, &self.errors, occluded) {
            // Rebase the slot for WebGL2, which lacks first_instance.
            pass.set_vertex_buffer(
                1,
                self.instances
                    .slice(range.start as u64 * size_of::<Placement>() as u64..),
            );
            pass.draw_indexed(self.levels[lod].clone(), 0, 0..range.end - range.start);
        }
    }
}

/// Vertex animation and shading shared by a batch.
#[derive(Clone, Copy)]
pub enum Surface {
    /// Draw rigid geometry with the placement tint.
    Solid,
    /// Bend vertices using the environment wind settings.
    Wind,
    /// Animate waves and use simplified shading on mobile and WebGL.
    Water,
}

/// Camera and animation uniforms consumed by the batch shader.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Environment {
    /// Column-major world-to-clip matrix.
    pub view_projection: [[f32; 4]; 4],
    /// Direction XZ, speed, gust amplitude.
    pub wind: [f32; 4],
    /// Seconds, wave amplitude, depth colour distance, foam width.
    pub water: [f32; 4],
}

/// What the scene renderer binds: the frame, and the phases of everything that repeats.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SceneEnvironment {
    frame: Environment,
    phases: [[f32; 4]; 2],
}

impl SceneEnvironment {
    fn new(frame: &crate::FrameGpu<'_>, wind: [f32; 4], water: [f32; 3]) -> Self {
        let [a, b, c] = water;
        Self {
            frame: Environment {
                view_projection: frame.view_projection.to_cols_array_2d(),
                wind,
                // The scene shader reads the phases, not the seconds.
                water: [0., a, b, c],
            },
            phases: phases(frame.time.now, wind[2]),
        }
    }
}

/// The phases of the swells and the foam edge, then those of the gust, sway and flutter, `now`
/// seconds in with wind of this `speed`. They are taken to one turn here, where the clock is
/// still exact, so they never jump. The rates are those of scatter_time.wgsl.
fn phases(now: f64, speed: f32) -> [[f32; 4]; 2] {
    let swell = |k: f64| (9.81 * k).sqrt();
    let speed = f64::from(speed);
    [
        [swell(1.4), swell(3.1), swell(6.2), 1.],
        [0.7 * speed, speed, 9. * speed, 0.],
    ]
    .map(|rates| rates.map(|rate| (now * rate).rem_euclid(std::f64::consts::TAU) as f32))
}

#[test]
fn scene_phases_run_on_at_every_time() {
    use std::f32::consts::{PI, TAU};
    let step = 0.01;
    for start in [0., 16384. - step / 2., 1e6] {
        let [before, after] = [start, start + step].map(|now| {
            let frame = crate::FrameGpu {
                time: amper_client_core::FrameTime {
                    now,
                    ..Default::default()
                },
                size: [1; 2],
                scene: &crate::Scene::default(),
                palettes: &amper_client_core::PaletteArena::new(0, 0),
                view_projection: Mat4::IDENTITY,
                view: None,
                eye: None,
                render_scale: 1.,
            };
            SceneEnvironment::new(&frame, [0., 0., 1., 0.], [0.; 3]).phases
        });
        let rates = [3.7059, 5.5146, 7.7988, 1., 0.7, 1., 9., 0.];
        for ((a, b), rate) in before
            .as_flattened()
            .iter()
            .zip(after.as_flattened())
            .zip(rates)
        {
            let moved = (b - a + PI).rem_euclid(TAU) - PI;
            let expected = rate * step as f32;
            assert!(
                (moved - expected).abs() < 1e-4,
                "{start}: {moved} {expected}"
            );
        }
    }
}

/// Builds a standalone instancing pipeline for the target formats and surface, using simpler
/// water shading on constrained tiers.
pub fn pipeline(
    device: &Device,
    format: TextureFormat,
    depth: Option<TextureFormat>,
    surface: Surface,
    preset: Preset,
    webgl: bool,
) -> RenderPipeline {
    let collector = PipelineCollector::default();
    let ctx = PipelineCtx::new(device, &collector);
    make_pipeline(ctx, format, depth, surface, preset, webgl, None)
}
fn make_pipeline(
    ctx: PipelineCtx<'_>,
    format: TextureFormat,
    depth: Option<TextureFormat>,
    surface: Surface,
    preset: Preset,
    webgl: bool,
    // Samples per pixel of the scene it draws into, None for a view of its own.
    scene_samples: Option<u32>,
) -> RenderPipeline {
    let scene_pass = scene_samples.is_some();
    let cheap =
        webgl || cfg!(all(target_arch = "wasm32", feature = "webgl2")) || preset == Preset::Mobile;
    let (vs, fs) = match surface {
        Surface::Solid => ("solid", "colour"),
        Surface::Wind => ("wind", "colour"),
        Surface::Water if cheap => ("wave", "shallow"),
        Surface::Water if scene_pass => ("wave", "scene_water"),
        Surface::Water => ("wave", "refract_water"),
    };
    let source = if scene_pass { SCENE_SHADER } else { SHADER }.replace(
        "const detail = 2;",
        if cheap {
            "const detail = 0;"
        } else if preset == Preset::Medium {
            "const detail = 1;"
        } else {
            "const detail = 2;"
        },
    );
    let shader = ctx.create_shader_module(ShaderModuleDescriptor {
        label: Some("Scatter"),
        source: ShaderSource::Wgsl(source.into()),
    });
    let positions = vertex_attr_array![0=>Float32x3];
    let instances =
        vertex_attr_array![1=>Float32x4,2=>Float32x4,3=>Float32x4,4=>Float32x4,5=>Float32x4];
    let buffers = [
        Some(VertexBufferLayout {
            array_stride: 12,
            step_mode: VertexStepMode::Vertex,
            attributes: &positions,
        }),
        Some(VertexBufferLayout {
            array_stride: size_of::<Placement>() as u64,
            step_mode: VertexStepMode::Instance,
            attributes: &instances,
        }),
    ];
    let target = ColorTargetState {
        format,
        blend: Some(BlendState::ALPHA_BLENDING),
        write_mask: ColorWrites::ALL,
    };
    let vertex = VertexState {
        module: &shader,
        entry_point: Some(vs),
        compilation_options: Default::default(),
        buffers: &buffers,
    };
    let fragment = FragmentState {
        module: &shader,
        entry_point: Some(fs),
        compilation_options: Default::default(),
        targets: &[Some(target)],
    };
    ctx.create_render_pipeline(
        PipelineOrigin::Vfx,
        &RenderPipelineDescriptor {
            label: Some("Scatter"),
            layout: None,
            vertex,
            fragment: Some(fragment),
            primitive: Default::default(),
            multisample: MultisampleState {
                count: scene_samples.unwrap_or(1),
                ..Default::default()
            },
            depth_stencil: depth.map(|format| DepthStencilState {
                format,
                depth_write_enabled: Some(!matches!(surface, Surface::Water)),
                depth_compare: Some(CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multiview_mask: None,
            cache: ctx.cache,
        },
    )
}

/// Conservative occlusion against the current opaque view. Each tile holds its
/// farthest WebGPU depth, including clear pixels (1). Rows start at the top.
pub struct Occlusion<'a> {
    /// Grid width and height in tiles.
    pub size: [usize; 2],
    /// Row-major maximum depth per tile, with 1 for uncovered pixels.
    pub farthest: &'a [f32],
    /// World-to-clip transform used to generate the grid.
    pub view_projection: Mat4,
}
impl Occlusion<'_> {
    /// Tests whether the entire projected chunk is occluded. Zero dimensions, mismatched
    /// depth counts and near-plane crossings keep the chunk visible.
    pub fn hidden(&self, chunk: &Chunk) -> bool {
        let [w, h] = self.size;
        if w == 0 || h == 0 || w.checked_mul(h) != Some(self.farthest.len()) {
            return false;
        }
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = -lo;
        for x in [chunk.min.x, chunk.max.x] {
            for y in [chunk.min.y, chunk.max.y] {
                for z in [chunk.min.z, chunk.max.z] {
                    let clip = self.view_projection * Vec3::new(x, y, z).extend(1.);
                    if !clip.is_finite() || clip.w <= 0. || clip.z <= 0. {
                        return false;
                    }
                    let ndc = clip.truncate() / clip.w;
                    let p = Vec3::new(
                        (ndc.x + 1.) * 0.5 * w as f32,
                        (1. - ndc.y) * 0.5 * h as f32,
                        ndc.z,
                    );
                    lo = lo.min(p);
                    hi = hi.max(p);
                }
            }
        }
        let x0 = (lo.x as usize).min(w - 1);
        let x1 = (hi.x as usize).min(w - 1);
        ((lo.y as usize).min(h - 1)..=(hi.y as usize).min(h - 1)).all(|row| {
            self.farthest[row * w + x0..=row * w + x1]
                .iter()
                .all(|&depth| depth + 1e-5 < lo.z)
        })
    }
}

/// Combine an original index stream and the (error, indices) pairs from the LOD importer.
pub fn index_levels<'a>(
    base: &[u32],
    lods: impl IntoIterator<Item = (f32, &'a [u32])>,
) -> (Vec<u32>, Vec<Level>) {
    let mut indices = base.to_vec();
    let mut levels = vec![Level {
        indices: 0..base.len() as u32,
        error: 0.,
    }];
    for (error, level) in lods {
        let start = indices.len() as u32;
        indices.extend_from_slice(level);
        levels.push(Level {
            indices: start..indices.len() as u32,
            error,
        });
    }
    (indices, levels)
}

/// A persistent batch for SceneOverlays::vfx. The renderer provides the camera,
/// frame clock, opaque snapshot and depth. Rebuild after changing device.
pub struct SceneBatch {
    batch: Batch,
    positions: Buffer,
    indices: Buffer,
    surface: Surface,
    /// Wind direction in XZ followed by speed and gust amplitude.
    pub wind: [f32; 4],
    /// Amplitude, absorption distance and foam width in metres.
    pub water: [f32; 3],
    state: Option<SceneState>,
    view: Mat4,
}

struct SceneState {
    key: ([u32; 2], (Preset, u32), TextureFormat),
    pipeline: RenderPipeline,
    settings: Buffer,
    inverse: Buffer,
    snapshot: Option<TextureView>,
    group: BindGroup,
    depth: TextureView,
}

impl SceneBatch {
    /// Associates the uploaded placements with position and 32-bit index buffers for the scene
    /// effects pass.
    pub fn new(batch: Batch, positions: Buffer, indices: Buffer, surface: Surface) -> Self {
        Self {
            batch,
            positions,
            indices,
            surface,
            wind: [1., 0., 1., 0.35],
            water: [0.12, 3., 0.25],
            state: None,
            view: Mat4::IDENTITY,
        }
    }
    fn resources(&self, gpu: &crate::GpuCx<'_>, s: &crate::SceneGpu<'_>) -> SceneState {
        let device = gpu.device;
        let preset = s.preset;
        let format = preset.color_format();
        // Only the snapshot and its bindings depend on the size.
        let pipeline = match &self.state {
            Some(old) if (old.key.1, old.key.2) == ((preset, s.samples), s.depth_format) => {
                old.pipeline.clone()
            }
            _ => make_pipeline(
                PipelineCtx::with_cache(device, &gpu.collector, gpu.cache),
                format,
                Some(s.depth_format),
                self.surface,
                preset,
                false,
                Some(s.samples),
            ),
        };
        let uniform = |size| {
            device.create_buffer(&BufferDescriptor {
                label: Some("MultiMesh frame"),
                size,
                usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let settings = uniform(size_of::<SceneEnvironment>() as u64);
        let inverse = uniform(64);
        let snapshot = (matches!(self.surface, Surface::Water)
            && preset != Preset::Mobile
            && !cfg!(all(target_arch = "wasm32", feature = "webgl2")))
        .then(|| {
            device
                .create_texture(&TextureDescriptor {
                    label: Some("Water refraction"),
                    size: Extent3d {
                        width: s.size[0],
                        height: s.size[1],
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format,
                    usage: TextureUsages::TEXTURE_BINDING
                        | TextureUsages::COPY_DST
                        | TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        });
        let mut entries = vec![BindGroupEntry {
            binding: 0,
            resource: settings.as_entire_binding(),
        }];
        if let Some(ref image) = snapshot {
            entries.extend([
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::TextureView(image),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::TextureView(s.scene_depth),
                },
                BindGroupEntry {
                    binding: 3,
                    resource: inverse.as_entire_binding(),
                },
            ]);
        }
        let group = device.create_bind_group(&BindGroupDescriptor {
            label: Some("MultiMesh scene"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        SceneState {
            key: (s.size, (preset, s.samples), s.depth_format),
            pipeline,
            settings,
            inverse,
            snapshot,
            group,
            depth: s.scene_depth.clone(),
        }
    }
}
impl crate::PassContributor for SceneBatch {
    fn opaque_snapshot(&self) -> Option<&TextureView> {
        self.state.as_ref()?.snapshot.as_ref()
    }
    fn prepare(&mut self, _: &crate::GpuCx<'_>, _: &crate::FrameGpu<'_>) {}
    fn draw<'p>(&'p self, _: crate::PassId, _: &mut RenderPass<'p>) {}
    fn prepare_scene(
        &mut self,
        gpu: &crate::GpuCx<'_>,
        frame: &crate::FrameGpu<'_>,
        s: &crate::SceneGpu<'_>,
    ) {
        if self.state.as_ref().is_none_or(|state| {
            state.key != (s.size, (s.preset, s.samples), s.depth_format)
                || state.depth != *s.scene_depth
        }) {
            self.state = Some(self.resources(gpu, s));
        }
        let state = self.state.as_ref().unwrap();
        self.view = frame.view_projection;
        let env = SceneEnvironment::new(frame, self.wind, self.water);
        gpu.queue
            .write_buffer(&state.settings, 0, bytemuck::bytes_of(&env));
        if state.snapshot.is_some() {
            gpu.queue
                .write_buffer(&state.inverse, 0, bytemuck::bytes_of(&self.view.inverse()));
        }
    }
    fn transparent_draws(&self) -> &[crate::TransparentDraw] {
        &[crate::TransparentDraw {
            queue: 0,
            depth: f32::MAX,
        }]
    }
    fn draw_transparent<'p>(&'p self, _: usize, pass: &mut RenderPass<'p>) {
        let Some(s) = &self.state else { return };
        pass.set_pipeline(&s.pipeline);
        pass.set_bind_group(0, &s.group, &[]);
        pass.set_vertex_buffer(0, self.positions.slice(..));
        pass.set_index_buffer(self.indices.slice(..), IndexFormat::Uint32);
        self.batch
            .draw_in(pass, self.view, s.key.0, s.key.1.0, |_| false);
    }
}

pub(crate) struct Registered {
    pub mesh: std::sync::Arc<MultiMesh>,
    pub model: crate::ModelId,
    pub errors: [f32; 3],
    pub hidden: Option<(Mat4, std::collections::BTreeSet<u32>)>,
}

/// Conservative software depth for opaque occluder proxies. A tile is covered
/// only when one triangle covers all four corners. Reject near-plane crossings.
pub struct DepthTiles {
    size: [usize; 2],
    depth: Vec<f32>,
    vp: Mat4,
}
impl DepthTiles {
    /// Creates an empty tile grid for a world-to-clip transform.
    /// # Panics
    /// Panics if either dimension is zero. Ensure the tile count fits in a usize.
    pub fn new(size: [usize; 2], vp: Mat4) -> Self {
        assert!(size[0] > 0 && size[1] > 0);
        Self {
            size,
            depth: vec![1.; size[0] * size[1]],
            vp,
        }
    }
    /// Borrows the current depth values and projection for chunk visibility tests.
    pub fn grid(&self) -> Occlusion<'_> {
        Occlusion {
            size: self.size,
            view_projection: self.vp,
            farthest: &self.depth,
        }
    }
    /// Updates fully covered tiles from a world-space triangle. Skips the triangle if any
    /// vertex projects outside the depth range or has invalid clip coordinates.
    pub fn triangle(&mut self, world: [Vec3; 3]) {
        let [w, h] = self.size;
        let clip = world.map(|p| self.vp * p.extend(1.));
        if clip
            .iter()
            .any(|p| !p.is_finite() || p.w <= 0. || p.z <= 0. || p.z > p.w)
        {
            return;
        }
        let [a, b, c] = clip.map(|p| {
            let q = p.truncate() / p.w;
            Vec3::new(
                (q.x + 1.) * 0.5 * w as f32,
                (1. - q.y) * 0.5 * h as f32,
                q.z,
            )
        });
        let min = a.min(b).min(c);
        let max = a.max(b).max(c);
        let edges = [(a, b), (b, c), (c, a)];
        let orientation = (b - a).cross(c - a).z.signum();
        for y in min.y.ceil() as usize..(max.y as usize).min(h) {
            for x in min.x.ceil() as usize..(max.x as usize).min(w) {
                let center = glam::Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                if edges.iter().all(|(p, q)| {
                    let edge = (*q - *p).truncate();
                    edge.perp_dot(center - p.truncate()) * orientation
                        > 0.5 * (edge.x.abs() + edge.y.abs()) + 1e-5
                }) {
                    self.depth[y * w + x] = self.depth[y * w + x].min(max.z);
                }
            }
        }
    }
}

/// Attach wind to a module using standard rigid geometry entry points.
/// Keeps fragment lighting, texture sampling, cutouts and shadow passes.
/// Reserves group 0 binding 2. Supply a vec4 with Scene::set_game_uniform.
pub fn wind_material(
    mut material: crate::MaterialModule,
    max_displacement: f32,
) -> crate::MaterialModule {
    assert!(max_displacement.is_finite() && max_displacement >= 0.);
    material
        .source
        .to_mut()
        .push_str(include_str!("vegetation.wgsl"));
    for pass in &mut material.passes {
        pass.vertex = match pass.vertex {
            "mesh_vertex" => "vegetation_vertex",
            "shadow_vertex" => "vegetation_shadow",
            _ => continue,
        };
        pass.vertex_slack += max_displacement;
    }
    material
}
