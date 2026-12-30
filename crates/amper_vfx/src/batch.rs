//! Quad resources, visibility checks and transparent draw submission.
use amper_client_core::{Error, IdMap};
use amper_render::pipeline_stats::{FramePass, FrameUploads};
use amper_render::{
    FrameGpu, GpuCx, PassContributor, PassId, Preset, SceneGpu, TransparentDraw, wgpu::*,
};
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec2, Vec3, Vec4};
use std::ops::Range;

use crate::BASE_QUEUE;

/// Number of game-defined vec4 rows available as `frame.game` in quad shaders.
pub const QUAD_FRAME_ROWS: usize = 16;
pub(crate) type FrameData = [[f32; 4]; QUAD_FRAME_ROWS];

const QUAD_ABI: &str = include_str!("batch.wgsl");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
/// Handle to a registered quad image, with the default selecting opaque white.
pub struct TextureId(u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
/// Handle to a registered quad program, with the default selecting built-in shading.
pub struct ShaderId(u32);

/// Timing and random seed available to the quad shader.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QuadTiming {
    /// Elapsed animation time in seconds.
    pub age: f32,
    /// Normalized position in the layer lifetime from zero to one.
    pub progress: f32,
    /// Random key for repeatable shader variation.
    pub seed: u32,
}

/// A CPU-placed quad. `right` and `up` are orthogonal half-extents in world metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quad {
    /// Center of the quad in world metres.
    pub origin: Vec3,
    /// World vector from the center to the right edge midpoint, in metres.
    pub right: Vec3,
    /// World vector from the center to the upper edge midpoint, in metres.
    pub up: Vec3,
    /// RGBA multiplier for the surface, with zero alpha suppressing submission.
    pub tint: [f32; 4],
    /// Normalized texture corners in minimum u, minimum v, maximum u, maximum v order.
    pub uv_rect: [f32; 4],
    /// Shader shape code followed by shape-specific parameters.
    pub shape: [f32; 4],
    /// Four shader-specific parameters, including fill progress for indicators.
    pub data: [f32; 4],
    /// Animation clock and random input supplied to the shader.
    pub timing: QuadTiming,
    /// Registered image to sample, white by default.
    pub texture: TextureId,
    /// Program registered for shading the quad, defaulting to the built-in shader.
    pub shader: ShaderId,
    /// Render ordering group within the transparent pass.
    pub queue: i32,
    /// Vertical half-extent in metres for projected geometry. Zero uses an ordinary quad.
    pub projection_height: f32,
    /// Allows an additive quad to batch across depth in its queue.
    pub additive: bool,
}

impl Default for Quad {
    fn default() -> Self {
        Self {
            origin: Vec3::ZERO,
            right: Vec3::X * 0.5,
            up: Vec3::Y * 0.5,
            tint: [1.0; 4],
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            shape: [1.0, 0.0, 0.0, 1.0],
            data: [0.0; 4],
            timing: QuadTiming::default(),
            texture: TextureId::default(),
            shader: ShaderId::default(),
            queue: BASE_QUEUE,
            projection_height: 0.0,
            additive: true,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct View {
    pub(super) vp: Mat4,
    depth_axis: Vec4,
    pub right: Vec3,
    pub up: Vec3,
}

impl View {
    /// Derives billboard axes from the view matrix or falls back to the view-projection basis.
    pub fn new(vp: Mat4, view: Option<Mat4>) -> Self {
        amper_client_core::heap_scope!(Vfx);
        let basis = view.unwrap_or(vp).transpose();
        let right = basis.x_axis.truncate().normalize_or(Vec3::X);
        let up = basis.y_axis.truncate().normalize_or(Vec3::Y);
        Self {
            vp,
            right,
            up,
            depth_axis: TransparentDraw::depth_axis(vp, view),
        }
    }

    pub(super) fn depth(self, point: Vec3) -> f32 {
        self.depth_axis.dot(point.extend(1.))
    }

    /// Unit cross product of billboard right and up, falling back to positive Z.
    pub fn normal(self) -> Vec3 {
        self.right.cross(self.up).normalize_or(Vec3::Z)
    }

    fn bounds(self, q: Quad) -> Option<[f32; 4]> {
        let mut min = Vec2::splat(1.0);
        let mut max = Vec2::splat(-1.0);
        for y in [-1.0, 1.0] {
            for uv in [
                q.right + q.up,
                q.right - q.up,
                -q.right + q.up,
                -q.right - q.up,
            ] {
                let clip =
                    self.vp * (q.origin + uv + Vec3::Y * (y * q.projection_height)).extend(1.0);
                if clip.w <= f32::EPSILON {
                    return Some([-1.0, -1.0, 1.0, 1.0]);
                }
                let xy = clip.truncate().truncate() / clip.w;
                min = min.min(xy);
                max = max.max(xy);
            }
        }
        min = min.max(Vec2::splat(-1.0));
        max = max.min(Vec2::splat(1.0));
        (min.x < max.x && min.y < max.y).then_some([min.x, min.y, max.x, max.y])
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    vp: Mat4,
    inverse_vp: Mat4,
    screen: [f32; 4],
    game: FrameData,
    particles: ParticleUniform,
}

#[derive(Default, Clone, Copy, Debug)]
/// Lighting and depth interaction for particle billboards simulated on the CPU.
pub struct ParticleSettings {
    /// Apply scene lighting to particle sprites.
    pub lit: bool,
    /// Bend the billboard normal over a hemisphere.
    pub sprite_normal: bool,
    /// Intersection fade distance in metres. Zero disables fading.
    pub soft_distance: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ParticleUniform {
    params: [f32; 4],
    sun: [f32; 4],
    color: [f32; 4],
    positions: [[f32; 4]; 32],
    colors: [[f32; 4]; 32],
    cones: [[f32; 4]; 32],
}

impl ParticleSettings {
    fn fade_rate(self) -> f32 {
        if self.soft_distance > 0. {
            self.soft_distance.clamp(0.001, 100.).recip()
        } else {
            0.
        }
    }

    fn uniform(self, scene: &SceneGpu<'_>) -> ParticleUniform {
        let mut u = ParticleUniform::zeroed();
        u.params = [
            f32::from(self.lit),
            f32::from(self.sprite_normal),
            self.fade_rate(),
            0.,
        ];
        if self.lit {
            u.sun = scene
                .sun
                .direction
                .normalize_or(Vec3::Y)
                .extend(0.)
                .to_array();
            u.color = scene.sun.color.extend(0.).to_array();
            for (i, p) in scene
                .points
                .iter()
                .take(scene.preset.point_light_budget())
                .enumerate()
            {
                u.positions[i] = p.position.extend(p.radius).to_array();
                let (cone, width) = scene.cones.get(i).copied().unwrap_or_default();
                u.cones[i] = cone;
                u.colors[i] = (Vec3::from_array(p.color) * p.intensity)
                    .extend(width)
                    .to_array();
                u.params[3] += 1.;
            }
        }
        u
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    origin: [f32; 4],
    right: [f32; 4],
    up: [f32; 4],
    tint: [f32; 4],
    uv_rect: [f32; 4],
    shape: [f32; 4],
    data: [f32; 4],
    bounds: [f32; 4],
    timing: [u32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    shader: ShaderId,
    projected: bool,
    texture: TextureId,
}

struct Work {
    key: Key,
    queue: i32,
    depth: f32,
    additive: bool,
    vertices: Range<u32>,
}

impl Work {
    fn draw_order(&self, other: &Self) -> std::cmp::Ordering {
        self.queue
            .cmp(&other.queue)
            .then_with(|| other.depth.total_cmp(&self.depth))
            .then(self.additive.cmp(&other.additive))
            .then_with(|| {
                if self.additive && other.additive {
                    self.key.cmp(&other.key)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then(self.vertices.start.cmp(&other.vertices.start))
    }

    fn source(&self) -> Range<usize> {
        self.vertices.start as usize..self.vertices.end as usize
    }

    fn append(
        &self,
        unsorted: &[Vertex],
        vertices: &mut Vec<Vertex>,
        draws: &mut Vec<TransparentDraw>,
        ranges: &mut Vec<(Key, Range<u32>)>,
    ) {
        let start = vertices.len() as u32;
        vertices.extend_from_slice(&unsorted[self.source()]);
        let end = vertices.len() as u32;
        if let Some((key, range)) = ranges.last_mut()
            && *key == self.key
            && draws
                .last()
                .is_some_and(|draw| draw.queue == self.queue && draw.depth == self.depth)
        {
            range.end = end;
        } else {
            draws.push(TransparentDraw {
                queue: self.queue,
                depth: self.depth,
            });
            ranges.push((self.key, start..end));
        }
    }
}

struct Texture {
    size: [u32; 2],
    rgba: Vec<u8>,
    group: Option<BindGroup>,
    /// The graphics device cannot hold an image this large.
    refused: bool,
}

struct Shader {
    source: std::borrow::Cow<'static, str>,
    fragment: &'static str,
    coverage: &'static str,
    /// Whether it may read the scene depth where the built-in shader would not.
    reads_depth: bool,
    pipelines: Option<[RenderPipeline; 2]>,
    mask_pipelines: Option<[RenderPipeline; 2]>,
}

struct Resources {
    device: Device,
    token: Option<amper_render::DeviceToken>,
    preset: Preset,
    samples: u32,
    depth_format: TextureFormat,
    vfx_capture_depth: Option<TextureFormat>,
    uniform: Buffer,
    vertices: Buffer,
    frame_layout: BindGroupLayout,
    image_layout: BindGroupLayout,
    pipeline_layout: PipelineLayout,
    sampler: Sampler,
    /// The scene depth quads sample, and the frame inputs bound with it. None while no quad
    /// has drawn with the current depth, so that nothing holds on to an old one.
    frame: Option<(TextureView, BindGroup)>,
}

pub(crate) struct Batch {
    pub particles: ParticleSettings,
    textures: IdMap<String, Texture>,
    shaders: IdMap<String, Shader>,
    jobs: Vec<Work>,
    unsorted: Vec<Vertex>,
    vertices: Vec<Vertex>,
    draws: Vec<TransparentDraw>,
    ranges: Vec<(Key, Range<u32>)>,
    resources: Option<Resources>,
    pub(crate) drops: [u64; 2],
}

impl Batch {
    pub(crate) fn cpu_bytes(&self) -> usize {
        use amper_client_core::{map_entry_bytes, vec_bytes};
        use std::borrow::Cow;

        vec_bytes(&self.jobs)
            + vec_bytes(&self.unsorted)
            + vec_bytes(&self.vertices)
            + vec_bytes(&self.draws)
            + vec_bytes(&self.ranges)
            + map_entry_bytes(&self.textures)
            + self
                .textures
                .iter()
                .map(|(name, texture)| name.capacity() + texture.rgba.capacity())
                .sum::<usize>()
            + map_entry_bytes(&self.shaders)
            + self
                .shaders
                .iter()
                .map(|(name, shader)| {
                    name.capacity()
                        + match &shader.source {
                            Cow::Owned(source) => source.capacity(),
                            Cow::Borrowed(_) => 0,
                        }
                })
                .sum::<usize>()
    }

    /// Creates a batch with a quad budget and built-in shader and white texture.
    pub fn new(capacity: usize) -> Self {
        Self {
            textures: IdMap::from([(
                String::new(),
                Texture {
                    size: [1, 1],
                    rgba: vec![255; 4],
                    group: None,
                    refused: false,
                },
            )]),
            shaders: IdMap::from([(
                String::new(),
                Shader {
                    source: QUAD_ABI.into(),
                    fragment: "builtin_fragment",
                    coverage: "builtin_coverage",
                    reads_depth: false,
                    pipelines: None,
                    mask_pipelines: None,
                },
            )]),
            jobs: Vec::with_capacity(capacity),
            unsorted: Vec::with_capacity(capacity),
            vertices: Vec::with_capacity(capacity),
            draws: Vec::with_capacity(capacity),
            ranges: Vec::with_capacity(capacity),
            resources: None,
            drops: [0; 2],
            particles: ParticleSettings::default(),
        }
    }

    /// Registers or replaces a tightly packed RGBA8 image by name.
    ///
    /// # Errors
    /// Rejects empty names, zero dimensions and byte counts inconsistent with the pixel
    /// dimensions.
    pub fn register_texture(
        &mut self,
        name: &str,
        size: [u32; 2],
        rgba: Vec<u8>,
    ) -> Result<TextureId, Error> {
        amper_client_core::heap_scope!(Vfx);
        let bytes = (size[0] as usize)
            .checked_mul(size[1] as usize)
            .and_then(|n| n.checked_mul(4));
        if name.is_empty() || size.contains(&0) || bytes != Some(rgba.len()) {
            return Err("invalid VFX texture name, size or RGBA bytes".into());
        }
        let (id, _) = self.textures.insert_full(
            name.into(),
            Texture {
                size,
                rgba,
                group: None,
                refused: false,
            },
        );
        Ok(TextureId(id as u32))
    }

    /// How many quad shaders a warm-up draws, the built-in one included.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn shader_count(&self) -> usize {
        self.shaders.len()
    }

    /// Registers or replaces WGSL providing the quad fragment function `shade`.
    ///
    /// # Errors
    /// Rejects the reserved empty name, invalid shader code or extra bindings.
    pub fn register_shader(&mut self, name: &str, wgsl: &str) -> Result<ShaderId, Error> {
        amper_client_core::heap_scope!(Vfx);
        if name.is_empty() {
            return Err("empty name reserved for built-in quad shader".into());
        }
        let source = format!(
            "{QUAD_ABI}\n{wgsl}\n@fragment fn game_fragment(v: Fragment) -> @location(0) vec4<f32> {{ return shade(v); }}
@fragment fn game_coverage(v: Fragment) -> @location(0) vec4<f32> {{ return coverage_mask(shade(v)); }}"
        );
        let module = crate::validate_wgsl(name, &source)?;
        if module
            .global_variables
            .iter()
            .filter(|(_, var)| var.binding.is_some())
            .count()
            != 4
        {
            return Err(format!("VFX shader {name} declares bindings outside the quad ABI").into());
        }
        let (id, _) = self.shaders.insert_full(
            name.into(),
            Shader {
                source: source.into(),
                fragment: "game_fragment",
                coverage: "game_coverage",
                // The functions of the quad ABI read it by the quad's own fields. A shader that
                // names these could change them.
                reads_depth: ["scene_depth", "origin", "particle"]
                    .iter()
                    .any(|name| wgsl.contains(name)),
                pipelines: None,
                mask_pipelines: None,
            },
        );
        Ok(ShaderId(id as u32))
    }

    /// Looks up an image handle and pixel dimensions, or `None` for an unknown name.
    pub fn texture(&self, name: &str) -> Option<(TextureId, [u32; 2])> {
        let (id, _, tex) = self.textures.get_full(name)?;
        Some((TextureId(id as u32), tex.size))
    }

    /// Looks up a program by name, with the empty name selecting the built-in shader.
    pub fn shader(&self, name: &str) -> Option<ShaderId> {
        self.shaders.get_index_of(name).map(|i| ShaderId(i as u32))
    }

    /// Queues a quad for the view, ignoring invalid geometry, invisible tint or unknown
    /// resources.
    pub fn push(&mut self, q: Quad, view: &View) {
        self.push_geometry(q, view, q.origin, None, false);
    }

    /// Marks a particle for lighting and depth fade, sorting the layer at `sorted_at`.
    pub fn push_particle(&mut self, q: Quad, view: &View, sorted_at: Vec3) {
        self.push_geometry(q, view, sorted_at, None, true);
    }
    /// Two triangles through both socket pairs. The cross term accounts for rotation.
    pub fn ribbon(&mut self, mut q: Quad, view: &View, [a, b, c, d]: [Vec3; 4]) {
        q.origin = (a + b + c + d) * 0.25;
        q.right = (c + d - a - b) * 0.25;
        q.up = (b + d - a - c) * 0.25;
        let twist = (d - c - b + a) * 0.25;
        if twist.is_finite() {
            self.push_geometry(q, view, q.origin, Some(twist), false);
        }
    }
    fn push_geometry(
        &mut self,
        q: Quad,
        view: &View,
        sorted_at: Vec3,
        twist: Option<Vec3>,
        particle: bool,
    ) {
        if !q.origin.is_finite()
            || !q.right.is_finite()
            || !q.up.is_finite()
            || !Vec4::from_array(q.tint).is_finite()
            || q.tint[3] <= 0.0
            || q.right.length_squared() <= f32::EPSILON
            || q.up.length_squared() <= f32::EPSILON
            || q.texture.0 as usize >= self.textures.len()
            || q.shader.0 as usize >= self.shaders.len()
        {
            return;
        }
        let projected = q.projection_height > 0.0;
        let bounds = if let Some(t) = twist {
            t.extend(1.).to_array()
        } else if projected {
            let Some(bounds) = view.bounds(q) else { return };
            bounds
        } else {
            [0.0; 4]
        };
        if self.unsorted.len() == self.unsorted.capacity() {
            self.drops[usize::from(q.queue >= super::OVERLAY_QUEUE)] += 1;
            return;
        }
        let key = Key {
            shader: q.shader,
            texture: q.texture,
            projected,
        };
        // Additive quads group by resource at zero depth. Only alpha uses the layer depth.
        let depth = if q.additive {
            0.0
        } else {
            view.depth(sorted_at)
        };
        let vertex = self.unsorted.len() as u32;
        // Submission order breaks ties, so no other job can sort inside a contiguous run.
        // Match signed zeros as total_cmp does, and keep NaNs in separate draws as before.
        if let Some(last) = self.jobs.last_mut()
            && last.vertices.end == vertex
            && last.queue == q.queue
            && last.additive == q.additive
            && last.key == key
            && !depth.is_nan()
            && last.depth.to_bits() == depth.to_bits()
        {
            last.vertices.end += 1;
        } else {
            self.jobs.push(Work {
                key,
                queue: q.queue,
                depth,
                additive: q.additive,
                vertices: vertex..vertex + 1,
            });
        }
        self.unsorted.push(Vertex {
            origin: q.origin.extend(q.projection_height).to_array(),
            right: q.right.extend(f32::from(particle)).to_array(),
            up: q.up.extend(0.0).to_array(),
            tint: q.tint,
            uv_rect: q.uv_rect,
            shape: q.shape,
            data: q.data,
            bounds,
            timing: [
                q.timing.age.to_bits(),
                q.timing.progress.to_bits(),
                q.timing.seed,
                0,
            ],
        });
    }

    /// Whether the prepared draw list is empty, even if new jobs await upload.
    pub fn is_empty(&self) -> bool {
        self.draws.is_empty()
    }

    /// Whether a prepared draw reads the scene depth.
    pub fn reads_scene_depth(&self) -> bool {
        let soft = self.particles.fade_rate() > 0.0;
        self.ranges
            .iter()
            .any(|(key, _)| key.projected || self.shaders[key.shader.0 as usize].reads_depth)
            || (soft && self.vertices.iter().any(|vertex| vertex.right[3] != 0.0))
    }

    /// Each placed quad's origin and tint, and whether it adds its light.
    #[cfg(test)]
    pub(crate) fn placed(&self) -> impl Iterator<Item = (Vec3, [f32; 4], bool)> + '_ {
        self.jobs.iter().flat_map(move |job| {
            self.unsorted[job.source()].iter().map(move |vertex| {
                let [x, y, z, _] = vertex.origin;
                (Vec3::new(x, y, z), vertex.tint, job.additive)
            })
        })
    }

    /// Discards pending jobs and prepared draws while keeping registered assets.
    pub fn clear(&mut self) {
        self.jobs.clear();
        self.unsorted.clear();
        self.vertices.clear();
        self.draws.clear();
        self.ranges.clear();
    }

    /// Prepares draw ranges and transfers quad and frame inputs to the GPU, reporting separate
    /// byte counts for frame uniforms and quad instances.
    pub fn upload(
        &mut self,
        gpu: &GpuCx<'_>,
        scene: &SceneGpu<'_>,
        view: &View,
        game: FrameData,
    ) -> FrameUploads {
        if self.jobs.is_empty() {
            return FrameUploads::default();
        }
        self.release_depth(Some(scene.scene_depth));
        self.ensure_resources(gpu, scene);
        let device = gpu.device;
        let resources = self.resources.as_mut().expect("batch allocated");
        self.jobs.sort_unstable_by(Work::draw_order);
        for job in &self.jobs {
            let index = job.key.texture.0 as usize;
            let (name, texture) = self.textures.get_index_mut(index).expect("known texture");
            if !resources.prepare(gpu, name, texture) {
                continue;
            }
            let shader = &mut self.shaders[job.key.shader.0 as usize];
            if shader.pipelines.is_none() {
                shader.pipelines =
                    Some(resources.pipelines(device, shader, None, &gpu.collector, gpu.cache));
            }
            if let Some(depth) = resources.vfx_capture_depth
                && shader.mask_pipelines.is_none()
            {
                shader.mask_pipelines = Some(resources.pipelines(
                    device,
                    shader,
                    Some(depth),
                    &gpu.collector,
                    gpu.cache,
                ));
            }
            job.append(
                &self.unsorted,
                &mut self.vertices,
                &mut self.draws,
                &mut self.ranges,
            );
        }
        self.write_buffers(gpu, scene, view, game)
    }

    fn ensure_resources(&mut self, gpu: &GpuCx<'_>, scene: &SceneGpu<'_>) {
        let device = gpu.device;
        let new_device = self
            .resources
            .as_ref()
            .is_none_or(|r| !gpu.is_same_device(&r.device, r.token.as_ref()));
        if new_device {
            self.resources = Some(Resources::new(gpu, scene, self.vertices.capacity()));
            for texture in self.textures.values_mut() {
                texture.group = None;
                texture.refused = false;
            }
        }
        let resources = self.resources.as_mut().expect("batch allocated");
        // The layouts and image bindings are independent of the render formats.
        if new_device
            || (resources.preset, resources.samples) != (scene.preset, scene.samples)
            || resources.depth_format != scene.depth_format
            || resources.vfx_capture_depth != scene.vfx_capture_depth
        {
            resources.preset = scene.preset;
            resources.samples = scene.samples;
            resources.depth_format = scene.depth_format;
            resources.vfx_capture_depth = scene.vfx_capture_depth;
            for shader in self.shaders.values_mut() {
                shader.pipelines = None;
                shader.mask_pipelines = None;
            }
        }
        if resources.frame.is_none() {
            let group = frame_group(
                device,
                &resources.frame_layout,
                &resources.uniform,
                scene.scene_depth,
            );
            resources.frame = Some((scene.scene_depth.clone(), group));
        }
    }

    /// Lets go of the scene depth unless it is `current`. The renderer replaces it when the
    /// view changes size, and the next quad binds the new one.
    pub(crate) fn release_depth(&mut self, current: Option<&TextureView>) {
        if let Some(resources) = &mut self.resources {
            resources
                .frame
                .take_if(|(depth, _)| Some(&*depth) != current);
        }
    }

    fn write_buffers(
        &self,
        gpu: &GpuCx<'_>,
        scene: &SceneGpu<'_>,
        view: &View,
        game: FrameData,
    ) -> FrameUploads {
        let resources = self.resources.as_ref().expect("batch allocated");
        amper_client_core::heap_scope!(
            Wgpu,
            gpu.queue.write_buffer(
                &resources.uniform,
                0,
                bytemuck::bytes_of(&Uniforms {
                    vp: view.vp,
                    inverse_vp: view.vp.inverse(),
                    screen: [
                        scene.size[0] as f32,
                        scene.size[1] as f32,
                        f32::from(
                            scene.scene_depth.texture().format() == TextureFormat::Rgba8Unorm,
                        ),
                        0.0,
                    ],
                    game,
                    particles: self.particles.uniform(scene),
                }),
            )
        );
        amper_client_core::heap_scope!(
            Wgpu,
            gpu.queue
                .write_buffer(&resources.vertices, 0, bytemuck::cast_slice(&self.vertices))
        );
        FrameUploads {
            uniform_bytes: size_of::<Uniforms>(),
            instance_bytes: size_of_val(self.vertices.as_slice()),
        }
    }

    /// Transparent draw descriptors prepared for the renderer by upload.
    pub fn draws(&self) -> &[TransparentDraw] {
        &self.draws
    }

    /// Issues one uploaded draw, selecting the coverage pipeline when requested.
    ///
    /// # Panics
    /// Panics for an invalid draw index or missing uploaded resources.
    pub fn draw(&self, index: usize, pass: &mut FramePass<'_, '_>, coverage: bool) {
        let (key, instances) = &self.ranges[index];
        let r = self.resources.as_ref().expect("uploaded quads");
        let shader = &self.shaders[key.shader.0 as usize];
        let texture = &self.textures[key.texture.0 as usize];
        let pipelines = if coverage {
            &shader.mask_pipelines
        } else {
            &shader.pipelines
        };
        pass.set_pipeline(
            &pipelines.as_ref().expect("uploaded shader")[usize::from(key.projected)],
        );
        let (_, frame) = r.frame.as_ref().expect("bound frame inputs");
        pass.set_bind_group(0, frame, &[]);
        pass.set_bind_group(1, texture.group.as_ref().expect("uploaded image"), &[]);
        // Slice the instance vertex stream so WebGL2 never needs base-instance.
        let stride = size_of::<Vertex>() as u64;
        pass.set_vertex_buffer(
            0,
            r.vertices
                .slice(u64::from(instances.start) * stride..u64::from(instances.end) * stride),
        );
        pass.draw(0..6, 0..instances.len() as u32);
    }
}

/// Compiles each quad shader's colour pipelines during loading. The capture mask pipelines
/// are left to their first use: only offline capture tools draw them, and warming them here
/// would add their compile time to every player's startup.
pub(crate) struct Warmup<'a>(pub &'a mut Batch, pub Option<&'a mut crate::gpu::Emitters>);

impl PassContributor for Warmup<'_> {
    fn prepare(&mut self, _: &GpuCx<'_>, _: &FrameGpu<'_>) {}

    fn prepare_scene(&mut self, gpu: &GpuCx<'_>, frame: &FrameGpu<'_>, scene: &SceneGpu<'_>) {
        if let Some(particles) = &mut self.1 {
            particles.ensure_resources(gpu, scene);
        }
        let batch = &mut self.0;
        batch.clear();
        batch.release_depth(Some(scene.scene_depth));
        batch.ensure_resources(gpu, scene);
        let view = View::new(frame.view_projection, scene.view);
        batch.push(Quad::default(), &view);
        batch.vertices.extend_from_slice(&batch.unsorted);
        let resources = batch.resources.as_ref().expect("batch allocated");
        for (name, texture) in batch.textures.iter_mut() {
            resources.prepare(gpu, name, texture);
        }
        let pipelines = |shader: &Shader| {
            resources.pipelines(gpu.device, shader, None, &gpu.collector, gpu.cache)
        };
        // D3D12 compiles each shader inside its first pipeline, so its shaders build side by side.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let missing: Vec<&mut Shader> = batch
                .shaders
                .values_mut()
                .filter(|shader| shader.pipelines.is_none())
                .collect();
            let built = amper_render::pipeline_stats::build_on_threads(
                amper_render::pipeline_stats::pipeline_threads(gpu.device),
                missing.len(),
                |index| {
                    amper_client_core::heap_scope!(Vfx);
                    pipelines(&*missing[index])
                },
            );
            for (shader, built) in missing.into_iter().zip(built) {
                shader.pipelines = Some(built);
            }
        }
        let depth = 0.0;
        let queue = BASE_QUEUE;
        for (i, shader) in batch.shaders.values_mut().enumerate() {
            if shader.pipelines.is_none() {
                shader.pipelines = Some(pipelines(shader));
            }
            for projected in [false, true] {
                batch.draws.push(TransparentDraw { queue, depth });
                batch.ranges.push((
                    Key {
                        shader: ShaderId(i as u32),
                        projected,
                        texture: TextureId::default(),
                    },
                    0..1,
                ));
            }
        }
        batch.write_buffers(gpu, scene, &view, FrameData::default());
    }

    fn draw<'p>(&'p self, _: PassId, _: &mut RenderPass<'p>) {}

    fn transparent_draws(&self) -> &[TransparentDraw] {
        self.0.draws()
    }

    fn draw_transparent<'p>(&'p self, index: usize, pass: &mut RenderPass<'p>) {
        self.draw_transparent_counted(index, &mut FramePass::untracked(pass));
    }

    fn draw_transparent_counted<'p>(&'p self, index: usize, pass: &mut FramePass<'_, 'p>) {
        self.0.draw(index, pass, false);
    }
}

impl Resources {
    fn new(gpu: &GpuCx<'_>, scene: &SceneGpu<'_>, capacity: usize) -> Self {
        let device = gpu.device;
        let buffer = |label, size, usage| {
            amper_client_core::heap_scope!(
                Wgpu,
                device.create_buffer(&BufferDescriptor {
                    label: Some(label),
                    size,
                    usage: usage | BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            )
        };
        let uniform = buffer(
            "vfx frame",
            size_of::<Uniforms>() as u64,
            BufferUsages::UNIFORM,
        );
        let vertices = buffer(
            "vfx quads",
            (capacity * size_of::<Vertex>()) as u64,
            BufferUsages::VERTEX,
        );
        let entry = |binding, visibility, ty| BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let texture = |filterable| BindingType::Texture {
            sample_type: TextureSampleType::Float { filterable },
            view_dimension: TextureViewDimension::D2,
            multisampled: false,
        };
        let frame_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("vfx frame layout"),
            entries: &[
                entry(
                    0,
                    ShaderStages::VERTEX_FRAGMENT,
                    BindingType::Buffer {
                        ty: BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                entry(1, ShaderStages::FRAGMENT, texture(false)),
            ],
        });
        let image_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("vfx image layout"),
            entries: &[
                entry(0, ShaderStages::FRAGMENT, texture(true)),
                entry(
                    1,
                    ShaderStages::FRAGMENT,
                    BindingType::Sampler(SamplerBindingType::Filtering),
                ),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("vfx pipeline layout"),
            bind_group_layouts: &[Some(&frame_layout), Some(&image_layout)],
            immediate_size: 0,
        });
        Self {
            device: device.clone(),
            token: gpu.token.cloned(),
            preset: scene.preset,
            samples: scene.samples,
            depth_format: scene.depth_format,
            vfx_capture_depth: scene.vfx_capture_depth,
            uniform: uniform.clone(),
            vertices,
            frame: None,
            frame_layout,
            image_layout,
            pipeline_layout,
            sampler: device.create_sampler(&SamplerDescriptor {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                ..Default::default()
            }),
        }
    }

    /// Uploads the image at its first use. False if the device cannot hold it: quads with it
    /// stay out of the picture, and the log names it once.
    fn prepare(&self, gpu: &GpuCx<'_>, name: &str, texture: &mut Texture) -> bool {
        if texture.group.is_none() && !texture.refused {
            let limit = gpu.device.limits().max_texture_dimension_2d;
            let [width, height] = texture.size;
            if width.max(height) > limit {
                texture.refused = true;
                log::warn!(
                    "VFX texture {name:?} is {width}x{height} and this device allows {limit}. \
                     Effects with it are not drawn."
                );
            } else {
                texture.group = Some(self.texture(gpu, texture));
            }
        }
        !texture.refused
    }

    fn texture(&self, gpu: &GpuCx<'_>, texture: &Texture) -> BindGroup {
        use amper_render::wgpu::util::DeviceExt;
        let image = gpu.device.create_texture_with_data(
            gpu.queue,
            &TextureDescriptor {
                label: Some("vfx image"),
                size: Extent3d {
                    width: texture.size[0],
                    height: texture.size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8UnormSrgb,
                usage: TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            util::TextureDataOrder::LayerMajor,
            &texture.rgba,
        );
        gpu.device.create_bind_group(&BindGroupDescriptor {
            label: Some("vfx image"),
            layout: &self.image_layout,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(&image.create_view(&Default::default())),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    fn pipelines(
        &self,
        device: &Device,
        program: &Shader,
        coverage_depth: Option<TextureFormat>,
        collector: &amper_render::pipeline_stats::PipelineCollector,
        cache: Option<&PipelineCache>,
    ) -> [RenderPipeline; 2] {
        let coverage = coverage_depth.is_some();
        let shader = collector.create_shader_module(
            device,
            ShaderModuleDescriptor {
                label: Some("VFX quad"),
                source: ShaderSource::Wgsl(std::borrow::Cow::Borrowed(&program.source)),
            },
        );
        [false, true].map(|projected| collector.create_render_pipeline(
            device,
            amper_render::pipeline_stats::PipelineOrigin::Vfx,
            &RenderPipelineDescriptor {
            label: Some("VFX quad"), layout: Some(&self.pipeline_layout),
            vertex: VertexState {
                module: &shader, entry_point: Some("vertex"), compilation_options: Default::default(),
                buffers: &[Some(VertexBufferLayout {
                    array_stride: size_of::<Vertex>() as u64, step_mode: VertexStepMode::Instance,
                    attributes: &vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4,
                        4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 8 => Uint32x4],
                })],
            },
            primitive: PrimitiveState::default(),
            depth_stencil: Some(DepthStencilState {
                format: coverage_depth.unwrap_or(self.depth_format),
                depth_write_enabled: Some(false),
                depth_compare: Some(if projected { CompareFunction::Always } else { CompareFunction::LessEqual }),
                stencil: StencilState::default(), bias: DepthBiasState::default(),
            }),
            multisample: MultisampleState { count: if coverage { 1 } else { self.samples }, ..Default::default() },
            fragment: Some(FragmentState {
                module: &shader, entry_point: Some(if coverage { program.coverage } else { program.fragment }), compilation_options: Default::default(),
                targets: &[Some(ColorTargetState {
                    format: if coverage { TextureFormat::Rgba8Unorm } else { self.preset.color_format() },
                    blend: (!coverage).then_some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: if coverage { ColorWrites::GREEN } else { ColorWrites::ALL },
                })],
            }),
            multiview_mask: None, cache,
            },
        ))
    }
}

fn frame_group(
    device: &Device,
    layout: &BindGroupLayout,
    uniform: &Buffer,
    scene: &TextureView,
) -> BindGroup {
    device.create_bind_group(&BindGroupDescriptor {
        label: Some("vfx frame"),
        layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: BindingResource::TextureView(scene),
            },
        ],
    })
}

#[cfg(feature = "dev")]
impl Batch {
    /// Count accepted particle vertices and enclose every billboard in world space.
    pub(super) fn preview_stats(&self) -> (usize, Option<(Vec3, Vec3)>) {
        let mut count = 0;
        let mut low = Vec3::splat(f32::INFINITY);
        let mut high = -low;
        for v in &self.unsorted {
            count += usize::from(v.right[3] != 0.);
            let center = Vec4::from_array(v.origin).truncate();
            let extent = Vec4::from_array(v.right).truncate().abs()
                + Vec4::from_array(v.up).truncate().abs();
            low = low.min(center - extent);
            high = high.max(center + extent);
        }
        (count, (!self.unsorted.is_empty()).then_some((low, high)))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    #[test]
    fn soft_particle_depth_fade() {
        let rate = |soft_distance| {
            super::ParticleSettings {
                soft_distance,
                ..Default::default()
            }
            .fade_rate()
        };
        assert_eq!(rate(f32::NAN), 0.);
        assert_eq!(rate(-1.), 0.);
        assert_eq!(rate(0.), 0.);
        let fade = |gap: f32| (gap * rate(0.4)).clamp(0., 1.);
        assert_eq!(
            [fade(-0.2), fade(0.), fade(0.2), fade(1.)],
            [0., 0., 0.5, 1.]
        );
    }

    use super::*;
    use crate::Vfx;
    use amper_assets::Assets;
    use amper_client_core::PaletteArena;
    use amper_render::{RenderSetup, Renderer, Scene, SceneOverlays};

    /// A machine without the GPU feature a test needs skips it. CI has lavapipe, so a skip there means a broken
    /// image, and the test fails instead.
    fn skip(reason: &str) {
        let ci = std::env::var("CI").is_ok_and(|value| {
            !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
        });
        assert!(!ci, "{reason}: CI must run this test");
        eprintln!("skipping: {reason}");
    }

    use crate::{Anchor, SpawnParams};
    use amper_client_core::{
        DataPath, HitStop, HitStopLimits, RigId, SocketId, Sockets, TimelineId, Timelines,
    };
    use glam::Affine3A;

    struct NoRigs;
    impl Sockets for NoRigs {
        fn root(&self, _: RigId) -> Option<Affine3A> {
            None
        }
        fn socket(&self, _: RigId, _: SocketId) -> Option<Affine3A> {
            None
        }
    }

    /// The quads of trail `layers` whose anchor has moved along X at 1 m/s for `halves` half
    /// seconds. `paused` stops the source clock for the last 0.4 s.
    fn trail_quads(
        layers: &str,
        rate: u64,
        halves: u64,
        paused: bool,
    ) -> Result<Vec<Vertex>, Error> {
        let mut fx = Vfx::with_capacity(1);
        let recipe = format!(
            r#"{{"recipe":"trail","anchor":"event","clock":"world","life":10,"priority":"minor",
            "layers":{layers}}}"#
        );
        fx.load_recipes(&DataPath::from_bytes("trail.json", recipe.into_bytes(), 0))?;
        let rig = RigId(1);
        let handle = fx.spawn(
            fx.recipe("trail").unwrap(),
            Anchor::Point(Vec3::ZERO),
            &SpawnParams {
                source: Some(rig),
                ..Default::default()
            },
        );
        let mut timelines = Timelines::new(1);
        assert!(timelines.set_hit_stop_limits(HitStopLimits {
            window: 1.,
            max_held: 1.,
        }));
        let dt = 1. / rate as f32;
        let last = rate * halves / 2;
        for index in 0..=last {
            let frame = crate::FrameTime {
                index,
                now: index as f64 / rate as f64,
                dt,
                real_dt: dt,
                ..Default::default()
            };
            timelines.begin(frame);
            if paused && index == last - rate * 2 / 5 {
                assert!(timelines.hold(
                    TimelineId::Rig(rig),
                    HitStop {
                        seconds: 1.,
                        scale: 0.,
                    },
                ));
            }
            fx.keep(
                handle,
                Anchor::Point(Vec3::X * (index as f32 * dt)),
                &crate::LiveParams::default(),
            );
            fx.update(frame, &timelines, &NoRigs);
            timelines.end_frame();
        }
        fx.build_quads(&View::new(Mat4::IDENTITY, None), Preset::Medium);
        Ok(fx.batch.unsorted.clone())
    }

    #[test]
    fn trail_covers_its_envelope_at_low_and_high_frame_rates() -> Result<(), Error> {
        for rate in [60, 240] {
            let quads = trail_quads(r#"[{"trail":{}}]"#, rate, 1, false)?;
            let tail = quads.first().unwrap();
            assert!((0.5 - tail.origin[0] - 0.205).abs() < 0.205 / 14.);
            assert!(tail.tint[3] < 0.09);
            let head = quads.last().unwrap();
            assert!((head.origin[0] + head.right[0] - 0.5).abs() < 1e-6);
            if rate == 60 {
                assert_eq!(quads.len(), 13);
            }
        }
        Ok(())
    }

    #[test]
    fn a_short_trail_is_the_same_beside_a_long_one() -> Result<(), Error> {
        let look = |quads: &[Vertex]| -> Vec<_> {
            quads
                .iter()
                .map(|quad| [quad.origin, quad.right, quad.up, quad.tint])
                .collect()
        };
        for rate in [60, 240] {
            let alone = trail_quads(r#"[{"trail":{}}]"#, rate, 5, false)?;
            assert!(alone.len() >= 12, "{} pieces", alone.len());
            for (long, paused) in [
                (r#"{"seconds":3}"#, false),
                (r#"{"seconds":3,"clock":"source"}"#, true),
                (r#"{"seconds":3,"time_scale":0.1}"#, false),
            ] {
                let layers = format!(r#"[{{"trail":{{}}}},{{"trail":{long}}}]"#);
                let both = trail_quads(&layers, rate, 5, paused)?;
                let (short, long) = both.split_at(alone.len());
                assert_eq!(look(short), look(&alone), "{layers} at {rate}");
                // The long trail still reaches back to where the effect started.
                let tail = long.first().unwrap();
                assert!((tail.origin[0] - tail.right[0]).abs() < 1e-6);
                let head = long.last().unwrap();
                let end = if paused { 2.1 } else { 2.5 };
                assert!((head.origin[0] + head.right[0] - end).abs() < 1.5 / rate as f32);
            }
        }
        Ok(())
    }

    #[test]
    fn orthographic_alpha_quads_use_camera_distance() {
        let mut batch = Batch::new(2);
        let camera = Mat4::from_translation(-Vec3::Z * 4.);
        let projection = glam::camera::rh::proj::directx::orthographic(-1., 1., -1., 1., 0.1, 20.);
        let view = View::new(projection * camera, Some(camera));
        for z in [2., -4.] {
            batch.push(
                Quad {
                    origin: Vec3::Z * z,
                    additive: false,
                    ..Quad::default()
                },
                &view,
            );
        }
        assert_eq!(batch.jobs.len(), 2);
        assert_eq!([batch.jobs[0].depth, batch.jobs[1].depth], [2., 8.]);
        let fallback = View::new(projection * camera, None);
        assert!(fallback.depth(-Vec3::Z * 4.) > fallback.depth(Vec3::Z * 2.));
    }

    // Submit the same scene both as runs and as the original one job per quad.
    fn compare_particle_sort(batch: &mut Batch, layers: &[(Quad, f32, usize)]) -> (usize, usize) {
        batch.clear();
        let view = View {
            // Preserve the sign of a zero z coordinate in the dot product.
            depth_axis: Vec4::new(-0., -0., 1., -0.),
            ..View::new(Mat4::IDENTITY, None)
        };
        let mut singles = Vec::new();
        for &(mut quad, z, count) in layers {
            let at = Vec3::new(0., 0., z);
            for _ in 0..count {
                let vertex = singles.len() as u32;
                quad.timing.seed = vertex;
                if count == 1 {
                    quad.origin = at;
                    batch.push(quad, &view);
                } else {
                    batch.push_particle(quad, &view, at);
                }
                singles.push(Work {
                    key: Key {
                        shader: quad.shader,
                        projected: quad.projection_height > 0.,
                        texture: quad.texture,
                    },
                    queue: quad.queue,
                    depth: view.depth(at),
                    additive: quad.additive,
                    vertices: vertex..vertex + 1,
                });
            }
        }
        assert_eq!(batch.placed().count(), singles.len());
        let depth = |job: &Work| if job.additive { 0. } else { job.depth };
        let mut old = 0;
        singles.sort_unstable_by(|a, b| {
            old += 1;
            a.queue
                .cmp(&b.queue)
                .then_with(|| depth(b).total_cmp(&depth(a)))
                .then(a.additive.cmp(&b.additive))
                .then_with(|| {
                    if a.additive && b.additive {
                        a.key.cmp(&b.key)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then(a.vertices.start.cmp(&b.vertices.start))
        });
        let mut comparisons = 0;
        batch.jobs.sort_unstable_by(|a, b| {
            comparisons += 1;
            a.draw_order(b)
        });
        for job in &batch.jobs {
            job.append(
                &batch.unsorted,
                &mut batch.vertices,
                &mut batch.draws,
                &mut batch.ranges,
            );
        }
        assert_eq!(batch.vertices.len(), singles.len());
        for (vertex, expected) in batch.vertices.iter().zip(&singles) {
            assert_eq!(vertex.timing[2], expected.vertices.start);
        }
        assert_eq!(batch.ranges.len(), batch.draws.len());
        let mut draws = batch.ranges.iter().zip(&batch.draws);
        let mut start = 0;
        for group in
            singles.chunk_by(|a, b| a.key == b.key && a.queue == b.queue && depth(a) == depth(b))
        {
            let ((key, range), draw) = draws.next().unwrap();
            let end = start + group.len() as u32;
            assert_eq!(*range, start..end);
            assert_eq!(*key, group[0].key);
            assert_eq!(draw.queue, group[0].queue);
            assert_eq!(draw.depth.to_bits(), depth(&group[0]).to_bits());
            start = end;
        }
        assert!(draws.next().is_none());
        (comparisons, old)
    }

    #[test]
    fn one_particle_layer_needs_no_sort_comparisons() {
        let mut batch = Batch::new(1600);
        for additive in [false, true] {
            let quad = Quad {
                additive,
                ..Quad::default()
            };
            let (comparisons, old) = compare_particle_sort(&mut batch, &[(quad, 4., 1600)]);
            assert_eq!(batch.jobs.len(), 1);
            assert_eq!(comparisons, 0);
            assert!(old >= 1599);
        }
    }

    #[test]
    fn particle_runs_match_individual_quads_in_mixed_queues() -> Result<(), Error> {
        let mut batch = Batch::new(1600);
        let texture = batch.register_texture("second", [1, 1], vec![255; 4])?;
        let shader = batch.register_shader(
            "second",
            "fn shade(v: Fragment) -> vec4<f32> { return atlas_sample(v, v.uv); }",
        )?;
        let alpha = Quad {
            additive: false,
            ..Quad::default()
        };
        let other = Quad { texture, ..alpha };
        let light = Quad::default();
        compare_particle_sort(
            &mut batch,
            &[
                (alpha, 1., 3),
                (other, 1., 1),
                (alpha, 1., 4),
                (light, 2., 2),
                (alpha, -0., 3),
                (alpha, 0., 2),
                (alpha, f32::NAN, 2),
                (other, 0., 1),
                (light, -5., 3),
            ],
        );
        let mut seed = 123u32;
        let mut random = |limit: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) % limit
        };
        let mut layers = Vec::new();
        for _ in 0..64 {
            layers.clear();
            for _ in 0..100 {
                let quad = Quad {
                    additive: random(2) == 0,
                    queue: random(5) as i32 - 2,
                    texture: if random(2) == 0 {
                        texture
                    } else {
                        TextureId::default()
                    },
                    shader: if random(2) == 0 {
                        shader
                    } else {
                        ShaderId::default()
                    },
                    projection_height: random(2) as f32,
                    ..Quad::default()
                };
                layers.push((quad, random(7) as f32 - 3., 1 + random(16) as usize));
            }
            let (comparisons, old) = compare_particle_sort(&mut batch, &layers);
            assert!(
                comparisons < old,
                "{comparisons} comparisons, formerly {old}"
            );
        }
        Ok(())
    }

    #[test]
    fn full_quad_stream_counts_gameplay_and_cosmetic_drops() {
        let mut batch = Batch::new(1);
        let view = View::new(Mat4::IDENTITY, None);
        let cosmetic = Quad::default();
        let gameplay = Quad {
            queue: crate::OVERLAY_QUEUE,
            ..cosmetic
        };
        batch.push(gameplay, &view);
        batch.push(gameplay, &view);
        batch.push(cosmetic, &view);
        assert_eq!(batch.drops, [1, 1]);
    }

    #[test]
    fn first_effect_frame_reuses_warmed_pipelines_and_atlas() -> Result<(), Error> {
        let instance = Instance::default();
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
        else {
            skip("no GPU adapter for the warmup test");
            return Ok(());
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
        let gpu = GpuCx::new(&device, &queue);
        let output_format = TextureFormat::Rgba8UnormSrgb;
        let mut renderer =
            Renderer::new(&gpu, output_format, Preset::Medium, &RenderSetup::default())?;
        let mut fx = Vfx::default();
        let shader = fx.register_quad_shader(
            "glow",
            "fn shade(v: Fragment) -> vec4<f32> { return atlas_sample(v, v.uv); }",
        )?;
        let texture = fx.register_texture("atlas", [2, 2], vec![255; 16])?;
        fx.warmup(&gpu, &mut renderer, output_format)?;
        assert_eq!(
            renderer.frame_stats().passes,
            0,
            "warmup is not a live frame"
        );
        let warmed = fx.batch.shaders["glow"].pipelines.clone().unwrap();
        let atlas = fx.batch.textures["atlas"].group.clone().unwrap();

        fx.frame_quads.extend([
            Quad {
                shader,
                texture,
                ..Quad::default()
            },
            Quad {
                shader,
                texture,
                projection_height: 1.0,
                ..Quad::default()
            },
        ]);
        let output = amper_client_core::heap_scope!(
            Wgpu,
            device.create_texture(&TextureDescriptor {
                label: Some("first effect frame output"),
                size: Extent3d {
                    width: 80,
                    height: 80,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: output_format,
                usage: TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
        )
        .create_view(&Default::default());
        let mut encoder = amper_client_core::heap_scope!(
            Wgpu,
            device.create_command_encoder(&CommandEncoderDescriptor::default())
        );
        renderer.encode(
            &gpu,
            &mut encoder,
            &output,
            &FrameGpu {
                time: Default::default(),
                size: [80; 2],
                scene: &Scene::default(),
                palettes: &PaletteArena::new(1, 1),
                view_projection: Mat4::IDENTITY,
                view: None,
                eye: None,
                render_scale: 1.0,
            },
            &Assets::default(),
            SceneOverlays {
                vfx: Some(&mut fx),
                ui: None,
            },
        )?;
        let submission = amper_client_core::heap_scope!(Wgpu, queue.submit([encoder.finish()]));
        device.poll(PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(60)),
        })?;
        assert_eq!(fx.batch.draws().len(), 2);
        assert_eq!(
            fx.batch.shaders["glow"].pipelines.as_ref().unwrap(),
            &warmed
        );
        assert_eq!(fx.batch.textures["atlas"].group.as_ref().unwrap(), &atlas);
        let live = renderer.frame_stats();
        assert!(live.passes > 0);
        fx.submit_warmup(&gpu, &mut renderer, output_format)?;
        let after = renderer.frame_stats();
        assert_eq!(
            (after.passes, after.draws, after.uploads.instance_bytes),
            (live.passes, live.draws, live.uploads.instance_bytes)
        );
        let mut mobile =
            Renderer::new(&gpu, output_format, Preset::Mobile, &RenderSetup::default())?;
        fx.submit_warmup(&gpu, &mut mobile, output_format)?;
        assert_eq!(fx.batch.textures["atlas"].group.as_ref().unwrap(), &atlas);
        assert_ne!(
            fx.batch.shaders["glow"].pipelines.as_ref().unwrap(),
            &warmed
        );
        // A caller that names the device draws on the same one.
        let token = amper_render::DeviceToken::new();
        let named = GpuCx::new(&device, &queue).with_token(&token);
        fx.submit_warmup(&named, &mut mobile, output_format)?;
        assert_eq!(fx.batch.textures["atlas"].group.as_ref().unwrap(), &atlas);
        Ok(())
    }

    fn scene_depth(device: &Device) -> TextureView {
        device
            .create_texture(&TextureDescriptor {
                label: None,
                size: Extent3d::default(),
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default())
    }

    /// Uploads this frame's quads for a view with the given scene depth.
    fn prepare(fx: &mut Vfx, gpu: &GpuCx<'_>, scene_depth: &TextureView) {
        fx.prepare_scene(
            gpu,
            &FrameGpu {
                time: Default::default(),
                size: [1; 2],
                scene: &Scene::default(),
                palettes: &PaletteArena::new(1, 1),
                view_projection: Mat4::IDENTITY,
                view: None,
                eye: None,
                render_scale: 1.0,
            },
            &SceneGpu {
                sun: Default::default(),
                points: &[],
                cones: &[],
                preset: Preset::Medium,
                samples: 1,
                depth_format: TextureFormat::Depth32Float,
                scene_depth,
                vfx_capture_depth: None,
                size: [1; 2],
                view: None,
            },
        );
    }

    #[test]
    fn an_old_scene_depth_goes_without_a_new_quad() -> Result<(), Error> {
        let instance = Instance::default();
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
        else {
            skip("no GPU adapter for the scene depth test");
            return Ok(());
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
        let gpu = GpuCx::new(&device, &queue);
        let mut fx = Vfx::default();
        let held = |fx: &Vfx| {
            let resources = fx.batch.resources.as_ref().unwrap();
            resources.frame.as_ref().map(|(depth, _)| depth.clone())
        };
        let first = scene_depth(&device);
        fx.frame_quads.push(Quad::default());
        prepare(&mut fx, &gpu, &first);
        assert_eq!(held(&fx), Some(first));

        fx.frame_quads.clear();
        fx.batch.clear();
        let second = scene_depth(&device);
        prepare(&mut fx, &gpu, &second);
        assert_eq!(held(&fx), None, "nothing keeps the old depth");
        fx.frame_quads.push(Quad::default());
        prepare(&mut fx, &gpu, &second);
        assert_eq!(held(&fx), Some(second));
        Ok(())
    }

    #[test]
    fn only_quads_that_look_at_the_scene_depth_ask_for_it() -> Result<(), Error> {
        let instance = Instance::default();
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
        else {
            skip("no GPU adapter for the scene depth test");
            return Ok(());
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
        let gpu = GpuCx::new(&device, &queue);
        let mut fx = Vfx::default();
        let glow = "fn shade(v: Fragment) -> vec4<f32> { return atlas_sample(v, v.uv); }";
        let glow = fx.register_quad_shader("glow", glow)?;
        let fade = "fn shade(v: Fragment) -> vec4<f32> {
            return v.tint * textureLoad(scene_depth, vec2<i32>(v.clip.xy), 0).r;
        }";
        let fade = fx.register_quad_shader("fade", fade)?;
        let depth = scene_depth(&device);
        let plain = Quad::default();
        let ground = Quad {
            projection_height: 1.0,
            ..plain
        };
        let [glow, fade] = [glow, fade].map(|shader| Quad { shader, ..plain });
        for (quad, reads) in [(plain, false), (glow, false), (fade, true), (ground, true)] {
            fx.batch.clear();
            fx.frame_quads.clear();
            fx.frame_quads.push(quad);
            prepare(&mut fx, &gpu, &depth);
            assert_eq!(fx.batch.draws().len(), 1);
            assert_eq!(fx.reads_scene_depth(), reads);
        }
        fx.frame_quads.clear();
        fx.frame_quads.push(plain);
        fx.batch.particles.soft_distance = 0.5;
        prepare(&mut fx, &gpu, &depth);
        assert!(!fx.reads_scene_depth(), "only particles fade");
        fx.batch.vertices[0].right[3] = 1.0;
        assert!(fx.reads_scene_depth());
        fx.batch.particles.soft_distance = 0.0;
        assert!(!fx.reads_scene_depth(), "nothing fades");
        Ok(())
    }

    #[test]
    fn a_texture_the_device_cannot_hold_leaves_only_its_own_quads_out() -> Result<(), Error> {
        let instance = Instance::default();
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
        else {
            skip("no GPU adapter for the texture limit test");
            return Ok(());
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
        let gpu = GpuCx::new(&device, &queue);
        let mut fx = Vfx::default();
        let width = device.limits().max_texture_dimension_2d + 1;
        let texture = fx.register_texture("wide", [width, 1], vec![255; width as usize * 4])?;
        let wide = Quad {
            texture,
            ..Quad::default()
        };
        fx.frame_quads.extend([wide, Quad::default(), wide]);
        prepare(&mut fx, &gpu, &scene_depth(&device));
        assert_eq!(fx.batch.draws().len(), 1);
        assert_eq!(fx.batch.vertices.len(), 1);
        assert!(fx.batch.textures["wide"].refused);
        Ok(())
    }

    #[test]
    fn late_vfx_pipelines_charge_the_active_collector_after_a_same_format_rebuild()
    -> Result<(), Error> {
        use amper_render::pipeline_stats::PipelineCollector;

        let instance = Instance::default();
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
        else {
            skip("no GPU adapter for the warmup test");
            return Ok(());
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
        let output_format = TextureFormat::Rgba8UnormSrgb;
        let setup = RenderSetup::default();
        let shader = "fn shade(v: Fragment) -> vec4<f32> { return atlas_sample(v, v.uv); }";

        let first = PipelineCollector::default();
        let gpu = GpuCx {
            device: &device,
            queue: &queue,
            collector: first.clone(),
            cache: None,
            token: None,
        };
        let mut renderer = Renderer::new_with_quality_and_collector(
            &gpu,
            output_format,
            Preset::Medium,
            &setup,
            None,
            first.clone(),
        )?;
        let mut fx = Vfx::default();
        fx.register_quad_shader("first", shader)?;
        fx.warmup(&gpu, &mut renderer, output_format)?;
        let first_counts = first.counts();
        assert_eq!(first_counts.vfx, 4);

        // A same-format rebuild reuses the batch's GPU resources but has a new collector.
        let second = PipelineCollector::default();
        let gpu = GpuCx {
            device: &device,
            queue: &queue,
            collector: second.clone(),
            cache: None,
            token: None,
        };
        let mut renderer = Renderer::new_with_quality_and_collector(
            &gpu,
            output_format,
            Preset::Medium,
            &setup,
            None,
            second.clone(),
        )?;
        fx.register_quad_shader("late", shader)?;
        fx.warmup(&gpu, &mut renderer, output_format)?;
        assert_eq!(second.counts().vfx, 2);
        assert_eq!(first.counts(), first_counts);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn coverage_includes_visible_recipe_quads_and_transparent_meshes() -> Result<(), Error> {
        let mut instance_desc = InstanceDescriptor::new_without_display_handle_from_env();
        instance_desc.backends = Backends::VULKAN;
        let instance = Instance::new(instance_desc);
        let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        }))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
        let gpu = GpuCx::new(&device, &queue);

        let mut fx = Vfx::default();
        fx.load_recipes(&DataPath::from_bytes(
            "coverage.json",
            &br#"[
          {"recipe":"glow","anchor":"event","clock":"world","life":1,"priority":"minor",
           "layers":[{"quad":{"size":0.25,"shader":"timed","queue":2987}}]},
          {"recipe":"box","anchor":"event","clock":"world","life":1,"priority":"minor",
           "layers":[{"mesh":{"materials":{"spark":{"emission":1,"blend":"additive"}},
             "boxes":[{"material":"spark","center":[0,0,0],"size":[0.25,0.25,0.25]}]}}]}
        ]"#[..],
            0,
        ))?;
        fx.register_quad_shader(
            "timed",
            r"
fn shade(v: Fragment) -> vec4<f32> {
    if frame.game[15].x == 0.75 && recipe_age(v) == 0.25
        && recipe_progress(v) == 0.25 && recipe_seed(v) == 0xfbadc0deu {
        return vec4(0.5, 0.0, 0.0, 0.0);
    }
    return vec4(0.0);
}",
        )?;
        let mut setup = RenderSetup::default();
        setup.enable_vfx_capture();
        fx.prepare_meshes(&mut setup, 0xff00, |_| Ok(None))?;
        let format = TextureFormat::Rgba8Unorm;
        let mut renderer = Renderer::new(&gpu, format, Preset::High, &setup)?;
        let mut game = FrameData::default();
        game[15][0] = 0.75;
        fx.set_quad_frame_data(&game)?;
        fx.spawn_at_age(
            fx.recipe("glow").unwrap(),
            Anchor::Point(Vec3::new(0.5, 0.0, 0.4)),
            &SpawnParams {
                seed: 0xfbadc0de,
                ..Default::default()
            },
            0.25,
        );
        fx.spawn(
            fx.recipe("box").unwrap(),
            Anchor::Point(Vec3::new(-0.5, 0.0, 0.4)),
            &SpawnParams::default(),
        );

        let mut scene = Scene::default();
        let time = Default::default();
        let mut timelines = Timelines::new(0);
        timelines.begin(time);
        fx.update(time, &timelines, &NoRigs);
        fx.submit_scene(&mut scene);
        let extent = Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        };
        let output = amper_client_core::heap_scope!(
            Wgpu,
            device.create_texture(&TextureDescriptor {
                label: None,
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format,
                usage: TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
        )
        .create_view(&Default::default());
        let mut encoder = amper_client_core::heap_scope!(
            Wgpu,
            device.create_command_encoder(&CommandEncoderDescriptor::default())
        );
        renderer.encode(
            &gpu,
            &mut encoder,
            &output,
            &FrameGpu {
                time,
                size: [64; 2],
                scene: &scene,
                palettes: &PaletteArena::new(0, 0),
                view_projection: Mat4::IDENTITY,
                view: None,
                eye: None,
                render_scale: 1.0,
            },
            &Assets::default(),
            SceneOverlays {
                vfx: Some(&mut fx),
                ui: None,
            },
        )?;
        assert_eq!(fx.transparent_draws()[0].queue, 2987);
        let mask = renderer.capture_mask().ok_or("missing capture mask")?;
        let readback = amper_client_core::heap_scope!(
            Wgpu,
            device.create_buffer(&BufferDescriptor {
                label: None,
                size: 64 * 64 * 4,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        );
        encoder.copy_texture_to_buffer(
            mask.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &readback,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(64),
                },
            },
            extent,
        );
        let submitted = amper_client_core::heap_scope!(Wgpu, queue.submit([encoder.finish()]));
        let slice = readback.slice(..);
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        slice.map_async(MapMode::Read, move |result| send.send(result).unwrap());
        device.poll(PollType::Wait {
            submission_index: Some(submitted),
            timeout: None,
        })?;
        receive.recv()??;
        let pixels = slice.get_mapped_range()?;
        let rgb = |x: usize| &pixels[32 * 256 + x * 4..32 * 256 + x * 4 + 3];
        assert_eq!(rgb(16), [0, 255, 0]);
        assert_eq!(rgb(48), [0, 255, 0]);
        assert_eq!(rgb(32), [0, 0, 0]);
        Ok(())
    }
}
