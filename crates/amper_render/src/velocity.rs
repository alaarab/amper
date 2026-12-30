//! Camera motion, depth of field and temporal image reconstruction.

use super::*;
use crate::{
    CameraEffects,
    geometry::{entry, texture, uniform},
};
use std::sync::OnceLock;

impl crate::Scene {
    /// Associate dynamic draws with a persistent entity. Keep draw order within
    /// the entity stable and use each ID once per frame. A draw without an ID is
    /// matched by where it stands, so it can lose its motion for a frame in which
    /// another draw of the same model joins or leaves.
    pub fn with_motion_id(&mut self, id: u64, submit: impl FnOnce(&mut Self)) {
        let first = self.instances.len();
        submit(self);
        for slot in first..self.instances.len() {
            self.motion_ids.insert(slot, (id, slot - first));
        }
    }
}

/// One draw across frames: its primitive, its motion ID if it has one, the rig that poses it
/// otherwise, and its slot.
type MotionKey = (DrawKey, Option<u64>, Option<RigId>, usize);

// Draw with the same indices as colour. The level can change between frames
// without changing the primitive or its previous transform.
fn motion_draws(jobs: &[Job]) -> impl Iterator<Item = (&Job, DrawKey)> {
    jobs.iter()
        .filter(|j| j.submission_slot != usize::MAX && j.clearance[0] >= 0.)
        .map(|j| {
            let mut identity = without_winding(j.key);
            identity.4 = 0;
            (j, identity)
        })
}

struct Pose {
    root: Mat4,
    base: u32,
    vertices: Buffer,
    revision: u64,
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Transform {
    current: Mat4,
    previous: Mat4,
    bases: [u32; 4],
}

/// Pairs this frame's draws of one primitive with last frame's when nothing names them. Both
/// lists are in submission order; the result maps a new slot to its old one.
///
/// A draw that stands where one stood is that one, so a still object never takes the motion of
/// its neighbour in the list when others join or leave. The rest moved: they pair in order while
/// their number holds. When it does not, nothing tells who is new, and no motion is better than
/// a jump. Skinned draws often share one root; that says who they are only while as many share it.
fn pair_draws(old: &[(usize, Mat4)], new: &[(usize, Mat4)], rigid: bool) -> BTreeMap<usize, usize> {
    if old == new {
        return new.iter().map(|&(slot, _)| (slot, slot)).collect();
    }
    type Stands = BTreeMap<[u32; 16], Vec<usize>>;
    let group = |draws: &[(usize, Mat4)]| {
        let mut stands = Stands::new();
        for (slot, root) in draws {
            let place = root.to_cols_array().map(f32::to_bits);
            stands.entry(place).or_default().push(*slot);
        }
        stands
    };
    let mut before = group(old);
    let mut pairs = BTreeMap::new();
    let mut moved = Vec::new();
    for (place, slots) in group(new) {
        match before.remove(&place) {
            Some(olds) if rigid || olds.len() == slots.len() => {
                pairs.extend(slots.into_iter().zip(olds))
            }
            Some(_) => {}
            None => moved.extend(slots),
        }
    }
    let mut left: Vec<usize> = before.into_values().flatten().collect();
    if moved.len() == left.len() {
        moved.sort_unstable();
        left.sort_unstable();
        pairs.extend(moved.into_iter().zip(left));
    }
    pairs
}

impl Renderer {
    /// Replace a primitive with a blended pose before skinning. Keep topology,
    /// joint indices, weights and conservative animation bounds unchanged.
    /// All draws of this model share the blend: give an instance that needs its own a copy from
    /// [`Self::copy_model`]. Returns false on a size or ID mismatch, or if the device refuses
    /// the memory.
    pub fn set_morph_vertices(
        &mut self,
        device: &Device,
        model: ModelId,
        mesh: usize,
        primitive: usize,
        vertices: &[amper_assets::Vertex],
    ) -> bool {
        let Some(part) = self
            .models
            .map
            .get_mut(&model.0)
            .and_then(|(_, m)| m.meshes.get_mut(mesh))
            .and_then(|m| m.primitives.get_mut(primitive))
        else {
            return false;
        };
        if size_of_val(vertices) as u64 != part.vertices.size() || vertices.is_empty() {
            return false;
        }
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("morph pose"),
            size: part.vertices.size(),
            usage: BufferUsages::VERTEX,
            mapped_at_creation: true,
        });
        if crate::geometry::fill_mapped(&buffer, bytemuck::cast_slice(vertices)).is_err() {
            return false;
        }
        part.vertices = buffer;
        true
    }

    /// Makes `copy` draw what `model` draws now, for an instance with its own morph blend.
    /// The two share their GPU buffers and textures. Only primitives that
    /// [`Self::set_morph_vertices`] changes take more memory.
    ///
    /// Choose an ID that nothing else uses. The copy stays as it is when `model` reloads or
    /// unloads, until [`Self::remove_model_copy`] or another call for the same ID. Returns false
    /// if `model` is not uploaded yet or still streaming, or if `copy` names another model.
    pub fn copy_model(&mut self, model: ModelId, copy: ModelId) -> bool {
        if model == copy
            || self.models.contains_key(&copy.0) && !self.model_copies.contains(&copy.0)
        {
            return false;
        }
        let Some((_, source)) = self.models.get(&model.0).filter(|(_, m)| !m.is_streaming()) else {
            return false;
        };
        let source = source.clone();
        self.forget_copy(copy);
        self.model_copies.insert(copy.0);
        self.models.insert(copy.0, u64::MAX, source);
        true
    }

    /// Frees a copy made by [`Self::copy_model`]. Returns false if there is none.
    pub fn remove_model_copy(&mut self, copy: ModelId) -> bool {
        if !self.model_copies.remove(&copy.0) {
            return false;
        }
        self.forget_copy(copy);
        self.models.edit().remove(&copy.0).is_some()
    }

    fn forget_copy(&mut self, copy: ModelId) {
        self.variant_bindings.retain(|(id, _), _| *id != copy.0);
        if let Some(t) = &mut self.targets
            && let Some(lens) = t.lens.get_mut().unwrap()
        {
            lens.roots.retain(|(draw, ..), _| draw.0 != copy.0);
        }
    }

    /// Animate focus or exposure duration without rebuilding the pass graph.
    pub fn set_camera_effects(&mut self, effects: CameraEffects) {
        let old = self.camera_effects.effective();
        self.camera_effects = effects;
        let new = effects.effective();
        let mut dropped = None;
        if let Some(t) = &mut self.targets {
            let lens = t.lens.get_mut().unwrap();
            if new == Default::default()
                || old.taa != new.taa
                || old.spatial_upscale != new.spatial_upscale
                || (old.shutter_angle > 0.) != (new.shutter_angle > 0.)
            {
                dropped = lens.take();
            } else if let Some(lens) = lens {
                lens.effects = new;
            }
        }
        if let Some(lens) = dropped {
            self.replace(|| lens.textures());
        }
    }
    /// Call on camera cuts or changes to untagged submission order.
    pub fn reset_camera_history(&mut self) {
        self.ao_previous.2 = 0;
        if let Some(fog) = &mut self.fog {
            fog.reset();
        }
        if let Some(t) = &mut self.targets
            && let Some(lens) = t.lens.get_mut().unwrap()
        {
            lens.index = 0;
            lens.roots.clear();
            lens.joints.clear();
        }
    }
    /// Bytes tracked for camera effect textures and palettes, zero before allocation.
    /// # Panics
    /// Panics if a prior failure poisoned the camera resource lock.
    pub fn camera_texture_bytes(&self) -> u64 {
        self.targets
            .as_ref()
            .and_then(|t| {
                t.lens
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|l| l.bytes + l.motion.as_ref().map_or(0, MotionInputs::pose_bytes))
            })
            .unwrap_or(0)
    }
}

impl CameraEffects {
    pub(super) fn effective(mut self) -> Self {
        if cfg!(all(target_arch = "wasm32", feature = "webgl2")) {
            self.shutter_angle = 0.;
            if let Some(d) = &mut self.dof {
                d.bokeh_quality = Preset::Mobile;
            }
        }
        if !self.taa && !self.spatial_upscale {
            self.sharpening = 0.;
        }
        self
    }
}

pub(super) fn jitter(index: usize, [w, h]: [u32; 2]) -> Mat4 {
    // Eight samples of a centred Halton sequence.
    let [x, y] = [
        [0., -3.],
        [-4., 3.],
        [4., -7.],
        [-6., -1.],
        [2., 5.],
        [-2., -5.],
        [6., 1.],
        [-7., 7.],
    ][index % 8];
    Mat4::from_translation(Vec3::new(
        (x + 0.875) / 8. / w as f32,
        y / 9. / h as f32,
        0.,
    ))
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Params {
    inverse: Mat4,
    previous: Mat4,
    view: Mat4,
    lens: [f32; 4],
    flags: [f32; 4],
    extra: [f32; 4],
    jitter_uv: [f32; 4],
    earlier: Mat4,
    blur: [f32; 4],
}

/// What the camera effects need at any size, made at their first use. All of it depends on the
/// preset only, and a renderer keeps its preset. A resize or a switch off and on compiles
/// nothing again.
#[derive(Default)]
pub(super) struct Pipelines {
    inputs: OnceLock<(BindGroupLayout, Sampler)>,
    temporal: OnceLock<RenderPipeline>,
    spatial: OnceLock<RenderPipeline>,
    gather: OnceLock<RenderPipeline>,
    tiles: OnceLock<RenderPipeline>,
    vectors: OnceLock<RenderPipeline>,
}

impl Pipelines {
    /// The layout and sampler every pass shares.
    fn inputs(&self, d: &Device) -> &(BindGroupLayout, Sampler) {
        self.inputs.get_or_init(|| {
            let float = |binding| texture(binding, TextureSampleType::Float { filterable: true });
            let layout = d.create_bind_group_layout(&BindGroupLayoutDescriptor {
                label: Some("lens"),
                entries: &[
                    uniform(0, ShaderStages::FRAGMENT),
                    float(1),
                    texture(2, TextureSampleType::Float { filterable: false }),
                    float(3),
                    float(4),
                    float(6),
                    entry(
                        5,
                        ShaderStages::FRAGMENT,
                        BindingType::Sampler(SamplerBindingType::Filtering),
                    ),
                ],
            });
            let sampler = d.create_sampler(&SamplerDescriptor {
                mag_filter: FilterMode::Linear,
                min_filter: FilterMode::Linear,
                ..Default::default()
            });
            (layout, sampler)
        })
    }

    /// The fullscreen pass drawn by the shader's `name` entry point.
    fn pass(
        &self,
        slot: &OnceLock<RenderPipeline>,
        ctx: PipelineCtx<'_>,
        name: &str,
        format: TextureFormat,
    ) -> RenderPipeline {
        let (layout, _) = self.inputs(ctx.device);
        slot.get_or_init(|| {
            let source = concat!(
                include_str!("../shaders/fullscreen.wgsl"),
                include_str!("../shaders/lens.wgsl")
            );
            crate::post::fullscreen(ctx, name, source, name, layout, format)
        })
        .clone()
    }

    /// The pass that draws moving objects into the motion vectors.
    fn vectors(&self, ctx: PipelineCtx<'_>) -> RenderPipeline {
        let d = ctx.device;
        let (layout, _) = self.inputs(d);
        self.vectors
            .get_or_init(|| {
                let attributes = vertex_attr_array![
                    1=>Float32x4, 2=>Float32x4, 3=>Float32x4, 4=>Float32x4,
                    5=>Float32x4, 6=>Float32x4, 7=>Float32x4, 8=>Float32x4, 9=>Uint32x4
                ];
                let module = ctx.create_shader_module(ShaderModuleDescriptor {
                    label: Some("object velocity"),
                    source: ShaderSource::Wgsl(include_str!("../shaders/velocity.wgsl").into()),
                });
                ctx.create_render_pipeline(
                    crate::pipeline_stats::PipelineOrigin::Post,
                    &RenderPipelineDescriptor {
                        label: Some("object velocity"),
                        layout: Some(&d.create_pipeline_layout(&PipelineLayoutDescriptor {
                            label: None,
                            bind_group_layouts: &[
                                Some(layout),
                                Some(&d.create_bind_group_layout(&BindGroupLayoutDescriptor {
                                    label: Some("velocity joints"),
                                    entries: &[BindGroupLayoutEntry {
                                        visibility: ShaderStages::VERTEX,
                                        ..texture(0, TextureSampleType::Float { filterable: false })
                                    }],
                                })),
                            ],
                            immediate_size: 0,
                        })),
                        vertex: VertexState {
                            module: &module,
                            entry_point: Some("project"),
                            compilation_options: Default::default(),
                            buffers: &[
                                Some(VertexBufferLayout {
                                    array_stride: size_of::<amper_assets::Vertex>() as u64,
                                    step_mode: VertexStepMode::Vertex,
                                    attributes: &[
                                        vertex_attr_array![0=>Float32x3][0],
                                        VertexAttribute {
                                            shader_location: 10,
                                            offset: 24,
                                            format: VertexFormat::Uint8x4,
                                        },
                                        VertexAttribute {
                                            shader_location: 11,
                                            offset: 28,
                                            format: VertexFormat::Unorm8x4,
                                        },
                                    ],
                                }),
                                Some(VertexBufferLayout {
                                    array_stride: size_of::<Transform>() as u64,
                                    step_mode: VertexStepMode::Instance,
                                    attributes: &attributes,
                                }),
                                Some(VertexBufferLayout {
                                    array_stride: size_of::<amper_assets::Vertex>() as u64,
                                    step_mode: VertexStepMode::Vertex,
                                    attributes: &vertex_attr_array![12=>Float32x3],
                                }),
                            ],
                        },
                        fragment: Some(FragmentState {
                            module: &module,
                            entry_point: Some("velocity"),
                            compilation_options: Default::default(),
                            targets: &[Some(TextureFormat::Rgba16Float.into())],
                        }),
                        primitive: Default::default(),
                        depth_stencil: None,
                        multisample: Default::default(),
                        multiview_mask: None,
                        cache: ctx.cache,
                    },
                )
            })
            .clone()
    }
}

/// The transforms and joints the motion vectors read. They keep their storage from frame to
/// frame and grow in powers of two. Queue writes land before the submission that draws them,
/// so they rely on [`Renderer::encode`]'s rule of one main view per submission, as the frame
/// uniforms and the lens settings do.
struct MotionInputs {
    transforms: Buffer,
    poses: Texture,
    group: BindGroup,
}

impl MotionInputs {
    /// Joints in a full row of the pose texture.
    const ROW: usize = 256;

    fn transforms(d: &Device, count: usize) -> Buffer {
        d.create_buffer(&BufferDescriptor {
            label: Some("motion transforms"),
            size: ((count.next_power_of_two() * size_of::<Transform>()) as u64)
                .min(d.limits().max_buffer_size / 4 * 4),
            usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn poses(d: &Device, layout: &BindGroupLayout, joints: usize) -> (Texture, BindGroup) {
        let capacity = joints.max(1).next_power_of_two();
        let width = capacity.min(Self::ROW);
        // Four adjacent RGBA texels per matrix. Texture loads work
        // on adapters with no vertex storage buffers.
        let poses = d.create_texture(&TextureDescriptor {
            label: Some("velocity poses"),
            size: extent([width as u32 * 4, (capacity / width) as u32]),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba32Float,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let group = d.create_bind_group(&BindGroupDescriptor {
            label: Some("velocity joints"),
            layout,
            entries: &[view_entry(0, &poses.create_view(&Default::default()))],
        });
        (poses, group)
    }

    fn pose_bytes(&self) -> u64 {
        u64::from(self.poses.width()) * u64::from(self.poses.height()) * 16
    }

    fn capacity(&self) -> usize {
        self.pose_bytes() as usize / size_of::<Mat4>()
    }

    /// Writes this frame's inputs, into larger storage if they no longer fit. Pads `joints` to
    /// whole rows when they take more than one. Returns any displaced pose texture for collection.
    fn write<'a>(
        slot: &'a mut Option<Self>,
        gpu: &GpuCx<'_>,
        pipeline: &RenderPipeline,
        matrices: &[Transform],
        joints: &mut Vec<Mat4>,
    ) -> (&'a Self, Option<Texture>) {
        let d = gpu.device;
        let layout = || pipeline.get_bind_group_layout(1);
        let inputs = slot.get_or_insert_with(|| {
            let (poses, group) = Self::poses(d, &layout(), joints.len());
            Self {
                transforms: Self::transforms(d, matrices.len()),
                poses,
                group,
            }
        });
        if inputs.transforms.size() < size_of_val(matrices) as u64 {
            inputs.transforms = Self::transforms(d, matrices.len());
        }
        let replaced = (inputs.capacity() < joints.len()).then(|| {
            let (poses, group) = Self::poses(d, &layout(), joints.len());
            inputs.group = group;
            std::mem::replace(&mut inputs.poses, poses)
        });
        gpu.queue
            .write_buffer(&inputs.transforms, 0, bytemuck::cast_slice(matrices));
        if !joints.is_empty() {
            let rows = joints.len().div_ceil(Self::ROW);
            if rows > 1 {
                joints.resize(rows * Self::ROW, Mat4::IDENTITY);
            }
            let columns = joints.len() / rows;
            gpu.queue.write_texture(
                inputs.poses.as_image_copy(),
                bytemuck::cast_slice(joints.as_slice()),
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some((columns * size_of::<Mat4>()) as u32),
                    rows_per_image: None,
                },
                extent([columns as u32 * 4, rows as u32]),
            );
        }
        (inputs, replaced)
    }
}

pub(super) struct Lens {
    pub index: usize,
    pub output: [u32; 2],
    bytes: u64,
    effects: CameraEffects,
    previous: Mat4,
    earlier: Mat4,
    last_shift: [f32; 2],
    tiles: Option<(RenderPipeline, TextureView)>,
    roots: BTreeMap<MotionKey, Pose>,
    joints: Vec<Mat4>,
    motion: Option<MotionInputs>,
    vectors: Option<RenderPipeline>,
    velocity: TextureView,
    prior_velocity: TextureView,
    history: [TextureView; 2],
    resolved: TextureView,
    scaled: Option<TextureView>,
    params: Buffer,
    layout: BindGroupLayout,
    sampler: Sampler,
    temporal: Option<RenderPipeline>,
    gather: RenderPipeline,
    spatial: Option<RenderPipeline>,
}

pub(super) const GL: bool = cfg!(all(target_arch = "wasm32", feature = "webgl2"));
fn samples(p: Preset) -> f32 {
    match p {
        Preset::Mobile => 6.,
        Preset::Medium => 12.,
        Preset::High => 24.,
    }
}

impl Lens {
    /// The textures only the lens has. Without temporal antialiasing it borrows the scene's
    /// colour as its prior motion.
    pub(super) fn textures(&self) -> Vec<Texture> {
        let prior = self.temporal.as_ref().map(|_| &self.prior_velocity);
        [&self.velocity, &self.resolved]
            .into_iter()
            .chain(prior)
            .chain(&self.history)
            .chain(&self.scaled)
            .chain(self.tiles.iter().map(|(_, view)| view))
            .map(|view| view.texture().clone())
            .chain(self.motion.iter().map(|motion| motion.poses.clone()))
            .collect()
    }

    /// Allocates camera effect resources for the selected view and output dimensions.
    pub fn new(
        r: &Renderer,
        gpu: &GpuCx<'_>,
        t: &Targets,
        output: [u32; 2],
        effects: CameraEffects,
    ) -> Self {
        let d = gpu.device;
        let ctx = PipelineCtx::with_cache(d, &r.collector, gpu.cache);
        let preset = r.format.preset;
        let fmt = preset.color_format();
        let taa = effects.taa && !GL;
        let motion = taa || effects.shutter_angle > 0.;
        let mut bytes = 0;
        let mut alloc = |name: &str, size: [u32; 2], format: TextureFormat| {
            bytes += u64::from(size[0])
                * u64::from(size[1])
                * if format == TextureFormat::Rgba16Float {
                    8
                } else {
                    4
                };
            target(d, name, size, format, 1, TextureUsages::TEXTURE_BINDING)
        };
        let velocity = if motion {
            alloc("motion vectors", t.size, TextureFormat::Rgba16Float)
        } else {
            alloc("unused motion", [1; 2], fmt)
        };
        let prior_velocity = if taa {
            alloc("prior motion", t.size, TextureFormat::Rgba16Float)
        } else {
            t.color.clone()
        };
        let history = std::array::from_fn(|_| {
            if taa {
                alloc("temporal history", t.size, TextureFormat::Rgba16Float)
            } else {
                velocity.clone()
            }
        });
        let resolved = alloc("lens", t.size, fmt);
        let scaled = (effects.spatial_upscale && output != t.size)
            .then(|| alloc("spatial reconstruction", output, fmt));
        let pipelines = &r.camera_pipelines;
        let pass = |slot, name, format| pipelines.pass(slot, ctx, name, format);
        let temporal =
            taa.then(|| pass(&pipelines.temporal, "temporal", TextureFormat::Rgba16Float));
        let spatial = scaled
            .as_ref()
            .map(|_| pass(&pipelines.spatial, "spatial", fmt));
        let gather = pass(&pipelines.gather, "gather_lens", fmt);
        let tiles = (effects.shutter_angle > 0.).then(|| {
            (
                pass(&pipelines.tiles, "motion_tiles", TextureFormat::Rgba16Float),
                alloc(
                    "shutter tiles",
                    t.size.map(|v| v.div_ceil(16)),
                    TextureFormat::Rgba16Float,
                ),
            )
        });
        let vectors = motion.then(|| pipelines.vectors(ctx));
        let (layout, sampler) = pipelines.inputs(d).clone();
        Self {
            index: 0,
            output,
            bytes,
            effects,
            previous: Mat4::IDENTITY,
            earlier: Mat4::IDENTITY,
            last_shift: [0.; 2],
            tiles,
            roots: Default::default(),
            joints: Vec::new(),
            motion: None,
            vectors,
            velocity,
            prior_velocity,
            history,
            resolved,
            scaled,
            params: d.create_buffer(&BufferDescriptor {
                label: Some("camera settings"),
                size: size_of::<Params>() as u64,
                usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            layout,
            sampler,
            temporal,
            gather,
            spatial,
        }
    }

    /// Encodes the enabled camera effects and supplies the resulting binding for presentation.
    pub fn encode(
        &mut self,
        r: &Renderer,
        gpu: &GpuCx<'_>,
        encoder: &mut CommandEncoder,
        t: &Targets,
        f: &FrameGpu<'_>,
        stats: &mut FrameStats,
    ) -> (BindGroup, usize, Option<Texture>) {
        let e = self.effects;
        let p = r.format.preset;
        let lens = e.dof.unwrap_or_default();
        let focal = lens.focal_length_mm.clamp(1., 500.) * 0.001;
        let focus = lens.focus_distance.max(focal + 0.001);
        let radius = if e.dof.is_some() {
            focal * focal * t.size[1] as f32
                / (0.048 * lens.aperture_f_number.max(0.1) * (focus - focal))
        } else {
            0.
        };
        let vp = f.view_projection;
        let prev = if self.index == 0 { vp } else { self.previous };
        // Remove sampling jitter from the physical shutter path only.
        let shift = if self.temporal.is_some() && self.index > 0 {
            (jitter(self.index - 1, t.size).w_axis - jitter(self.index, t.size).w_axis) * 0.5
        } else {
            glam::Vec4::ZERO
        };
        let jitter_uv = jitter(self.index, t.size).w_axis * 0.5;
        let params = Params {
            blur: [
                e.object_blur_only as u8 as f32,
                (r.format.samples > 1) as u8 as f32,
                0.,
                0.,
            ],
            earlier: if self.index < 2 { prev } else { self.earlier },
            jitter_uv: [
                jitter_uv.x,
                -jitter_uv.y,
                self.last_shift[0],
                self.last_shift[1],
            ],
            inverse: vp.inverse(),
            previous: prev,
            view: f.view.expect("resolved camera"),
            lens: [
                focus,
                radius,
                samples(p).min(samples(lens.bokeh_quality)),
                e.shutter_angle.clamp(0., 360.) / 360.,
            ],
            flags: [
                (p != Preset::High) as u8 as f32,
                (self.index != 0) as u8 as f32,
                e.sharpening.clamp(0., 1.),
                (GL && e.taa) as u8 as f32,
            ],
            extra: [
                (self.temporal.is_some() && self.scaled.is_none()) as u8 as f32,
                samples(p),
                shift.x,
                -shift.y,
            ],
        };
        gpu.queue
            .write_buffer(&self.params, 0, bytemuck::bytes_of(&params));
        let d = gpu.device;
        let bind = |src, vel, history| {
            d.create_bind_group(&BindGroupDescriptor {
                label: Some("camera inputs"),
                layout: &self.layout,
                entries: &[
                    BindGroupEntry {
                        binding: 0,
                        resource: self.params.as_entire_binding(),
                    },
                    view_entry(1, src),
                    view_entry(2, &t.scene_depth),
                    view_entry(3, vel),
                    view_entry(4, history),
                    view_entry(6, &self.prior_velocity),
                    BindGroupEntry {
                        binding: 5,
                        resource: BindingResource::Sampler(&self.sampler),
                    },
                ],
            })
        };
        let mut draws = 0;
        let mut replaced = None;
        let mut begin = r.timings.as_ref().map(|t| {
            let mut stamp = t.pass(12);
            stamp.end_of_pass_write_index = None;
            stamp
        });
        if let Some(pipe) = &self.vectors {
            let mut roots = BTreeMap::new();
            let mut matrices = Vec::new();
            let mut batches = Vec::new();
            // Publication order can change. Remember the base alongside each
            // draw and keep one copy of shared joints, independent of arena capacity.
            let current = f
                .palettes
                .published_ranges()
                .next()
                .map_or(&[][..], |(_, m)| m);
            // World-space rigs all draw with the same root, so the rig tells them apart.
            let rig = |j: &Job| {
                (j.instance.motion_transform().1 != u32::MAX)
                    .then(|| f.scene.instances[j.submission_slot].rig)
                    .flatten()
            };
            type Unnamed = BTreeMap<(DrawKey, Option<RigId>), BTreeMap<usize, (Mat4, u32)>>;
            let mut unnamed = Unnamed::new();
            for (j, identity) in motion_draws(&r.jobs) {
                if !f.scene.motion_ids.contains_key(&j.submission_slot) {
                    unnamed
                        .entry((identity, rig(j)))
                        .or_default()
                        .insert(j.submission_slot, j.instance.motion_transform());
                }
            }
            let mut pairs = BTreeMap::new();
            for ((key, rig), new) in unnamed {
                let old: Vec<_> = self
                    .roots
                    .range((key, None, rig, 0)..=(key, None, rig, usize::MAX))
                    .map(|(&(_, _, _, slot), pose)| (slot, pose.root))
                    .collect();
                let rigid = new.values().all(|&(_, base)| base == u32::MAX);
                let new: Vec<_> = new
                    .into_iter()
                    .map(|(slot, (root, _))| (slot, root))
                    .collect();
                pairs.insert((key, rig), pair_draws(&old, &new, rigid));
            }
            let most = gpu.device.limits().max_buffer_size as usize / size_of::<Transform>();
            for (j, identity) in motion_draws(&r.jobs) {
                let (root, base) = j.instance.motion_transform();
                let (id, slot) = f
                    .scene
                    .motion_ids
                    .get(&j.submission_slot)
                    .map_or((None, j.submission_slot), |&(id, slot)| (Some(id), slot));
                let rig = if id.is_none() { rig(j) } else { None };
                let key = (identity, id, rig, slot);
                let (model, mesh, primitive, ..) = j.key;
                let (revision, m) = &r.models[&model];
                let vertices = &m.meshes[mesh].primitives[primitive].vertices;
                roots.insert(
                    key,
                    Pose {
                        root,
                        base,
                        vertices: vertices.clone(),
                        revision: *revision,
                    },
                );
                let earlier = match id {
                    Some(_) => Some(slot),
                    None => pairs[&(identity, rig)].get(&slot).copied(),
                };
                let Some(old) = earlier.and_then(|slot| self.roots.get(&(identity, id, rig, slot)))
                else {
                    continue;
                };
                let rigid = base == u32::MAX;
                if old.revision != *revision
                    || rigid != (old.base == u32::MAX)
                    || vertices.size() != old.vertices.size()
                    || (rigid && root == old.root && *vertices == old.vertices)
                    // What the device cannot hold stays sharp.
                    || matrices.len() == most
                {
                    continue;
                }
                matrices.push(Transform {
                    current: vp * root,
                    previous: prev * old.root,
                    // Object-only blur leaves unnamed draws sharp; anti-aliasing still needs them.
                    bases: [base, old.base, u32::from(id.is_some()), 0],
                });
                // Velocity uses one unculled pipeline, but the current level
                // still determines the index range.
                let batch = without_winding(j.key);
                match batches.last_mut() {
                    Some((key, buffer, count)) if *key == batch && *buffer == old.vertices => {
                        *count += 1
                    }
                    _ => batches.push((batch, old.vertices.clone(), 1u32)),
                }
            }
            self.roots = roots;
            let offset = self.joints.len() as u32;
            if matrices.iter().any(|m| m.bases[0] != u32::MAX) {
                for m in &mut matrices {
                    if m.bases[0] != u32::MAX {
                        m.bases[0] += offset;
                    }
                }
                self.joints.extend_from_slice(current);
            } else {
                self.joints.clear();
            }
            let mut pass = stats.begin_pass(
                encoder,
                &RenderPassDescriptor {
                    label: Some("object velocity"),
                    timestamp_writes: begin.take(),
                    color_attachments: &[attachment(
                        &self.velocity,
                        None,
                        LoadOp::Clear(Color::TRANSPARENT),
                    )],
                    ..Default::default()
                },
                FrameStage::Post,
            );
            if !matrices.is_empty() {
                let (inputs, previous) =
                    MotionInputs::write(&mut self.motion, gpu, pipe, &matrices, &mut self.joints);
                replaced = previous;
                pass.set_pipeline(pipe);
                pass.set_bind_group(1, &inputs.group, &[]);
                pass.set_bind_group(0, &bind(&t.color, &t.color, &t.color), &[]);
                let mut first = 0;
                for ((model, mesh, primitive, _, level, _), old, count) in batches {
                    let part = &r.models[&model].1.meshes[mesh].primitives[primitive];
                    pass.set_vertex_buffer(0, part.vertices.slice(..));
                    pass.set_vertex_buffer(
                        1,
                        inputs
                            .transforms
                            .slice(first * size_of::<Transform>() as u64..),
                    );
                    pass.set_vertex_buffer(2, old.slice(..));
                    pass.set_index_buffer(part.indices.slice(..), part.index_format);
                    let indices = if level == 0 {
                        0..part.count
                    } else {
                        part.levels[level as usize - 1].indices.clone()
                    };
                    pass.draw_indexed(indices, 0, 0..count);
                    first += u64::from(count);
                    draws += 1;
                }
            }
            self.joints.clear();
            if self.roots.values().any(|pose| pose.base != u32::MAX) {
                self.joints.extend_from_slice(current);
            }
        }
        // A uniform image translation has no relative foreground motion.
        let reprojection = prev * vp.inverse();
        let uniform_pan = reprojection.x_axis.abs_diff_eq(glam::Vec4::X, 1e-5)
            && reprojection.y_axis.abs_diff_eq(glam::Vec4::Y, 1e-5)
            && reprojection.z_axis.abs_diff_eq(glam::Vec4::Z, 1e-5)
            && (reprojection.w_axis.w - 1.).abs() < 1e-5;
        let need_tiles = draws > 0 || (!uniform_pan && !e.object_blur_only);
        // The first pass opens the timer row and the last one closes it.
        let mut run = |name, pipe, out, src, hist, last: bool| {
            let mut stamp = begin.take();
            if last && let Some(t) = r.timings.as_ref() {
                let whole = t.pass(12);
                stamp = Some(RenderPassTimestampWrites {
                    beginning_of_pass_write_index: stamp
                        .and_then(|s| s.beginning_of_pass_write_index),
                    ..whole
                });
            }
            blit(
                encoder,
                name,
                out,
                pipe,
                &bind(src, &self.velocity, hist),
                stamp,
                (stats, FrameStage::Post),
            );
            draws += 1;
        };
        let mut src = &t.color;
        if let Some(pipe) = &self.temporal {
            let i = self.index % 2;
            run(
                "temporal",
                pipe,
                &self.history[i],
                src,
                &self.history[1 - i],
                false,
            );
            src = &self.history[i];
        }
        let mut coverage = &t.color;
        if let Some((pipe, tiles)) = &self.tiles
            && need_tiles
        {
            run("shutter tiles", pipe, tiles, src, &t.color, false);
            coverage = tiles;
        }
        let upscale = self.spatial.as_ref().zip(self.scaled.as_ref());
        run(
            "camera lens",
            &self.gather,
            &self.resolved,
            src,
            coverage,
            upscale.is_none(),
        );
        if let Some((pipe, out)) = upscale {
            run("spatial", pipe, out, &self.resolved, &t.color, true);
        }
        if self.temporal.is_some() {
            std::mem::swap(&mut self.velocity, &mut self.prior_velocity);
        }
        self.index += 1;
        self.earlier = prev;
        self.last_shift = [shift.x, -shift.y];
        self.previous = vp;
        (
            r.post.bind(
                d,
                self.scaled.as_ref().unwrap_or(&self.resolved),
                t.bloom.as_ref().map(|b| &b.result),
            ),
            draws,
            replaced,
        )
    }
}

#[cfg(test)]
mod pair_tests {
    use super::*;

    #[test]
    fn motion_uses_resolved_indices_but_keeps_identity_across_detail_changes() {
        let mut job = Job {
            key: (7, 1, 2, None, 2, false),
            instance: Instance::new(Mat4::IDENTITY, None, [[0.; 4]; 2], [0; 3]),
            submission_slot: 3,
            lod_pose: None,
            static_index: Job::DYNAMIC,
            depth: 0.,
            clearance: [0.; VIEWS],
            order: 0,
        };
        let coarse = job;
        job.key.4 = 0;
        let mut world = job;
        // A static placement can have a dynamic look override.
        world.submission_slot = usize::MAX;
        let mut hidden = job;
        hidden.clearance[0] = -1.;
        let jobs = [coarse, job, world, hidden];
        let keys: Vec<_> = motion_draws(&jobs)
            .map(|(draw, identity)| (draw.key.4, identity))
            .collect();
        assert_eq!(keys, [(2, job.key), (0, job.key)]);
    }

    fn at(draws: &[(usize, f32)]) -> Vec<(usize, Mat4)> {
        draws
            .iter()
            .map(|&(slot, x)| (slot, Mat4::from_translation(Vec3::X * x)))
            .collect()
    }

    fn pairs(old: &[(usize, f32)], new: &[(usize, f32)], rigid: bool) -> Vec<(usize, usize)> {
        pair_draws(&at(old), &at(new), rigid).into_iter().collect()
    }

    #[test]
    fn still_draws_keep_their_partner_when_others_join_or_leave() {
        let still = [(0, 1.), (1, 2.), (2, 3.)];
        let joined = [(0, 9.), (1, 1.), (2, 2.), (3, 3.)];
        assert_eq!(pairs(&still, &joined, true), [(1, 0), (2, 1), (3, 2)]);
        assert_eq!(pairs(&joined, &still, true), [(0, 1), (1, 2), (2, 3)]);
        // One leaves as another joins, and the still ones change their order.
        assert_eq!(pairs(&still, &[(0, 3.), (1, 1.)], true), [(0, 2), (1, 0)]);
        // Two on one spot are the same whichever is which.
        assert_eq!(pairs(&[(0, 1.), (1, 1.)], &[(4, 1.)], true), [(4, 0)]);
    }

    #[test]
    fn moving_draws_pair_in_order_only_while_their_number_holds() {
        let old = [(0, 1.), (1, 5.), (2, 7.)];
        // The still one goes from the front of the list to the back.
        assert_eq!(
            pairs(&old, &[(0, 5.5), (1, 7.5), (2, 1.)], true),
            [(0, 1), (1, 2), (2, 0)]
        );
        assert_eq!(
            pairs(&old, &[(0, 9.), (1, 1.), (2, 5.5), (3, 7.5)], true),
            [(1, 0)]
        );
        assert_eq!(pairs(&old, &[(0, 1.), (1, 7.5)], true), [(0, 0)]);
    }

    #[test]
    fn skinned_draws_that_share_a_root_pair_only_while_as_many_share_it() {
        let two = [(0, 0.), (1, 0.)];
        assert_eq!(pairs(&two, &[(3, 0.), (5, 0.)], false), [(3, 0), (5, 1)]);
        assert_eq!(pairs(&two, &[(0, 0.)], false), []);
        assert_eq!(pairs(&two, &[(0, 0.), (1, 0.), (2, 0.)], false), []);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod motion_tests {
    use super::{shared_texture_tests::draw_test_view as draw, *};

    const MODEL: ModelId = ModelId(7);

    fn cubes(count: u64, step: f32) -> Scene {
        let mut scene = Scene::default();
        for id in 0..count {
            scene.with_motion_id(id, |s| {
                s.mesh(
                    MODEL,
                    glam::Affine3A::from_scale_rotation_translation(
                        Vec3::splat(0.1),
                        glam::Quat::IDENTITY,
                        Vec3::new(id as f32 * 0.2 - 0.5 + step, 0., 0.),
                    ),
                    &Default::default(),
                );
            });
        }
        scene
    }

    fn storage(r: &Renderer) -> (Buffer, Texture) {
        let lens = r.targets.as_ref().unwrap().lens.lock().unwrap();
        let motion = lens.as_ref().unwrap().motion.as_ref().unwrap();
        (motion.transforms.clone(), motion.poses.clone())
    }

    #[test]
    fn moving_draws_reuse_their_storage_until_it_is_too_small() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut setup = RenderSetup::default();
        setup.register_model(MODEL, crate::primitives::cuboid());
        let mut r = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        r.set_camera_effects(CameraEffects {
            shutter_angle: 180.,
            ..Default::default()
        });
        draw(&gpu, &mut r, &cubes(1, 0.))?;
        draw(&gpu, &mut r, &cubes(1, 0.1))?;
        let first = storage(&r);
        draw(&gpu, &mut r, &cubes(1, 0.2))?;
        assert!(storage(&r) == first, "one moving draw keeps its storage");

        // A draw has motion from its second frame on.
        draw(&gpu, &mut r, &cubes(5, 0.))?;
        draw(&gpu, &mut r, &cubes(5, 0.1))?;
        let grown = storage(&r);
        assert_eq!(grown.0.size(), 8 * size_of::<Transform>() as u64);
        draw(&gpu, &mut r, &cubes(1, 0.2))?;
        assert!(storage(&r) == grown, "fewer draws keep the larger storage");
        Ok(())
    }

    #[test]
    fn growing_motion_palettes_collect_only_the_displaced_texture() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut setup = RenderSetup::default();
        let mut model = crate::primitives::cuboid();
        model.meshes[0].skinned = true;
        for vertex in &mut model.meshes[0].primitives[0].vertices {
            vertex.weights[0] = 255;
        }
        setup.register_model(MODEL, model);
        let mut r = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        r.collect_replaced();
        r.set_camera_effects(CameraEffects {
            shutter_angle: 180.,
            ..Default::default()
        });
        let crowd = |renderer: &mut Renderer, count: u32| {
            let mut scene = Scene::default();
            let mut poses = PaletteArena::new(count as usize, 1);
            for id in 0..count {
                let rig = RigId(id);
                poses.write_rig(rig).unwrap()[0] =
                    Mat4::from_translation(Vec3::X * (id as f32 * 0.2));
                scene.skinned(MODEL, crate::Lod::Lod0, rig, &Default::default());
            }
            shared_texture_tests::draw_with_palettes(
                &gpu,
                renderer,
                &scene,
                [64; 2],
                &poses,
                &Assets::default(),
            )
        };
        crowd(&mut r, 1)?;
        crowd(&mut r, 1)?;
        r.destroy_replaced();
        let old = storage(&r).1;
        crowd(&mut r, 4)?;
        let grown = storage(&r).1;
        assert!(grown != old);
        let queued = r.replaced.as_ref().unwrap();
        assert!(queued.contains(&old));
        assert!(!queued.contains(&grown));
        r.destroy_replaced();
        assert!(r.replaced.as_ref().unwrap().is_empty());
        crowd(&mut r, 4)?;
        assert!(storage(&r).1 == grown);
        Ok(())
    }

    #[test]
    fn poses_grow_in_powers_of_two() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        let pipeline = Pipelines::default().vectors(PipelineCtx::new(&device, &gpu.collector));
        let mut slot = None;
        let mut poses = |joints: usize| {
            let mut joints = vec![Mat4::IDENTITY; joints];
            let matrices = [Transform::zeroed()];
            let (inputs, _) =
                MotionInputs::write(&mut slot, &gpu, &pipeline, &matrices, &mut joints);
            queue.submit([]);
            (
                inputs.poses.clone(),
                [inputs.poses.width(), inputs.poses.height()],
            )
        };
        assert_eq!(poses(0).1, [4, 1]);
        let (small, size) = poses(3);
        assert_eq!(size, [16, 1]);
        assert!(poses(4).0 == small);
        let (large, size) = poses(700);
        assert_eq!(size, [1024, 4]);
        assert!(poses(1024).0 == large);
        assert!(poses(5).0 == large);
        Ok(())
    }
}
