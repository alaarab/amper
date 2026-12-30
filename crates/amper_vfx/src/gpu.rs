//! Decorative, age-addressable particles. Only recipe parameters cross the bus.
use crate::{
    LayerFrame, OVERLAY_QUEUE,
    layers::{Draw, random},
    recipe::{Blend, Count, Layer, Priority, QuadLayer, Recipe},
};
use amper_render::{
    GpuCx, Preset, SceneGpu, TransparentDraw,
    pipeline_stats::FramePass,
    wgpu::{util::DeviceExt, *},
};
use glam::{Quat, Vec3};
use serde::Deserialize;
use std::sync::{Arc, OnceLock};

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Shape {
    #[default]
    Point,
    Sphere(f32),
    Box([f32; 3]),
    Ring([f32; 2]),
    Mesh(Vec<[[f32; 3]; 3]>),
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Options {
    emission: Shape,
    #[serde(skip)]
    triangles: OnceLock<Arc<[Row]>>,
    turbulence: f32,
    /// Time between the head and tail in seconds.
    trail: f32,
    /// Particles stay where the emitter was when they left it, instead of following it.
    world_space: bool,
    collision: bool,
    colors: Vec<[f32; 5]>,
    death: Option<Death>,
}

#[derive(Deserialize)]
struct Death {
    count: u32,
    speed: f32,
    life: f32,
    size: f32,
    color: [f32; 4],
}

fn area(t: &[[f32; 3]; 3]) -> f32 {
    let [a, b, c] = t.map(Vec3::from_array);
    (b - a).cross(c - a).length()
}

impl Options {
    /// Checks emission geometry, gradient keys, trail and death burst limits.
    ///
    /// # Errors
    /// Rejects unsupported dimensions, unordered gradient stops or invalid burst settings.
    pub fn validate(&self) -> Result<(), amper_client_core::Error> {
        let valid = match &self.emission {
            Shape::Point => true,
            Shape::Sphere(r) => *r >= 0.,
            Shape::Box(v) => v.iter().all(|x| *x >= 0.),
            Shape::Ring([a, b]) => *a >= 0. && a <= b,
            Shape::Mesh(ts) => {
                ts.len() <= 65536
                    && ts.iter().map(area).sum::<f32>().is_finite()
                    && ts.iter().any(|t| area(t) > 0.)
            }
        };
        if !valid
            || self.trail < 0.
            || self.colors.len() > 256
            || self.colors.windows(2).any(|w| w[0][0] >= w[1][0])
            || self.colors.iter().any(|k| !(0.0..=1.).contains(&k[0]))
            || self
                .death
                .as_ref()
                .is_some_and(|d| !(1..=16).contains(&d.count) || d.life <= 0. || d.size < 0.)
        {
            return Err("invalid GPU emission, gradient, trail or death burst".into());
        }
        Ok(())
    }
}

/// Poses kept for a world-space emitter. The shader's rows for them are always all written.
const PATH_POINTS: usize = 64;
/// A displacement above this many metres in one update breaks the path.
const TELEPORT: f32 = 10.;

#[derive(Clone, Copy)]
struct PathPoint {
    /// The layer's age when the emitter was here.
    age: f32,
    position: Vec3,
    rotation: Quat,
}

/// Where an emitter was during the longest life of its particles, oldest first.
pub(super) struct Path {
    layer: usize,
    points: Vec<PathPoint>,
}

impl Path {
    /// Notes the anchor of a world-space layer at `age`. Other layers keep nothing.
    pub fn record(
        paths: &mut Vec<Self>,
        layer: usize,
        l: &crate::recipe::QuadLayer,
        life: f32,
        age: f32,
        at: crate::Anchored,
    ) {
        let Some(options) = l.gpu.as_ref().filter(|options| options.world_space) else {
            return;
        };
        let path = match paths.iter().position(|path| path.layer == layer) {
            Some(index) => &mut paths[index],
            None => {
                paths.push(Self {
                    layer,
                    points: Vec::with_capacity(PATH_POINTS + 2),
                });
                paths.last_mut().expect("just pushed")
            }
        };
        let points = &mut path.points;
        // A playhead that went back forgets what comes after it.
        points.truncate(points.partition_point(|point| point.age <= age));
        if points.last().is_some_and(|point| point.age == age) {
            return;
        }
        // Spread the points over the longest life. The newest one moves until it is far enough
        // from the one before it.
        let [a, b] = l.life.unwrap_or([life; 2]);
        let longest = a.max(b).max(0.001) + options.death.as_ref().map_or(0., |death| death.life);
        let spacing = longest / (PATH_POINTS - 4) as f32;
        if let Some(&last) = points.last()
            && last.position.distance_squared(at.position) > TELEPORT * TELEPORT
        {
            // Hold the old pose right up to the jump. The second pose at this age
            // wins for births at the jump, and neither endpoint may be thinned.
            points.push(PathPoint { age, ..last });
        } else if let [.., before, last] = points[..]
            && last.age > before.age
            && last.age - before.age < spacing
        {
            points.pop();
        }
        points.push(PathPoint {
            age,
            position: at.position,
            rotation: at.rotation,
        });
        if points.len() > PATH_POINTS {
            points.drain(..points.len() - PATH_POINTS);
        }
    }

    /// The recorded path of a layer whose particles stay in the world, if it has one.
    pub fn for_layer<'a>(
        paths: &'a [Self],
        index: usize,
        l: &crate::recipe::QuadLayer,
    ) -> Option<&'a Self> {
        l.gpu.as_ref().filter(|options| options.world_space)?;
        paths
            .iter()
            .find(|p| p.layer == index && !p.points.is_empty())
    }

    /// Match the shader's interpolation of emission origins and shortest-arc rotations.
    pub fn sample(&self, l: &crate::recipe::QuadLayer, now: f32, ago: f32) -> (Vec3, Quat) {
        let points = &self.points;
        let i = points.partition_point(|p| now - p.age >= ago);
        let a = points[i.saturating_sub(1)];
        let from = origin(l, a.position, a.rotation);
        if i == 0 || i == points.len() {
            return (from, a.rotation);
        }
        let b = points[i];
        let t = ((now - a.age - ago) / (b.age - a.age).max(1e-6)).clamp(0., 1.);
        let to = origin(l, b.position, b.rotation);
        (from.lerp(to, t), a.rotation.lerp(b.rotation, t))
    }

    /// The memory the recorded points take.
    pub fn cpu_bytes(&self) -> usize {
        amper_client_core::vec_bytes(&self.points)
    }
}

/// The point particles leave from. It is offset from the anchor.
fn origin(l: &crate::recipe::QuadLayer, position: Vec3, rotation: Quat) -> Vec3 {
    position
        + rotation * Vec3::NEG_Z * l.forward.unwrap_or_default()
        + Vec3::Y * l.height.unwrap_or_default()
}

type Row = [f32; 4];
struct Job {
    data: Vec<Row>,
    triangles: Option<Arc<[Row]>>,
    draw: TransparentDraw,
    #[cfg(feature = "dev")]
    layer: usize,
    count: u32,
    padded: u32,
    alpha: bool,
}

#[derive(Default)]
pub(super) struct Emitters {
    pub enabled: bool,
    remaining: u32,
    collisions: u32,
    dropped: u64,
    jobs: Vec<Job>,
    draws: Vec<TransparentDraw>,
    resources: Option<Resources>,
}

pub(super) fn needs_pipelines(recipe: &Recipe) -> bool {
    recipe.layers.iter().any(|layer| {
        eligible(recipe, layer).is_some_and(|(l, _, _)| {
            !matches!(l.count, Some(Count::Fixed(0) | Count::Range([0, 0])))
        })
    })
}

fn eligible<'a>(recipe: &Recipe, layer: &'a Layer) -> Option<(&'a QuadLayer, &'a Options, bool)> {
    let (l, stream) = match layer {
        Layer::Burst(l) => (l, false),
        Layer::Emitter(l) => (l, true),
        _ => return None,
    };
    let o = l.gpu.as_deref()?;
    if recipe.priority > Priority::Minor
        || l.common.queue(recipe.draw_order) >= OVERLAY_QUEUE
        || recipe.is_bound()
        || l.volume.is_some()
        || l.shader.is_some()
        || l.texture.is_some()
        || matches!(l.motion.as_deref(), Some("swirl" | "pulse"))
        || l.primitive
            .as_deref()
            .or(l.shape.as_deref())
            .is_some_and(|s| !matches!(s, "core" | "glow" | "burst" | "Focus"))
    {
        return None;
    }
    Some((l, o, stream))
}

fn budgets(p: Preset) -> (u32, u32) {
    match p {
        Preset::Medium => (262144, 4096),
        Preset::High => (1048576, 16384),
        _ => (32768, 0),
    }
}

impl Emitters {
    /// Starts a frame with the device capabilities and preset budgets, recycling unused slots.
    pub fn begin(&mut self, device: &Device, preset: Preset) {
        if self.jobs.is_empty()
            && let Some(r) = &mut self.resources
        {
            r.slots.clear();
        }
        self.reset(preset);
        self.enabled = Self::supported(device);
    }

    pub(super) fn supported(device: &Device) -> bool {
        let l = device.limits();
        l.max_compute_workgroup_size_x >= 128
            && l.max_compute_invocations_per_workgroup >= 128
            && l.max_storage_buffers_per_shader_stage >= 3
            && l.max_storage_buffer_binding_size >= 50331648
            && l.max_compute_workgroups_per_dimension >= 8192
    }

    /// Drops every emitter's storage. Particles follow from their age, so nothing is lost.
    pub fn release(&mut self) {
        if let Some(r) = &mut self.resources {
            r.slots.clear();
        }
    }

    /// Clears jobs, draw metadata and drop counts and restores the preset budgets.
    pub fn reset(&mut self, preset: Preset) {
        self.jobs.clear();
        self.draws.clear();
        self.dropped = 0;
        (self.remaining, self.collisions) = budgets(preset);
    }

    #[cfg(feature = "dev")]
    /// Checks whether any pending job originated from this recipe layer index.
    pub fn has_layer(&self, index: usize) -> bool {
        self.jobs.iter().any(|job| job.layer == index)
    }

    /// Claims eligible decorative layers for GPU processing, including budget drops. False asks
    /// the CPU to draw the layer.
    pub fn collect(&mut self, d: &Draw<'_>, layer: &Layer, f: LayerFrame, index: usize) -> bool {
        if !self.enabled {
            return false;
        }
        let Some((l, o, stream)) = eligible(d.recipe, layer) else {
            return false;
        };
        if stream && d.at.radius.is_some() {
            return false;
        }
        let seed = d.instance.spawn.seed;
        let requested = match l.count {
            Some(Count::Fixed(n)) => n,
            Some(Count::Range([a, b])) => a.saturating_add(
                (random(seed, 0) * b.saturating_sub(a).saturating_add(1) as f32) as u32,
            ),
            None => {
                if stream {
                    6
                } else {
                    1
                }
            }
        };
        let family = 1 + o.death.as_ref().map_or(0, |x| x.count);
        if !stream {
            let life = l.life.unwrap_or([d.instance.life; 2]);
            if f.age > life[0].max(life[1]).max(0.001) + o.death.as_ref().map_or(0., |d| d.life) {
                return true;
            }
        }
        let alpha = l.blend == Blend::Alpha;
        let available = if alpha && self.remaining > 0 {
            1 << self.remaining.ilog2()
        } else {
            self.remaining
        };
        let count = requested.min(available / family) * family;
        let count = if self.jobs.len() >= 64 { 0 } else { count };
        self.dropped += u64::from(requested) * u64::from(family) - u64::from(count);
        if count == 0 {
            return true;
        }
        let padded = if alpha {
            count.next_power_of_two()
        } else {
            count
        };
        self.remaining -= padded;
        let cap = if o.collision {
            self.collisions.min(count) / family * family
        } else {
            0
        };
        self.collisions -= cap;
        let pos = origin(l, d.at.position, d.at.rotation);
        let path = Path::for_layer(&d.instance.paths, index, l);
        let path_points = path.map_or(0., |_| PATH_POINTS as f32);
        let mut data = d.view.vp.to_cols_array_2d().to_vec();
        data.push(pos.extend(f.age).to_array());
        data.push(d.at.rotation.to_array());
        let [a, b] = l.life.unwrap_or([d.instance.life; 2]);
        let [s, t] = l
            .speed
            .unwrap_or(if requested > 1 { [0.35, 1.8] } else { [0.; 2] });
        data.push([a, b, s, t]);
        data.push([
            l.cone.unwrap_or(360.).to_radians(),
            l.gravity.unwrap_or(if l.motion.as_deref() == Some("drip") {
                -7.
            } else {
                0.
            }),
            l.drag.unwrap_or_default(),
            o.turbulence,
        ]);
        data.push(
            Vec3::from_array(l.velocity.unwrap_or_default())
                .extend(o.trail)
                .to_array(),
        );
        data.push([count as f32, padded as f32, cap as f32, family as f32]);
        data.push([
            (seed & 65535) as f32,
            stream as u8 as f32,
            alpha as u8 as f32,
            0., // Resolved depth encoding is known at upload.
        ]);
        let mut tint = f.tint;
        tint[3] *= f.release * l.opacity.unwrap_or(1.);
        data.push(tint);
        let mut alt = l.secondary.map_or(tint, |c| {
            crate::scale_rgb(d.instance.color(c), f.overlap_gain)
        });
        if l.secondary.is_some() {
            alt[3] *=
                f.release * l.opacity.unwrap_or(1.) * l.common.tint_alpha * d.instance.tint_alpha;
        }
        data.push(alt);
        data.push(d.view.right.extend((seed >> 16) as f32).to_array());
        data.push(
            d.view
                .up
                .extend((!o.colors.is_empty()) as u8 as f32)
                .to_array(),
        );
        if let Some(child) = &o.death {
            data.push([child.speed, child.life, child.size, path_points]);
            let mut color = crate::scale_rgb(child.color, f.overlap_gain);
            color[3] *=
                f.release * d.instance.tint_alpha * l.opacity.unwrap_or(1.) * l.common.tint_alpha;
            data.push(color);
        } else {
            data.extend([[0., 0., 0., path_points], [0.; 4]]);
        }
        let shape = match &o.emission {
            Shape::Point => [0.; 4],
            Shape::Sphere(r) => [*r, 0., 0., 1.],
            Shape::Box([x, y, z]) => [*x, *y, *z, 2.],
            Shape::Ring([a, b]) => [*a, *b, 0., 3.],
            Shape::Mesh(ts) => [ts.len() as f32, 0., 0., 4.],
        };
        data.push(shape);
        // Interleaved gradient and width lookup, indexed by normalized lifetime.
        for i in 0..=64 {
            let x = i as f32 / 64.;
            let mut c = [1.; 4];
            if let Some(first) = o.colors.first() {
                c.copy_from_slice(&first[1..]);
                for w in o.colors.windows(2) {
                    let u = ((x - w[0][0]) / (w[1][0] - w[0][0])).clamp(0., 1.);
                    for (j, y) in c.iter_mut().enumerate() {
                        *y = w[0][j + 1] * (1. - u) + w[1][j + 1] * u;
                    }
                    if x <= w[1][0] {
                        break;
                    }
                }
            }
            data.push(c);
            let size = l.size.as_ref().map_or(
                d.instance.live.size * if requested > 1 { 0.36 } else { 1. },
                |s| s.sample(x),
            );
            data.push([size, 0., 0., 0.]);
        }
        if let Some(Path { points, .. }) = path {
            let now = d.instance.layer_ages[index];
            let newest = points[points.len() - 1];
            // Repeat the newest point, so the buffer keeps its size while the path grows.
            for point in points
                .iter()
                .chain(std::iter::repeat(&newest))
                .take(PATH_POINTS)
            {
                let from = origin(l, point.position, point.rotation);
                data.push(from.extend(now - point.age).to_array());
                data.push(point.rotation.to_array());
            }
        }
        // Cache immutable surface data across frames and instances. Hot reload
        // creates a new Arc, so unchanged surfaces require no transfer.
        let triangles = if let Shape::Mesh(ts) = &o.emission {
            Some(
                o.triangles
                    .get_or_init(|| {
                        let mut rows = Vec::with_capacity(3 * ts.len());
                        let mut sum = 0.;
                        for t in ts {
                            sum += area(t);
                            for p in t {
                                rows.push(Vec3::from_array(*p).extend(sum).to_array());
                            }
                        }
                        rows.into()
                    })
                    .clone(),
            )
        } else {
            None
        };
        self.jobs.push(Job {
            data,
            triangles,
            #[cfg(feature = "dev")]
            layer: index,
            draw: TransparentDraw {
                queue: f.queue,
                depth: if alpha { d.view.depth(pos) } else { 0. },
            },
            count,
            padded,
            alpha,
        });
        true
    }
}

struct Resources {
    device: Device,
    preset: Preset,
    samples: u32,
    depth: TextureFormat,
    simulate: ComputePipeline,
    sort: ComputePipeline,
    stages: Vec<BindGroup>,
    render: RenderPipeline,
    slots: Vec<Slot>,
}

fn group(device: &Device, layout: &BindGroupLayout, items: &[BindingResource<'_>]) -> BindGroup {
    let entries = items
        .iter()
        .enumerate()
        .map(|(i, r)| BindGroupEntry {
            binding: i as u32,
            resource: r.clone(),
        })
        .collect::<Vec<_>>();
    device.create_bind_group(&BindGroupDescriptor {
        label: Some("particle buffers"),
        layout,
        entries: &entries,
    })
}

impl Resources {
    fn new(g: &GpuCx<'_>, (preset, samples): (Preset, u32), depth: TextureFormat) -> Self {
        let d = g.device;
        let module = g.collector.create_shader_module(
            d,
            ShaderModuleDescriptor {
                label: Some("particles"),
                source: ShaderSource::Wgsl(include_str!("gpu.wgsl").into()),
            },
        );
        let pipeline = |name| {
            g.collector.create_compute_pipeline(
                d,
                &ComputePipelineDescriptor {
                    label: Some(name),
                    layout: None,
                    module: &module,
                    entry_point: Some(name),
                    compilation_options: Default::default(),
                    cache: g.cache,
                },
            )
        };
        let simulate = pipeline("simulate");
        let sort = pipeline("sort_step");
        let render = g.collector.create_render_pipeline(
            d,
            amper_render::pipeline_stats::PipelineOrigin::Vfx,
            &RenderPipelineDescriptor {
                label: Some("particle trails"),
                layout: None,
                vertex: VertexState {
                    module: &module,
                    entry_point: Some("vertex"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(FragmentState {
                    module: &module,
                    entry_point: Some("fragment"),
                    compilation_options: Default::default(),
                    targets: &[Some(ColorTargetState {
                        format: preset.color_format(),
                        blend: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: ColorWrites::ALL,
                    })],
                }),
                depth_stencil: Some(DepthStencilState {
                    format: depth,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                primitive: Default::default(),
                multisample: MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                multiview_mask: None,
                cache: g.cache,
            },
        );
        Self {
            device: d.clone(),
            preset,
            samples,
            depth,
            simulate,
            sort,
            render,
            slots: vec![],
            stages: vec![],
        }
    }

    // The same sequence of compare/exchange distances serves every alpha layer.
    fn prepare_sort(&mut self, n: u32) {
        let k = n.ilog2() as usize;
        let outer = k.saturating_sub(7);
        if self.stages.len() >= k + outer * (outer + 1) / 2 {
            return;
        }
        let layout = self.sort.get_bind_group_layout(1);
        let mut index = 0;
        for level in 1..=n.ilog2() {
            for shift in (6.min(level - 1)..level).rev() {
                if index == self.stages.len() {
                    let stage = self.device.create_buffer_init(&util::BufferInitDescriptor {
                        label: Some("bitonic stage"),
                        contents: bytemuck::cast_slice(&[1u32 << level, 1u32 << shift]),
                        usage: BufferUsages::UNIFORM,
                    });
                    self.stages
                        .push(group(&self.device, &layout, &[stage.as_entire_binding()]));
                }
                index += 1;
            }
        }
    }
}

struct Slot {
    params: Buffer,
    triangles: Option<Arc<[Row]>>,
    depth: TextureView,
    particles: Buffer,
    keys: Buffer,
    simulate: BindGroup,
    sort: BindGroup,
    render: BindGroup,
}

impl Slot {
    fn new(r: &Resources, depth: &TextureView, bytes: u64, n: u32) -> Self {
        let d = &r.device;
        let buffer = |size, usage| {
            d.create_buffer(&BufferDescriptor {
                label: Some("particle storage"),
                size,
                usage: BufferUsages::STORAGE | usage,
                mapped_at_creation: false,
            })
        };
        let params = buffer(bytes, BufferUsages::COPY_DST);
        let particles = buffer(48 * n as u64, BufferUsages::COPY_SRC);
        let keys = buffer(8 * n as u64, BufferUsages::COPY_SRC);
        let simulate = Self::simulation(r, &params, &particles, &keys, depth);
        let sort = group(
            d,
            &r.sort.get_bind_group_layout(0),
            &[keys.as_entire_binding()],
        );
        let render = group(
            d,
            &r.render.get_bind_group_layout(0),
            &[
                params.as_entire_binding(),
                particles.as_entire_binding(),
                keys.as_entire_binding(),
            ],
        );
        Self {
            params,
            triangles: None,
            depth: depth.clone(),
            particles,
            keys,
            simulate,
            sort,
            render,
        }
    }

    fn simulation(
        r: &Resources,
        p: &Buffer,
        output: &Buffer,
        keys: &Buffer,
        depth: &TextureView,
    ) -> BindGroup {
        group(
            &r.device,
            &r.simulate.get_bind_group_layout(0),
            &[
                p.as_entire_binding(),
                output.as_entire_binding(),
                keys.as_entire_binding(),
                BindingResource::TextureView(depth),
            ],
        )
    }
}

impl Emitters {
    /// Whether no particles are simulated on the GPU in this frame.
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// Uses the CPU list alone when no GPU jobs exist, otherwise the combined draw list.
    pub fn draws<'a>(&'a self, cpu: &'a [TransparentDraw]) -> &'a [TransparentDraw] {
        if self.jobs.is_empty() {
            cpu
        } else {
            &self.draws
        }
    }

    pub(super) fn ensure_resources(&mut self, g: &GpuCx<'_>, scene: &SceneGpu<'_>) {
        if self.resources.as_ref().is_none_or(|r| {
            r.device != *g.device
                || (r.preset, r.samples) != (scene.preset, scene.samples)
                || r.depth != scene.depth_format
        }) {
            self.resources = Some(Resources::new(
                g,
                (scene.preset, scene.samples),
                scene.depth_format,
            ));
        }
    }

    /// Combines CPU and GPU draws and reports bytes transferred for particle inputs.
    pub fn upload(
        &mut self,
        g: &GpuCx<'_>,
        scene: &SceneGpu<'_>,
        cpu: &[TransparentDraw],
    ) -> usize {
        if self.jobs.is_empty() {
            return 0;
        }
        self.draws.extend_from_slice(cpu);
        self.ensure_resources(g, scene);
        let r = self.resources.as_mut().unwrap();
        let mut bytes = 0;
        for (i, j) in self.jobs.iter_mut().enumerate() {
            j.data[10][3] =
                f32::from(scene.scene_depth.texture().format() == TextureFormat::Rgba8Unorm);
            self.draws.push(j.draw);
            if j.alpha {
                r.prepare_sort(j.padded);
            }
            let data = bytemuck::cast_slice(&j.data);
            let size = (data.len() + j.triangles.as_ref().map_or(0, |t| size_of_val(&**t))) as u64;
            // Emitters move up when an earlier one ends. Each then finds its storage further
            // back. What no emitter takes gathers at the end and goes below.
            let fits =
                |s: &Slot| s.params.size() == size && s.keys.size() == 8 * u64::from(j.padded);
            let found = r.slots[i..].iter().position(fits);
            if found.is_none() {
                let slot = Slot::new(r, scene.scene_depth, size, j.padded);
                r.slots.push(slot);
            }
            let from = found.map_or(r.slots.len() - 1, |offset| i + offset);
            r.slots.swap(i, from);
            if r.slots[i].depth != *scene.scene_depth {
                let s = &r.slots[i];
                let group =
                    Slot::simulation(r, &s.params, &s.particles, &s.keys, scene.scene_depth);
                r.slots[i].simulate = group;
                r.slots[i].depth = scene.scene_depth.clone();
            }
            let slot = &mut r.slots[i];
            if let Some(ts) = &j.triangles
                && slot
                    .triangles
                    .as_ref()
                    .is_none_or(|old| !Arc::ptr_eq(old, ts))
            {
                let surface = bytemuck::cast_slice(ts.as_ref());
                g.queue
                    .write_buffer(&slot.params, data.len() as u64, surface);
                bytes += surface.len();
                slot.triangles = Some(ts.clone());
            }
            g.queue.write_buffer(&slot.params, 0, data);
            bytes += data.len();
        }
        r.slots.truncate(self.jobs.len());
        bytes
    }

    /// Records particle compute work for uploaded jobs.
    ///
    /// # Panics
    /// Panics if jobs exist without initialized resources.
    pub fn encode(&self, encoder: &mut CommandEncoder) {
        if self.jobs.is_empty() {
            return;
        }
        let r = self.resources.as_ref().unwrap();
        let mut pass = encoder.begin_compute_pass(&ComputePassDescriptor {
            label: Some("GPU particles"),
            timestamp_writes: None,
        });
        for (j, s) in self.jobs.iter().zip(&r.slots) {
            pass.set_pipeline(&r.simulate);
            pass.set_bind_group(0, &s.simulate, &[]);
            pass.dispatch_workgroups(j.padded.div_ceil(128), 1, 1);
            if j.alpha && j.padded > 1 {
                pass.set_pipeline(&r.sort);
                pass.set_bind_group(0, &s.sort, &[]);
                let k = j.padded.ilog2() as usize;
                let outer = k.saturating_sub(7);
                for stage in &r.stages[..k + outer * (outer + 1) / 2] {
                    pass.set_bind_group(1, stage, &[]);
                    pass.dispatch_workgroups((j.padded / 2).div_ceil(128), 1, 1);
                }
            }
        }
    }

    /// Draws six vertices per particle for an uploaded emitter.
    ///
    /// # Panics
    /// Panics without resources or for an invalid job or slot index.
    pub fn draw(&self, index: usize, pass: &mut FramePass<'_, '_>) {
        let r = self.resources.as_ref().unwrap();
        pass.set_pipeline(&r.render);
        pass.set_bind_group(0, &r.slots[index].render, &[]);
        pass.draw(0..6, 0..self.jobs[index].count);
    }
}

impl crate::Vfx {
    /// Allocated particle slots in the last prepared scene, including death bursts.
    pub fn gpu_particle_slots(&self) -> u32 {
        self.compute.jobs.iter().map(|j| j.count).sum()
    }
    /// Number of GPU slots omitted by the current frame's emitter and memory budgets.
    pub fn gpu_particle_drops(&self) -> u64 {
        self.compute.dropped
    }

    /// Number of padded slots and slots with scene-depth collision enabled.
    pub fn gpu_particle_overhead(&self) -> (u32, u32) {
        self.compute.jobs.iter().fold((0, 0), |(pad, hits), job| {
            (pad + job.padded - job.count, hits + job.data[9][2] as u32)
        })
    }

    /// Resident particle and parameter buffers, excluding pipeline objects.
    pub fn gpu_particle_bytes(&self) -> u64 {
        self.compute.resources.as_ref().map_or(0, |r| {
            r.slots
                .iter()
                .map(|s| s.params.size() + s.keys.size() + s.particles.size())
                .sum::<u64>()
                + 8 * r.stages.len() as u64
        })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

/// Include every possible launch direction without a synchronous GPU readback.
#[cfg(feature = "dev")]
pub(super) fn bounds(
    layer: &Layer,
    index: usize,
    at: crate::Anchored,
    i: &crate::Instance,
    f: LayerFrame,
) -> Option<(Vec3, Vec3)> {
    let (Layer::Burst(l) | Layer::Emitter(l)) = layer else {
        return None;
    };
    let o = l.gpu.as_ref()?;
    let radius = match &o.emission {
        Shape::Point => 0.,
        Shape::Sphere(r) => *r,
        Shape::Box(e) => Vec3::from_array(*e).length(),
        Shape::Ring(r) => r[1],
        Shape::Mesh(ts) => ts
            .iter()
            .flatten()
            .map(|v| Vec3::from_array(*v).length())
            .fold(0., f32::max),
    };
    let speed = l
        .speed
        .unwrap_or([0.35, 1.8])
        .into_iter()
        .map(f32::abs)
        .fold(0., f32::max)
        * 1.1;
    let velocity = Vec3::from_array(l.velocity.unwrap_or_default()).length();
    let life = l
        .life
        .unwrap_or([i.life; 2])
        .into_iter()
        .fold(0.001, f32::max);
    let t = if matches!(layer, Layer::Burst(_)) {
        life.min(f.age)
    } else {
        life
    };
    let size = match &l.size {
        None => i.live.size.abs(),
        Some(crate::recipe::Scalar::Value(v)) => v.abs(),
        Some(crate::recipe::Scalar::Curve(keys)) => {
            keys.iter().map(|k| k[1].abs()).fold(0., f32::max)
        }
    };
    let child = o.death.as_ref().map_or(0., |d| {
        d.life * d.speed.abs() + d.size.abs() + 2. * o.turbulence.abs()
    });
    let extent =
        Vec3::splat(radius + (speed + velocity) * t + 2. * o.turbulence.abs() + size + child);
    let mut low = origin(l, at.position, at.rotation);
    let mut high = low;
    for path in i.paths.iter().filter(|path| path.layer == index) {
        for point in &path.points {
            let from = origin(l, point.position, point.rotation);
            low = low.min(from);
            high = high.max(from);
        }
    }
    let gravity = l.gravity.unwrap_or(if l.motion.as_deref() == Some("drip") {
        -7.
    } else {
        0.
    });
    let fall = Vec3::Y * 0.5 * gravity * (t * t + o.death.as_ref().map_or(0., |d| d.life * d.life));
    Some((
        low - extent + fall.min(Vec3::ZERO),
        high + extent + fall.max(Vec3::ZERO),
    ))
}
