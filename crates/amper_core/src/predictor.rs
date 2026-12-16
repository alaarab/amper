//! Local prediction and checkpoint reconciliation on the rules tick timeline.

use crate::{Predicted, Seat, Tick, Vec2, wire::Delta};

/// Maximum number of simulation ticks prediction may lead the last accepted checkpoint.
pub const MAX_PENDING: u32 = 60;
const INPUT_HISTORY: usize = 128;
const CHECKPOINT_HISTORY: usize = 64;

/// Evidence supplied by the caller when reconciling a seat against server state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CauseHints {
    /// The authority substituted an input for the player’s command.
    pub substituted: bool,
    /// An outside influence may have changed the predicted state.
    pub external: bool,
    /// Collision contact may explain the discrepancy and affects default snap distance.
    pub contact: bool,
    /// Motion was imposed on the seat, disabling distance-based snapping under the default policy.
    pub forced_motion: bool,
    /// Replay against changed blocking geometry even if the seat checkpoint matches.
    pub blocking_proxy_moved: bool,
}

/// Classification used to index [`PredictionCounters::corrections_5cm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum CorrectionCause {
    /// Attributed to the authority replacing a command.
    Substituted,
    /// Attributed to an outside influence or forced motion.
    External,
    /// Attributed to collision contact.
    Contact,
    /// No specific cause was identified.
    Unexplained,
}

/// Classifies and controls presentation of same-tick prediction corrections.
pub trait CorrectionPolicy {
    /// Classifies a correction whose position error exceeds 5 cm. Returning `None`
    /// leaves the correction unclassified and skips the per-cause counters.
    fn classify(&self, hints: &CauseHints) -> Option<CorrectionCause> {
        Some(if hints.external || hints.forced_motion {
            CorrectionCause::External
        } else if hints.substituted {
            CorrectionCause::Substituted
        } else if hints.contact {
            CorrectionCause::Contact
        } else {
            CorrectionCause::Unexplained
        })
    }

    /// Optional game-specific label for errors over 5 cm. Independent of the
    /// four built-in counter buckets, even when `classify` returns `None`.
    fn game_cause(&self, _hints: &CauseHints) -> Option<&'static str> {
        None
    }

    /// Distance in metres above which to snap. `None` disables distance-based snapping.
    /// A checkpoint discontinuity always snaps.
    fn snap_distance(&self, hints: &CauseHints) -> Option<f32> {
        (!hints.forced_motion).then_some(if hints.contact { 2.0 } else { 1.0 })
    }

    /// Blend duration in seconds for a correction that grows the render offset.
    /// Return zero for an immediate correction.
    fn blend_seconds(&self, hints: &CauseHints, error: f32) -> f32 {
        if (hints.contact && error > 1.0) || hints.forced_motion {
            0.200
        } else {
            0.125
        }
    }
}

/// The built-in classification and presentation policy.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultCorrectionPolicy;

impl CorrectionPolicy for DefaultCorrectionPolicy {}

/// Cumulative reconciliation statistics retained across [`Predictor::reset`].
#[derive(Clone, Copy, Debug, Default)]
pub struct PredictionCounters {
    /// Classified errors strictly over five centimetres, indexed by [`CorrectionCause`].
    pub corrections_5cm: [u64; 4],
    /// Corrections won by [`CorrectionCause::Substituted`] that also carried the contact hint.
    pub substituted_contact: u64,
    /// Corrections applied without blending due to a discontinuity or exceeded snap distance.
    pub snaps: u64,
    /// Accepted authoritative checkpoints, including matches.
    pub reconciles: u64,
    /// Matching checkpoints that skipped restore and replay.
    pub checkpoint_matches: u64,
    /// Total simulation steps repeated after restoring checkpoints.
    pub replay_ticks: u64,
    /// Most ticks replayed for any single accepted checkpoint.
    pub replay_max: u32,
}

/// Outcome of accepting one authoritative checkpoint.
#[derive(Clone, Copy, Debug)]
pub struct Reconciled {
    /// Authoritative checkpoint tick before replay.
    pub tick: Tick,
    /// Pending input steps repeated after restoration.
    pub replay_ticks: u32,
    /// A discontinuity or distance threshold cleared the presentation offset.
    pub snapped: bool,
    /// History agreed with the checkpoint and no proxy change forced replay.
    pub matched: bool,
    /// Position difference in metres between old and corrected present states, zero if no comparison ran.
    pub error: f32,
    /// The cause selected by the correction policy. [`Self::hints`] has the full picture.
    pub cause: Option<CorrectionCause>,
    /// Game-specific detail selected by [`CorrectionPolicy::game_cause`].
    pub game_cause: Option<&'static str>,
    /// Every hint the reconcile call carried, so a caller can classify the correction with its
    /// own policy (for example, treating contact on a substituted tick separately).
    pub hints: CauseHints,
}

/// Local prediction for one seat. It keeps a ring of inputs and checkpoints, steps the world
/// ahead of the authority with [`Predictor::predict`], and on a server checkpoint either
/// accepts the match or restores and replays the pending ticks with
/// [`Predictor::reconcile`]. The world is only ever stepped through this type, so predicted
/// and authoritative ticks share one timeline.
pub struct Predictor<R: Predicted> {
    world: R,
    seat: Seat,
    position: fn(&R::Checkpoint) -> Vec2,
    inputs: [Option<(Tick, R::Input)>; INPUT_HISTORY],
    history: Vec<Option<(Tick, R::Checkpoint)>>,
    commands: Vec<R::Input>,
    silent: Vec<R::Event>,
    authoritative: Option<Tick>,
    previous: R::Checkpoint,
    current: R::Checkpoint,
    render_offset: Vec2,
    blend_left: f32,
    counters: PredictionCounters,
}

impl<R: Predicted> Predictor<R> {
    /// Starts prediction for one seat using a checkpoint position extractor in metres. Reconcile before predicting.
    ///
    /// # Panics
    /// Panics if the seat index is outside `0..seats`.
    pub fn new(world: R, seat: Seat, seats: usize, position: fn(&R::Checkpoint) -> Vec2) -> Self {
        assert!(usize::from(seat) < seats);
        let mut history = Vec::with_capacity(CHECKPOINT_HISTORY);
        history.resize_with(CHECKPOINT_HISTORY, || None);
        Self {
            world,
            seat,
            position,
            inputs: [None; INPUT_HISTORY],
            history,
            commands: vec![R::Input::default(); seats],
            silent: Vec::with_capacity(256),
            authoritative: None,
            previous: R::Checkpoint::default(),
            current: R::Checkpoint::default(),
            render_offset: Vec2::ZERO,
            blend_left: 0.0,
            counters: PredictionCounters::default(),
        }
    }

    /// Simulation state including any locally predicted steps ahead of the authority.
    pub fn world(&self) -> &R {
        &self.world
    }
    /// Local player index whose commands are recorded and replayed.
    pub fn seat(&self) -> Seat {
        self.seat
    }
    /// Earlier interpolation sample, initially the same as the restored checkpoint before replay.
    pub fn previous(&self) -> &R::Checkpoint {
        &self.previous
    }
    /// Latest captured or restored seat state, default-initialized before the first reconciliation.
    pub fn current(&self) -> &R::Checkpoint {
        &self.current
    }
    /// Most recent accepted server tick, or `None` before synchronization or after reset.
    pub fn authoritative_tick(&self) -> Option<Tick> {
        self.authoritative
    }
    /// Running statistics for accepted checkpoints and their replay costs.
    pub fn counters(&self) -> &PredictionCounters {
        &self.counters
    }
    /// Displacement in metres to add to the displayed position while blending a correction.
    pub fn render_offset(&self) -> Vec2 {
        self.render_offset
    }

    /// Checks that the input tick matches the world and there is room to advance within [`MAX_PENDING`] after synchronization.
    pub fn can_predict(&self, tick: Tick) -> bool {
        tick == self.world.tick()
            && self
                .authoritative
                .is_some_and(|base| tick - base < MAX_PENDING)
    }

    /// Tick T supplies the command to step state T to state T+1.
    pub fn predict(&mut self, tick: Tick, input: R::Input, events: &mut Vec<R::Event>) -> bool {
        if !self.can_predict(tick) {
            return false;
        }
        self.inputs[tick as usize % INPUT_HISTORY] = Some((tick, input));
        self.commands[usize::from(self.seat)] = input;
        self.world.step(&self.commands, events);
        self.capture();
        true
    }

    /// Accepts a newer checkpoint, restoring and replaying available inputs unless history matches and blocking proxies stayed put. Ignores stale or duplicate ticks with `None`.
    pub fn reconcile(
        &mut self,
        tick: Tick,
        checkpoint: &R::Checkpoint,
        context: &R::Context,
        hints: CauseHints,
    ) -> Option<Reconciled> {
        let first = self.authoritative.is_none();
        if self.authoritative.is_some_and(|base| tick <= base) {
            return None;
        }
        self.authoritative = Some(tick);
        self.counters.reconciles += 1;
        for entry in &mut self.inputs {
            if entry.is_some_and(|(input_tick, _)| input_tick < tick) {
                *entry = None;
            }
        }
        for entry in &mut self.history {
            if entry.as_ref().is_some_and(|(sample, _)| *sample < tick) {
                *entry = None;
            }
        }
        let mut result = Reconciled {
            tick,
            replay_ticks: 0,
            snapped: false,
            matched: false,
            error: 0.0,
            cause: None,
            game_cause: None,
            hints,
        };
        let history = self.history[tick as usize % CHECKPOINT_HISTORY]
            .as_ref()
            .filter(|(sample, _)| *sample == tick);
        if !hints.blocking_proxy_moved
            && history.is_some_and(|(_, predicted)| predicted.same(checkpoint))
        {
            self.counters.checkpoint_matches += 1;
            result.matched = true;
            return Some(result);
        }

        let present = self.world.tick();
        let old = self.current.clone();
        self.world.restore(self.seat, tick, checkpoint, context);
        self.previous.clone_from(checkpoint);
        self.current.clone_from(checkpoint);
        self.history[tick as usize % CHECKPOINT_HISTORY] = Some((tick, checkpoint.clone()));
        for replay in tick..present.min(tick.saturating_add(MAX_PENDING)) {
            let Some((_, input)) = self.inputs[replay as usize % INPUT_HISTORY]
                .filter(|(stored, _)| *stored == replay)
            else {
                break;
            };
            self.silent.clear();
            self.commands[usize::from(self.seat)] = input;
            self.world.step(&self.commands, &mut self.silent);
            self.capture();
            result.replay_ticks += 1;
        }
        self.counters.replay_ticks += u64::from(result.replay_ticks);
        self.counters.replay_max = self.counters.replay_max.max(result.replay_ticks);
        if first || self.world.tick() != present {
            self.render_offset = Vec2::ZERO;
            self.blend_left = 0.0;
            return Some(result);
        }
        let correction = (self.position)(&old) - (self.position)(&self.current);
        result.error = R::position_error(&old, &self.current);
        let policy = self.world.correction_policy();
        if result.error > 0.05 {
            result.game_cause = policy.game_cause(&hints);
            if let Some(cause) = policy.classify(&hints) {
                self.counters.corrections_5cm[cause as usize] += 1;
                if cause == CorrectionCause::Substituted && hints.contact {
                    self.counters.substituted_contact += 1;
                }
                result.cause = Some(cause);
            }
        }
        if R::discontinuity(&old, &self.current)
            || policy
                .snap_distance(&hints)
                .is_some_and(|distance| result.error > distance)
        {
            self.render_offset = Vec2::ZERO;
            self.blend_left = 0.0;
            self.counters.snaps += 1;
            result.snapped = true;
        } else {
            let old_offset = self.render_offset.length_sq();
            self.render_offset = self.render_offset + correction;
            if self.render_offset.length_sq() > old_offset {
                self.blend_left = policy.blend_seconds(&hints, result.error);
                if self.blend_left <= 0.0 {
                    self.render_offset = Vec2::ZERO;
                }
            }
        }
        Some(result)
    }

    /// Linearly decays the render offset over elapsed seconds, ignoring negative time.
    pub fn advance_presentation(&mut self, seconds: f32) {
        if self.blend_left > 0.0 {
            let left = crate::det::max(self.blend_left - crate::det::max(seconds, 0.0), 0.0);
            self.render_offset = self.render_offset * (left / self.blend_left);
            self.blend_left = left;
        }
    }

    /// Reanchor after prediction is disabled or a connection is replaced.
    pub fn reset(&mut self) {
        self.authoritative = None;
        self.inputs.fill(None);
        self.history.fill_with(|| None);
        self.render_offset = Vec2::ZERO;
        self.blend_left = 0.0;
    }

    fn capture(&mut self) {
        self.previous.clone_from(&self.current);
        self.world.capture(self.seat, &mut self.current);
        let tick = self.world.tick();
        self.history[tick as usize % CHECKPOINT_HISTORY] = Some((tick, self.current.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Predicted, Rules};

    /// A world whose checkpoint is its tick, so any divergence is a full metre.
    #[derive(Default)]
    struct World(Tick, Option<ExternalPolicy>);

    impl Rules for World {
        type Config = ();
        type Input = u8;
        type Event = ();

        fn new(_: &(), _: u64) -> Self {
            Self::default()
        }
        fn step(&mut self, _: &[u8], _: &mut Vec<()>) {
            self.0 += 1;
        }
        fn tick(&self) -> Tick {
            self.0
        }
        fn hash(&self) -> u64 {
            u64::from(self.0)
        }
    }

    impl Predicted for World {
        type Checkpoint = u32;
        type Context = ();

        fn capture(&self, _: Seat, out: &mut u32) {
            *out = self.0;
        }
        fn restore(&mut self, _: Seat, tick: Tick, _: &u32, _: &()) {
            self.0 = tick;
        }
        fn position_error(a: &u32, b: &u32) -> f32 {
            if a == b { 0.0 } else { 1.0 }
        }
        fn discontinuity(_: &u32, _: &u32) -> bool {
            false
        }

        fn correction_policy(&self) -> &dyn CorrectionPolicy {
            match &self.1 {
                Some(policy) => policy,
                None => &DefaultCorrectionPolicy,
            }
        }
    }

    struct ExternalPolicy;

    impl CorrectionPolicy for ExternalPolicy {
        fn classify(&self, _: &CauseHints) -> Option<CorrectionCause> {
            Some(CorrectionCause::External)
        }

        fn game_cause(&self, hints: &CauseHints) -> Option<&'static str> {
            hints.contact.then_some("moving_platform")
        }

        fn blend_seconds(&self, _: &CauseHints, _: f32) -> f32 {
            0.5
        }

        fn snap_distance(&self, hints: &CauseHints) -> Option<f32> {
            hints.contact.then_some(0.5)
        }
    }

    #[test]
    fn game_policy_changes_cause_and_snap_distance() {
        let hints = CauseHints {
            substituted: true,
            contact: true,
            ..CauseHints::default()
        };
        let (_, default) = corrected(hints);
        let default = default.unwrap();
        assert_eq!(default.cause, Some(CorrectionCause::Substituted));
        assert!(!default.snapped);

        let mut predictor = primed();
        predictor.world.1 = Some(ExternalPolicy);
        let custom = predictor.reconcile(1, &0, &(), hints).unwrap();
        assert_eq!(custom.cause, Some(CorrectionCause::External));
        assert!(custom.snapped);
        assert_eq!(custom.game_cause, Some("moving_platform"));
        assert_eq!(default.game_cause, None);

        let mut blended = primed();
        blended.world.1 = Some(ExternalPolicy);
        let result = blended
            .reconcile(1, &0, &(), CauseHints::default())
            .unwrap();
        assert!(!result.snapped);
        blended.advance_presentation(0.25);
        assert_eq!(blended.blend_left, 0.25);
        blended.advance_presentation(0.25);
        assert_eq!(blended.render_offset, Vec2::ZERO);
    }

    fn new_predictor() -> Predictor<World> {
        Predictor::new(World::default(), 0, 1, |&value| {
            Vec2::new(value as f32, 0.0)
        })
    }

    /// The session's first sample is the authority; the predictor then steps once to tick 1.
    fn primed() -> Predictor<World> {
        let mut predictor = new_predictor();
        predictor.reconcile(0, &0, &(), CauseHints::default());
        assert!(predictor.predict(0, 0, &mut Vec::new()));
        predictor
    }

    #[test]
    fn contact_on_a_substituted_tick_keeps_both_hints() {
        let mut predictor = primed();
        let hints = CauseHints {
            substituted: true,
            contact: true,
            ..CauseHints::default()
        };
        let result = predictor.reconcile(1, &0, &(), hints).unwrap();
        assert_eq!(result.cause, Some(CorrectionCause::Substituted));
        assert!(result.hints.substituted && result.hints.contact);
        assert_eq!(result.hints, hints);
        assert_eq!(
            predictor.counters().corrections_5cm[CorrectionCause::Substituted as usize],
            1
        );
    }

    /// A correction at tick 1 whose authoritative checkpoint disagrees with the prediction.
    fn corrected(hints: CauseHints) -> (Predictor<World>, Option<Reconciled>) {
        let mut predictor = primed();
        let result = predictor.reconcile(1, &0, &(), hints);
        (predictor, result)
    }

    #[test]
    fn substituted_contact_counts_only_substituted_corrections_with_contact() {
        let (predictor, result) = corrected(CauseHints {
            substituted: true,
            contact: true,
            ..CauseHints::default()
        });
        assert_eq!(result.unwrap().cause, Some(CorrectionCause::Substituted));
        assert_eq!(predictor.counters().substituted_contact, 1);

        let others = [
            CauseHints {
                substituted: true,
                ..CauseHints::default()
            },
            CauseHints {
                contact: true,
                ..CauseHints::default()
            },
            CauseHints {
                substituted: true,
                contact: true,
                external: true,
                ..CauseHints::default()
            },
        ];
        for hints in others {
            let (predictor, result) = corrected(hints);
            assert!(result.is_some_and(|result| result.cause.is_some()));
            assert_eq!(predictor.counters().substituted_contact, 0);
        }
    }

    #[test]
    fn a_result_without_a_correction_still_carries_the_hints() {
        let mut predictor = primed();
        let hints = CauseHints {
            contact: true,
            ..CauseHints::default()
        };
        let matched = predictor.reconcile(1, &1, &(), hints).unwrap();
        assert!(matched.matched);
        assert_eq!(matched.cause, None);
        assert_eq!(matched.hints, hints);

        let mut fresh = new_predictor();
        let hints = CauseHints {
            external: true,
            ..CauseHints::default()
        };
        let first = fresh.reconcile(0, &0, &(), hints).unwrap();
        assert_eq!(first.cause, None);
        assert_eq!(first.hints, hints);
    }
}
