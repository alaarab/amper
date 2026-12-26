//! Skeletal animation: clips, layers, state machines, IK and foot locking.
//!
//! A game drives animation by naming a rig, a layer and a clip, then setting parameters each
//! frame. [`Anim`] samples the clip, blends layers, applies inertialization and procedural
//! work, and publishes a joint palette that the renderer skins with. Rigs and commands
//! use fixed storage. Event buffers grow to fit bursts and retain that storage.
//!
//! # Main types
//!
//! - [`Anim`]: owns graphs, rigs, poses and the frame update.
//! - [`RigConfig`]: per-rig options such as springs, lean, look-at and model-space poses.
//! - [`Play`]: loop, speed, blend and start options for one clip.
//! - [`UpdateRate`]: evaluate a rig every frame, or every second or fourth frame.
//! - [`Pose`] and [`Skeleton`]: joint transforms and their parent order.
//! - [`PoseHooks`]: a game's chance to resample or edit a pose before publication.
//! - [`PosePool`]: model-space poses shared by many instances of one figure.
//! - [`Clip`], [`LayerView`] and [`AnimFrameStats`]: sampled data and diagnostics.
//! - [`AnimEvent`]: markers and foot contacts for audio and VFX.
//!
//! # Features
//!
//! `dev` tracks disk graphs for live reload in native debug builds.
//!
//! # Platform notes
//!
//! The same code runs natively and on `wasm32`. A rig may be evaluated at a lower
//! [`UpdateRate`] on either; a skipped frame keeps the last pose and catches up its clip time.
//!
//! # Example
//!
//! Resolving data names once, before the first frame:
//!
//! ```
//! use amper_anim::Anim;
//!
//! let mut anim = Anim::with_capacity(8);
//! let footstep = anim.marker("footstep");
//! let hand = anim.socket_id("socket_hand_r");
//! assert!(footstep.is_none() && hand.is_none(), "no model is loaded yet");
//! ```
#![allow(clippy::disallowed_methods)]

mod body;
mod condition;
mod feet;
#[cfg(test)]
#[path = "../tests/figure/mod.rs"]
mod figure;
mod graph;
mod hooks;
mod inertia;
mod layer;
mod model;
pub mod modifiers;
mod pool;
mod pose;
mod procedural;
#[cfg(feature = "physics")]
pub mod ragdoll;
pub use procedural::{Spring, SpringPreset};
pub mod properties;
mod rig;
mod root_motion;
pub mod sequence;
pub use root_motion::RootMotion;

pub mod trace;

use amper_assets::{Assets, Model as AssetModel, ModelId};
use amper_client_core::{
    AnimEvent, DataPath, Error, FrameTime, IdMap, Observer, PaletteArena, Sockets, TimelineId,
    Timelines,
};
use glam::{Affine3A, Mat4, Vec3};

use condition::Kind;
use graph::{BoundGraph, Graph};
use layer::Command;
use model::Model;
use procedural::Presets;
use rig::{Frame, Rig};

pub use amper_client_core::{LayerId, MarkerId, RigId, SocketId};
pub use feet::solve_two_bone;
pub use graph::{GraphLayer, GraphState};
pub use hooks::{LayerView, OverlaySample, PoseEdit, PoseHooks, PreviousState};
pub use inertia::{FLINCH_BLEND_FLOOR, POSE_BLEND_FLOOR};
pub use pool::{PoseKey, PosePool};
pub use pose::{Clip, Pose, Skeleton};

/// An animation graph loaded from data. One graph can drive many rigs that share a skeleton.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct GraphId(
    /// Zero-based index in the animation system’s graph list.
    pub u32,
);
/// A parameter in one animation graph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParamId(
    /// Zero-based parameter index, or `u32::MAX` for a failed lookup.
    pub u32,
);
/// A clip slot on one model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClipId(
    /// Zero-based slot in the model’s clip table.
    pub u32,
);

/// The lead foot selected by a graph parameter of type `foot`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foot {
    /// Lead with the left foot.
    Left,
    /// Lead with the right foot.
    Right,
}

/// Text substitutions for `{name}` placeholders applied before parsing graph JSON.
pub type GraphVars = IdMap<String, String>;

/// Per-rig animation options, passed once at [`Anim::add_rig`]. Names refer to entries in
/// loaded data. Procedural states may use fallback lean when no preset is named.
#[derive(Clone, Debug, Default)]
pub struct RigConfig {
    /// Name of the graph preset that adds spring motion to joints.
    pub springs: Option<String>,
    /// Named lean preset, or `None` to allow the default fallback on procedural states.
    pub lean: Option<String>,
    /// Enables aiming through the graph’s look chain.
    pub look: bool,
    /// Unit key in the loaded procedural motion foot placement table.
    pub foot_placement: Option<String>,
    /// Makes this a pose rig: it has no place in the world, and publishes its palette
    /// relative to its own root. Any number of instances draw from it, each placed by the
    /// root it passes to `Scene::skinned_at`, so a crowd costs one rig update per pose and
    /// not one per unit ([`PosePool`] hands these out). `set_root` does nothing to it, and
    /// its sockets are in the same model space. Its feet play the clip as it is, without
    /// foot placement.
    pub model_space: bool,
}

/// How often a rig is evaluated. A rig that is not evaluated in a frame keeps the pose of
/// its last evaluation, carried rigidly to wherever its root is now, and catches up the
/// time it missed when it is next evaluated, so clips run at their own speed at any rate.
///
/// The frames are chosen by `FrameTime::index` and the rig's ID alone, so a replay
/// evaluates the same rigs on the same frames, and rigs at one rate take turns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpdateRate {
    /// Evaluate on every visible frame.
    #[default]
    EveryFrame,
    /// Every second frame.
    Half,
    /// Every fourth frame.
    Quarter,
}

impl UpdateRate {
    /// Frames from one evaluation to the next.
    pub const fn interval(self) -> u64 {
        match self {
            Self::EveryFrame => 1,
            Self::Half => 2,
            Self::Quarter => 4,
        }
    }
}

/// Options for playing one clip on one layer: loop, speed, blend-in seconds, start offset and
/// an optional marker to line the clip up with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Play {
    /// Marker and target time in `FrameTime::now` seconds. For a resolved marker and nonzero speed,
    /// alignment adjusts the start and limits playback to 0.7–1.5 times normal speed.
    pub align: Option<(MarkerId, f64)>,
    /// Clip playback rate. `0` (including `-0.0`) holds the clip at [`Self::start`]: the
    /// layer keeps sampling that pose every update, never advances, never finishes and
    /// emits no marker after `start`; `align` is ignored for a hold. Negative and
    /// non-finite rates play at `1`.
    pub speed: f32,
    /// Requested blend duration in seconds, subject to the layer’s minimum.
    pub blend: f32,
    /// Repeat the clip when it reaches the end.
    pub looped: bool,
    /// Initial offset in seconds, clamped to the clip duration before alignment.
    pub start: f32,
}

impl Default for Play {
    fn default() -> Self {
        Self {
            align: None,
            speed: 1.0,
            blend: 0.1,
            looped: false,
            start: 0.0,
        }
    }
}

/// Arguments reported to the animation observer, including requests the rig ignores.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnimCall {
    /// Reports the result of adding a rig.
    AddRig(
        /// Assigned rig ID, or `RigId(u32::MAX)` on failure.
        RigId,
        /// Model to animate.
        ModelId,
        /// Graph driving the rig.
        GraphId,
    ),
    /// Requests removal of a rig.
    RemoveRig(
        /// Rig to remove.
        RigId,
    ),
    /// Sets the rig’s placement.
    SetRoot(
        /// Rig to place.
        RigId,
        /// Model-to-world transform.
        Affine3A,
    ),
    /// Supplies a numeric or boolean parameter.
    SetParam(
        /// Target rig.
        RigId,
        /// Parameter in the rig’s graph.
        ParamId,
        /// Requested value, with zero meaning false for booleans.
        f32,
    ),
    /// Selects a lead foot.
    SetFootParam(
        /// Target rig.
        RigId,
        /// Foot parameter in the rig’s graph.
        ParamId,
        /// Requested lead foot.
        Foot,
    ),
    /// Enables or disables foot placement.
    SetFootPlacementEnabled(
        /// Target rig.
        RigId,
        /// Whether to apply foot placement.
        bool,
    ),
    /// Requests clip playback on a layer.
    Play(
        /// Target rig.
        RigId,
        /// Layer to play on.
        LayerId,
        /// Clip on the rig’s model.
        ClipId,
        /// Playback and blending options.
        Play,
    ),
    /// Stops explicit playback on a layer.
    Stop(
        /// Target rig.
        RigId,
        /// Layer to stop.
        LayerId,
        /// Requested blend duration in seconds.
        f32,
    ),
    /// Sets or releases the aim target.
    LookAt(
        /// Target rig.
        RigId,
        /// Point in the rig root’s destination space, or `None` to release.
        Option<Vec3>,
        /// Requested influence before clamping to 0–1.
        f32,
    ),
}

struct ModelEntry {
    data: Model,
    graphs: Vec<(GraphId, BoundGraph)>,
    revision: Option<u64>,
    binding: u64,
    /// Skin joints and the joints a rig could publish, once a palette was too short.
    clipped: Option<(usize, usize)>,
    clip_reported: bool,
}

struct Unit {
    id: RigId,
    model: ModelId,
    graph: GraphId,
    config: RigConfig,
    root: Affine3A,
    params: Vec<f32>,
    commands: Vec<Option<Command>>,
    aim: (Option<Vec3>, f32),
    ground: [Option<f32>; 2],
    foot_placement_enabled: bool,
    rate: UpdateRate,
    seen: bool,
    /// Back in sight, or back to a size, since its last evaluation: it has not moved from
    /// where it was left.
    resumed: bool,
    /// World and rig timeline seconds since the last evaluation.
    pending: [f32; 2],
    /// The root the rig's pose was last evaluated at.
    evaluated_root: Affine3A,
    rig: Option<Rig>,
}

/// Whether a root can be turned back, so that a pose in the world can be made with it.
fn has_size(root: Affine3A) -> bool {
    root.is_finite() && root.matrix3.determinant().abs() > 1e-18
}

impl Unit {
    fn replace_rig(&mut self, rig: Rig) {
        // A new rig's rest pose was computed under the identity root.
        self.evaluated_root = Affine3A::IDENTITY;
        self.rig = Some(rig);
    }
}

/// What takes a pose evaluated at one root to where the root is now, when it has moved.
fn carry(config: &RigConfig, root: Affine3A, evaluated: Affine3A) -> Option<Mat4> {
    (!config.model_space && root != evaluated).then(|| Mat4::from(root * evaluated.inverse()))
}

/// The animation runtime: loaded graphs, live rigs, sampled poses and the published palette.
/// Add rigs from loaded models, set parameters and play clips through [`Anim::rig`], then
/// call [`Anim::update`] once per frame before rendering.
pub struct Anim {
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    graph_files: Vec<(std::path::PathBuf, GraphId, GraphVars)>,
    graphs: Vec<Graph>,
    models: IdMap<ModelId, ModelEntry>,
    rigs: Vec<Unit>,
    errors: IdMap<(ModelId, GraphId), String>,
    pending_binding_errors: Vec<(ModelId, GraphId)>,
    failed_revisions: IdMap<ModelId, u64>,
    markers: IdMap<String, MarkerId>,
    sockets: IdMap<String, SocketId>,
    events: Vec<AnimEvent>,
    presets: Presets,
    next_rig: u32,
    // Never reused, so a consumer notices a model that was dropped and registered again.
    next_binding: u64,
    clipped_joints: u64,
    clips_unreported: bool,
    /// `add_rig` calls refused because the pool was full, and how many were reported.
    refused: (u64, u64),
    /// Receives selected animation requests and the IDs assigned to new rigs through `AnimCall`.
    pub observer: Observer<AnimCall>,
}

impl Default for Anim {
    fn default() -> Self {
        Self::with_capacity(64)
    }
}

/// CPU time for a traced animation update, summed over the rigs evaluated.
#[derive(Clone, Copy, Debug, Default)]
pub struct AnimFrameStats {
    /// Rigs evaluated this frame.
    pub rigs: usize,
    /// Rigs that published the pose of an earlier frame, by their [`UpdateRate`].
    pub held: usize,
    /// Rigs the game marked unseen: not evaluated and not published.
    pub unseen: usize,
    /// Clip sampling, including mirrored samples and blend tree leaves.
    pub sample_ms: f64,
    /// Blend tree mixes, layer composition and transition inertialization.
    pub blend_ms: f64,
    /// Foot placement and procedural aim and spring work.
    pub ik_ms: f64,
    /// Whole update, including pose hooks, global transforms and palette publication.
    pub total_ms: f64,
}

struct AnimProfiler {
    enabled: bool,
    stats: AnimFrameStats,
}

impl AnimProfiler {
    fn start(&self) -> Option<web_time::Instant> {
        self.enabled.then(web_time::Instant::now)
    }

    fn record(total: &mut f64, started: Option<web_time::Instant>) {
        if let Some(started) = started {
            *total += started.elapsed().as_secs_f64() * 1_000.0;
        }
    }
}

impl Anim {
    /// Allocates space for `rigs` simultaneous rigs and reserves 32 events per rig.
    ///
    /// # Panics
    /// Panics if either allocation would exceed `isize::MAX` bytes.
    pub fn with_capacity(rigs: usize) -> Self {
        amper_client_core::heap_scope!(Anim);
        Self {
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            graph_files: Vec::new(),
            graphs: Vec::new(),
            models: IdMap::new(),
            rigs: Vec::with_capacity(rigs),
            errors: IdMap::new(),
            pending_binding_errors: Vec::new(),
            failed_revisions: IdMap::new(),
            markers: IdMap::new(),
            sockets: IdMap::new(),
            events: Vec::with_capacity(rigs.saturating_mul(32)),
            presets: Presets::default(),
            next_rig: 0,
            next_binding: 0,
            clipped_joints: 0,
            clips_unreported: false,
            refused: (0, 0),
            observer: Observer::default(),
        }
    }

    /// CPU heap retained by imported animation copies, bound graphs and rig pose buffers.
    pub fn presentation_copy_bytes(&self) -> usize {
        use amper_client_core::{map_entry_bytes, vec_bytes};

        map_entry_bytes(&self.models)
            + self
                .models
                .values()
                .map(|entry| {
                    entry.data.heap_bytes()
                        + vec_bytes(&entry.graphs)
                        + entry
                            .graphs
                            .iter()
                            .map(|(_, graph)| graph.heap_bytes())
                            .sum::<usize>()
                })
                .sum::<usize>()
            + vec_bytes(&self.rigs)
            + self
                .rigs
                .iter()
                .map(|unit| {
                    vec_bytes(&unit.params)
                        + vec_bytes(&unit.commands)
                        + unit.rig.as_ref().map_or(0, Rig::heap_bytes)
                })
                .sum::<usize>()
            + vec_bytes(&self.events)
    }

    /// Loads an animation graph. Its optional `lean_fallback` map uses the same preset format as `lean`.
    /// Named rigs look up `lean` first. Procedural states on rigs without a
    /// named lean preset use the fallback table's `default` entry, if present.
    ///
    /// A two-axis blend nests named `blend1d` trees. For example, blend speeds within
    /// each direction, then blend the resulting poses by angle. Parameters start at
    /// zero. A leaf’s contribution is the product of weights along its path.
    ///
    /// State flags `terrain` and `root_motion` default to false. Enable the first for
    /// ground queries and the second to extract bone-zero displacement and yaw.
    /// Optional `look` requires a nonempty chain and finite nonnegative `max_deg`.
    /// If supplied, `shares` must give one finite nonnegative weight per bone with
    /// at least one positive weight. A finite nonnegative `half_life` in rig seconds
    /// smooths aiming and release. Zero (default) applies changes immediately.
    pub fn load_graph(&mut self, path: &DataPath, vars: &GraphVars) -> Result<GraphId, Error> {
        amper_client_core::heap_scope!(Anim);
        let graph = Self::read_graph(path, vars)?;
        let id = GraphId(self.graphs.len() as u32);
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        if path.embedded_bytes().is_none() {
            self.graph_files
                .push((std::path::absolute(path.as_path())?, id, vars.clone()));
        }
        self.graphs.push(graph);
        Ok(id)
    }

    fn read_graph(path: &DataPath, vars: &GraphVars) -> Result<Graph, Error> {
        let bytes = path.read()?;
        let mut source = std::str::from_utf8(&bytes)
            .map_err(|error| path.error(error))?
            .to_owned();
        for (name, value) in vars {
            source = source.replace(&format!("{{{name}}}"), value);
        }
        let graph: Graph = serde_json::from_str(&source).map_err(|error| path.error(error))?;
        graph.validate().map_err(|error| path.error(error))?;
        Ok(graph)
    }

    /// Stage every variant of the edited file and every affected binding before
    /// publishing any of them. Games can cache parameter and layer indices.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub fn reload_graphs(&mut self, path: &std::path::Path) -> Result<(), Error> {
        amper_client_core::heap_scope!(Anim);
        let mut replacements = Vec::new();
        for (file, id, vars) in &self.graph_files {
            if file != path {
                continue;
            }
            let next = Self::read_graph(&DataPath::new(path), vars)?;
            let old = &self.graphs[id.0 as usize];
            if !next
                .params
                .iter()
                .take(old.params.len())
                .eq(old.params.iter())
                || !next
                    .layers
                    .iter()
                    .map(|l| &l.name)
                    .take(old.layers.len())
                    .eq(old.layers.iter().map(|l| &l.name))
            {
                return Err(
                    "reload must preserve existing parameter types and parameter and layer indices"
                        .into(),
                );
            }
            let mut bindings = Vec::new();
            for (&model, entry) in &self.models {
                if !entry.graphs.iter().any(|(g, _)| g == id)
                    && !self.rigs.iter().any(|u| u.model == model && u.graph == *id)
                {
                    continue;
                }
                let bound = next.bind(&entry.data)?;
                let mut rigs = Vec::new();
                for (i, u) in self
                    .rigs
                    .iter()
                    .enumerate()
                    .filter(|(_, u)| u.model == model && u.graph == *id)
                {
                    rigs.push((
                        i,
                        Rig::new(&entry.data, &next, &bound, &u.config, &self.presets)?,
                    ));
                }
                bindings.push((model, bound, rigs));
            }
            replacements.push((*id, next, bindings));
        }
        for (id, next, bindings) in replacements {
            for (model, bound, rigs) in bindings {
                let entry = self.models.get_mut(&model).unwrap();
                entry.graphs.retain(|(g, _)| *g != id);
                entry.graphs.push((id, bound));
                self.errors.shift_remove(&(model, id));
                for (i, rig) in rigs {
                    self.rigs[i].replace_rig(rig);
                }
            }
            for unit in self.rigs.iter_mut().filter(|u| u.graph == id) {
                unit.params.resize(next.params.len(), 0.0);
                unit.commands.resize_with(next.layers.len(), || None);
            }
            self.graphs[id.0 as usize] = next;
        }
        Ok(())
    }

    /// Registers a one-state graph that plays `clip` on its base layer forever, with no data
    /// file or JSON. Bind it with [`add_rig`](Self::add_rig); a clip the model does not have
    /// shows up as the usual [`binding_error`](Self::binding_error).
    pub fn single_clip_graph(&mut self, clip: &str) -> GraphId {
        amper_client_core::heap_scope!(Anim);
        let id = GraphId(self.graphs.len() as u32);
        self.graphs.push(graph::Graph::looping(clip));
        id
    }

    /// Loads the Default and per-unit FootPlacement entries for new rigs.
    pub fn load_foot_placement_presets(&mut self, path: &DataPath) -> Result<(), Error> {
        amper_client_core::heap_scope!(Anim);
        #[derive(serde::Deserialize)]
        struct File {
            #[serde(rename = "FootPlacement")]
            feet: feet::FootPlacement,
        }
        let file: File = path.json()?;
        file.feet.validate().map_err(|error| path.error(error))?;
        self.presets.feet = file.feet;
        Ok(())
    }

    /// Registers imported animation data for callers using their own asset loading.
    /// The client facade synchronizes its ready assets automatically.
    ///
    /// Registering a model again rebuilds its rigs from the rest pose, unless its skeleton,
    /// clips and markers are the ones already registered. A reload that only brings back
    /// mesh or texture data leaves every rig as it is.
    pub fn register_model(&mut self, id: ModelId, asset: &AssetModel) -> Result<(), Error> {
        amper_client_core::heap_scope!(Anim);
        let previous = self.models.get(&id);
        if previous.is_some_and(|entry| entry.data.built_from(asset)) {
            return Ok(());
        }
        let mut markers = self.markers.clone();
        let mut sockets = self.sockets.clone();
        let data = Model::new(
            asset,
            previous.map(|entry| &entry.data),
            &mut markers,
            &mut sockets,
        )?;
        let mut graphs = Vec::new();
        let mut rigs = Vec::new();
        let mut failures = IdMap::new();
        for (index, unit) in self
            .rigs
            .iter()
            .enumerate()
            .filter(|(_, unit)| unit.model == id)
        {
            let graph = self
                .graphs
                .get(unit.graph.0 as usize)
                .ok_or("unknown animation graph")?;
            let result = bind(&mut graphs, unit.graph, graph, &data)
                .and_then(|bound| Rig::new(&data, graph, bound, &unit.config, &self.presets));
            match result {
                Ok(rig) => rigs.push((index, rig)),
                Err(error) if unit.rig.is_some() => return Err(error),
                Err(error) => {
                    failures.entry(unit.graph).or_insert(error);
                }
            }
        }
        self.markers = markers;
        self.sockets = sockets;
        let binding = self.next_binding;
        self.next_binding += 1;
        self.models.insert(
            id,
            ModelEntry {
                data,
                graphs,
                revision: None,
                binding,
                clipped: None,
                clip_reported: false,
            },
        );
        for (index, rig) in rigs {
            let graph = self.rigs[index].graph;
            if !failures.contains_key(&graph) {
                self.errors.shift_remove(&(id, graph));
            }
            self.rigs[index].replace_rig(rig);
        }
        // Several rigs can share a graph, and only some configurations may fail.
        for (graph, error) in failures {
            let key = (id, graph);
            if self.errors.insert(key, error.to_string()).is_none()
                && !self.pending_binding_errors.contains(&key)
            {
                self.pending_binding_errors.push(key);
            }
        }
        Ok(())
    }

    /// Register a ready asset with shared humanoid clips. Call at the asset boundary
    /// on each target revision, before adding rigs. Normal sync skips this revision.
    /// Supply target mapping JSON as bytes or `None` for automatic mapping. Returns
    /// an error if the target has not loaded or its skeleton or clips cannot bind.
    pub fn register_retargeted(
        &mut self,
        assets: &Assets,
        id: ModelId,
        set: &mut amper_assets::RetargetSet,
        target_profile: Option<&[u8]>,
    ) -> Result<(), Error> {
        let target = assets.model(id).ok_or("retarget target is not loaded")?;
        let animation = set.bind(target, target_profile)?;
        self.register_model(id, animation)?;
        self.models.get_mut(&id).expect("registered").revision = assets.revision(id);
        Ok(())
    }

    /// Whether this exact revision's clips are bound here, so the loaded copy can go.
    #[doc(hidden)]
    pub fn holds_clips(&self, model: ModelId, revision: u64) -> bool {
        self.models
            .get(&model)
            .is_some_and(|entry| entry.revision == Some(revision))
            && self.failed_revisions.get(&model) != Some(&revision)
    }

    /// Synchronizes ready models and calls `on_error` once for each rejected revision.
    /// A rig added before its model also reports a binding failure once per model
    /// and graph, until that binding succeeds.
    ///
    /// Drops the skeleton, clips and graph bindings of an unloaded model once no rig uses
    /// it. They come back when the model loads again. A model registered by hand and never
    /// loaded stays.
    pub fn sync_assets(&mut self, assets: &Assets, mut on_error: impl FnMut(ModelId, Error)) {
        amper_client_core::heap_scope!(Anim);
        let rigs = &self.rigs;
        self.models.retain(|&id, entry| {
            !entry
                .revision
                .is_some_and(|revision| assets.revision_unloaded(id, revision))
                || rigs.iter().any(|unit| unit.model == id)
        });
        for (id, revision, model) in assets.models() {
            if model.skin.is_none()
                || self
                    .models
                    .get(&id)
                    .is_some_and(|m| m.revision == Some(revision))
                || self.failed_revisions.get(&id) == Some(&revision)
            {
                continue;
            }
            if let Err(error) = self.register_model(id, model) {
                on_error(id, error);
            }
            // Remember rejected revisions too so a broken asset doesn't allocate each frame.
            if let Some(model) = self.models.get_mut(&id) {
                model.revision = Some(revision);
            } else {
                self.failed_revisions.insert(id, revision);
            }
        }
        for key in self.pending_binding_errors.drain(..) {
            if let Some(reason) = self.errors.get(&key) {
                on_error(key.0, reason.clone().into());
            }
        }
    }

    /// Resolves the graph's clip choices and joint names against a registered model.
    pub fn validate_graph(&mut self, model: ModelId, graph: GraphId) -> Result<(), Error> {
        amper_client_core::heap_scope!(Anim);
        let spec = self
            .graphs
            .get(graph.0 as usize)
            .ok_or("unknown animation graph")?;
        let entry = self
            .models
            .get_mut(&model)
            .ok_or("unknown animation model")?;
        bind(&mut entry.graphs, graph, spec, &entry.data)?;
        Ok(())
    }

    /// Returns `RigId(u32::MAX)` when the rig pool is full, the graph is unknown, or the graph
    /// does not bind to a registered model; [`binding_error`](Self::binding_error) has the reason.
    /// A rig added before its model is registered binds when the model arrives.
    pub fn add_rig(&mut self, model: ModelId, graph: GraphId, cfg: &RigConfig) -> RigId {
        amper_client_core::heap_scope!(Anim);
        let mut id = RigId(u32::MAX);
        if self.rigs.len() == self.rigs.capacity() {
            self.refused.0 += 1;
        } else if let Some(spec) = self.graphs.get(graph.0 as usize) {
            let mut instance = None;
            if let Some(entry) = self.models.get_mut(&model) {
                match bind(&mut entry.graphs, graph, spec, &entry.data)
                    .and_then(|bound| Rig::new(&entry.data, spec, bound, cfg, &self.presets))
                {
                    Ok(rig) => instance = Some(rig),
                    Err(error) => {
                        self.errors.insert((model, graph), error.to_string());
                    }
                }
            }
            if instance.is_some() || !self.models.contains_key(&model) {
                id = RigId(self.next_rig);
                self.next_rig = self.next_rig.checked_add(1).expect("rig ids exhausted");
                self.rigs.push(Unit {
                    id,
                    model,
                    graph,
                    config: cfg.clone(),
                    rig: instance,
                    root: Affine3A::IDENTITY,
                    params: vec![0.0; spec.params.len()],
                    commands: vec![None; spec.layers.len()],
                    aim: (None, 0.0),
                    ground: [None; 2],
                    foot_placement_enabled: true,
                    rate: UpdateRate::EveryFrame,
                    seen: true,
                    resumed: false,
                    pending: [0.0; 2],
                    evaluated_root: Affine3A::IDENTITY,
                });
            }
        }
        self.observer.emit(AnimCall::AddRig(id, model, graph));
        id
    }

    /// Returns the stored binding failure for this model and graph, if any.
    pub fn binding_error(&self, model: ModelId, graph: GraphId) -> Option<&str> {
        self.errors.get(&(model, graph)).map(String::as_str)
    }

    /// Removes the rig if present and reports the request to the observer.
    pub fn remove_rig(&mut self, rig: RigId) {
        // Rigs stay in the order of their IDs, which is how one is found.
        if let Ok(index) = self.slot(rig) {
            self.rigs.remove(index);
        }
        self.observer.emit(AnimCall::RemoveRig(rig));
    }

    /// Returns controls for a rig ID. Commands for missing rigs leave animation state unchanged.
    pub fn rig(&mut self, rig: RigId) -> RigMut<'_> {
        RigMut { anim: self, rig }
    }

    /// Returns `ParamId(u32::MAX)` for a name the graph does not declare. Setting that
    /// parameter does nothing.
    pub fn param(&self, graph: GraphId, name: &str) -> ParamId {
        self.graphs
            .get(graph.0 as usize)
            .and_then(|g| g.params.get_index_of(name))
            .map_or(ParamId(u32::MAX), |i| ParamId(i as u32))
    }

    /// Finds a layer by name, returning `None` for an unknown graph or layer.
    pub fn layer(&self, graph: GraphId, name: &str) -> Option<LayerId> {
        let graph = self.graphs.get(graph.0 as usize)?;
        graph
            .layers
            .iter()
            .position(|layer| layer.name == name)
            .map(|i| LayerId(i as u32))
    }

    /// Whether a rig without an explicit lean preset will bind the default fallback.
    pub fn has_default_lean(&self, graph: GraphId) -> bool {
        self.graphs
            .get(graph.0 as usize)
            .is_some_and(|spec| spec.lean(None).is_some())
    }

    /// Distinct resolved leaves of a state's blend in binding order. Returns
    /// None for a non-blend or unknown state. Missing clips are omitted so
    /// tools can inspect a graph even before successful model binding.
    pub fn blend_clips(
        &self,
        model: ModelId,
        graph: GraphId,
        layer: &str,
        state: &str,
    ) -> Option<Vec<ClipId>> {
        self.graphs
            .get(graph.0 as usize)?
            .blend_clips(&self.models.get(&model)?.data, layer, state)
    }

    /// Finds a clip by name, returning `None` for an unknown model or unavailable clip.
    pub fn clip(&self, model: ModelId, name: &str) -> Option<ClipId> {
        self.models.get(&model)?.data.clip(name)
    }

    /// Schedule the registered clip by ID using the same data as
    /// [`amper_assets::AnimSidecar::clip_events`]. No rig or update is required.
    pub fn clip_events(
        &self,
        model: ModelId,
        clip: ClipId,
        hz: u32,
        speed: f32,
    ) -> Result<Vec<amper_assets::ClipEvent<'_>>, Error> {
        let name = self
            .clip_name(model, clip)
            .ok_or("unknown animation clip")?;
        self.models[&model]
            .data
            .sidecar
            .clip_events(name, hz, speed)
    }

    /// Length of a clip in seconds.
    pub fn clip_seconds(&self, model: ModelId, clip: ClipId) -> Option<f32> {
        Some(self.models.get(&model)?.data.take(clip)?.clip.duration)
    }

    /// Returns the clip name if the model and clip are available.
    pub fn clip_name(&self, model: ModelId, clip: ClipId) -> Option<&str> {
        Some(&self.models.get(&model)?.data.take(clip)?.clip.name)
    }

    /// Returns the name at a zero-based bone index, or `None` for an unknown model or index.
    pub fn bone_name(&self, model: ModelId, bone: usize) -> Option<&str> {
        Some(
            &self
                .models
                .get(&model)?
                .data
                .skeleton
                .skin
                .bones
                .get(bone)?
                .name,
        )
    }

    /// Looks up a registered marker by name without creating one.
    pub fn marker(&self, name: &str) -> Option<MarkerId> {
        self.markers.get(name).copied()
    }

    /// Looks up a registered socket by name without creating one.
    pub fn socket_id(&self, name: &str) -> Option<SocketId> {
        self.sockets.get(name).copied()
    }

    /// Returns the bound rig’s motion sample, initially zeroed before its first evaluation.
    pub fn motion(&self, rig: RigId) -> Option<&trace::Motion> {
        Some(&self.unit(rig)?.rig.as_ref()?.motion)
    }

    /// Returns the current local pose of a bound rig, initially its rest pose.
    pub fn pose(&self, rig: RigId) -> Option<&Pose> {
        Some(self.unit(rig)?.rig.as_ref()?.body.pose())
    }

    /// Reads one layer's state from the rig's last completed update, without
    /// allocating. This is the same snapshot the pose hook saw for that frame.
    /// Returns `None` before the rig's first update and after a model rebind.
    pub fn layer_view(&self, rig: RigId, layer: LayerId) -> Option<LayerView<'_>> {
        let unit = self.unit(rig)?;
        let rig = unit.rig.as_ref()?;
        if !rig.initialized() {
            return None;
        }
        let entry = self.models.get(&unit.model)?;
        let graph = &entry.graphs.iter().find(|(id, _)| *id == unit.graph)?.1;
        rig.layer_view(layer, graph)
    }

    /// Returns the bound skeleton and its revision for the rig. Use the revision
    /// to refresh cached bone indices and scratch storage after a model rebind.
    pub fn rig_skeleton(&self, rig: RigId) -> Option<(&Skeleton, u64)> {
        let unit = self.unit(rig)?;
        unit.rig.as_ref()?;
        let model = self.models.get(&unit.model)?;
        Some((&model.data.skeleton, model.binding))
    }

    /// Markers and foot contacts from the latest update. Forward matching markers
    /// to presentation effects here or read a single layer with [`LayerView::events`].
    pub fn events(&self) -> &[AnimEvent] {
        &self.events
    }

    /// Starts a new frame of events and skinning palettes and advances visible rigs on their
    /// timelines.
    pub fn update(&mut self, time: FrameTime, timelines: &Timelines, palettes: &mut PaletteArena) {
        self.update_with_hooks(time, timelines, palettes, None);
    }

    /// Advances bound rigs and publishes final palettes and sockets. Optional hooks
    /// borrow game state for this update and run without allocating engine storage.
    pub fn update_with_hooks(
        &mut self,
        time: FrameTime,
        timelines: &Timelines,
        palettes: &mut PaletteArena,
        hooks: Option<&mut dyn PoseHooks>,
    ) {
        self.update_frame(time, timelines, palettes, hooks, false);
    }

    /// Runs the frame update with optional pose hooks and returns evaluation counts and timings
    /// in milliseconds.
    pub fn update_profiled(
        &mut self,
        time: FrameTime,
        timelines: &Timelines,
        palettes: &mut PaletteArena,
        hooks: Option<&mut dyn PoseHooks>,
    ) -> AnimFrameStats {
        self.update_frame(time, timelines, palettes, hooks, true)
    }

    fn update_frame(
        &mut self,
        time: FrameTime,
        timelines: &Timelines,
        palettes: &mut PaletteArena,
        mut hooks: Option<&mut dyn PoseHooks>,
        profile: bool,
    ) -> AnimFrameStats {
        amper_client_core::heap_scope!(Anim);
        let mut profiler = AnimProfiler {
            enabled: profile,
            stats: AnimFrameStats::default(),
        };
        let started = profiler.start();
        self.events.clear();
        palettes.begin_frame();
        for unit in &mut self.rigs {
            let Some(rig) = &mut unit.rig else { continue };
            rig.clear_motion();
            if !unit.seen {
                profiler.stats.unseen += 1;
                continue;
            }
            let pose_rig = unit.config.model_space;
            unit.pending[0] += rig::dt(timelines, TimelineId::World, time);
            unit.pending[1] += rig::dt(timelines, TimelineId::Rig(unit.id), time);
            let due = !rig.initialized()
                || unit.resumed
                || (time.index.wrapping_add(u64::from(unit.id.0))) % unit.rate.interval() == 0;
            let entry = &mut self.models[&unit.model];
            let graph = &entry
                .graphs
                .iter()
                .find(|(id, _)| *id == unit.graph)
                .expect("bound graph")
                .1;
            let model = &entry.data;
            if due {
                profiler.stats.rigs += 1;
                // A root without a size has no directions to pose in. The pose is made at the
                // last good one and carried from there, and the feet start anew after it.
                let sized = pose_rig || has_size(unit.root);
                let root = if pose_rig {
                    Affine3A::IDENTITY
                } else if sized {
                    unit.root
                } else {
                    unit.evaluated_root
                };
                let [world_dt, rig_dt] = std::mem::take(&mut unit.pending);
                rig.update(
                    Frame {
                        id: unit.id,
                        model,
                        graph,
                        root,
                        params: &unit.params,
                        commands: &mut unit.commands,
                        aim: unit.aim,
                        ground: unit.ground,
                        // The units that draw a shared pose move; the pose itself has no ground.
                        foot_placement_enabled: unit.foot_placement_enabled && !pose_rig && sized,
                        time,
                        world_dt,
                        rig_dt,
                        resumed: std::mem::take(&mut unit.resumed),
                    },
                    &mut self.events,
                    &mut hooks,
                    &mut profiler,
                );
                unit.evaluated_root = root;
                unit.resumed = !sized;
            } else {
                profiler.stats.held += 1;
            }
            let joints = &model.skeleton.skin.joints;
            let carry = carry(&unit.config, unit.root, unit.evaluated_root);
            let palette = if pose_rig {
                palettes.write_model_joints(unit.id, joints.len())
            } else {
                palettes.write_joints(unit.id, joints.len())
            };
            if let Some(palette) = palette {
                let globals = rig.body.globals();
                for (entry, joint) in palette.iter_mut().zip(joints) {
                    let global = globals[joint.bone as usize];
                    *entry = carry.map_or(global, |carry| carry * global) * joint.inverse_bind;
                }
                let (skin, published) = (joints.len(), palette.len());
                if published < skin {
                    self.clipped_joints += (skin - published) as u64;
                    if entry.clipped.is_none() {
                        entry.clipped = Some((skin, published));
                        self.clips_unreported = true;
                    }
                }
            }
        }
        AnimProfiler::record(&mut profiler.stats.total_ms, started);
        profiler.stats
    }

    /// Joints left out of palettes since start because a skin has more joints than a rig
    /// may publish. Vertices bound to those joints read another rig's matrices.
    pub fn clipped_joints(&self) -> u64 {
        self.clipped_joints
    }

    /// Reports each model whose skin was clipped by the last updates, once per registration.
    pub fn report_clipped_skins(&mut self, mut on_error: impl FnMut(ModelId, Error)) {
        if !std::mem::take(&mut self.clips_unreported) {
            return;
        }
        for (id, entry) in &mut self.models {
            if let Some((joints, published)) = entry.clipped.filter(|_| !entry.clip_reported) {
                entry.clip_reported = true;
                on_error(
                    *id,
                    format!(
                        "skin has {joints} joints but a rig publishes at most {published}; \
                         raise Capacities::joints_per_rig"
                    )
                    .into(),
                );
            }
        }
    }

    /// Reports `add_rig` calls refused since the last report because the rig pool was full.
    /// The refused rigs draw nothing, so the shell logs this every time it happens.
    pub fn report_refused_rigs(&mut self, mut on_error: impl FnMut(Error)) {
        let (refused, reported) = self.refused;
        if refused > reported {
            self.refused.1 = refused;
            on_error(
                format!(
                    "the animation rig pool is full: {} add_rig calls refused at {} rigs \
                     ({refused} since start); raise Capacities::rigs",
                    refused - reported,
                    self.rigs.capacity(),
                )
                .into(),
            );
        }
    }

    /// `add_rig` calls refused since start because the rig pool was full.
    pub fn refused_rigs(&self) -> u64 {
        self.refused.0
    }

    /// Rigs alive now, and the most there can be (`Capacities::rigs`).
    pub fn rig_count(&self) -> (usize, usize) {
        (self.rigs.len(), self.rigs.capacity())
    }

    /// Rigs are kept in the order of their IDs, which only ever rise.
    fn slot(&self, rig: RigId) -> Result<usize, usize> {
        self.rigs.binary_search_by_key(&rig, |unit| unit.id)
    }

    fn unit(&self, rig: RigId) -> Option<&Unit> {
        Some(&self.rigs[self.slot(rig).ok()?])
    }
}

fn bind<'a>(
    graphs: &'a mut Vec<(GraphId, BoundGraph)>,
    id: GraphId,
    graph: &Graph,
    data: &Model,
) -> Result<&'a BoundGraph, Error> {
    let index = if let Some(i) = graphs.iter().position(|(other, _)| *other == id) {
        i
    } else {
        let bound = graph.bind(data)?;
        let index = graphs.len();
        graphs.push((id, bound));
        index
    };
    Ok(&graphs[index].1)
}

impl Sockets for Anim {
    fn socket(&self, rig: RigId, socket: SocketId) -> Option<Affine3A> {
        let unit = self.unit(rig)?;
        let rig = unit.rig.as_ref()?;
        let model = &self.models.get(&unit.model)?.data;
        let (_, node) = model.socket_ids.iter().find(|(id, _)| *id == socket)?;
        let global = rig.body.globals()[*node];
        Some(Affine3A::from_mat4(
            carry(&unit.config, unit.root, unit.evaluated_root)
                .map_or(global, |carry| carry * global),
        ))
    }

    fn root(&self, rig: RigId) -> Option<Affine3A> {
        Some(self.unit(rig)?.root)
    }
}

/// Mutable controls for one rig ID in an animation system.
pub struct RigMut<'a> {
    anim: &'a mut Anim,
    rig: RigId,
}

impl RigMut<'_> {
    fn unit_mut(&mut self) -> Option<&mut Unit> {
        let index = self.anim.slot(self.rig).ok()?;
        Some(&mut self.anim.rigs[index])
    }

    /// Sets how often the rig is evaluated: every frame for what the player is looking at,
    /// less often for the far end of a crowd. See [`UpdateRate`].
    pub fn set_update_rate(&mut self, rate: UpdateRate) {
        if let Some(unit) = self.unit_mut() {
            unit.rate = rate;
        }
    }

    /// Says whether anything draws this rig. An unseen rig is not evaluated and publishes no
    /// palette, so an instance drawn from it is skipped; its clips and clocks stand still,
    /// and it carries on from where it stopped when it is seen again.
    pub fn set_seen(&mut self, seen: bool) {
        if let Some(unit) = self.unit_mut()
            && unit.seen != seen
        {
            unit.seen = seen;
            unit.resumed = seen;
            unit.pending = [0.0; 2];
        }
    }

    /// Apply one layer's extracted motion to a world rig for the next evaluation.
    /// Call once after each update. Returns the new transform for the game entity.
    pub fn apply_root_motion(&mut self, layer: LayerId) -> Option<Affine3A> {
        let delta = self.unit_mut()?.rig.as_mut()?.take_motion(layer)?;
        let mut root = self.unit_mut()?.root;
        delta.apply(&mut root);
        self.set_root(root);
        Some(root)
    }

    /// Sets the model-to-world transform for a world-space rig.
    pub fn set_root(&mut self, xf: Affine3A) {
        amper_client_core::heap_scope!(Anim);
        if let Some(unit) = self.unit_mut() {
            unit.root = xf;
        }
        self.anim.observer.emit(AnimCall::SetRoot(self.rig, xf));
    }

    /// Samples every layer at `seconds` into its clip on the next update, instead of
    /// advancing the clip clock, then lets playback continue from there. Tools and
    /// screenshot captures use it to pose a rig at an exact moment; a game normally lets
    /// clips run on the frame clock.
    pub fn set_time(&mut self, seconds: f32) {
        if seconds.is_finite()
            && let Some(unit) = self.unit_mut()
            && let Some(rig) = &mut unit.rig
        {
            rig.seek(seconds.max(0.0));
        }
    }

    fn param_kind(&self, p: ParamId) -> Option<Kind> {
        let unit = self.anim.unit(self.rig)?;
        let (_, kind) = self.anim.graphs[unit.graph.0 as usize]
            .params
            .get_index(p.0 as usize)?;
        Some(*kind)
    }

    /// Sets a finite value, treating nonzero as true for booleans. Ignores nonfinite values,
    /// unknown parameters and foot parameters.
    pub fn set_param(&mut self, p: ParamId, v: f32) {
        amper_client_core::heap_scope!(Anim);
        if let Some(kind) = self.param_kind(p)
            && kind != Kind::Foot
            && v.is_finite()
            && let Some(unit) = self.unit_mut()
        {
            unit.params[p.0 as usize] = if kind == Kind::Bool {
                (v != 0.0) as u8 as f32
            } else {
                v
            };
        }
        self.anim.observer.emit(AnimCall::SetParam(self.rig, p, v));
    }

    /// Sets a parameter declared as `foot` in the graph.
    pub fn set_foot_param(&mut self, p: ParamId, foot: Foot) {
        amper_client_core::heap_scope!(Anim);
        if self.param_kind(p) == Some(Kind::Foot)
            && let Some(unit) = self.unit_mut()
        {
            unit.params[p.0 as usize] = foot as u8 as f32;
        }
        self.anim
            .observer
            .emit(AnimCall::SetFootParam(self.rig, p, foot));
    }

    /// Queues playback for the next evaluation, replacing any pending command on this layer.
    pub fn play(&mut self, layer: LayerId, clip: ClipId, opts: &Play) {
        amper_client_core::heap_scope!(Anim);
        if let Some(unit) = self.unit_mut()
            && let Some(cmd) = unit.commands.get_mut(layer.0 as usize)
        {
            *cmd = Some(Command::Play(clip, *opts));
        }
        self.anim
            .observer
            .emit(AnimCall::Play(self.rig, layer, clip, *opts));
    }

    /// Preview a graph edge on the next update, ignoring its guard.
    pub fn preview_edge(&mut self, layer: LayerId, destination: usize) {
        if let Some(unit) = self.unit_mut()
            && let Some(cmd) = unit.commands.get_mut(layer.0 as usize)
        {
            *cmd = Some(Command::Preview(destination));
        }
    }

    /// Sends a layer to `state` over the fewest transitions and exits, whatever their conditions
    /// say. Each state on the way shows for its `min_seconds` and until the blend into it has
    /// ended. No other transition is taken until the layer arrives. [`Self::play`],
    /// [`Self::stop`] and another call replace the journey; during a clip from `play` it waits.
    ///
    /// Returns `false`, and changes nothing, when the layer has no such state or no way to it.
    pub fn travel(&mut self, layer: LayerId, state: &str) -> bool {
        amper_client_core::heap_scope!(Anim);
        let Some(unit) = self.anim.unit(self.rig) else {
            return false;
        };
        let index = layer.0 as usize;
        let found = self
            .anim
            .models
            .get(&unit.model)
            .and_then(|entry| entry.graphs.iter().find(|(id, _)| *id == unit.graph))
            .and_then(|(_, graph)| graph.layers.get(index))
            .and_then(|graph| {
                let to = graph.states.iter().position(|s| s.name == state)?;
                let from = unit
                    .rig
                    .as_ref()
                    .and_then(|rig| rig.state(index))
                    .unwrap_or(graph.initial);
                graph.route(from, to).map(|_| to)
            });
        let Some(to) = found else {
            return false;
        };
        if let Some(unit) = self.unit_mut()
            && let Some(cmd) = unit.commands.get_mut(index)
        {
            *cmd = Some(Command::Travel(to));
        }
        true
    }

    /// Queues a return to the initial state or fades out a stateless layer. The requested blend
    /// is in seconds and subject to the layer minimum.
    pub fn stop(&mut self, layer: LayerId, blend: f32) {
        amper_client_core::heap_scope!(Anim);
        if let Some(unit) = self.unit_mut()
            && let Some(cmd) = unit.commands.get_mut(layer.0 as usize)
        {
            *cmd = Some(Command::Stop(blend));
        }
        self.anim
            .observer
            .emit(AnimCall::Stop(self.rig, layer, blend));
    }

    /// Aim the enabled look chain at a point in the rig root’s destination space
    /// (world coordinates for a world-space rig). The angle limit applies before
    /// weight, which clamps to 0–1. The initial target is absent with zero weight.
    /// Pass `None` to release. Nonfinite points also clear the target.
    pub fn look_at(&mut self, target: Option<Vec3>, weight: f32) {
        amper_client_core::heap_scope!(Anim);
        if let Some(unit) = self.unit_mut() {
            unit.aim = (
                target.filter(|point| point.is_finite()),
                weight.clamp(0.0, 1.0),
            );
        }
        self.anim
            .observer
            .emit(AnimCall::LookAt(self.rig, target, weight));
    }

    /// Supplies world-space ground heights under the left and right ball joints.
    /// A missing height uses the clip's floor for contact detection.
    pub fn set_ground(&mut self, heights: [Option<f32>; 2]) {
        if let Some(unit) = self.unit_mut() {
            unit.ground = heights.map(|height| height.filter(|height| height.is_finite()));
        }
    }

    /// Enables foot IK and warping when the graph allows it. A change clears
    /// the current locks, including any in-progress pivot step.
    pub fn set_foot_placement_enabled(&mut self, enabled: bool) {
        amper_client_core::heap_scope!(Anim);
        if let Some(unit) = self.unit_mut()
            && unit.foot_placement_enabled != enabled
        {
            unit.foot_placement_enabled = enabled;
            if let Some(rig) = &mut unit.rig {
                rig.reset_foot_placement();
            }
            self.anim
                .observer
                .emit(AnimCall::SetFootPlacementEnabled(self.rig, enabled));
        }
    }

    /// Returns the support side (0 left, 1 right), or `None` without bound feet. When both or
    /// neither are planted, the left wins unless the right toe is over 2 mm lower.
    pub fn planted_foot(&self) -> Option<u8> {
        let unit = self.anim.unit(self.rig)?;
        unit.rig.as_ref()?.planted()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_assets::{Bone, BoneTrack, Clip as AssetClip, Joint, Skin, Track, Trs};

    /// Two bones and one clip whose arm rotates by a known amount at each sample.
    fn model() -> AssetModel {
        let rest = Trs {
            translation: Vec3::ZERO,
            rotation: glam::Quat::IDENTITY,
            scale: Vec3::ONE,
        };
        let bone = |name: &str, parent, rest| Bone {
            name: name.into(),
            parent,
            rest,
        };
        AssetModel {
            skin: Some(Skin {
                bones: vec![
                    bone("root", None, rest),
                    bone(
                        "arm",
                        Some(0),
                        Trs {
                            translation: Vec3::Y,
                            ..rest
                        },
                    ),
                ],
                joints: vec![
                    Joint {
                        bone: 0,
                        inverse_bind: Mat4::IDENTITY,
                    },
                    Joint {
                        bone: 1,
                        inverse_bind: Mat4::from_translation(-Vec3::Y),
                    },
                ],
                sockets: Vec::new(),
            }),
            clips: vec![AssetClip {
                name: "wave".into(),
                fps: 10,
                duration: 0.3,
                sample_count: 4,
                tracks: vec![BoneTrack {
                    bone: 1,
                    translation: None,
                    rotation: Some(Track::Samples(
                        (0..4)
                            .map(|sample| glam::Quat::from_rotation_z(sample as f32 * 0.5))
                            .collect(),
                    )),
                }],
            }],
            ..Default::default()
        }
    }

    fn step(anim: &mut Anim, timelines: &mut Timelines, palettes: &mut PaletteArena, index: u64) {
        let dt = 1.0 / 60.0;
        let frame = FrameTime {
            index,
            now: f64::from(index as u32) * f64::from(dt),
            dt,
            real_dt: dt,
            fixed: true,
        };
        timelines.begin(frame);
        anim.update(frame, timelines, palettes);
        timelines.end_frame();
    }

    /// Rotation of the arm joint about Z, from the published pose.
    fn arm_angle(anim: &Anim, rig: RigId) -> f32 {
        anim.pose(rig).expect("the rig is bound").rotations[1]
            .to_scaled_axis()
            .z
    }

    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    #[test]
    fn graph_edit_rebinds_only_its_rigs_and_rejects_missing_clips() {
        let file = std::env::temp_dir().join(format!("graph-{}.json", std::process::id()));
        let source = r#"{"graph":"test","layers":[{"name":"base","timeline":"world","states":{"idle":{"clip":"{move}","loop":true}}}]}"#;
        std::fs::write(&file, source).unwrap();
        let mut anim = Anim::with_capacity(2);
        let id = ModelId(0);
        anim.register_model(id, &model()).unwrap();
        let mut vars = GraphVars::new();
        vars.insert("move".into(), "wave".into());
        let graph = anim.load_graph(&DataPath::new(&file), &vars).unwrap();
        let other = anim.single_clip_graph("wave");
        let a = anim.add_rig(id, graph, &RigConfig::default());
        let b = anim.add_rig(id, other, &RigConfig::default());
        step(
            &mut anim,
            &mut Timelines::new(2),
            &mut PaletteArena::new(2, 4),
            0,
        );
        std::fs::write(&file, source.replace("{move}", "missing")).unwrap();
        assert!(anim.reload_graphs(&file).is_err());
        assert!(anim.layer_view(a, LayerId(0)).is_some());
        std::fs::write(
            &file,
            source.replace(r#""layers""#, r#""params":{"speed":"f32"},"layers""#),
        )
        .unwrap();
        anim.reload_graphs(&file).unwrap();
        assert_eq!(anim.unit(a).unwrap().params.len(), 1);
        assert!(anim.layer_view(a, LayerId(0)).is_none());
        assert!(anim.layer_view(b, LayerId(0)).is_some());
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn single_clip_graph_binds_and_set_time_seeks_the_pose() {
        let id = ModelId(0);
        let mut anim = Anim::with_capacity(1);
        anim.register_model(id, &model()).expect("valid model");
        let graph = anim.single_clip_graph("wave");
        let rig = anim.add_rig(id, graph, &RigConfig::default());
        assert_eq!(anim.binding_error(id, graph), None);
        let mut timelines = Timelines::new(1);
        let mut palettes = PaletteArena::new(1, 2);

        // Seeking before the first update still samples the requested time.
        anim.rig(rig).set_time(0.1);
        step(&mut anim, &mut timelines, &mut palettes, 0);
        assert!(
            (arm_angle(&anim, rig) - 0.5).abs() < 1e-4,
            "{:?}",
            arm_angle(&anim, rig)
        );

        // And it keeps working once the clip clock is running.
        anim.rig(rig).set_time(0.2);
        step(&mut anim, &mut timelines, &mut palettes, 1);
        assert!(
            (arm_angle(&anim, rig) - 1.0).abs() < 1e-4,
            "{:?}",
            arm_angle(&anim, rig)
        );
    }
}
