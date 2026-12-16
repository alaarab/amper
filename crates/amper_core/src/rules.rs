//! The contracts every game implements. Deliberately small: a game adds a hook only when it
//! needs one.

/// A simulation tick (typically 60 Hz). Tick 0 is the state before the first step.
pub type Tick = u32;

/// A player seat in a match.
pub type Seat = u8;

/// A deterministic game: the same config, seed and inputs give the same bits everywhere.
pub trait Rules: Sized + 'static {
    /// Map, seats, mode, defs.
    type Config;
    /// One seat's command for one tick.
    type Input: Copy + Default;
    /// Facts for presentation, stats and highlight search.
    type Event;

    /// Builds the initial tick-zero state reproducibly from the match configuration and seed.
    fn new(config: &Self::Config, seed: u64) -> Self;
    /// Advance one tick. `inputs` has one entry per seat. Events are appended, never cleared.
    fn step(&mut self, inputs: &[Self::Input], events: &mut Vec<Self::Event>);
    /// Identifies the current state and the input tick needed to advance it.
    fn tick(&self) -> Tick;
    /// Canonical hash of the whole state, built with [`crate::Hasher64`].
    fn hash(&self) -> u64;
}

/// A game whose client predicts its own seat and reconciles against the authority.
pub trait Predicted: Rules {
    /// Exact state of one predicted seat.
    type Checkpoint: crate::wire::Delta + crate::wire::Wire;
    /// Context built from the replicated view: proxies and dynamic walls.
    type Context;

    /// Overwrites the reusable checkpoint with the seat’s state at the current tick.
    fn capture(&self, seat: Seat, out: &mut Self::Checkpoint);
    /// Reanchors the seat at the authoritative tick using replicated context before pending inputs are replayed.
    fn restore(
        &mut self,
        seat: Seat,
        tick: Tick,
        checkpoint: &Self::Checkpoint,
        cx: &Self::Context,
    );
    /// Distance in metres between the seat's positions in two checkpoints.
    fn position_error(a: &Self::Checkpoint, b: &Self::Checkpoint) -> f32;
    /// True when a correction must snap.
    fn discontinuity(a: &Self::Checkpoint, b: &Self::Checkpoint) -> bool;

    /// Policy for classifying, snapping and blending corrections after restore and replay.
    fn correction_policy(&self) -> &dyn crate::predictor::CorrectionPolicy {
        &crate::predictor::DefaultCorrectionPolicy
    }
}
