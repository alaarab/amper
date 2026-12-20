//! Press-to-visible hit latency and remote-unit delay for one attacking client.
//!
//! The attacker presses at a target that is always in reach, and the hit lands
//! on the press tick. "Visible" is the client frame that first presents the
//! hit: the predicted event when the match keys its hits, otherwise the
//! authoritative event as the session delivers it.

use super::{ClientCase, Config, Distribution, run};
use amper_core::{Hasher64, Predicted, Rules, Seat, Tick, Vec2, wire::WireCx};
use amper_derive::{Delta, Wire};
use amper_net::{
    client::{
        ClientSession, EventSource,
        clock::{DelayFloor, TICK_HZ},
        input::Sample,
        interpolation::{Bounds, Motion},
    },
    event_ring::{EventWire, Timed},
    frame::Entity,
    header::Protocol,
    replicate::{
        InputAcks, PredictReplication, Recipient, Replicate, ReplicatedEvent, SequencedInput,
        SessionConfig, Source, View,
    },
    server::ServerMatch,
    slots::{NetId, QPos},
    transport::MemServer,
};
use std::{cell::RefCell, collections::BTreeMap, fmt, rc::Rc, time::Duration};

const SEATS: usize = 1;
const UNITS: usize = 4;
const TARGET: u16 = 1;
/// Presses start once the clock and lead have settled and the default delay
/// has shrunk to its floor.
const WARM_UP_TICKS: Tick = 600;
/// A press every 23 ticks, which cycles through every frame phase.
const PRESS_PERIOD: Tick = 23;

/// How the measured match presents hits and paces remote units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatencySetup {
    /// Key predicted and authoritative hits so the hit shows when predicted
    /// and its authoritative copy arrives as a confirmation.
    pub keyed: bool,
    /// Server snapshot interval in ticks: 2 for 30 Hz, 1 for 60 Hz.
    pub snapshot_interval: u8,
    /// The client's interpolation delay floor.
    pub delay_floor: DelayFloor,
}

impl LatencySetup {
    /// Unkeyed hits on the render clock, 30 Hz snapshots, the fixed floor.
    pub const BEFORE: Self = Self {
        keyed: false,
        snapshot_interval: 2,
        delay_floor: DelayFloor::Fixed,
    };
    /// Keyed hits at 30 Hz with the fixed floor.
    pub const KEYED: Self = Self {
        keyed: true,
        ..Self::BEFORE
    };
    /// Keyed hits at 60 Hz snapshots with the snapshot-interval floor.
    pub const KEYED_60HZ_FLOOR: Self = Self {
        keyed: true,
        snapshot_interval: 1,
        delay_floor: DelayFloor::SnapshotInterval,
    };
}

/// Milliseconds from press to presentation, over every press in the run.
#[derive(Clone, Copy, Debug)]
pub struct LatencyReport {
    /// The setup this run measured.
    pub setup: LatencySetup,
    /// Presses the client made after warm-up.
    pub presses: usize,
    /// Press to the first frame presenting the hit.
    pub visible_ms: Distribution,
    /// Press to the frame the authoritative hit is delivered, whatever its source.
    pub authoritative_ms: Distribution,
    /// Server's current tick minus the render clock, in milliseconds: how
    /// old the remote target is when drawn.
    pub remote_ms: Distribution,
    /// Remote entities held past extrapolation.
    pub interpolation_holds: u64,
    /// Authoritative hits delivered as [EventSource::Confirmed].
    pub confirmed: u64,
    /// Predictions reported by [ClientSession::mispredicted].
    pub mispredicted: u64,
}

impl fmt::Display for LatencyReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let LatencySetup {
            keyed,
            snapshot_interval,
            delay_floor,
        } = self.setup;
        write!(
            f,
            "keyed {keyed}, {} Hz snapshots, floor {delay_floor:?}: {} presses; visible p50 {:.0} p95 {:.0} ms; authoritative p50 {:.0} p95 {:.0} ms; remote p50 {:.0} p95 {:.0} ms; {} holds, {} confirmed, {} mispredicted",
            60 / u32::from(snapshot_interval.max(1)),
            self.presses,
            self.visible_ms.p50,
            self.visible_ms.p95,
            self.authoritative_ms.p50,
            self.authoritative_ms.p95,
            self.remote_ms.p50,
            self.remote_ms.p95,
            self.interpolation_holds,
            self.confirmed,
            self.mispredicted,
        )
    }
}

#[derive(Clone, Copy, Default, Delta, Wire)]
struct Checkpoint {
    #[delta(var(4, 8, 12), abs = 16)]
    casts: u16,
}

#[derive(Clone, Copy, Debug, Wire)]
struct Hit {
    victim: u16,
    cast: u16,
}

impl EventWire for Hit {}

#[derive(Clone, Delta, Default)]
struct Target {
    #[delta(spawn)]
    #[delta(net_id)]
    id: u32,
    #[delta(var(4, 8, 12), abs = 16)]
    x: i16,
}

impl Entity for Target {
    fn net_id(&self) -> NetId {
        self.id
    }
    fn priority(&self, _: QPos) -> f32 {
        1.0
    }
    fn motion(&self, _: Tick) -> Option<Motion> {
        Some(Motion {
            position: Vec2::new(f32::from(self.x) / 64.0, 0.0),
            ..Motion::default()
        })
    }
}

#[derive(Clone, Delta)]
struct Fixed {
    local: Option<Checkpoint>,
    #[delta(var(4, 8, 12), abs = 16)]
    press_ack: u16,
}

impl Default for Fixed {
    fn default() -> Self {
        Self {
            local: None,
            press_ack: u16::MAX,
        }
    }
}

struct World {
    tick: Tick,
    casts: u16,
}

impl Rules for World {
    type Config = ();
    /// The cast sequence of an attack pressed for this tick.
    type Input = Option<u16>;
    type Event = Hit;

    fn new(_: &(), _: u64) -> Self {
        Self { tick: 0, casts: 0 }
    }

    fn step(&mut self, inputs: &[Option<u16>], events: &mut Vec<Hit>) {
        self.tick += 1;
        if let Some(cast) = inputs[0] {
            // The target is always in reach: the hit lands on the press tick.
            self.casts = self.casts.wrapping_add(1);
            events.push(Hit {
                victim: TARGET,
                cast,
            });
        }
    }

    fn tick(&self) -> Tick {
        self.tick
    }

    fn hash(&self) -> u64 {
        let mut hash = Hasher64::new();
        hash.u32(self.tick).u32(u32::from(self.casts));
        hash.finish()
    }
}

impl Predicted for World {
    type Checkpoint = Checkpoint;
    type Context = ();

    fn capture(&self, _: Seat, out: &mut Checkpoint) {
        out.casts = self.casts;
    }
    fn restore(&mut self, _: Seat, tick: Tick, checkpoint: &Checkpoint, _: &()) {
        self.tick = tick;
        self.casts = checkpoint.casts;
    }
    fn position_error(_: &Checkpoint, _: &Checkpoint) -> f32 {
        0.0
    }
    fn discontinuity(_: &Checkpoint, _: &Checkpoint) -> bool {
        false
    }
}

struct Replicator<const KEYED: bool> {
    interval: u8,
}

impl<const KEYED: bool> Replicate<World> for Replicator<KEYED> {
    type Fixed = Fixed;
    type Unit = Target;
    type Effect = ();
    type Event = Hit;
    type Input = ();
    type Press = u16;
    type Request = ();

    fn snapshot_interval_ticks(&self, _: &World, _: Seat) -> u8 {
        self.interval
    }

    fn fill(&mut self, world: &World, recipient: Recipient, out: &mut Source<World, Self>) {
        out.fixed = Fixed {
            local: Some(Checkpoint { casts: world.casts }),
            press_ack: recipient.input_acks.press,
        };
        // The target paces back and forth one unit a tick.
        let phase = (world.tick % 512) as i16;
        out.units.push(Target {
            id: NetId::from(TARGET),
            x: if phase < 256 { phase } else { 512 - phase },
        });
    }

    fn events(
        &mut self,
        world: &World,
        _: Seat,
        events: &[Hit],
        emit: &mut dyn FnMut(ReplicatedEvent<Hit>),
    ) {
        for &event in events {
            emit(ReplicatedEvent::Reliable(Timed {
                tick: world.tick(),
                event,
            }));
        }
    }

    fn neutral(_: ()) {}

    fn input(_: (), press: Option<SequencedInput<u16>>, _: &[SequencedInput<()>]) -> Option<u16> {
        press.map(|press| press.value)
    }
}

impl<const KEYED: bool> PredictReplication<World, UNITS, 0> for Replicator<KEYED> {
    fn checkpoint(fixed: &Fixed) -> Option<&Checkpoint> {
        fixed.local.as_ref()
    }
    fn input_acks(fixed: &Fixed) -> InputAcks {
        InputAcks {
            press: fixed.press_ack,
            ..InputAcks::default()
        }
    }
    fn position(_: &Checkpoint) -> Vec2 {
        Vec2::ZERO
    }
    fn context(_: &View<World, Self, UNITS, 0>) {}
    fn predicted_key(hit: &Hit, _: Seat) -> Option<u64> {
        KEYED.then_some((u64::from(hit.victim) << 16) | u64::from(hit.cast))
    }
    fn receipt_key(hit: &Hit, seat: Seat) -> Option<u64> {
        Self::predicted_key(hit, seat)
    }
}

#[derive(Default)]
struct Trace {
    next_cast: u16,
    just_pressed: Vec<u16>,
    pressed: BTreeMap<u16, Duration>,
    visible: BTreeMap<u16, Duration>,
    authoritative: BTreeMap<u16, Duration>,
    remote_ticks: Vec<f64>,
    confirmed: u64,
    mispredicted: u64,
}

/// Runs one 60 Hz attacking client over `config`'s link and reports its
/// press-to-visible latency and remote-unit delay. Deterministic per seed.
pub fn run_latency(config: Config, setup: LatencySetup) -> LatencyReport {
    if setup.keyed {
        measure::<true>(config, setup)
    } else {
        measure::<false>(config, setup)
    }
}

fn measure<const KEYED: bool>(config: Config, setup: LatencySetup) -> LatencyReport {
    let session_config = SessionConfig::new(
        Protocol::new(1, 1),
        WireCx {
            id_bits: 8,
            pos_bits: [16; 2],
        },
    )
    .with_delay_floor(setup.delay_floor);
    let authority = ServerMatch::<World, Replicator<KEYED>, UNITS, 0>::new(
        World::new(&(), config.seed),
        Replicator {
            interval: setup.snapshot_interval,
        },
        session_config.protocol.generation,
        SEATS,
        Duration::ZERO,
    );
    let first_deadline = authority.next_deadline();
    let first_tick = authority.world().tick();
    let trace = Rc::new(RefCell::new(Trace::default()));
    let input = trace.clone();
    let case = ClientCase {
        seat: 0,
        hz: 60,
        session: ClientSession::new(
            session_config,
            Some((World::new(&(), config.seed), 0, SEATS)),
            Bounds::default(),
        ),
        input: Box::new(move |tick| {
            let mut trace = input.borrow_mut();
            let press = (tick >= WARM_UP_TICKS && tick.is_multiple_of(PRESS_PERIOD)).then(|| {
                trace.next_cast = trace.next_cast.wrapping_add(1);
                trace.next_cast
            });
            trace.just_pressed.extend(press);
            Sample {
                held: (),
                press,
                request: None,
            }
        }),
    };
    let report = run(
        MemServer::for_attached_sessions(),
        authority,
        vec![case],
        config,
        |_, now, session| {
            let mut trace = trace.borrow_mut();
            let trace = &mut *trace;
            for cast in trace.just_pressed.drain(..) {
                trace.pressed.insert(cast, now);
            }
            if KEYED {
                for due in session.predicted_events() {
                    trace.visible.entry(due.event.cast).or_insert(now);
                }
            }
            for due in session.events() {
                trace.confirmed += u64::from(due.source == EventSource::Confirmed);
                trace.authoritative.entry(due.event.cast).or_insert(now);
                trace.visible.entry(due.event.cast).or_insert(now);
            }
            trace.mispredicted += session.mispredicted().len() as u64;
            let elapsed = now.saturating_sub(first_deadline);
            let clock = session.clock();
            if clock.started() && elapsed.as_secs_f64() * TICK_HZ >= f64::from(WARM_UP_TICKS) {
                let server = f64::from(first_tick) + 1.0 + elapsed.as_secs_f64() * TICK_HZ;
                trace.remote_ticks.push(server - clock.render());
            }
        },
    );
    let trace = trace.borrow_mut();
    let millis = |seen: &BTreeMap<u16, Duration>| {
        let mut values: Vec<f64> = trace
            .pressed
            .iter()
            .filter_map(|(cast, pressed)| {
                seen.get(cast)
                    .map(|at| at.saturating_sub(*pressed).as_secs_f64() * 1000.0)
            })
            .collect();
        Distribution::new(&mut values)
    };
    let visible_ms = millis(&trace.visible);
    let authoritative_ms = millis(&trace.authoritative);
    let mut remote: Vec<f64> = trace
        .remote_ticks
        .iter()
        .map(|ticks| ticks * 1000.0 / TICK_HZ)
        .collect();
    LatencyReport {
        setup,
        presses: trace.pressed.len(),
        visible_ms,
        authoritative_ms,
        remote_ms: Distribution::new(&mut remote),
        interpolation_holds: report.clients[0].interpolation_holds,
        confirmed: trace.confirmed,
        mispredicted: trace.mispredicted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netsim::Preset;

    #[test]
    fn keyed_prediction_shows_own_hits_sooner_and_the_interval_floor_shortens_remote_delay() {
        for preset in [Preset::M2Gate, Preset::Bad] {
            let config = Config::preset(preset, 7, Duration::from_secs(40));
            let before = run_latency(config, LatencySetup::BEFORE);
            let keyed = run_latency(config, LatencySetup::KEYED);
            let fast = run_latency(config, LatencySetup::KEYED_60HZ_FLOOR);
            for report in [&before, &keyed, &fast] {
                println!("{preset:?} {report}");
                assert!(report.presses > 50);
            }
            // Predicted hits show within a frame of the press; the render
            // clock costs a round trip plus the interpolation delay.
            assert!(keyed.visible_ms.p50 <= 17.0, "{keyed}");
            assert!(
                keyed.visible_ms.p95 + 80.0 < before.visible_ms.p50,
                "{keyed}"
            );
            // Keyed copies arrive as confirmations, ahead of the render clock.
            assert!(keyed.authoritative_ms.p50 + 30.0 < before.authoritative_ms.p50);
            assert!(keyed.confirmed as usize + keyed.mispredicted as usize >= keyed.presses - 2);
            assert_eq!(before.confirmed, 0);
            // 60 Hz snapshots with the interval floor draw remote units sooner.
            assert!(fast.remote_ms.p50 + 15.0 < before.remote_ms.p50, "{fast}");
            if preset == Preset::M2Gate {
                assert_eq!(fast.interpolation_holds, 0);
                assert_eq!(keyed.mispredicted, 0);
            }
        }
    }

    #[test]
    fn latency_runs_repeat_for_a_seed() {
        let config = Config::preset(Preset::Bad, 11, Duration::from_secs(15));
        let first = run_latency(config, LatencySetup::KEYED_60HZ_FLOOR);
        let second = run_latency(config, LatencySetup::KEYED_60HZ_FLOOR);
        assert_eq!(first.to_string(), second.to_string());
    }
}
