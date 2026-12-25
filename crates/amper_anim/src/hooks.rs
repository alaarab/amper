use glam::{Affine3A, Quat, Vec3};

use crate::{
    ClipId, LayerId, MarkerId, Pose, RigId, Skeleton,
    graph::Layer,
    layer::LayerState,
    model::{Model, Take},
    pose::sample_time,
};

/// Optional callbacks for a single animation update. Keep frame work allocation-free.
pub trait PoseHooks {
    /// World height under a pre-IK ball joint for locomotion states with terrain enabled.
    /// Return None to fall back to the explicit ground height or clip floor.
    /// The point and returned Y coordinate are in metres. Missing or nonfinite
    /// samples fade back to the fallback height. The default returns `None`.
    fn ground_height(&mut self, _rig: RigId, _ball: Vec3) -> Option<f32> {
        None
    }

    /// Lets the game choose per-bone sample times ([OverlaySample::set_time]) for each active single-clip layer
    /// other than locomotion. Runs before additive conversion, inertialization, and layer composition.
    fn sample_overlay(&mut self, _sample: &mut OverlaySample<'_>) {}

    /// Edits the blended local pose after lean and before foot placement.
    /// Configured engine spring and look passes still run after foot placement.
    fn edit_pose(&mut self, _edit: &mut PoseEdit<'_>) {}
}

/// The selected take and its clock for an active single-clip overlay.
pub struct OverlaySample<'a> {
    /// The rig being sampled.
    pub rig: RigId,
    /// The layer within the rig's graph.
    pub layer: LayerId,
    /// The selected clip ID, scoped to the rig's model.
    pub clip: ClipId,
    /// Authored seconds after playback, alignment, and loop handling.
    pub seconds: f32,
    pub(crate) looped: bool,
    pub(crate) mirrored: bool,
    pub(crate) model: &'a Model,
    pub(crate) take: &'a Take,
    pub(crate) times: &'a mut [Option<f32>],
    pub(crate) cleared: bool,
    pub(crate) overridden: &'a mut bool,
}

impl OverlaySample<'_> {
    /// Authored duration in seconds.
    pub fn duration(&self) -> f32 {
        self.take.clip.duration
    }

    /// Whether playback wraps at the clip duration.
    pub fn looped(&self) -> bool {
        self.looped
    }

    /// Whether the sampled take is reflected into the opposite lead.
    pub fn mirrored(&self) -> bool {
        self.mirrored
    }

    /// The bound skeleton. Bone indices refer to the output of this layer.
    pub fn skeleton(&self) -> &Skeleton {
        &self.model.skeleton
    }

    /// The first authored occurrence of a marker, in seconds.
    pub fn marker_seconds(&self, marker: MarkerId) -> Option<f32> {
        self.take.marker(marker)
    }

    /// Uses alternate authored seconds for this bone's translation and rotation this
    /// frame. Looping takes wrap and other takes clamp. The last write to a bone wins.
    /// Returns false for an out-of-range bone or non-finite time. The layer's mask,
    /// weight, playback clock, and emitted markers are preserved.
    pub fn set_time(&mut self, bone: usize, seconds: f32) -> bool {
        if bone >= self.times.len() || !seconds.is_finite() {
            return false;
        }
        if !self.cleared {
            self.times.fill(None);
            self.cleared = true;
        }
        self.times[bone] = Some(sample_time(seconds, self.duration(), self.looped));
        *self.overridden = true;
        true
    }
}

/// A read-only snapshot of one graph layer for the frame being edited.
///
/// Values are the ones the layer used for the pose passed to
/// [`PoseHooks::edit_pose`], after this update's transitions and time advance.
#[derive(Clone, Copy)]
pub struct LayerView<'a> {
    state: &'a LayerState,
    layer: &'a Layer,
}

impl<'a> LayerView<'a> {
    pub(crate) fn new(state: &'a LayerState, layer: &'a Layer) -> Self {
        Self { state, layer }
    }

    /// Markers crossed on this layer in the current update, in playback order.
    pub fn events(&self) -> &'a [amper_client_core::AnimEvent] {
        &self.state.events
    }

    /// Translation and yaw extracted on this update, before layer masks and weight.
    /// Read once per update for movement. Repeated reads return the same delta.
    /// Seeking or a nonpositive time step yields zero motion.
    pub fn root_motion(&self) -> crate::RootMotion {
        self.state.motion.raw.delta
    }

    /// Displacement in the previous heading, composing turns across loop boundaries.
    pub fn local_root_motion(&self) -> crate::RootMotion {
        self.state.motion.local.delta
    }

    /// The evaluated graph state's index within its layer, for mapping to
    /// [`Self::state_name`]. `None` while a command override plays or for a
    /// driven layer without states.
    pub fn state(&self) -> Option<u32> {
        self.state.active_state.map(|state| state as u32)
    }

    /// The evaluated graph state's authored name, or `None` while a command
    /// override plays or for a driven layer without states. Games use this to
    /// recognize start, stop, pivot, and locomotion.
    pub fn state_name(&self) -> Option<&str> {
        self.state
            .active_state
            .and_then(|state| self.layer.states.get(state))
            .map(|state| state.name.as_str())
    }

    /// The state [`RigMut::travel`](crate::RigMut::travel) is taking the layer to, or `None`
    /// once it has arrived.
    pub fn destination(&self) -> Option<&str> {
        self.state
            .destination()
            .and_then(|state| self.layer.states.get(state))
            .map(|state| state.name.as_str())
    }

    /// Seconds spent in the active state, or zero once the layer is inactive;
    /// it resets when the layer enters another state.
    pub fn elapsed(&self) -> f32 {
        if self.state.playing {
            self.state.elapsed
        } else {
            0.0
        }
    }

    /// The active single non-looping clip's playback length in layer seconds,
    /// measured from its actual entry sample to its endpoint, or `None` for
    /// blends and loops. Stepped motion uses this as the stop duration.
    pub fn duration(&self) -> Option<f32> {
        self.state.duration
    }

    /// The layer's composed weight after this frame's fades, in `0..=1`.
    pub fn weight(&self) -> f32 {
        self.state.weight
    }

    /// The normalized position in the active locomotion cycle, in `0..1`.
    pub fn phase(&self) -> f32 {
        self.state.phase
    }

    /// Signed phase rate in cycles per second, zero while a non-looping clip is
    /// held at its endpoint. Entering a state or changing the dominant blend clip
    /// can reposition phase, so use this with [`Self::phase`] rather than integrating it.
    pub fn cadence(&self) -> f32 {
        self.state.cadence
    }

    /// The authored clip speed times the layer's current playback rate.
    pub fn speed(&self) -> f32 {
        self.state.pose_speed
    }

    /// The blended clips and their weights in the active state, empty for a single clip.
    /// Games read the walk/run mix from this as a run influence.
    pub fn blend(&self) -> &[(ClipId, f32)] {
        &self.state.blend_weights
    }

    /// True when the layer has finished both pose correction and weight fading.
    pub fn settled(&self) -> bool {
        self.state.settled()
    }

    /// The state left by the transition still settling, with its inertialized age.
    pub fn previous(&self) -> Option<PreviousState<'a>> {
        let index = self.state.previous?;
        let name = self.layer.states.get(index)?.name.as_str();
        Some(PreviousState {
            state: index as u32,
            name,
            age: self.state.transition_age,
        })
    }
}

/// The state a layer is transitioning away from while inertialization settles.
#[derive(Clone, Copy)]
pub struct PreviousState<'a> {
    state: u32,
    name: &'a str,
    age: f32,
}

impl PreviousState<'_> {
    /// The previous state's index within its layer.
    pub fn state(&self) -> u32 {
        self.state
    }

    /// The previous state's authored name.
    pub fn state_name(&self) -> &str {
        self.name
    }

    /// Seconds since the transition began.
    pub fn age(&self) -> f32 {
        self.age
    }
}

/// The rig's frame inputs and blended local transforms at the pose edit stage.
pub struct PoseEdit<'a> {
    /// The rig whose pose is being edited.
    pub rig: RigId,
    /// The model-to-world transform used by animation and skinning.
    pub root: Affine3A,
    /// Elapsed seconds on the rig timeline.
    pub rig_dt: f32,
    /// Elapsed seconds on the world timeline.
    pub world_dt: f32,
    /// The skeleton that defines pose order, hierarchy, and fixed scales.
    pub skeleton: &'a Skeleton,
    pub(crate) pose: &'a mut Pose,
    pub(crate) layers: &'a [LayerState],
    pub(crate) graph_layers: &'a [Layer],
    pub(crate) edited: bool,
}

impl<'a> PoseEdit<'a> {
    /// Reads every layer's state for the pose passed to this hook, without allocating.
    /// The values already include this update's transitions and time advance.
    pub fn layers(&self) -> impl Iterator<Item = LayerView<'a>> + '_ {
        self.layers
            .iter()
            .zip(self.graph_layers)
            .map(|(state, layer)| LayerView::new(state, layer))
    }

    /// Reads one layer's state by its graph layer ID, without allocating.
    pub fn layer(&self, layer: LayerId) -> Option<LayerView<'a>> {
        let index = layer.0 as usize;
        Some(LayerView::new(
            self.layers.get(index)?,
            self.graph_layers.get(index)?,
        ))
    }

    /// Reads the current local pose in skeleton order.
    pub fn pose(&self) -> &Pose {
        self.pose
    }

    /// Borrow the whole pose for modifiers and physical bone blending.
    /// Preserve bone count and order. Globals are rebuilt after the hook.
    pub fn pose_mut(&mut self) -> &mut Pose {
        self.edited = true;
        self.pose
    }

    /// The local translations in skeleton order, for editing; marks the globals for recomputation.
    /// Write finite values (debug builds check after the hook).
    pub fn translations_mut(&mut self) -> &mut [Vec3] {
        self.edited = true;
        &mut self.pose.translations
    }

    /// The local rotations in skeleton order, for editing; marks the globals for recomputation.
    /// Write finite unit quaternions (debug builds check after the hook).
    pub fn rotations_mut(&mut self) -> &mut [Quat] {
        self.edited = true;
        &mut self.pose.rotations
    }
}
