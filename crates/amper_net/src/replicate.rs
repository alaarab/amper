//! The game supplies quantised data and input conversion. Replication owns the per-peer wire state.

pub use crate::client::clock::DelayFloor;
use crate::{
    event_ring::{EventWire, Timed},
    frame::{Cue, Entity, Frame, Snapshot},
    header::{Protocol, SnapshotFlags},
    server::Detach,
    slots::{Despawn, NetId, QPos},
};
use amper_core::{
    Predicted, Rules, Seat, Tick, Vec2,
    predictor::CauseHints,
    wire::{Delta, Wire, WireCx},
};

/// Build with [SessionConfig::new]: the struct can gain fields.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct SessionConfig {
    pub protocol: Protocol,
    pub wire: WireCx,
    /// Lower bound of a client's interpolation delay. The server ignores it.
    pub delay_floor: DelayFloor,
    /// Ticks the newest snapshot may pass a keyed prediction before the client
    /// reports it as mispredicted. The server ignores it.
    pub prediction_timeout: Tick,
}

/// Default for [SessionConfig::prediction_timeout]: one second.
pub const PREDICTION_TIMEOUT: Tick = 60;

impl SessionConfig {
    pub const fn new(protocol: Protocol, wire: WireCx) -> Self {
        Self {
            protocol,
            wire,
            delay_floor: DelayFloor::Fixed,
            prediction_timeout: PREDICTION_TIMEOUT,
        }
    }

    /// Opts a client into a different interpolation delay floor.
    #[must_use]
    pub const fn with_delay_floor(mut self, floor: DelayFloor) -> Self {
        self.delay_floor = floor;
        self
    }

    /// Sets how many ticks a keyed prediction waits for its authoritative copy.
    #[must_use]
    pub const fn with_prediction_timeout(mut self, ticks: Tick) -> Self {
        self.prediction_timeout = ticks;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SequencedInput<T> {
    pub seq: u16,
    pub tick: Tick,
    pub value: T,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputAcks {
    pub press: u16,
    pub request: u16,
}

impl Default for InputAcks {
    fn default() -> Self {
        Self {
            press: u16::MAX,
            request: u16::MAX,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PressDisposition {
    Apply,
    Superseded,
    Expired,
}

#[derive(Clone, Copy)]
pub struct Recipient {
    pub seat: Seat,
    pub input_acks: InputAcks,
    pub flags: SnapshotFlags,
}

/// Reusable staging for a recipient. The server sorts each table by net ID and
/// retains one record per ID. Emitting sorted, unique IDs skips that work.
pub struct ViewSource<F, U, X> {
    pub fixed: F,
    pub units: Vec<U>,
    pub effects: Vec<X>,
    pub focus: QPos,
}

impl<F: Default, U, X> ViewSource<F, U, X> {
    pub fn with_capacity(units: usize, effects: usize) -> Self {
        Self {
            fixed: F::default(),
            units: Vec::with_capacity(units),
            effects: Vec::with_capacity(effects),
            focus: [0; 2],
        }
    }

    pub(crate) fn clear(&mut self) {
        self.fixed = F::default();
        self.units.clear();
        self.effects.clear();
        self.focus = [0; 2];
    }
}

pub enum ReplicatedEvent<E> {
    Reliable(Timed<E>),
    Cue(Cue<E>),
}

pub type View<R, P, const NU: usize = 128, const NX: usize = 128> = Frame<
    <P as Replicate<R>>::Fixed,
    <P as Replicate<R>>::Unit,
    <P as Replicate<R>>::Effect,
    NU,
    NX,
>;

pub(crate) type Decoded<R, P, const NU: usize, const NX: usize> =
    Snapshot<View<R, P, NU, NX>, <P as Replicate<R>>::Event>;

pub type Source<R, P> =
    ViewSource<<P as Replicate<R>>::Fixed, <P as Replicate<R>>::Unit, <P as Replicate<R>>::Effect>;

/// What one game replicates and how its step inputs are assembled. Every method has a
/// default where a game can ignore it; `fill`, `neutral` and `input` are the core.
pub trait Replicate<R: Rules> {
    /// Aggregate delta with a valid zero-change encoding, such as a derived struct.
    type Fixed: Delta;
    type Unit: Entity;
    /// Effects are replicated units with slots of their own. A game with no
    /// effects names `()`: the empty [`Entity`], which never reaches the wire.
    type Effect: Entity;
    /// Reliable events ride in snapshots until acknowledged. A game with no
    /// events names `()`, the empty [`EventWire`].
    type Event: EventWire;
    /// Aggregate delta of held controls, including a valid zero-change encoding.
    /// Discrete presses and requests use their own streams.
    type Input: Delta + Copy;
    /// Payloads implement the game-specific suffix of section 3.4. A game with
    /// no presses or requests names `()` for them: no payload bits, while the
    /// stream's own fields code as usual.
    type Press: Wire + Copy;
    type Request: Wire + Copy;

    /// Requests sharing a key enter the simulation on separate steps. Use the
    /// same key for every payload that writes the same step input field.
    /// Unclassified requests keep the legacy release and expiry behavior.
    fn request_kind(_request: Self::Request) -> Option<u8> {
        None
    }

    /// Snapshot interval for this recipient in simulation ticks, clamped to 1–4
    /// so the substitution feedback window covers the interval.
    fn snapshot_interval_ticks(&self, _world: &R, _seat: Seat) -> u8 {
        2
    }

    fn begin(&mut self, _world: &R) {}
    fn fill(&mut self, world: &R, recipient: Recipient, out: &mut Source<R, Self>)
    where
        Self: Sized;

    fn despawn(&self, _world: &R, _seat: Seat, _effect: bool, _id: NetId) -> Despawn {
        Despawn::Removed
    }

    /// Called once per step and recipient, including steps without a snapshot.
    fn events(
        &mut self,
        _world: &R,
        _seat: Seat,
        _events: &[R::Event],
        _emit: &mut dyn FnMut(ReplicatedEvent<Self::Event>),
    ) {
    }

    fn neutral(input: Self::Input) -> Self::Input;
    fn input(
        held: Self::Input,
        press: Option<SequencedInput<Self::Press>>,
        requests: &[SequencedInput<Self::Request>],
    ) -> R::Input;

    /// Replaced by [Replicate::idle_input] (`connected` true) and
    /// [Replicate::detached_input] (`connected` false), which call this until
    /// they are implemented.
    #[deprecated(note = "implement idle_input and detached_input")]
    fn fallback_input(&mut self, _world: &R, _seat: Seat, _connected: bool) -> R::Input {
        R::Input::default()
    }

    /// The step input of a connected seat that supplies none: it has sent no
    /// input on this connection yet, or [Replicate::flags] marks it `bot`. A
    /// seat that goes quiet after its first input is not asked here; its last
    /// held input is repeated and then passed through [Replicate::neutral].
    fn idle_input(&mut self, world: &R, seat: Seat) -> R::Input {
        #[allow(deprecated)]
        self.fallback_input(world, seat, true)
    }

    /// The step input of a seat with no connection: a bot, a stand-in or an idle seat.
    fn detached_input(&mut self, world: &R, seat: Seat) -> R::Input {
        #[allow(deprecated)]
        self.fallback_input(world, seat, false)
    }

    fn flags(&self, _world: &R, _seat: Seat) -> SnapshotFlags {
        SnapshotFlags::default()
    }

    /// Whether a held sample counts as the player doing nothing, for
    /// [`crate::server::SeatLink::last_active`]. Presses and requests always count as activity.
    fn is_neutral(_held: Self::Input) -> bool {
        false
    }

    /// A connection took this seat, or replaced the one that had it. The world
    /// is mutable so the game can queue a host command for the next step.
    /// Change only what the step itself records: replicas and journals see
    /// the step, not this call.
    fn attached(&mut self, _world: &mut R, _seat: Seat) {}

    /// The seat lost its connection, whoever closed it. Called once per loss,
    /// before the next step chooses the seat's input.
    fn detached(&mut self, _world: &mut R, _seat: Seat, _why: Detach) {}

    /// Checked after each step. Once true the match stops stepping the world
    /// and its seats and only serves the tail to delayed spectators, as after
    /// [`crate::server::ServerMatch::finish`].
    fn ended(&self, _world: &R) -> bool {
        false
    }

    /// Expiry and supersession can emit game-specific rejection events.
    fn press_result(
        &mut self,
        _world: &R,
        _seat: Seat,
        _press: SequencedInput<Self::Press>,
        _disposition: PressDisposition,
        _events: &mut Vec<R::Event>,
    ) {
    }
}

/// A replicator's client-side interpretation of its own view.
pub trait PredictReplication<R: Predicted, const NU: usize = 128, const NX: usize = 128>:
    Replicate<R> + Sized
{
    fn checkpoint(fixed: &Self::Fixed) -> Option<&R::Checkpoint>;
    fn input_acks(fixed: &Self::Fixed) -> InputAcks;
    fn position(checkpoint: &R::Checkpoint) -> Vec2;
    fn context(view: &View<R, Self, NU, NX>) -> R::Context;
    fn cause_hints(
        _view: &View<R, Self, NU, NX>,
        _previous: Option<&R::Context>,
        _context: &R::Context,
    ) -> CauseHints {
        CauseHints::default()
    }
    /// Own-seat receipts are presented immediately. Other events follow the render clock.
    fn is_receipt(_event: &Self::Event, _seat: Seat) -> bool {
        false
    }
    /// Key of a predicted rules event that the server will confirm with a
    /// replicated event of the same key, such as the local seat's hit on a
    /// target: `(target id, cast sequence)` packed into 64 bits. `None` (the
    /// default) leaves the event unmatched.
    fn predicted_key(_event: &R::Event, _seat: Seat) -> Option<u64> {
        None
    }
    /// Key of a replicated event for `seat` that confirms a prediction with
    /// the same [PredictReplication::predicted_key]. A keyed event is delivered
    /// on arrival as [Confirmed](crate::client::EventSource::Confirmed) when
    /// it matches a pending prediction, otherwise as
    /// [Receipt](crate::client::EventSource::Receipt). `None` (the default)
    /// keeps [PredictReplication::is_receipt] and the render clock.
    fn receipt_key(_event: &Self::Event, _seat: Seat) -> Option<u64> {
        None
    }
}
