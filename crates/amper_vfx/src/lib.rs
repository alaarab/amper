//! Effect recipes and presenter-facing instance calls.
//!
//! A game describes effects in JSON recipes (particles, meshes, beams, trails, decals, lights
//! and telegraphs) and spawns them at [`Anchor`]s such as a point, a rig or an animated socket.
//! [`Vfx`] follows each instance on its own timeline, then submits the result to a
//! [`Scene`]. Callers name recipes and anchors, never meshes or shaders.
//!
//! # Main types
//!
//! - [`Vfx`]: loads recipes, spawns and updates instances, and submits them to a scene.
//! - [`RecipeId`]: a loaded recipe, resolved by name.
//! - [`Anchor`]: where an effect is placed, including rigs and sockets that move.
//! - [`SpawnParams`] and [`LiveParams`]: colour, size, life and progress for one effect.
//! - [`VfxHandle`]: a live instance; [`Vfx::stop`] or [`Vfx::release`] ends it.
//! - [`Retained`] and [`RetainedHandle`]: an effect kept on screen until released.
//! - [`Telegraph`] and [`Shape`]: ground indicators drawn by the VFX pass.
//! - [`Quad`]: a screen- or world-space quad drawn with a registered shader.
//! - [`Particles`] and [`ParticleLayer`]: recipe-level particle settings.
//! - [`VfxStats`]: active, spawned and evicted counts for diagnostics.
//!
//! # Features
//!
//! - `dev` tracks disk recipes for live reload in native debug builds.
//! - `webgpu`: selects the browser WebGPU backend through `amper_render`.
//! - `webgl2`: selects the browser WebGL2 fallback instead.
//!
//! # Platform notes
//!
//! Decorative layers may opt into GPU simulation. Gameplay and WebGL2 use CPU simulation.
//! Particle counts and quad capacity are smaller in a browser build by default.
//!
//! # Example
//!
//! Looking up a recipe after recipes are loaded, before spawning:
//!
//! ```
//! use amper_vfx::Vfx;
//!
//! let mut vfx = Vfx::with_capacity(128);
//! assert!(vfx.recipe("spark").is_none(), "no recipes are loaded yet");
//! ```
#![allow(clippy::disallowed_methods)]

mod ability;
pub use ability::TelegraphStyle;
#[cfg(all(test, target_os = "linux"))]
mod atmosphere_tests;
mod batch;
mod gpu;
mod layers;
mod light;
pub use amper_render::effect_lights::EffectLightSettings;
use amper_render::effect_lights::EffectLights;
pub use light::LightCurve;
mod mesh;
mod particles;
mod recipe;

pub use amper_client_core::HandleStatus;
pub use batch::{ParticleSettings, QUAD_FRAME_ROWS, Quad, QuadTiming, ShaderId, TextureId};
pub use particles::{
    LAYER_PARTICLES, ParticleBlend, ParticleLayer, ParticleShape, ParticleStyle, Particles,
    RecipeDesc, VolumeParticles,
};
#[allow(deprecated)]
pub use recipe::{BASE_QUEUE, GAMEPLAY_TELEGRAPH_QUEUE, OVERLAY_QUEUE, Priority, SIGNATURE_QUEUE};

use amper_assets::Model;
use amper_client_core::{
    DataPath, Error, FrameTime, Handle, IdMap, Observer, PaletteArena, Pool, Rgb, RigId, SocketId,
    Sockets, TimelineId, Timelines,
};
use amper_render::{
    FrameGpu, GpuCx, Look, PointLight, RenderSetup, Renderer, Scene, SceneOverlays, wgpu,
};
use glam::{Affine3A, FloatExt, Mat4, Quat, Vec2, Vec3};
use recipe::{Clock, Color, Layer, Recipe};
use serde::Deserialize;

const MAX_LAYERS: usize = 32;
const TRAIL_SAMPLES: usize = 16;
const DEFAULT_TRAIL_SECONDS: f32 = 0.205;
const QUAD_CAPACITY: usize = 2112;
/// Room for the most lights any preset draws. The list grows past it: only the scene knows which
/// lights a view shows, so it must receive them all.
const LIGHT_CAPACITY: usize = amper_render::Preset::High.point_light_budget();

/// A recipe loaded by name from a VFX JSON file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecipeId(
    /// Index in the owning effect registry. Look it up with [`Vfx::recipe`].
    pub u32,
);

/// Where an instance is placed. Rig and socket anchors resolve against the final animated
/// pose each frame, so the effect follows the figure; the others are world positions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Anchor {
    /// Fixes the effect at a world position.
    Point(
        /// World x, y and z coordinates in metres.
        Vec3,
    ),
    /// Places the effect on the world plane at zero elevation.
    Ground(
        /// Ground coordinates mapped to world x and z, in metres.
        Vec2,
    ),
    /// The root of a rig's body, on the ground when `ground` is set.
    RigBody {
        /// Rig whose animated root supplies the anchor transform.
        rig: RigId,
        /// Set the root's world y coordinate to zero while preserving orientation.
        ground: bool,
    },
    /// Follows an attachment point in the final animated pose.
    Socket {
        /// Owner of the socket and source of model scale.
        rig: RigId,
        /// Attachment to resolve on the rig each frame.
        socket: SocketId,
        /// Face along the socket's horizontal forward projection. Keep the socket rotation
        /// if that projection has no usable direction.
        upright: bool,
    },
    /// Follows a rig root with a vertical offset and identity rotation.
    AboveRig {
        /// Rig whose animated root supplies position and scale.
        rig: RigId,
        /// Offset along world Y in metres.
        height: f32,
    },
    /// Orients an effect along a span and supplies its length.
    Segment {
        /// World-space start and effect origin.
        from: Vec3,
        /// World-space endpoint used to determine direction and length.
        to: Vec3,
    },
    /// Places a radial effect around a world point.
    Area {
        /// World-space center of the affected region.
        center: Vec3,
        /// Extent in metres from the center to the edge.
        radius: f32,
    },
    /// Faces along a velocity vector without integrating motion.
    Velocity {
        /// Current world position in metres.
        pos: Vec3,
        /// World velocity used only for its direction.
        vel: Vec3,
    },
}

/// Appearance and lifetime overrides for one spawn. A seed makes a recipe's random choices
/// reproducible, which capture tools rely on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpawnParams {
    /// Initial linear RGB for cue-colored layers, falling back to the first accent.
    pub color: Option<Rgb>,
    /// Two linear RGB palette entries available to recipe layers, white by default.
    pub accent: [Rgb; 2],
    /// A colour a recipe can name with the `tint` colour keyword.
    pub tint: Rgb,
    /// Initial size in metres for layers driven by instance size.
    pub size: f32,
    /// Positive finite lifetime override in seconds. Invalid or absent overrides use the recipe
    /// duration.
    pub life: Option<f32>,
    /// Rig providing the source timeline for layer clocks.
    pub source: Option<RigId>,
    /// Rig providing the target timeline for layer clocks.
    pub target: Option<RigId>,
    /// Starting value for reproducible particle variation.
    pub seed: u32,
}

impl Default for SpawnParams {
    fn default() -> Self {
        Self {
            color: None,
            accent: [[1.0; 3]; 2],
            tint: [1.0; 3],
            size: 1.0,
            life: None,
            source: None,
            target: None,
            seed: 0,
        }
    }
}

/// Per-frame values for a kept instance: size, optional colour and progress from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveParams {
    /// Current size in metres for layers that use the live scale.
    pub size: f32,
    /// Override the cue's linear RGB this frame, falling back to spawn color then the first
    /// accent.
    pub color: Option<Rgb>,
    /// Fill fraction for indicator layers, from zero to one.
    pub progress: f32,
}

impl Default for LiveParams {
    fn default() -> Self {
        Self {
            size: 1.0,
            color: None,
            progress: 0.0,
        }
    }
}

/// The ground shape a [`Telegraph`] draws: circle, ring, cone, line, dash or rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// Geometry and team edge prepared by [`Telegraph::from_footprint`].
    Footprint {
        /// Shader geometry derived from the ability footprint.
        profile: IndicatorProfile,
        /// Linear RGB for the bright team outline.
        edge: Rgb,
    },
    /// A filled circular footprint on the ground.
    Circle {
        /// Distance from center to edge in metres.
        radius: f32,
    },
    /// A circular band that fills the center when its effective width reaches the outer radius.
    Ring {
        /// Outer radius in metres.
        radius: f32,
        /// Thickness measured inward from the outer edge in metres.
        width: f32,
    },
    /// A sector centered on the indicator's direction.
    Cone {
        /// Distance from apex to outer arc in metres.
        range: f32,
        /// Full opening angle in radians.
        arc: f32,
    },
    /// A line indicator along the aim direction.
    Line {
        /// Span along the aim direction in metres.
        length: f32,
        /// Lateral reach on each side in metres, capped at half the line length.
        half_width: f32,
    },
    /// A directional dash indicator.
    Dash {
        /// Forward extent in metres.
        length: f32,
        /// Maximum half-width of the arrowhead in metres.
        half_width: f32,
    },
    /// A rectangular area aligned with the aim direction.
    Rect {
        /// Longitudinal span in metres.
        length: f32,
        /// Half the sideways span in metres.
        half_width: f32,
    },
}

/// Shader shape number, span and secondary dimension.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IndicatorProfile([f32; 3]);

impl Shape {
    fn profile(self) -> IndicatorProfile {
        IndicatorProfile(match self {
            Self::Footprint { profile, .. } => return profile,
            Self::Circle { radius } => [10., radius, 0.],
            Self::Ring { radius, width } => [11., radius, width],
            Self::Cone { range, arc } => [12., range, arc * 0.5],
            Self::Line { length, half_width } => [13., length, half_width],
            Self::Dash { length, half_width } => [14., length, half_width],
            Self::Rect { length, half_width } => [15., length, half_width],
        })
    }
}

/// A ground indicator submitted for one frame, with its own fill and outline colours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Telegraph {
    /// Ground footprint and its dimensions.
    pub shape: Shape,
    /// Reference point in world x and z metres.
    pub origin: Vec2,
    /// Ground-plane aim vector in world x and z order.
    pub direction: Vec2,
    /// Progress of the fill sweep, clamped to zero through one.
    pub fill: f32,
    /// Stroke width in metres, with a rendering minimum of 0.001.
    pub outline: f32,
    /// Linear RGB of the wash inside the indicator.
    pub color: Rgb,
    /// Alpha multiplier for fill and stroke. Zero hides both and one preserves their shader opacity.
    pub opacity: f32,
}

/// Identifies a live effect instance. Once it ends, [`Vfx::keep`] reports the stale
/// handle through [`HandleStatus`] and [`Vfx::stop`] leaves the pool unchanged.
pub type VfxHandle = Handle<Instance>;

/// Runtime state behind a [`VfxHandle`], including per-layer clocks and the last resolved anchor.
pub struct Instance {
    recipe: Option<RecipeId>,
    priority: Priority,
    anchor: Anchor,
    resolved: Option<Anchored>,
    spawn: SpawnParams,
    live: LiveParams,
    overlap_gain: Option<f32>,
    tint_alpha: f32,
    life: f32,
    age: f32,
    layer_ages: [f32; MAX_LAYERS],
    beam_lengths: [Option<BeamLength>; MAX_LAYERS],
    beam_length: Option<BeamLength>,
    /// Where each trail layer has been, on that layer's own clock.
    trails: Vec<Trail>,
    /// Where the emitters with world-space particles were.
    paths: Vec<gpu::Path>,
    fresh: bool,
    kept: bool,
    released: Option<f32>,
    holder: Holder,
    /// Drawn for a retained effect: `life` does not end it, as for a looping recipe.
    endless: bool,
}

/// Who holds an instance on screen. Evicting a held instance counts in
/// [`VfxStats::held_evictions`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Holder {
    /// A one-shot, or an instance fading out after its release.
    Nobody,
    /// The presenter keeps it with [`Vfx::keep`].
    Presenter,
    /// It draws a retained effect, which keeps it with no calls.
    Retained,
}

/// A retained effect (client spec 5.5): a recipe the engine keeps on screen at an anchor
/// until [`Vfx::release_retained`] or [`Vfx::stop_retained`]. Pool pressure may evict the
/// instance that draws it; the engine spawns one again when a slot frees.
pub struct Retained {
    recipe: RecipeId,
    priority: Priority,
    anchor: Anchor,
    spawn: SpawnParams,
    live: LiveParams,
    /// The instance drawing it, or a stale or invalid handle while it waits for a slot.
    instance: VfxHandle,
}

/// Identifies a retained request across eviction and respawn of its drawing instance.
pub type RetainedHandle = Handle<Retained>;

#[derive(Clone, Copy, Debug, PartialEq)]
/// Presenter operations recorded by [`Vfx::observer`], including the handles assigned at spawn.
pub enum VfxCall {
    /// Records a new instance request and its admission result.
    Spawn(
        /// Requested registry entry, possibly unknown.
        RecipeId,
        /// Initial placement of this instance.
        Anchor,
        /// Appearance, lifetime and random seed at spawn.
        SpawnParams,
        /// Assigned instance handle, invalid if admission
        /// failed.
        VfxHandle,
    ),
    /// Recorded only when the handle was live.
    Keep(
        /// Live instance kept for this frame.
        VfxHandle,
        /// Replacement placement for the instance.
        Anchor,
        /// Appearance and progress at the time of the keep.
        LiveParams,
    ),
    /// Requests immediate removal of an instance.
    Stop(
        /// Instance named by the caller, possibly already stale.
        VfxHandle,
    ),
    /// Records a persistent request that can survive instance eviction.
    SpawnRetained(
        /// Recipe to recreate when capacity returns.
        RecipeId,
        /// Placement retained between updates.
        Anchor,
        /// Initial overrides kept for respawns.
        SpawnParams,
        /// Optional admission priority overriding the recipe default.
        Option<Priority>,
        /// Assigned request handle, invalid if refused.
        RetainedHandle,
    ),
    /// This and the two below are recorded only when the handle was live.
    UpdateRetained(
        /// Live retained request being changed.
        RetainedHandle,
        /// New placement to keep across frames.
        Anchor,
        /// Updated appearance and progress for the retained
        /// effect.
        LiveParams,
    ),
    /// Ends retention and lets the effect release normally.
    ReleaseRetained(
        /// Live request whose instance may now fade.
        RetainedHandle,
    ),
    /// Cancels retention and stops the drawing instance immediately.
    StopRetained(
        /// Live retained request to discard.
        RetainedHandle,
    ),
    /// Submits a ground indicator for this frame.
    Telegraph(
        /// Geometry, style and progress of the submitted indicator.
        Telegraph,
    ),
    /// Queues geometry for a single frame.
    Quad(
        /// Complete quad including its shader inputs and queue.
        Quad,
    ),
}

#[derive(Clone, Copy)]
struct Anchored {
    position: Vec3,
    rotation: Quat,
    model_scale: Vec3,
    radius: Option<f32>,
    length: Option<f32>,
}

impl Anchored {
    fn point(position: Vec3) -> Self {
        Self {
            position,
            rotation: Quat::IDENTITY,
            model_scale: Vec3::ONE,
            radius: None,
            length: None,
        }
    }

    fn transform(xf: Affine3A) -> Self {
        let (model_scale, rotation, position) = xf.to_scale_rotation_translation();
        Self {
            model_scale,
            rotation,
            ..Self::point(position)
        }
    }

    fn facing(self, forward: Vec3, upright: bool) -> Self {
        let forward = if upright {
            forward.with_y(0.0)
        } else {
            forward
        };
        if let Some(forward) = forward.try_normalize() {
            let right = forward.cross(Vec3::Y).try_normalize().unwrap_or(Vec3::X);
            let up = right.cross(forward);
            Self {
                rotation: Quat::from_mat3(&glam::Mat3::from_cols(right, up, -forward)),
                ..self
            }
        } else {
            self
        }
    }

    fn resolve(anchor: Anchor, sockets: &dyn Sockets) -> Option<Self> {
        Some(match anchor {
            Anchor::Point(pos) => Self::point(pos),
            Anchor::Ground(pos) => Self::point(Vec3::new(pos.x, 0.0, pos.y)),
            Anchor::RigBody { rig, ground } => {
                let root = Self::transform(sockets.root(rig)?);
                if ground {
                    Self {
                        position: root.position.with_y(0.0),
                        ..root
                    }
                } else {
                    root
                }
            }
            Anchor::AboveRig { rig, height } => {
                let root = Self::transform(sockets.root(rig)?);
                Self {
                    position: root.position + Vec3::Y * height,
                    rotation: Quat::IDENTITY,
                    ..root
                }
            }
            Anchor::Socket {
                rig,
                socket,
                upright,
            } => {
                let mut socket = Self::transform(sockets.socket(rig, socket)?);
                socket.model_scale = Self::transform(sockets.root(rig)?).model_scale;
                if upright {
                    socket.facing(socket.forward(), true)
                } else {
                    socket
                }
            }
            Anchor::Area { center, radius } => Self {
                radius: Some(radius),
                ..Self::point(center)
            },
            Anchor::Segment { from, to } => Self {
                length: Some(from.distance(to)),
                ..Self::point(from).facing(to - from, false)
            },
            Anchor::Velocity { pos, vel } => Self::point(pos).facing(vel, false),
        })
    }

    fn forward(self) -> Vec3 {
        self.rotation * Vec3::NEG_Z
    }
}

#[derive(Clone, Copy)]
struct BeamLength {
    from: f32,
    target: f32,
    duration: f32,
    elapsed: f32,
}

impl BeamLength {
    fn current(self) -> f32 {
        if self.duration <= 0.0 {
            return self.target;
        }
        self.from
            .lerp(self.target, (self.elapsed / self.duration).min(1.0))
    }

    fn update(span: &mut Option<Self>, target: f32, duration: f32, dt: f32) {
        amper_client_core::heap_scope!(Vfx);
        let length = span.get_or_insert(Self {
            from: target,
            target,
            duration,
            elapsed: 0.0,
        });
        if length.target != target {
            *length = Self {
                from: length.current(),
                target,
                duration,
                elapsed: 0.0,
            };
        }
        length.elapsed = (length.elapsed + dt).min(duration.max(0.0));
    }
}

#[derive(Clone, Copy, Default)]
struct TrailPoint {
    tip: Option<Vec3>,
    position: Vec3,
    /// The layer's age when the anchor was here.
    age: f32,
}

/// The recent anchor samples of one trail layer.
#[derive(Default)]
struct Trail {
    layer: usize,
    points: [TrailPoint; TRAIL_SAMPLES],
    next: usize,
    len: usize,
}

impl Trail {
    /// Adds a sample. The newest one moves with the anchor until it is far enough from the one
    /// before it, so the samples always span `seconds` of the layer's clock.
    fn append(&mut self, point: TrailPoint, seconds: f32) {
        let newest = (self.next + TRAIL_SAMPLES - 1) % TRAIL_SAMPLES;
        let last = self.points[newest];
        if self.len > 0
            && (point.age == last.age
                || (point.tip == last.tip
                    && point.position.distance_squared(last.position) < 0.000001))
        {
            return;
        }
        let before = self.points[(newest + TRAIL_SAMPLES - 1) % TRAIL_SAMPLES];
        if self.len >= 2 && last.age - before.age < seconds / (TRAIL_SAMPLES - 2) as f32 {
            self.points[newest] = point;
            return;
        }
        self.points[self.next] = point;
        self.next = (self.next + 1) % TRAIL_SAMPLES;
        self.len = (self.len + 1).min(TRAIL_SAMPLES);
    }

    fn iter(&self) -> impl Iterator<Item = TrailPoint> + '_ {
        let first = (self.next + TRAIL_SAMPLES - self.len) % TRAIL_SAMPLES;
        (0..self.len).map(move |i| self.points[(first + i) % TRAIL_SAMPLES])
    }
}

#[derive(Clone, Copy)]
struct LayerFrame {
    age: f32,
    progress: f32,
    release: f32,
    overlap_gain: f32,
    tint: [f32; 4],
    queue: i32,
    explicit_queue: bool,
}

fn scale_rgb(mut color: [f32; 4], gain: f32) -> [f32; 4] {
    for channel in &mut color[..3] {
        *channel *= gain;
    }
    color
}

impl Instance {
    fn new(recipe: &Recipe, id: Option<RecipeId>, at: Anchor, p: &SpawnParams, age: f32) -> Self {
        let mut layer_ages = [0.0; MAX_LAYERS];
        for (layer_age, layer) in layer_ages.iter_mut().zip(&recipe.layers) {
            *layer_age = age * layer.common().time_scale;
        }
        Self {
            recipe: id,
            priority: recipe.priority,
            anchor: at,
            resolved: None,
            spawn: *p,
            live: LiveParams {
                size: p.size,
                color: p.color,
                ..LiveParams::default()
            },
            life: p
                .life
                .filter(|s| s.is_finite() && *s > 0.0)
                .unwrap_or(recipe.life),
            age,
            layer_ages,
            beam_lengths: [None; MAX_LAYERS],
            beam_length: None,
            // One exact allocation when the effect starts, none while it plays.
            trails: Vec::with_capacity(
                recipe
                    .layers
                    .iter()
                    .filter(|layer| matches!(layer, Layer::Trail(_)))
                    .count(),
            ),
            paths: Vec::new(),
            fresh: true,
            kept: true,
            released: None,
            overlap_gain: None,
            tint_alpha: 1.0,
            holder: Holder::Nobody,
            endless: false,
        }
    }

    /// Adds the anchor to the history of every trail layer whose clock has moved.
    fn record_trails(&mut self, recipe: &Recipe, position: Vec3, tip: Option<Vec3>) {
        for (index, layer) in recipe.layers.iter().enumerate() {
            let Layer::Trail(layer) = layer else { continue };
            let slot = self
                .trails
                .iter()
                .position(|trail| trail.layer == index)
                .unwrap_or_else(|| {
                    self.trails.push(Trail {
                        layer: index,
                        ..Trail::default()
                    });
                    self.trails.len() - 1
                });
            self.trails[slot].append(
                TrailPoint {
                    tip,
                    position,
                    age: self.layer_ages[index],
                },
                layer.common.seconds.unwrap_or(DEFAULT_TRAIL_SECONDS),
            );
        }
    }

    fn retained(recipes: &IdMap<String, Recipe>, held: &Retained) -> Self {
        let id = known(recipes, held.recipe);
        Self {
            priority: held.priority,
            live: held.live,
            holder: Holder::Retained,
            endless: true,
            ..Self::new(definition(recipes, id), id, held.anchor, &held.spawn, 0.0)
        }
    }

    fn color(&self, color: Color) -> [f32; 4] {
        let rgb = match color {
            Color::Linear(rgba) => return rgba,
            Color::White => [1.0; 3],
            Color::Cue => self
                .live
                .color
                .or(self.spawn.color)
                .unwrap_or(self.spawn.accent[0]),
            Color::Accent(index) => self.spawn.accent[index],
            Color::Tint => self.spawn.tint,
        };
        [rgb[0], rgb[1], rgb[2], 1.0]
    }
}

// Preserve the recorder's placeholder handles for callers that submit a numeric ID
// before the recipe data arrives. These instances have a lifetime and no layers.
static PLACEHOLDER: Recipe = Recipe {
    light_curve: None,
    disable_light: false,
    tip_socket: None,
    decal_limit: None,
    recipe: String::new(),
    anchor: String::new(),
    clock: Clock::World,
    life: 0.4,
    priority: Priority::Ambient,
    layers: Vec::new(),
    draw_order: recipe::Order::Default,
    release: None,
    state_bound: false,
    looping: false,
};

fn definition(recipes: &IdMap<String, Recipe>, id: Option<RecipeId>) -> &Recipe {
    id.and_then(|id| recipes.get_index(id.0 as usize))
        .map_or(&PLACEHOLDER, |(_, recipe)| recipe)
}

/// `r` if a recipe is registered under it; spawning anything else draws the placeholder.
fn known(recipes: &IdMap<String, Recipe>, r: RecipeId) -> Option<RecipeId> {
    ((r.0 as usize) < recipes.len()).then_some(r)
}

/// Puts an instance of `priority` in the pool, building it only once it has a slot. A full
/// pool first evicts one instance of a lower priority: the lowest, and among equals the one
/// spawned first (`active` is in spawn order). With nothing lower, the newcomer is refused.
fn admit(
    instances: &mut Pool<Instance>,
    active: &mut Vec<VfxHandle>,
    stats: &mut VfxStats,
    priority: Priority,
    instance: impl FnOnce() -> Instance,
) -> Option<VfxHandle> {
    if instances.len() == instances.capacity() {
        let (_, index) = active
            .iter()
            .enumerate()
            .filter_map(|(index, &handle)| {
                let other = instances.get(handle)?;
                (other.priority < priority).then_some((other.priority, index))
            })
            .min()?;
        let evicted = instances.remove(active.remove(index));
        stats.evictions += 1;
        if evicted.is_some_and(|evicted| evicted.holder != Holder::Nobody) {
            stats.held_evictions += 1;
        }
    }
    let handle = instances.insert(instance())?;
    active.push(handle);
    Some(handle)
}

impl Recipe {
    /// Strict validation also rejects unknown box materials in an unfiltered recipe.
    fn validate(&self, path: &DataPath) -> Result<(), Error> {
        if self.recipe.is_empty()
            || self.anchor.is_empty()
            || (self.layers.is_empty() && self.light_curve.is_none())
            || self.light_curve.is_some_and(|curve| !curve.valid())
            || self.decal_limit.is_some_and(|n| {
                n == 0
                    || self.looping
                    || self.is_bound()
                    || !self.layers.iter().all(|l| matches!(l, Layer::Decal(_)))
            })
            || self.layers.len() > MAX_LAYERS
            || !self.life.is_finite()
            || self.life <= 0.0
            || self.release.is_some_and(|s| !s.is_finite() || s < 0.0)
        {
            return Err(path.error(format!("invalid VFX recipe {}", self.recipe)));
        }
        for layer in &self.layers {
            layer
                .validate()
                .map_err(|e| path.error(format!("{}: {e}", self.recipe)))?;
        }
        Ok(())
    }

    fn is_bound(&self) -> bool {
        self.state_bound
            || self
                .layers
                .iter()
                .any(|layer| matches!(layer, Layer::Mesh(mesh) if mesh.state_bound()))
    }

    /// Takes over the models of `old`. `prepared`: models were installed already, so a mesh
    /// without one stays invisible until a restart.
    fn reuse_meshes(&mut self, old: &Self, prepared: bool) {
        let mut previous: Vec<_> = old
            .layers
            .iter()
            .filter_map(|layer| match layer {
                Layer::Mesh(mesh) => Some((mesh.as_ref(), false)),
                _ => None,
            })
            .collect();
        if !prepared && previous.iter().all(|(mesh, _)| mesh.models.is_empty()) {
            return;
        }

        // Match appearances before assigning any fallback, so a moved layer
        // keeps its own models even when another layer changed.
        let mut edited = Vec::new();
        for layer in &mut self.layers {
            let Layer::Mesh(mesh) = layer else { continue };
            let queue = mesh.common.queue(self.draw_order);
            let same = previous
                .iter_mut()
                .filter(|(prior, _)| {
                    prior.visual == mesh.visual && prior.common.queue(old.draw_order) == queue
                })
                .min_by_key(|(_, used)| *used);
            if let Some((prior, used)) = same {
                *used = true;
                mesh.models.clone_from(&prior.models);
                mesh.restart_required = prior.restart_required;
            } else {
                edited.push(mesh);
            }
        }
        let warned = previous.iter().any(|(mesh, _)| mesh.restart_required);
        let mut remaining = previous.into_iter().filter(|(_, used)| !used);
        let restart = !edited.is_empty();
        for mesh in edited {
            if let Some((prior, _)) = remaining.next() {
                mesh.models.clone_from(&prior.models);
            }
            mesh.restart_required = true;
        }
        if restart && !warned {
            log::warn!(
                "VFX recipe {:?} changed its meshes. Restart to show the change.",
                self.recipe
            );
        }
    }

    fn release_seconds(&self) -> f32 {
        self.release.unwrap_or(0.09)
    }

    fn layer_frame(&self, instance: &Instance, index: usize) -> Option<LayerFrame> {
        let layer = self.layers[index].common();
        let age = instance.layer_ages[index] - layer.delay;
        if age < 0.0 || layer.seconds.is_some_and(|seconds| age >= seconds) {
            return None;
        }
        let lifetime = layer.seconds.unwrap_or(instance.life);
        let release = instance.released.map_or(1.0, |time| {
            (1.0 - time / self.release_seconds().max(f32::EPSILON)).clamp(0.0, 1.0)
        });
        let mut tint = instance.color(layer.color);
        tint[3] *= layer.tint_alpha * instance.tint_alpha;
        let queue = layer.queue(self.draw_order);
        let overlap_gain =
            if queue < OVERLAY_QUEUE && !matches!(self.layers[index], Layer::Telegraph(_)) {
                instance.overlap_gain.unwrap_or(1.)
            } else {
                1.
            };
        Some(LayerFrame {
            age,
            progress: (age / lifetime).clamp(0.0, 1.0),
            release,
            tint: scale_rgb(tint, overlap_gain),
            overlap_gain,
            queue,
            explicit_queue: layer.queue.is_some(),
        })
    }
}

/// Cumulative counts for this VFX pool and its quad budgets.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VfxStats {
    /// Spawns refused by a full pool, and retained effects refused by a full retained table.
    pub dropped_spawns: u64,
    /// Instances displaced to admit other effects or enforce a decal limit.
    pub evictions: u64,
    /// Evictions of held instances: ones the presenter keeps with [`Vfx::keep`] and has not
    /// released, and the instances of retained effects. Also counted in `evictions`.
    pub held_evictions: u64,
    /// Instances spawned again for retained effects, after an eviction or a wait for a slot.
    pub retained_respawns: u64,
    /// Accepted spawns that used a placeholder because the recipe was unknown.
    pub placeholders: u64,
    /// Quads below [`OVERLAY_QUEUE`] dropped for lack of space or displaced by higher-priority quads.
    pub dropped_quads: u64,
    /// Budget drops for immediate indicators and gameplay-priority quads.
    pub dropped_telegraphs: u64,
}

/// Screen-space density budget for cosmetic recipe layers, independent of bloom.
#[derive(Clone, Copy, Debug)]
pub struct Overlap {
    /// First protected priority.
    pub primary: Priority,
    /// Anchor influence radius in normalized device coordinates.
    pub radius: f32,
    /// Minimum retained linear intensity.
    pub floor: f32,
    /// Response time in seconds.
    pub seconds: f32,
}
impl Overlap {
    /// Opt-in settings for the active rendering tier.
    pub fn for_preset(preset: amper_render::Preset) -> Self {
        Self {
            primary: Priority::Major,
            radius: 0.18,
            floor: if preset == amper_render::Preset::Mobile {
                0.15
            } else {
                0.2
            },
            seconds: 0.08,
        }
    }
    /// Smooth radial weight of another projected center.
    pub fn coverage(self, distance_squared: f32) -> f32 {
        let x = (1. - distance_squared / self.radius.max(0.001).powi(2)).clamp(0., 1.);
        x * x * (3. - 2. * x)
    }
    /// Linear RGB multiplier for a recipe or manually drawn effect.
    pub fn gain(self, priority: Priority, neighbors: f32) -> f32 {
        if priority >= self.primary {
            return 1.;
        }
        let floor = self.floor.clamp(0., 1.);
        floor + (1. - floor) / (1. + neighbors.max(0.) * 0.5)
    }
    fn smooth(self, previous: f32, target: f32, dt: f32) -> f32 {
        target + (previous - target) * (-dt.max(0.) / self.seconds.max(0.001)).exp()
    }
}

/// The effects runtime. Load recipes and meshes at startup, spawn and keep instances during
/// play, then call [`Vfx::update`] and [`Vfx::submit_scene`] once per frame.
pub struct Vfx {
    overlap: Option<(Overlap, Mat4)>,
    centers: Vec<(VfxHandle, Vec2)>,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    recipe_files: std::collections::BTreeSet<std::path::PathBuf>,
    recipes: IdMap<String, Recipe>,
    warned_box_materials: std::collections::BTreeSet<(String, String)>,
    /// Whether [`Vfx::prepare_meshes`] has installed the models of the loaded recipes.
    meshes_prepared: bool,
    instances: Pool<Instance>,
    /// Live instance handles in spawn order, the order eviction takes among equals.
    active: Vec<VfxHandle>,
    retained: Pool<Retained>,
    mesh_draws: Vec<mesh::MeshDraw>,
    lights: Vec<PointLight>,
    effect_lights: EffectLights,
    effect_settings: EffectLightSettings,
    effect_view: Mat4,
    pending_quads: Vec<Quad>,
    /// Pending quads at or after this index are known to be gameplay quads. A full queue
    /// looks for a cosmetic quad to give up only below it, so the search is linear per frame.
    pending_gameplay_from: usize,
    frame_quads: Vec<Quad>,
    quad_game: batch::FrameData,
    pending_quad_game: batch::FrameData,
    pending_telegraphs: Vec<Telegraph>,
    frame_telegraphs: Vec<Telegraph>,
    batch: batch::Batch,
    compute: gpu::Emitters,
    stats: VfxStats,
    /// Receives [`VfxCall`] records for capture and playback tools.
    pub observer: Observer<VfxCall>,
}

impl Default for Vfx {
    fn default() -> Self {
        Self::with_capacity(if cfg!(target_arch = "wasm32") {
            256
        } else {
            512
        })
    }
}

impl Vfx {
    /// Applies to built-in bursts, streams and volumes simulated on the CPU.
    /// GPU simulation ignores lighting and soft intersection fades.
    pub fn set_particle_settings(&mut self, settings: ParticleSettings) {
        self.batch.particles = settings;
    }

    /// A pool of `instances` effects, and room for as many retained effects.
    pub fn with_capacity(instances: usize) -> Self {
        amper_client_core::heap_scope!(Vfx);
        Self {
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            recipe_files: Default::default(),
            overlap: None,
            centers: Vec::new(),
            recipes: IdMap::new(),
            warned_box_materials: Default::default(),
            meshes_prepared: false,
            instances: Pool::with_capacity(instances),
            active: Vec::with_capacity(instances),
            retained: Pool::with_capacity(instances),
            mesh_draws: Vec::with_capacity(instances.saturating_mul(8)),
            lights: Vec::with_capacity(LIGHT_CAPACITY),
            effect_lights: EffectLights::default(),
            effect_settings: EffectLightSettings::default(),
            effect_view: Mat4::IDENTITY,
            pending_quads: Vec::with_capacity(QUAD_CAPACITY),
            pending_gameplay_from: QUAD_CAPACITY,
            frame_quads: Vec::with_capacity(QUAD_CAPACITY),
            quad_game: batch::FrameData::default(),
            pending_quad_game: batch::FrameData::default(),
            pending_telegraphs: Vec::with_capacity(QUAD_CAPACITY),
            frame_telegraphs: Vec::with_capacity(QUAD_CAPACITY),
            compute: Default::default(),
            batch: batch::Batch::new(QUAD_CAPACITY),
            stats: VfxStats::default(),
            observer: Observer::default(),
        }
    }

    /// CPU heap reserved for effects, recipes, queued draws and batched rendering.
    pub fn pool_bytes(&self) -> usize {
        use amper_client_core::{map_entry_bytes, vec_bytes};

        self.instances.reserved_bytes()
            + self
                .instances
                .iter()
                .map(|instance| {
                    vec_bytes(&instance.trails)
                        + vec_bytes(&instance.paths)
                        + instance
                            .paths
                            .iter()
                            .map(gpu::Path::cpu_bytes)
                            .sum::<usize>()
                })
                .sum::<usize>()
            + vec_bytes(&self.active)
            + vec_bytes(&self.centers)
            + self.retained.reserved_bytes()
            + vec_bytes(&self.mesh_draws)
            + vec_bytes(&self.lights)
            + self.effect_lights.reserved_bytes()
            + vec_bytes(&self.pending_quads)
            + vec_bytes(&self.frame_quads)
            + vec_bytes(&self.pending_telegraphs)
            + vec_bytes(&self.frame_telegraphs)
            + map_entry_bytes(&self.recipes)
            + self
                .recipes
                .iter()
                .map(|(name, recipe)| name.capacity() + recipe.cpu_bytes())
                .sum::<usize>()
            + self
                .warned_box_materials
                .iter()
                .map(|(recipe, name)| {
                    size_of::<(String, String)>() + recipe.capacity() + name.capacity()
                })
                .sum::<usize>()
            + self.batch.cpu_bytes()
    }

    /// Re-read a known disk bundle. load_recipes validates all entries before
    /// updating the name-indexed map, preserving existing recipe IDs.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub fn reload_recipes(&mut self, path: &std::path::Path) -> Result<(), Error> {
        if self.recipe_files.contains(path) {
            self.load_recipes(&DataPath::new(path))?;
        }
        Ok(())
    }

    /// Load one JSON recipe, an array, or an object with a `recipes` array. Validate the
    /// whole batch before replacing entries by name. Lifetime must be finite and positive
    /// in seconds. Only unbound, non-looping decal-only recipes can set a positive
    /// `decal_limit` count. Omit it for no per-recipe cap.
    ///
    /// A mesh box with an unknown material is skipped with one warning per recipe and name.
    /// Mesh material slots default to `"blend":"additive"`. Use `alpha_over` for
    /// premultiplied surface colour and coverage, including dark smoke. The legacy
    /// `alpha` mode adds 0.30 to emission and still composites additively.
    /// Except with `alpha_over`, pixels darker than about `#2B2B2B` take the
    /// layer tint, or orange if the tint is also that dark.
    ///
    /// Reloads reuse prepared models. Restart after editing mesh geometry,
    /// materials or the draw queue to replace the previous models.
    ///
    /// Optional `emission_limit` must be finite and positive. Outside Medium it caps
    /// the opaque brightness multiplier (normally 1.28) or the brightest additive
    /// RGB channel before coverage, scaling all channels together. Medium keeps its
    /// built-in limits. The `alpha_over` path ignores emission.
    pub fn load_recipes(&mut self, path: &DataPath) -> Result<(), Error> {
        amper_client_core::heap_scope!(Vfx);
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Document {
            One(Recipe),
            Many(Vec<Recipe>),
            Bundle { recipes: Vec<Recipe> },
        }
        let mut recipes = match path.json()? {
            Document::One(recipe) => vec![recipe],
            Document::Many(recipes) | Document::Bundle { recipes } => recipes,
        };
        let mut skipped = std::collections::BTreeSet::new();
        for r in &mut recipes {
            for layer in &mut r.layers {
                if let Layer::Mesh(mesh) = layer {
                    mesh.skip_unknown_boxes(|name| {
                        skipped.insert((r.recipe.clone(), name.to_owned()));
                    });
                }
            }
            r.validate(path)?;
        }
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        if path.embedded_bytes().is_none() {
            self.recipe_files
                .insert(std::path::absolute(path.as_path())?);
        }
        for (recipe, name) in skipped.difference(&self.warned_box_materials) {
            log::warn!("VFX recipe {recipe:?} skips mesh boxes with unknown material {name:?}");
        }
        self.warned_box_materials.extend(skipped);
        for mut r in recipes {
            if let Some(old) = self.recipes.get(&r.recipe) {
                r.reuse_meshes(old, self.meshes_prepared);
            }
            self.recipes.insert(r.recipe.clone(), r);
        }
        Ok(())
    }

    /// Registers a recipe built in code under `name`, replacing one of that name, and
    /// returns the ID [`spawn`](Self::spawn) takes. A game with no recipe files defines its
    /// dust, sparks and weather this way.
    pub fn define_recipe(&mut self, name: &str, desc: RecipeDesc) -> Result<RecipeId, Error> {
        amper_client_core::heap_scope!(Vfx);
        let recipe = desc.build(name)?;
        let (index, _) = self.recipes.insert_full(name.into(), recipe);
        Ok(RecipeId(index as u32))
    }

    /// Looks up a loaded effect by name, yielding `None` for unknown recipes.
    pub fn recipe(&self, name: &str) -> Option<RecipeId> {
        self.recipes.get_index_of(name).map(|i| RecipeId(i as u32))
    }

    /// Installs each distinct loaded mesh appearance into the renderer's material modules.
    /// Reserve the returned range of model IDs for VFX. Missing names are returned for diagnostics.
    pub fn prepare_meshes(
        &mut self,
        setup: &mut RenderSetup,
        mut next_model_id: u32,
        mut asset: impl FnMut(&str) -> Result<Option<Model>, Error>,
    ) -> Result<(u32, Vec<String>), Error> {
        amper_client_core::heap_scope!(Vfx);
        let mut registered = Vec::new();
        let mut missing = Vec::new();
        let mut assets = IdMap::<String, Option<Model>>::new();
        for recipe in self.recipes.values_mut() {
            for layer in &mut recipe.layers {
                let Layer::Mesh(mesh) = layer else { continue };
                mesh.restart_required = false;
                let layer_queue = mesh.common.queue(recipe.draw_order);
                if let Some((_, _, models)) = registered
                    .iter()
                    .find(|(visual, queue, _)| *visual == &mesh.visual && *queue == layer_queue)
                {
                    mesh.models = Vec::<amper_render::ModelId>::clone(models);
                    continue;
                }
                let model = if let Some(name) = &mesh.visual.asset {
                    if !assets.contains_key(name) {
                        let model = asset(name)?;
                        if model.is_none() {
                            missing.push(name.clone());
                        }
                        assets.insert(name.clone(), model);
                    }
                    assets[name].as_ref()
                } else {
                    None
                };
                mesh.models =
                    mesh::register(&mesh.visual, model, setup, layer_queue, &mut next_model_id)?;
                if !mesh.models.is_empty() {
                    setup.prewarm(&[]);
                }
                registered.push((&mesh.visual, layer_queue, mesh.models.clone()));
            }
        }
        self.meshes_prepared = true;
        Ok((next_model_id, missing))
    }

    /// The models [`prepare_meshes`](Self::prepare_meshes) registered for an effect, one per
    /// material slot of its meshes. Effects that look the same share them, so an id can come up
    /// more than once.
    pub fn recipe_models(
        &self,
        recipe: RecipeId,
    ) -> impl Iterator<Item = amper_render::ModelId> + '_ {
        self.recipes
            .get_index(recipe.0 as usize)
            .into_iter()
            .flat_map(|(_, recipe)| &recipe.layers)
            .filter_map(|layer| match layer {
                Layer::Mesh(mesh) => Some(&mesh.models),
                _ => None,
            })
            .flatten()
            .copied()
    }

    /// Frees the storage of GPU particles and the scene depth effects sample, for a system
    /// that is short of memory. The next frame makes both again and draws the same picture.
    pub fn release_view_memory(&mut self) {
        self.batch.release_depth(None);
        self.compute.release();
    }

    /// Registers an sRGB, tightly packed RGBA8 atlas or decal at load time. Keep both sides
    /// within 2048 pixels, which every device can hold. Effects with an image larger than the
    /// player's device allows are not drawn, and the log names it once.
    pub fn register_texture(
        &mut self,
        name: &str,
        size: [u32; 2],
        rgba: Vec<u8>,
    ) -> Result<TextureId, Error> {
        amper_client_core::heap_scope!(Vfx);
        self.batch.register_texture(name, size, rgba)
    }

    /// Registers a game fragment function using the quad shader ABI.
    pub fn register_quad_shader(&mut self, name: &str, wgsl: &str) -> Result<ShaderId, Error> {
        amper_client_core::heap_scope!(Vfx);
        self.batch.register_shader(name, wgsl)
    }

    /// Upload registered atlases and exercise quad pipelines through the renderer's scene pass.
    /// Also builds particle pipelines for eligible recipes on devices with compute support.
    /// Call during loading, after registration and renderer creation, with its output format.
    pub fn warmup(
        &mut self,
        gpu: &GpuCx<'_>,
        renderer: &mut Renderer,
        output_format: wgpu::TextureFormat,
    ) -> Result<(), Error> {
        #[cfg(not(target_arch = "wasm32"))]
        let shaders = self.batch.shader_count();
        self.warmup_with(gpu, renderer, output_format, |submission| {
            #[cfg(not(target_arch = "wasm32"))]
            gpu.collector
                .wait_for_warmup(gpu.device, submission, shaders)?;
            #[cfg(target_arch = "wasm32")]
            let _ = submission;
            Ok(())
        })
    }

    /// Submit the VFX warm-up draw without waiting for GPU completion.
    /// The caller must track completion before declaring the renderer warm.
    pub fn submit_warmup(
        &mut self,
        gpu: &GpuCx<'_>,
        renderer: &mut Renderer,
        output_format: wgpu::TextureFormat,
    ) -> Result<wgpu::SubmissionIndex, Error> {
        self.warmup_with(gpu, renderer, output_format, Ok)
    }

    // Finish inside the heap scope while the temporary output view is still alive.
    fn warmup_with<T>(
        &mut self,
        gpu: &GpuCx<'_>,
        renderer: &mut Renderer,
        output_format: wgpu::TextureFormat,
        finish: impl FnOnce(wgpu::SubmissionIndex) -> Result<T, Error>,
    ) -> Result<T, Error> {
        amper_client_core::heap_scope!(Vfx);
        let output = gpu
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("VFX warmup output"),
                size: wgpu::Extent3d {
                    width: 64,
                    height: 64,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: output_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("VFX warmup"),
            });
        let particles =
            self.recipes.values().any(gpu::needs_pipelines) && gpu::Emitters::supported(gpu.device);
        let mut warmup = batch::Warmup(&mut self.batch, particles.then_some(&mut self.compute));
        let result = renderer.encode_warmup(
            gpu,
            &mut encoder,
            &output,
            &FrameGpu {
                time: FrameTime::default(),
                size: [64; 2],
                scene: &Scene::default(),
                palettes: &PaletteArena::new(1, 1),
                view_projection: Mat4::IDENTITY,
                view: None,
                eye: None,
                render_scale: 1.0,
            },
            SceneOverlays {
                vfx: Some(&mut warmup),
                ui: None,
            },
        );
        self.batch.clear();
        result?;
        finish(gpu.queue.submit([encoder.finish()]))
    }

    /// Starts a recipe at age zero. Unknown IDs use a placeholder and rejected spawns yield an
    /// invalid handle.
    pub fn spawn(&mut self, r: RecipeId, at: Anchor, p: &SpawnParams) -> VfxHandle {
        self.spawn_at_age(r, at, p, 0.0)
    }

    /// Starts a replay or capture at a specific presentation age.
    pub fn spawn_at_age(
        &mut self,
        r: RecipeId,
        at: Anchor,
        p: &SpawnParams,
        age: f32,
    ) -> VfxHandle {
        amper_client_core::heap_scope!(Vfx);
        let id = known(&self.recipes, r);
        let age = if age.is_finite() { age.max(0.0) } else { 0.0 };
        let recipe = definition(&self.recipes, id);
        if let Some(limit) = recipe.decal_limit {
            // Active handles are ordered oldest first, including after slot reuse.
            let mut matching = self
                .active
                .iter()
                .enumerate()
                .filter(|(_, h)| self.instances.get(**h).is_some_and(|i| i.recipe == id));
            if let Some((oldest, _)) = matching.next()
                && matching.count() >= limit - 1
            {
                self.instances.remove(self.active.remove(oldest));
                self.stats.evictions += 1;
            }
        }
        let handle = admit(
            &mut self.instances,
            &mut self.active,
            &mut self.stats,
            recipe.priority,
            || Instance::new(recipe, id, at, p, age),
        )
        .unwrap_or(Handle::INVALID);
        if handle == Handle::INVALID {
            self.stats.dropped_spawns += 1;
        } else {
            self.stats.placeholders += u64::from(id.is_none());
        }
        self.observer.emit(VfxCall::Spawn(r, at, *p, handle));
        handle
    }

    /// Refreshes a state-bound instance for this frame (5.5) and reports whether `h` still
    /// names it. A handle whose instance has ended (evicted by a higher-priority spawn,
    /// stopped, faded out after its release, or past its life) is [`HandleStatus::Stale`]
    /// and changes nothing, even when its slot now holds another instance: spawn again to
    /// show the effect, or use [`spawn_retained`](Self::spawn_retained), which does that
    /// itself. Only a live keep reaches the observer.
    pub fn keep(&mut self, h: VfxHandle, at: Anchor, p: &LiveParams) -> HandleStatus {
        amper_client_core::heap_scope!(Vfx);
        let Some(instance) = self.instances.get_mut(h) else {
            return self.instances.status(h);
        };
        instance.anchor = at;
        instance.live = *p;
        instance.kept = true;
        instance.released = None;
        if instance.holder == Holder::Nobody {
            instance.holder = Holder::Presenter;
        }
        self.observer.emit(VfxCall::Keep(h, at, *p));
        HandleStatus::Live
    }

    /// Changes the instance's alpha while preserving the presenter's RGB.
    pub fn set_tint_alpha(&mut self, h: VfxHandle, alpha: f32) {
        if let Some(instance) = self.instances.get_mut(h) {
            instance.tint_alpha = alpha.clamp(0.0, 1.0);
        }
    }

    /// Removes a live instance immediately without a release fade. The observer also records
    /// stale stop requests.
    pub fn stop(&mut self, h: VfxHandle) {
        amper_client_core::heap_scope!(Vfx);
        if self.instances.remove(h).is_some() {
            self.active.retain(|&handle| handle != h);
        }
        self.observer.emit(VfxCall::Stop(h));
    }

    /// Starts the recipe's release phase once and lets a held instance fade. Stale handles have
    /// no effect.
    pub fn release(&mut self, h: VfxHandle) {
        if let Some(instance) = self.instances.get_mut(h) {
            instance.kept = false;
            instance.released.get_or_insert(0.0);
            instance.holder = Holder::Nobody;
        }
    }

    /// Keeps `r` on screen at `at` until [`release_retained`](Self::release_retained) or
    /// [`stop_retained`](Self::stop_retained), with no call each frame (5.5). Its instance
    /// outlives the recipe's life like a looping one, and evicts and is evicted at
    /// `priority`, or the recipe's priority when `None`. If pool pressure evicts it, or
    /// there is no slot now, the engine spawns it again, from age zero, as soon as
    /// [`update`](Self::update) finds a slot. Returns [`Handle::INVALID`] when every
    /// retained slot is taken (counted in [`VfxStats::dropped_spawns`]).
    pub fn spawn_retained(
        &mut self,
        r: RecipeId,
        at: Anchor,
        p: &SpawnParams,
        priority: Option<Priority>,
    ) -> RetainedHandle {
        amper_client_core::heap_scope!(Vfx);
        let id = known(&self.recipes, r);
        if definition(&self.recipes, id).decal_limit.is_some() {
            return Handle::INVALID;
        }
        let handle = self
            .retained
            .insert(Retained {
                recipe: r,
                priority: priority.unwrap_or(definition(&self.recipes, id).priority),
                anchor: at,
                spawn: *p,
                live: LiveParams {
                    size: p.size,
                    color: p.color,
                    ..LiveParams::default()
                },
                instance: Handle::INVALID,
            })
            .unwrap_or(Handle::INVALID);
        if let Some(held) = self.retained.get_mut(handle) {
            held.instance = admit(
                &mut self.instances,
                &mut self.active,
                &mut self.stats,
                held.priority,
                || Instance::retained(&self.recipes, held),
            )
            .unwrap_or(Handle::INVALID);
            self.stats.placeholders += u64::from(id.is_none());
        } else {
            self.stats.dropped_spawns += 1;
        }
        self.observer
            .emit(VfxCall::SpawnRetained(r, at, *p, priority, handle));
        handle
    }

    /// Moves a retained effect and sets its live size, colour and progress, as
    /// [`keep`](Self::keep) does for an instance; a respawned instance starts from them.
    /// Calling it is optional: a retained effect stays without it. The status is the
    /// retained effect's: live until it is released or stopped, whether or not its instance
    /// is waiting for a slot.
    pub fn update_retained(
        &mut self,
        h: RetainedHandle,
        at: Anchor,
        p: &LiveParams,
    ) -> HandleStatus {
        amper_client_core::heap_scope!(Vfx);
        let Some(held) = self.retained.get_mut(h) else {
            return self.retained.status(h);
        };
        held.anchor = at;
        held.live = *p;
        if let Some(instance) = self.instances.get_mut(held.instance) {
            instance.anchor = at;
            instance.live = *p;
        }
        self.observer.emit(VfxCall::UpdateRetained(h, at, *p));
        HandleStatus::Live
    }

    /// Ends a retained effect: its instance fades over the recipe's release time.
    pub fn release_retained(&mut self, h: RetainedHandle) {
        amper_client_core::heap_scope!(Vfx);
        let Some(held) = self.retained.remove(h) else {
            return;
        };
        if let Some(instance) = self.instances.get_mut(held.instance) {
            instance.holder = Holder::Nobody;
            instance.kept = false;
            instance.released.get_or_insert(0.0);
        }
        self.observer.emit(VfxCall::ReleaseRetained(h));
    }

    /// Ends a retained effect and removes its instance at once.
    pub fn stop_retained(&mut self, h: RetainedHandle) {
        amper_client_core::heap_scope!(Vfx);
        let Some(held) = self.retained.remove(h) else {
            return;
        };
        if self.instances.remove(held.instance).is_some() {
            self.active.retain(|&handle| handle != held.instance);
        }
        self.observer.emit(VfxCall::StopRetained(h));
    }

    /// Queues an immediate indicator for the next rendered frame.
    pub fn telegraph(&mut self, t: &Telegraph) {
        amper_client_core::heap_scope!(Vfx);
        if self.pending_telegraphs.len() < QUAD_CAPACITY {
            self.pending_telegraphs.push(*t);
        } else {
            self.stats.dropped_telegraphs += 1;
        }
        self.observer.emit(VfxCall::Telegraph(*t));
    }

    /// Queues a CPU-placed quad for the next rendered frame.
    pub fn quad(&mut self, quad: Quad) {
        amper_client_core::heap_scope!(Vfx);
        if self.pending_quads.len() < QUAD_CAPACITY {
            self.pending_quads.push(quad);
        } else if quad.queue < OVERLAY_QUEUE {
            self.stats.dropped_quads += 1;
        } else {
            // A full queue gives up its newest cosmetic quad for a gameplay one.
            let searched = &self.pending_quads[..self.pending_gameplay_from];
            match searched
                .iter()
                .rposition(|pending| pending.queue < OVERLAY_QUEUE)
            {
                Some(cosmetic) => {
                    self.pending_quads[cosmetic] = quad;
                    self.pending_gameplay_from = cosmetic;
                    self.stats.dropped_quads += 1;
                }
                None => {
                    self.pending_gameplay_from = 0;
                    self.stats.dropped_telegraphs += 1;
                }
            }
        }
        self.observer.emit(VfxCall::Quad(quad));
    }

    /// Sets the next rendered frame's game-defined quad shader data. Missing
    /// rows read as zero. Shaders access the values through `frame.game`.
    pub fn set_quad_frame_data(&mut self, rows: &[[f32; 4]]) -> Result<(), Error> {
        amper_client_core::heap_scope!(Vfx);
        let destination = self
            .pending_quad_game
            .get_mut(..rows.len())
            .ok_or("too many VFX quad frame rows")?;
        destination.copy_from_slice(rows);
        self.pending_quad_game[rows.len()..].fill([0.0; 4]);
        Ok(())
    }

    /// Cumulative admission and rendering counters including drops in the current batch.
    pub fn stats(&self) -> VfxStats {
        let [quads, telegraphs] = self.batch.drops;
        VfxStats {
            dropped_quads: self.stats.dropped_quads + quads,
            dropped_telegraphs: self.stats.dropped_telegraphs + telegraphs,
            ..self.stats
        }
    }

    /// Number of occupied instance slots, excluding retained requests waiting for a slot.
    pub fn active_count(&self) -> usize {
        self.instances.len()
    }

    /// Whether no effect is alive, waiting for a slot or drawn in this frame.
    pub fn is_idle(&self) -> bool {
        self.instances.is_empty()
            && self.retained.is_empty()
            && self.frame_quads.is_empty()
            && self.frame_telegraphs.is_empty()
    }

    /// Discards frame-local requests when the client skips rendering.
    pub fn discard_immediate(&mut self) {
        self.pending_quad_game = batch::FrameData::default();
        self.pending_quads.clear();
        self.pending_gameplay_from = QUAD_CAPACITY;
        self.pending_telegraphs.clear();
    }

    /// Set the camera and secondary effect budget before update. None restores full tint.
    pub fn set_overlap(&mut self, settings: Option<(Overlap, Mat4)>) {
        if self.overlap.is_some()
            && self.overlap.map(|(s, _)| s.primary) != settings.map(|(s, _)| s.primary)
        {
            for &handle in &self.active {
                if let Some(i) = self.instances.get_mut(handle) {
                    i.overlap_gain = None;
                }
            }
        }
        if settings.is_some() && self.centers.capacity() < self.active.capacity() {
            self.centers.clear();
            self.centers.reserve(self.active.capacity());
        }
        self.overlap = settings;
    }

    fn dim_overlaps(&mut self, dt: f32) {
        let Some((settings, vp)) = self.overlap else {
            return;
        };
        self.centers.clear();
        for &handle in &self.active {
            let Some(at) = self.instances.get(handle).and_then(|i| i.resolved) else {
                continue;
            };
            let p = vp * at.position.extend(1.);
            if p.is_finite() && p.w > 0. && p.z >= 0. && p.z <= p.w {
                self.centers.push((handle, p.truncate().truncate() / p.w));
            }
        }
        // Only visit anchors within one radius on the horizontal axis. The
        // radial kernel reaches zero at the boundary, including on camera pans.
        self.centers
            .sort_unstable_by(|a, b| a.1.x.total_cmp(&b.1.x));
        let radius = settings.radius.max(0.001);
        let (mut left, mut right) = (0, 0);
        for &(handle, center) in &self.centers {
            let i = self.instances.get_mut(handle).expect("active instance");
            if i.priority >= settings.primary {
                continue;
            }
            left += self.centers[left..].partition_point(|(_, p)| p.x < center.x - radius);
            right += self.centers[right..].partition_point(|(_, p)| p.x <= center.x + radius);
            let density = self.centers[left..right]
                .iter()
                .map(|(_, point)| settings.coverage(center.distance_squared(*point)))
                .sum::<f32>();
            let target = settings.gain(i.priority, (density - 1.).max(0.));
            i.overlap_gain = Some(settings.smooth(i.overlap_gain.unwrap_or(target), target, dt));
        }
    }

    /// Advances effect clocks, resolves animated anchors and retries retained requests before
    /// preparing scene contributions.
    pub fn update(&mut self, time: FrameTime, timelines: &Timelines, sockets: &dyn Sockets) {
        amper_client_core::heap_scope!(Vfx);
        self.instance_update(time, timelines, sockets);
        self.respawn_retained(time, timelines, sockets);
        self.dim_overlaps(time.real_dt);
        self.mesh_draws.clear();
        self.lights.clear();
        for instance in self.instances.iter() {
            let Some(at) = instance.resolved else {
                continue;
            };
            let recipe = definition(&self.recipes, instance.recipe);
            for (index, layer) in recipe.layers.iter().enumerate() {
                let Some(frame) = recipe.layer_frame(instance, index) else {
                    continue;
                };
                match layer {
                    Layer::Mesh(mesh) => {
                        let draw = mesh.transform(at, instance, frame);
                        for &model in &mesh.models {
                            if self.mesh_draws.len() == self.mesh_draws.capacity() {
                                break;
                            }
                            self.mesh_draws.push(mesh::MeshDraw { model, ..draw });
                        }
                    }
                    Layer::Light(light) if !recipe.disable_light => {
                        if let Some(light) = layers::point_light(light, at, frame) {
                            self.lights.push(light);
                        }
                    }
                    _ => {}
                }
            }
        }
        self.advance_lights();
        self.quad_game = std::mem::take(&mut self.pending_quad_game);
        std::mem::swap(&mut self.pending_quads, &mut self.frame_quads);
        self.pending_quads.clear();
        self.pending_gameplay_from = QUAD_CAPACITY;
        std::mem::swap(&mut self.pending_telegraphs, &mut self.frame_telegraphs);
        self.pending_telegraphs.clear();
    }

    fn instance_update(&mut self, time: FrameTime, timelines: &Timelines, sockets: &dyn Sockets) {
        self.active.retain(|&handle| {
            let instance = self.instances.get_mut(handle).expect("active instance");
            let recipe = definition(&self.recipes, instance.recipe);
            if advance(instance, recipe, time, timelines, sockets) {
                true
            } else {
                self.instances.remove(handle);
                false
            }
        });
    }

    /// Spawns again each retained effect without a live instance. It runs after this
    /// frame's instances end, so a retained effect takes a freed slot before the next
    /// frame's spawns can, and its new instance draws this frame.
    fn respawn_retained(&mut self, time: FrameTime, timelines: &Timelines, sockets: &dyn Sockets) {
        for held in self.retained.iter_mut() {
            if self.instances.get(held.instance).is_some() {
                continue;
            }
            let Some(handle) = admit(
                &mut self.instances,
                &mut self.active,
                &mut self.stats,
                held.priority,
                || Instance::retained(&self.recipes, held),
            ) else {
                continue;
            };
            held.instance = handle;
            self.stats.retained_respawns += 1;
            let instance = self.instances.get_mut(handle).expect("admitted instance");
            let recipe = definition(&self.recipes, instance.recipe);
            advance(instance, recipe, time, timelines, sockets);
        }
    }

    /// Adds mesh draws and point lights prepared by [`Self::update`] to the render scene.
    pub fn submit_scene(&self, scene: &mut Scene) {
        for mesh in &self.mesh_draws {
            scene.mesh_with_payload(
                mesh.model,
                amper_render::Lod::Lod0,
                mesh.transform,
                &Look::default(),
                mesh.payload,
            );
        }
        for &light in &self.lights {
            scene.light(light);
        }
        self.effect_lights.submit(scene);
    }
}

fn validate_wgsl(name: &str, source: &str) -> Result<naga::Module, Error> {
    use naga::{
        front::wgsl,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    let module = wgsl::parse_str(source)
        .map_err(|error| format!("VFX shader {name}: {}", error.emit_to_string(source)))?;
    Validator::new(ValidationFlags::all(), Capabilities::empty())
        .validate(&module)
        .map_err(|error| format!("VFX shader {name}: {}", error.emit_to_string(source)))?;
    Ok(module)
}

/// Validates `source` like [`validate_wgsl`], once per process. A source that passed before
/// returns at once; failures are not remembered.
fn validate_wgsl_once(name: &str, source: String) -> Result<(), Error> {
    use std::{
        collections::BTreeSet,
        sync::{Mutex, PoisonError},
    };
    static VALID: Mutex<Option<BTreeSet<String>>> = Mutex::new(None);
    let known = |source: &String| {
        VALID
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|valid| valid.contains(source))
    };
    if known(&source) {
        return Ok(());
    }
    validate_wgsl(name, &source)?;
    VALID
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(BTreeSet::new)
        .insert(source);
    Ok(())
}

/// Advances one instance by a frame: release, age, anchor, beam lengths and trail. Returns
/// false once the instance has ended.
fn advance(
    instance: &mut Instance,
    r: &Recipe,
    time: FrameTime,
    timelines: &Timelines,
    sockets: &dyn Sockets,
) -> bool {
    let bound = r.is_bound();
    if bound && !instance.kept && instance.holder != Holder::Retained && instance.released.is_none()
    {
        instance.released = Some(0.0);
        instance.holder = Holder::Nobody;
    } else if let Some(released) = &mut instance.released {
        *released += time.real_dt.max(0.0);
    }
    instance.kept = false;
    let dt = |clock| {
        if instance.fresh {
            0.0
        } else {
            timeline_dt(timelines, &instance.spawn, clock)
        }
    };
    let step = dt(r.clock);
    instance.age += step;
    if instance.released.is_some_and(|t| t >= r.release_seconds())
        || (!bound && !r.looping && !instance.endless && instance.age >= instance.life)
    {
        return false;
    }
    let at = Anchored::resolve(instance.anchor, sockets);
    instance.resolved = at.or_else(|| instance.released.and(instance.resolved));
    let segment = instance.resolved.and_then(|at| at.length);
    if let Some(length) = segment {
        BeamLength::update(&mut instance.beam_length, length, 0.045, step);
    }
    let mut trail_moved_in_time = false;
    for (index, layer) in r.layers.iter().enumerate() {
        let common = layer.common();
        let delta = dt(common.clock.unwrap_or(r.clock)) * common.time_scale;
        instance.layer_ages[index] += delta;
        match layer {
            Layer::Beam(beam) => {
                if let Some(length) = segment {
                    BeamLength::update(
                        &mut instance.beam_lengths[index],
                        length,
                        beam.interpolate_seconds.unwrap_or(0.045),
                        delta,
                    );
                }
            }
            Layer::Trail(_) => trail_moved_in_time |= delta > 0.0 || instance.fresh,
            Layer::Burst(quad) | Layer::Emitter(quad) => {
                if let Some(at) = instance.resolved {
                    let age = instance.layer_ages[index];
                    gpu::Path::record(&mut instance.paths, index, quad, instance.life, age, at);
                }
            }
            _ => {}
        }
    }
    instance.fresh = false;
    if r.tip_socket.is_some() && at.is_none() {
        instance.trails.clear();
    }
    if trail_moved_in_time && let Some(at) = instance.resolved {
        let tip = if let Some(index) = r.tip_socket {
            let Anchor::Socket { rig, .. } = instance.anchor else {
                return true;
            };
            let Some(tip) = sockets.socket(rig, SocketId(index)) else {
                instance.trails.clear();
                return true;
            };
            Some(tip.translation.into())
        } else {
            None
        };
        instance.record_trails(r, at.position, tip);
    }
    true
}

fn timeline_dt(timelines: &Timelines, params: &SpawnParams, clock: Clock) -> f32 {
    let dt = |clock| timelines.layer_dt(amper_client_core::PresentationLayer::Vfx, clock);
    let rig = |id: Option<RigId>| dt(id.map_or(TimelineId::World, TimelineId::Rig));
    match clock {
        Clock::World => dt(TimelineId::World),
        Clock::Source => rig(params.source),
        Clock::Target => rig(params.target),
        Clock::Ui => dt(TimelineId::Ui),
        Clock::Actors => rig(params.source).min(rig(params.target)),
    }
}

use amper_render::pipeline_stats::{FramePass, FrameUploads};

impl Vfx {
    /// Places this frame's quads for `view`: immediate telegraphs and quads, then every
    /// live instance's layers.
    fn build_quads(&mut self, view: &batch::View, preset: amper_render::Preset) {
        self.batch.clear();
        for t in &self.frame_telegraphs {
            if let Some(quad) = layers::telegraph_quad(*t, OVERLAY_QUEUE, 0.45) {
                self.batch.push(quad, view);
            }
        }
        // Reserve stream space for gameplay warnings before adding cosmetic work.
        for late in [true, false] {
            for &quad in &self.frame_quads {
                if (quad.queue >= OVERLAY_QUEUE) == late {
                    self.batch.push(quad, view);
                }
            }
            for instance in self.instances.iter() {
                let Some(at) = instance.resolved else {
                    continue;
                };
                let recipe = definition(&self.recipes, instance.recipe);
                let mut draw = layers::Draw {
                    recipe,
                    batch: &mut self.batch,
                    view,
                    at,
                    instance,
                    preset,
                };
                for (index, layer) in recipe.layers.iter().enumerate() {
                    if let Some(layer_frame) = recipe.layer_frame(instance, index)
                        && (layer_frame.queue >= OVERLAY_QUEUE
                            || matches!(layer, Layer::Telegraph(_)))
                            == late
                        && !self.compute.collect(&draw, layer, layer_frame, index)
                    {
                        draw.layer(layer, layer_frame, index);
                    }
                }
            }
        }
    }
}

impl amper_render::PassContributor for Vfx {
    fn prepare(&mut self, _gpu: &amper_render::GpuCx<'_>, _frame: &amper_render::FrameGpu<'_>) {}

    fn prepare_scene(
        &mut self,
        gpu: &amper_render::GpuCx<'_>,
        frame: &amper_render::FrameGpu<'_>,
        scene: &amper_render::SceneGpu<'_>,
    ) {
        self.prepare_scene_counted(gpu, frame, scene);
    }

    fn prepare_scene_counted(
        &mut self,
        gpu: &amper_render::GpuCx<'_>,
        frame: &amper_render::FrameGpu<'_>,
        scene: &amper_render::SceneGpu<'_>,
    ) -> FrameUploads {
        self.compute.begin(gpu.device, scene.preset);
        self.batch.release_depth(Some(scene.scene_depth));
        if self.frame_quads.is_empty()
            && self.frame_telegraphs.is_empty()
            && self.instances.is_empty()
            && self.batch.is_empty()
        {
            return FrameUploads::default();
        }
        let view = batch::View::new(frame.view_projection, scene.view);
        self.build_quads(&view, scene.preset);
        let mut uploads = self.batch.upload(gpu, scene, &view, self.quad_game);
        uploads.instance_bytes += self.compute.upload(gpu, scene, self.batch.draws());
        uploads
    }

    /// Quads on the ground, soft particles, particles simulated on the GPU and quad shaders
    /// that name the depth read it. The renderer finds meshes that do by their material.
    fn reads_scene_depth(&self) -> bool {
        !self.compute.is_empty() || self.batch.reads_scene_depth()
    }

    fn before_transparents(&self, encoder: &mut amper_render::wgpu::CommandEncoder) {
        self.compute.encode(encoder);
    }

    fn draw<'p>(&'p self, pass: amper_render::PassId, rp: &mut amper_render::wgpu::RenderPass<'p>) {
        self.draw_counted(pass, &mut FramePass::untracked(rp));
    }

    /// Quads draw as transparent jobs, sorted with the scene's own, and in the capture mask.
    /// The renderer also offers `PassId::Ground` and `PassId::Vfx` after the resolve; that
    /// stage is for other contributors and this one draws nothing there.
    fn draw_counted<'p>(&'p self, pass: amper_render::PassId, rp: &mut FramePass<'_, 'p>) {
        if pass == amper_render::PassId::Capture {
            for index in 0..self.batch.draws().len() {
                self.batch.draw(index, rp, true);
            }
        }
    }

    fn transparent_draws(&self) -> &[amper_render::TransparentDraw] {
        self.compute.draws(self.batch.draws())
    }

    fn draw_transparent<'p>(&'p self, index: usize, rp: &mut amper_render::wgpu::RenderPass<'p>) {
        self.draw_transparent_counted(index, &mut FramePass::untracked(rp));
    }

    fn draw_transparent_counted<'p>(&'p self, index: usize, rp: &mut FramePass<'_, 'p>) {
        if index < self.batch.draws().len() {
            self.batch.draw(index, rp, false);
        } else {
            self.compute.draw(index - self.batch.draws().len(), rp);
        }
    }
}

#[cfg(test)]
#[test]
fn pool_bytes_include_unused_slots_and_batch_backing() {
    assert!(Vfx::with_capacity(64).pool_bytes() > Vfx::with_capacity(1).pool_bytes());
    let mut vfx = Vfx::with_capacity(1);
    let before = vfx.pool_bytes();
    let mut rgba = Vec::with_capacity(4096);
    rgba.resize(4, 255);
    vfx.register_texture("test", [1, 1], rgba).unwrap();
    assert!(vfx.pool_bytes() >= before + 4096);
}

#[cfg(test)]
#[test]
fn a_full_quad_queue_gives_up_cosmetic_quads_for_gameplay_ones() {
    let cosmetic = Quad::default();
    let gameplay = Quad {
        queue: OVERLAY_QUEUE,
        ..Default::default()
    };
    assert!(cosmetic.queue < OVERLAY_QUEUE);
    let mut vfx = Vfx::with_capacity(1);
    vfx.quad(gameplay);
    for _ in 1..QUAD_CAPACITY {
        vfx.quad(cosmetic);
    }
    assert_eq!(vfx.stats().dropped_quads, 0);

    // The queue is full of cosmetic quads. Late gameplay quads still get in.
    for _ in 0..3 {
        vfx.quad(gameplay);
    }
    vfx.quad(cosmetic);
    let stats = vfx.stats();
    assert_eq!((stats.dropped_quads, stats.dropped_telegraphs), (4, 0));
    let admitted = |vfx: &Vfx| {
        vfx.pending_quads
            .iter()
            .filter(|quad| quad.queue >= OVERLAY_QUEUE)
            .count()
    };
    assert_eq!(vfx.pending_quads.len(), QUAD_CAPACITY);
    assert_eq!(admitted(&vfx), 4);

    // Only a queue that holds nothing but gameplay quads drops one.
    for _ in 4..QUAD_CAPACITY {
        vfx.quad(gameplay);
    }
    assert_eq!(admitted(&vfx), QUAD_CAPACITY);
    assert_eq!(vfx.stats().dropped_telegraphs, 0);
    vfx.quad(gameplay);
    assert_eq!(vfx.stats().dropped_telegraphs, 1);

    // The next frame starts over.
    vfx.discard_immediate();
    for _ in 0..QUAD_CAPACITY {
        vfx.quad(cosmetic);
    }
    vfx.quad(gameplay);
    assert_eq!(admitted(&vfx), 1);
}

#[cfg(test)]
#[test]
fn every_preset_can_receive_its_full_point_light_budget() {
    use amper_render::Preset;

    let vfx = Vfx::with_capacity(1);
    assert!(vfx.lights.capacity() >= Preset::High.point_light_budget());
    assert!(vfx.lights.capacity() >= Preset::Medium.point_light_budget());
}

#[cfg(test)]
#[test]
fn effects_out_of_view_leave_the_lights_of_visible_ones() -> Result<(), Error> {
    struct NoRigs;
    impl Sockets for NoRigs {
        fn root(&self, _: RigId) -> Option<Affine3A> {
            None
        }
        fn socket(&self, _: RigId, _: SocketId) -> Option<Affine3A> {
            None
        }
    }
    let mut vfx = Vfx::with_capacity(LIGHT_CAPACITY + 1);
    for (name, intensity) in [("lamp", 1), ("flare", 50)] {
        let recipe = serde_json::json!({
            "recipe": name, "life": 2, "anchor": "point", "clock": "world", "priority": "minor",
            "layers": [{"light": {"intensity": intensity, "radius": 4}}]
        });
        let recipe = serde_json::to_vec(&recipe)?;
        vfx.load_recipes(&DataPath::from_bytes(format!("{name}.json"), recipe, 0))?;
    }
    // Every other effect is brighter. Which of them a view shows is for the scene to find out.
    let mut spawn = |name: &str, x: f32| {
        let recipe = vfx.recipe(name).unwrap();
        vfx.spawn(recipe, Anchor::Point(Vec3::X * x), &SpawnParams::default());
    };
    spawn("lamp", 0.);
    for index in 0..LIGHT_CAPACITY {
        spawn("flare", 100. + index as f32);
    }
    vfx.update(FrameTime::default(), &Timelines::default(), &NoRigs);
    assert_eq!(vfx.lights.len(), LIGHT_CAPACITY + 1);
    assert!(vfx.lights.iter().any(|light| light.intensity < 2.));
    Ok(())
}

#[test]
fn a_box_with_an_unknown_material_is_an_error_that_names_it() {
    let recipe = serde_json::json!({"recipe":"probe","anchor":"event","clock":"world","life":1,"priority":"minor",
        "layers":[{"mesh":{"materials":{"glass":{"blend":"opaque"}},
            "boxes":[{"material":"glas","center":[0,0,0],"size":[1,1,1]}]}}]});
    let path = DataPath::from_bytes("test.json", recipe.to_string().into_bytes(), 0);
    let recipe: Recipe = path.json().unwrap();
    let error = recipe.validate(&path).unwrap_err();
    let error = error.to_string();
    assert!(
        error.contains("probe") && error.contains("\"glas\""),
        "{error}"
    );
}

#[test]
fn unknown_box_materials_warn_once_per_recipe_and_name() -> Result<(), Error> {
    let mesh = serde_json::json!({"mesh":{"boxes":[
        {"material":"old","center":[0,0,0],"size":[1,1,1]},
        {"material":"gone","center":[0,0,0],"size":[1,1,1]}]}});
    let recipes = ["one", "two"].map(|name| {
        serde_json::json!({
            "recipe":name,"anchor":"event","clock":"world","life":1,"priority":"minor",
            "layers":[mesh, mesh]
        })
    });
    let path = DataPath::from_bytes("test.json", serde_json::to_vec(&recipes)?, 0);
    let mut fx = Vfx::with_capacity(1);
    fx.load_recipes(&path)?;
    fx.load_recipes(&path)?;
    assert_eq!(fx.warned_box_materials.len(), 4);
    Ok(())
}

#[test]
fn a_first_mesh_added_by_a_reload_asks_for_a_restart() -> Result<(), Error> {
    let mesh = r#",{"mesh":{"materials":{"spark":{}},
        "boxes":[{"material":"spark","center":[0,0,0],"size":[1,1,1]}]}}"#;
    let recipe = |mesh: &str| {
        let json = format!(
            r#"{{"recipe":"spark","anchor":"event","clock":"world","life":1,"priority":"minor",
            "layers":[{{"quad":{{"shape":"glow"}}}}{mesh}]}}"#
        );
        DataPath::from_bytes("spark.json", json.into_bytes(), 0)
    };
    for prepared in [false, true] {
        let mut fx = Vfx::with_capacity(1);
        fx.load_recipes(&recipe(""))?;
        if prepared {
            fx.prepare_meshes(&mut RenderSetup::default(), 100, |_| Ok(None))?;
        }
        fx.load_recipes(&recipe(mesh))?;
        let layers = &definition(&fx.recipes, fx.recipe("spark")).layers;
        assert!(matches!(&layers[1], Layer::Mesh(m) if m.restart_required == prepared));
    }
    Ok(())
}

#[test]
fn recipe_reload_matches_moved_meshes_before_falling_back() -> Result<(), Error> {
    let mesh = |queue| {
        serde_json::json!({"mesh":{
            "queue":queue,"materials":{"spark":{}},
            "boxes":[{"material":"spark","center":[0,0,0],"size":[1,1,1]}]
        }})
    };
    let recipe = |queues: [i32; 2]| {
        let json = serde_json::json!({
            "recipe":"spark","anchor":"event","clock":"world","life":1,"priority":"minor",
            "layers":queues.map(mesh)
        });
        DataPath::from_bytes("spark.json", json.to_string().into_bytes(), 0)
    };
    let mut fx = Vfx::with_capacity(1);
    fx.load_recipes(&recipe([3010, 3011]))?;
    let id = fx.recipe("spark").unwrap();
    fx.prepare_meshes(&mut RenderSetup::default(), 100, |_| Ok(None))?;
    let models: Vec<_> = fx.recipe_models(id).collect();
    assert_eq!(models.len(), 2);
    assert_ne!(models[0], models[1]);
    for queues in [[3012, 3010], [3012, 3010], [3013, 3010]] {
        fx.load_recipes(&recipe(queues))?;
        assert!(fx.recipe_models(id).eq(models.iter().rev().copied()));
        let layers = &definition(&fx.recipes, Some(id)).layers;
        assert!(matches!(&layers[0], Layer::Mesh(m) if m.restart_required));
        assert!(matches!(&layers[1], Layer::Mesh(m) if !m.restart_required));
    }
    Ok(())
}

#[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
#[test]
fn recipe_reload_keeps_ids_and_rejects_a_partial_bundle() {
    let file = std::env::temp_dir().join(format!("recipe-{}.json", std::process::id()));
    let json = r#"{"recipe":"spark","anchor":"event","clock":"world","life":1,"priority":"minor",
        "layers":[{"quad":{"shape":"glow"}},{"mesh":{"materials":{"spark":{}},
        "boxes":[{"material":"spark","center":[0,0,0],"size":[1,1,1]}]}}]}"#;
    std::fs::write(&file, json).unwrap();
    let mut fx = Vfx::default();
    fx.load_recipes(&DataPath::new(&file)).unwrap();
    let id = fx.recipe("spark").unwrap();
    fx.prepare_meshes(&mut RenderSetup::default(), 100, |_| Ok(None))
        .unwrap();
    let models: Vec<_> = fx.recipe_models(id).collect();
    assert_eq!(models.len(), 1);
    std::fs::write(&file, json.replace(":1", ":2")).unwrap();
    fx.reload_recipes(&file).unwrap();
    assert_eq!(definition(&fx.recipes, Some(id)).life, 2.0);
    assert!(fx.recipe_models(id).eq(models.iter().copied()));
    std::fs::write(&file, format!("[{json},{}]", json.replace(":1", ":0"))).unwrap();
    assert!(fx.reload_recipes(&file).is_err());
    assert_eq!(definition(&fx.recipes, Some(id)).life, 2.0);
    assert!(fx.recipe_models(id).eq(models));
    std::fs::remove_file(file).unwrap();
}

#[cfg(feature = "dev")]
impl Vfx {
    /// Resolve the editor playhead before the overlay is painted. The normal
    /// update still runs with zero delta. Trail::append deduplicates equal ages.
    pub fn preview_frame(
        &mut self,
        handle: VfxHandle,
        vp: glam::Mat4,
        preset: amper_render::Preset,
    ) -> (usize, Option<(Vec3, Vec3)>) {
        struct NoRig;
        impl Sockets for NoRig {
            fn root(&self, _: RigId) -> Option<glam::Affine3A> {
                None
            }
            fn socket(&self, _: RigId, _: SocketId) -> Option<glam::Affine3A> {
                None
            }
        }
        if let Some(instance) = self.instances.get_mut(handle) {
            let recipe = definition(&self.recipes, instance.recipe);
            advance(
                instance,
                recipe,
                FrameTime::default(),
                &Timelines::default(),
                &NoRig,
            );
            instance.fresh = true;
            instance.kept = true;
            // A standalone recipe has no skeleton. Give a two-socket ribbon
            // a visible synthetic tip instead of silently dropping its trail.
            if recipe.tip_socket.is_some()
                && let Some(at) = instance.resolved
            {
                instance.record_trails(recipe, at.position, Some(at.position + Vec3::Y * 0.5));
            }
        }
        self.compute.reset(preset);
        self.build_quads(&batch::View::new(vp, None), preset);
        let (count, mut bounds) = self.preview_stats();
        if let Some(i) = self.instances.get(handle)
            && let Some(at) = i.resolved
        {
            let recipe = definition(&self.recipes, i.recipe);
            for (index, layer) in recipe.layers.iter().enumerate() {
                if self.compute.has_layer(index)
                    && let Some(f) = recipe.layer_frame(i, index)
                    && let Some((lo, hi)) = gpu::bounds(layer, index, at, i, f)
                {
                    bounds = Some(bounds.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
                }
            }
        }
        (count, bounds)
    }

    /// True for a layer scheduled on the GPU by the current preview.
    pub fn preview_gpu_layer(&self, index: usize) -> bool {
        self.compute.has_layer(index)
    }

    /// Use the same adapter capabilities for a detached lifetime sweep.
    pub fn preview_device_from(&mut self, live: &Self) {
        self.compute.enabled = live.compute.enabled;
    }

    /// Particle count and billboard bounds from the last prepared frame.
    pub fn preview_stats(&self) -> (usize, Option<(Vec3, Vec3)>) {
        self.batch.preview_stats()
    }

    /// Set the playhead before update, retaining trail history and overriding all clocks.
    pub fn preview_at(&mut self, handle: VfxHandle, age: f32, anchor: Anchor) {
        if let Some(instance) = self.instances.get_mut(handle) {
            let recipe = definition(&self.recipes, instance.recipe);
            instance.age = age;
            instance.anchor = anchor;
            instance.fresh = true;
            instance.kept = true;
            for (age_slot, layer) in instance.layer_ages.iter_mut().zip(&recipe.layers) {
                *age_slot = age * layer.common().time_scale;
            }
        }
    }
}

#[test]
fn overlap_is_continuous_bounded_and_protects_primary_even_on_mobile() {
    for preset in [amper_render::Preset::High, amper_render::Preset::Mobile] {
        let s = Overlap::for_preset(preset);
        assert_eq!(s.coverage(0.), 1.);
        assert_eq!(s.coverage(s.radius.powi(2)), 0.);
        assert!(s.coverage((s.radius - 0.0001).powi(2)) < 0.00001);
        let mut last = 1.;
        for n in 0..10000 {
            let density = n as f32 * 0.01;
            let next = s.gain(Priority::Minor, density);
            assert!((s.floor..=last).contains(&next) && last - next < 0.005);
            assert_eq!(s.gain(Priority::Major, density), 1.);
            last = next;
        }
        assert!(last < 0.25);
        let mid = s.smooth(1., last, 0.016);
        assert!(mid > last && mid < 1.);
        assert!((s.smooth(mid, last, 0.016) - s.smooth(1., last, 0.032)).abs() < 0.00001);
    }
}

#[test]
fn projected_minor_recipes_dim_locally_and_reset() {
    let mut fx = Vfx::with_capacity(4);
    fx.load_recipes(&DataPath::from_bytes("spark.json",
        &br#"{"recipe":"spark","anchor":"event","clock":"world","life":1,"priority":"minor","layers":[{"quad":{"shape":"glow"}}]}"#[..],0)).unwrap();
    let id = fx.recipe("spark").unwrap();
    let mut add = |x, priority| {
        let point = Vec3::new(x, 0., 0.5);
        let h = fx.spawn(id, Anchor::Point(point), &SpawnParams::default());
        let i = fx.instances.get_mut(h).unwrap();
        i.resolved = Some(Anchored::point(point));
        i.priority = priority;
        h
    };
    let minor = add(0., Priority::Minor);
    let primary = add(0., Priority::Major);
    let distant = add(0.7, Priority::Minor);
    let tint = |fx: &Vfx, h| {
        let i = fx.instances.get(h).unwrap();
        definition(&fx.recipes, i.recipe)
            .layer_frame(i, 0)
            .unwrap()
            .tint[0]
    };
    let base = tint(&fx, minor);
    fx.set_overlap(Some((
        Overlap::for_preset(amper_render::Preset::Mobile),
        Mat4::IDENTITY,
    )));
    fx.dim_overlaps(0.);
    assert!(tint(&fx, minor) < base);
    assert_eq!(tint(&fx, primary), base);
    assert_eq!(tint(&fx, distant), base);
    fx.set_overlap(None);
    assert_eq!(tint(&fx, minor), base);
}
