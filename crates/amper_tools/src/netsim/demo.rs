//! Built-in match for comparing link profiles without game-specific rules.

use super::{ClientCase, Config, Report, run};
use amper_core::{Hasher64, Predicted, Rules, Seat, Tick, Vec2, det, wire::WireCx};
use amper_derive::{Delta, Wire};
use amper_net::{
    client::{
        ClientSession,
        input::Sample,
        interpolation::{Bounds, Motion},
    },
    event_ring::{EventWire, Timed},
    frame::{Cue, Entity},
    header::Protocol,
    replicate::{
        InputAcks, PredictReplication, Recipient, Replicate, ReplicatedEvent, SequencedInput,
        SessionConfig, Source, View,
    },
    server::ServerMatch,
    slots::{NetId, QPos},
    transport::MemServer,
};
use std::time::Duration;

const SEATS: usize = 6;
const UNITS: usize = 16;
const EFFECTS: usize = 8;
const DEMO_HZ: [u32; SEATS] = [60, 144, 60, 144, 60, 144];

#[derive(Clone, Copy, Default, Delta)]
struct Controls {
    #[delta(bits = 3)]
    direction: i8,
}

#[derive(Clone, Copy, Default)]
struct Command {
    movement: Controls,
    press: bool,
    request: bool,
}

#[derive(Clone, Copy, Default, Delta, Wire)]
struct Checkpoint {
    #[delta(xor)]
    x: f32,
    #[delta(var(4, 8, 12), abs = 16)]
    receipts: u16,
}

#[derive(Clone, Copy, Wire)]
struct Beat {
    #[wire(bits = 3)]
    seat: Seat,
    #[wire(bits = 2)]
    kind: u8,
    index: u16,
}

impl EventWire for Beat {}

#[derive(Clone, Delta, Default)]
struct Actor {
    #[delta(spawn)]
    #[delta(net_id)]
    id: u32,
    #[delta(var(4, 8, 12), abs = 16)]
    x: i16,
    #[delta(bits = 3)]
    lane: u8,
}

impl Entity for Actor {
    fn net_id(&self) -> NetId {
        self.id
    }
    fn priority(&self, _: QPos) -> f32 {
        1.0
    }
    fn motion(&self, _: Tick) -> Option<Motion> {
        Some(Motion {
            position: Vec2::new(f32::from(self.x) / 256.0, f32::from(self.lane)),
            ..Motion::default()
        })
    }

    fn interpolate(&self, next: &Self, fraction: f32) -> Self {
        let x = f32::from(self.x);
        Self {
            x: det::round(x + (f32::from(next.x) - x) * fraction) as i16,
            ..self.clone()
        }
    }
}

#[derive(Clone, Delta)]
struct Fixed {
    local: Option<Checkpoint>,
    #[delta(var(4, 8, 12), abs = 16)]
    press_ack: u16,
    #[delta(var(4, 8, 12), abs = 16)]
    request_ack: u16,
}

impl Default for Fixed {
    fn default() -> Self {
        Self {
            local: None,
            press_ack: u16::MAX,
            request_ack: u16::MAX,
        }
    }
}

struct World {
    tick: Tick,
    seats: [Checkpoint; SEATS],
}

impl Rules for World {
    type Config = ();
    type Input = Command;
    type Event = Beat;

    fn new(_: &(), _: u64) -> Self {
        Self {
            tick: 0,
            seats: [Checkpoint::default(); SEATS],
        }
    }

    fn step(&mut self, inputs: &[Command], events: &mut Vec<Beat>) {
        self.tick += 1;
        for (seat, (actor, input)) in self.seats.iter_mut().zip(inputs).enumerate() {
            actor.x += f32::from(input.movement.direction) * 0.0625;
            if input.press || input.request {
                actor.receipts = actor
                    .receipts
                    .wrapping_add(u16::from(input.press) + u16::from(input.request));
                events.push(Beat {
                    seat: seat as Seat,
                    kind: 1,
                    index: actor.receipts,
                });
            }
            if self.tick.is_multiple_of(90) {
                events.push(Beat {
                    seat: seat as Seat,
                    kind: 0,
                    index: (self.tick / 90) as u16,
                });
            }
        }
    }

    fn tick(&self) -> Tick {
        self.tick
    }

    fn hash(&self) -> u64 {
        let mut hash = Hasher64::new();
        hash.u32(self.tick);
        for actor in self.seats {
            hash.f32(actor.x).u32(u32::from(actor.receipts));
        }
        hash.finish()
    }
}

impl Predicted for World {
    type Checkpoint = Checkpoint;
    type Context = ();

    fn capture(&self, seat: Seat, out: &mut Checkpoint) {
        *out = self.seats[usize::from(seat)];
    }
    fn restore(&mut self, seat: Seat, tick: Tick, checkpoint: &Checkpoint, _: &()) {
        self.tick = tick;
        self.seats[usize::from(seat)] = *checkpoint;
    }
    fn position_error(a: &Checkpoint, b: &Checkpoint) -> f32 {
        (a.x - b.x).abs()
    }
    fn discontinuity(_: &Checkpoint, _: &Checkpoint) -> bool {
        false
    }
}

#[derive(Default)]
struct Replicator {
    fast_seat: Option<Seat>,
}

impl Replicate<World> for Replicator {
    type Fixed = Fixed;
    type Unit = Actor;
    type Effect = Actor;
    type Event = Beat;
    type Input = Controls;
    type Press = bool;
    type Request = bool;

    fn snapshot_interval_ticks(&self, world: &World, seat: Seat) -> u8 {
        if self.fast_seat == Some(seat) && (120..180).contains(&world.tick()) {
            1
        } else {
            2
        }
    }

    fn fill(&mut self, world: &World, recipient: Recipient, out: &mut Source<World, Self>) {
        let seat = recipient.seat;
        out.fixed = Fixed {
            local: Some(world.seats[usize::from(seat)]),
            press_ack: recipient.input_acks.press,
            request_ack: recipient.input_acks.request,
        };
        for (index, cp) in world.seats.iter().enumerate() {
            if index != usize::from(seat) {
                out.units.push(Actor {
                    id: index as NetId + 1,
                    x: (cp.x * 256.0) as i16,
                    lane: index as u8,
                });
            }
        }
        if world.tick() % 120 < 60 {
            out.effects.push(Actor {
                id: 100,
                x: (world.tick() % 120) as i16 * 8,
                lane: 3,
            });
        }
    }

    fn events(
        &mut self,
        world: &World,
        seat: Seat,
        events: &[Beat],
        emit: &mut dyn FnMut(ReplicatedEvent<Beat>),
    ) {
        for &event in events {
            let item = Timed {
                tick: world.tick(),
                event,
            };
            if event.seat == seat {
                emit(ReplicatedEvent::Reliable(item));
            } else {
                emit(ReplicatedEvent::Cue(Cue {
                    item,
                    priority: 1.0,
                }));
            }
        }
    }

    fn neutral(_: Controls) -> Controls {
        Controls::default()
    }

    fn input(
        held: Controls,
        press: Option<SequencedInput<bool>>,
        requests: &[SequencedInput<bool>],
    ) -> Command {
        Command {
            movement: held,
            press: press.is_some_and(|command| command.value),
            request: requests.iter().any(|command| command.value),
        }
    }
}

impl PredictReplication<World, UNITS, EFFECTS> for Replicator {
    fn checkpoint(fixed: &Fixed) -> Option<&Checkpoint> {
        fixed.local.as_ref()
    }
    fn input_acks(fixed: &Fixed) -> InputAcks {
        InputAcks {
            press: fixed.press_ack,
            request: fixed.request_ack,
        }
    }
    fn position(checkpoint: &Checkpoint) -> Vec2 {
        Vec2::new(checkpoint.x, 0.0)
    }
    fn context(_: &View<World, Self, UNITS, EFFECTS>) {}
    fn is_receipt(event: &Beat, seat: Seat) -> bool {
        event.seat == seat
    }
}

fn script(seat: Seat, tick: Tick) -> Sample<Controls, bool, bool> {
    let phase = (tick + u32::from(seat) * 23) / 180;
    Sample {
        held: Controls {
            direction: if phase.is_multiple_of(2) { 1 } else { -1 },
        },
        press: (tick > 60 && tick % 137 == u32::from(seat)).then_some(true),
        request: (tick > 60 && tick % 389 == u32::from(seat)).then_some(true),
    }
}

fn session_config() -> SessionConfig {
    SessionConfig::new(
        Protocol::new(1, 1),
        WireCx {
            id_bits: 8,
            pos_bits: [16; 2],
        },
    )
}

/// Exercise six scripted clients alternating between 60 and 144 Hz and collect the same metrics
/// as [`run`].
pub fn run_demo(config: Config) -> Report {
    run_demo_with(config, Replicator::default(), DEMO_HZ, |_, _, _| {})
}

fn run_demo_with(
    config: Config,
    replicator: Replicator,
    hz: [u32; SEATS],
    observe: impl FnMut(Seat, Duration, &ClientSession<World, Replicator, UNITS, EFFECTS>),
) -> Report {
    let session = session_config();
    let authority = ServerMatch::new(
        World::new(&(), config.seed),
        replicator,
        session.protocol.generation,
        SEATS,
        Duration::ZERO,
    );
    let clients = hz
        .into_iter()
        .enumerate()
        .map(|(seat, hz)| {
            let seat = seat as Seat;
            ClientCase {
                seat,
                hz,
                session: ClientSession::new(
                    session,
                    Some((World::new(&(), config.seed), seat, SEATS)),
                    Bounds::default(),
                ),
                input: Box::new(move |tick| script(seat, tick)),
            }
        })
        .collect();
    run(
        MemServer::for_attached_sessions(),
        authority,
        clients,
        config,
        observe,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netsim::{
        Preset,
        allocations::{AllocationProbe, CountingAllocator},
    };

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    #[test]
    fn crowded_snapshots_store_partial_views_and_rotate_deferred_updates() {
        use amper_net::{
            event_ring::EventRing,
            frame::{Frame, read_snapshot},
            header::{SnapshotFlags, SnapshotHeader},
            priority::Priority,
        };
        let protocol = Protocol::new(1, 1);
        let wire = WireCx::default();
        let mut base = Frame::<Fixed, Actor, Actor, 128, 0>::default();
        for (slot, entity) in base.units.entities.iter_mut().enumerate() {
            *entity = Some(Actor {
                id: slot as u32 + 10,
                x: 0,
                lane: 0,
            });
        }
        let mut current = base.clone();
        let mut worked = [false; 128];
        let mut priority = Priority::default();
        let mut bytes = [0; 230];
        for seq in 1..=5u16 {
            for actor in current.units.entities.iter_mut().flatten() {
                actor.x += 300;
            }
            let mut partial = Frame::default();
            let work = priority
                .encode(
                    &mut bytes,
                    protocol,
                    SnapshotHeader {
                        seq,
                        base: seq - 1,
                        flags: SnapshotFlags::default(),
                        tick: u32::from(seq) * 2,
                        margin: 1,
                        substituted: 0,
                        echo: None,
                    },
                    u32::from(seq - 1) * 2,
                    &base,
                    &current,
                    [0; 2],
                    &EventRing::<Beat>::default(),
                    &[],
                    &wire,
                    &mut partial,
                )
                .unwrap();
            assert!(work.deferred > 0 && work.deferred < 128);
            let (_, decoded) = read_snapshot::<_, _, _, Beat, 128, 0>(
                &bytes[..work.length],
                protocol,
                u32::from(seq - 1) * 2,
                &base,
                &wire,
            )
            .unwrap();
            assert!(partial.same(&decoded.view));
            for (slot, seen) in worked.iter_mut().enumerate() {
                let deferred = partial.units.stale[slot];
                let expected = if deferred { &base } else { &current };
                assert_eq!(
                    partial.units.entities[slot].as_ref().unwrap().x,
                    expected.units.entities[slot].as_ref().unwrap().x
                );
                *seen |= !deferred;
            }
            base = partial;
        }
        assert!(worked.into_iter().all(|seen| seen));
    }

    #[test]
    fn rendered_effect_interpolates_continuous_entity_fields() {
        use amper_net::{
            baseline::{Baseline, Baselines},
            client::interpolation::Interpolated,
            frame::Frame,
        };

        let mut snapshots = Baselines::default();
        for (seq, tick, x, lane) in [(0, 120, 10, 1), (1, 121, 16, 2)] {
            let mut view = Frame::<Fixed, Actor, Actor, 0, 1>::default();
            view.effects.entities[0] = Some(Actor { id: 100, x, lane });
            assert!(snapshots.insert(Baseline {
                seq,
                tick,
                view,
                last_event: None,
                acknowledged: false,
            }));
        }
        let mut remote = Interpolated::default();
        remote.sample(&snapshots, 120.5, Bounds::default());
        let effect = &remote.effects[0].as_ref().unwrap().entity;
        assert_eq!((effect.x, effect.lane), (13, 1));
    }

    #[test]
    fn cadence_changes_only_for_the_recipient_and_ticks_requested() {
        let config = Config::preset(Preset::Lan, 9, Duration::from_secs(4));
        let mut received: [Vec<Tick>; 2] = std::array::from_fn(|_| Vec::new());
        let report = run_demo_with(
            config,
            Replicator { fast_seat: Some(1) },
            DEMO_HZ,
            |seat, _, session| {
                if let Some(ticks) = received.get_mut(usize::from(seat)) {
                    // A 144 Hz client sees each snapshot. The 60 Hz client only receives odd ticks.
                    if let Some(entry) = session.snapshots().newest()
                        && (118..=181).contains(&entry.tick)
                        && ticks.last() != Some(&entry.tick)
                    {
                        ticks.push(entry.tick);
                    }
                }
            },
        );
        assert_eq!(received[0], (119..=181).step_by(2).collect::<Vec<_>>());
        assert_eq!(
            received[1],
            (119..=181).filter(|tick| *tick != 180).collect::<Vec<_>>()
        );
        for client in report.clients {
            assert_eq!(client.bytes_down, client.bytes_down_received);
        }
    }

    #[test]
    fn real_match_datagrams_repeat_for_sixty_seconds() {
        let mut config = Config::preset(Preset::M2Gate, 7, Duration::from_secs(60));
        config.allocations = Some(AllocationProbe::THREAD_LOCAL);
        let first = run_demo(config);
        let second = run_demo(config);
        assert_eq!(first.steps, 3600);
        assert_eq!(first.datagram_hash, second.datagram_hash);
        for client in first.clients {
            assert_eq!(client.keyframes, 1);
            assert_eq!(client.checkpoint_overflow, 0);
            assert_eq!(client.missing_baselines, 0);
            assert_eq!(client.unflagged_fallback_ticks, 0);
            assert_eq!(client.corrections_5cm.unexplained, 0);
            assert_eq!(client.corrections_5cm.own_motion(), 0);
            assert_eq!(client.interpolation_holds, 0);
            assert_eq!(client.client_allocations, Some(0));
        }
    }

    #[test]
    fn low_frame_rates_keep_the_server_supplied_with_inputs() {
        for preset in [Preset::Good, Preset::M2Gate] {
            let mut config = Config::preset(preset, 7, Duration::from_secs(46));
            config.allocations = Some(AllocationProbe::THREAD_LOCAL);
            let mut full_rate_substitutions = 0;
            for hz in [60, 15, 20, 30] {
                let mut rates = DEMO_HZ;
                rates[0] = hz;
                let report = run_demo_with(config, Replicator::default(), rates, |_, _, _| {});
                let client = &report.clients[0];
                println!(
                    "{preset:?} {hz} Hz: {} substitutions, {:?} delivery, {:?} allocations",
                    client.substituted_ticks, client.input_delivery, client.client_allocations,
                );
                if hz == 60 {
                    full_rate_substitutions = client.substituted_ticks;
                }
                assert!(
                    client.substituted_ticks <= full_rate_substitutions,
                    "{preset:?} at {hz} Hz exceeded {full_rate_substitutions} substitutions"
                );
                assert_eq!(client.input_delivery.duplicate_samples, 0);
                assert_eq!(client.client_allocations, Some(0));
            }
        }
    }

    #[test]
    fn multi_tick_frame_sends_all_held_inputs_and_one_sequenced_press() {
        use amper_net::{
            client::input::{HELD_WINDOW, InputPacket},
            transport::{ServerEvent, ServerTransport},
        };

        let config = session_config();
        let mut authority = ServerMatch::<_, _, UNITS, EFFECTS>::new(
            World::new(&(), 7),
            Replicator::default(),
            config.protocol.generation,
            SEATS,
            Duration::ZERO,
        );
        let mut client = ClientSession::<World, Replicator, UNITS, EFFECTS>::new(
            config,
            Some((World::new(&(), 7), 0, SEATS)),
            Bounds::default(),
        );
        let mut server = MemServer::for_attached_sessions();
        let (conn, mut transport) = server.connect();
        transport.set_rtt(Duration::ZERO);
        authority.attach(conn, 0, config, Duration::ZERO).unwrap();
        for frame in 0..4 {
            let now = Duration::from_micros(frame * 16_667);
            server.advance_to(now);
            authority.poll(&mut server, now, |_, _, _| {});
            authority.advance(&mut server, now);
            client.frame(&mut transport, now, |tick| script(0, tick), |_| {});
        }
        server.poll(&mut |_, _| {});

        let now = Duration::from_millis(250);
        server.advance_to(now);
        let mut sampled = Vec::new();
        let steps = client.frame(
            &mut transport,
            now,
            |tick| {
                let press = sampled.is_empty().then_some(true);
                let direction = (tick % 3) as i8 - 1;
                sampled.push((tick, direction));
                Sample {
                    held: Controls { direction },
                    press,
                    request: None,
                }
            },
            |_| {},
        );
        assert!(
            steps as usize > HELD_WINDOW,
            "frame must overflow a single packet"
        );
        assert_eq!(steps as usize, sampled.len());
        assert!(sampled.windows(2).all(|w| w[0].0 + 1 == w[1].0));

        let first = sampled[0].0;
        let mut covered = vec![false; sampled.len()];
        let mut last_head = first - 1;
        server.poll(&mut |_, event| {
            if let ServerEvent::Datagram(bytes) = event {
                let packet =
                    InputPacket::<Controls, bool, bool>::read(bytes, config.protocol, &config.wire)
                        .unwrap();
                assert!(packet.header.tick > last_head);
                let new_inputs = (packet.header.tick - last_head) as usize;
                if packet.header.tick >= first + 5 {
                    assert_eq!(packet.held.len(), 6);
                }
                assert!(packet.held.len() > new_inputs);
                last_head = packet.header.tick;
                for (index, input) in packet.held.iter().enumerate() {
                    let tick = packet.header.tick - index as Tick;
                    if tick >= first {
                        let slot = (tick - first) as usize;
                        assert_eq!(input.direction, sampled[slot].1);
                        covered[slot] = true;
                    }
                }
                let [press] = &packet.presses[..] else {
                    panic!("each packet should carry the one pending press");
                };
                assert_eq!((press.seq, press.tick, press.value), (0, first, true));
            }
        });
        assert!(covered.into_iter().all(|sent| sent));
    }

    #[test]
    fn six_seat_server_allocates_nothing_over_ten_thousand_ticks() {
        let mut config = Config::preset(Preset::Lan, 8, Duration::from_micros(166_666_667));
        config.allocations = Some(AllocationProbe::THREAD_LOCAL);
        let report = run_demo(config);
        assert_eq!(report.steps, 10_000);
        assert_eq!(report.sim_allocations, Some(0));
        for client in report.clients {
            assert!(client.checkpoint_match_rate >= 0.99);
            assert_eq!(client.corrections_5cm.own_motion(), 0);
            assert_eq!(client.client_allocations, Some(0));
        }
    }

    #[test]
    fn lossy_datagrams_stay_within_the_late_delivery_budget() {
        // Baseline first deliveries across six seats, at 60 and 144 Hz, with
        // receive times taken from message arrival. The movement is not only
        // the echo RTT: snapshot samples dated at arrival cost the Wifi jitter
        // seed 7 three late and four missing deliveries, while echo timing
        // alone lowers that seed's late count by three. The other seeds and
        // Bad improve, so this keeps the seed-7 baseline.
        for (preset, seed, late_budget, missing_budget) in [
            (Preset::Bad, 7, 63, 0),
            (Preset::Bad, 25, 49, 0),
            (Preset::Wifi, 7, 77, 102),
            (Preset::Wifi, 25, 73, 64),
        ] {
            let mut config = Config::preset(preset, seed, Duration::from_secs(60));
            config.allocations = Some(AllocationProbe::THREAD_LOCAL);
            let (mut late, mut missing) = (0, 0);
            for client in run_demo(config).clients {
                late += client.input_delivery.late;
                missing += client.input_delivery.not_received;
                assert_eq!(client.client_allocations, Some(0));
            }
            assert!(late <= late_budget, "{preset:?} seed {seed}: {late} late");
            assert!(
                missing <= missing_budget,
                "{preset:?} seed {seed}: {missing} missing"
            );
        }
    }

    #[test]
    fn ordered_fallback_buffers_retransmission_stalls_without_reanchoring() {
        for (seed, late_budget) in [(7, 1293), (25, 1238)] {
            let mut config = Config::preset(Preset::WsFallback, seed, Duration::from_secs(60));
            config.allocations = Some(AllocationProbe::THREAD_LOCAL);
            let mut missed_deadline = 0;
            for client in run_demo(config).clients {
                missed_deadline += client.input_delivery.late + client.input_delivery.not_received;
                assert_eq!(client.clock_resyncs, 0);
                assert_eq!(client.client_allocations, Some(0));
            }
            assert!(
                missed_deadline < late_budget,
                "seed {seed}: {missed_deadline} missed deadlines"
            );
        }
    }

    #[test]
    fn delayed_keyframe_is_retried_and_receipts_are_applied_once() {
        let mut config = Config::preset(Preset::Lan, 9, Duration::from_secs(8));
        config.downlink().latency_micros = 400_000;
        // An ordered fallback has no transport RTT to extend the initial retry interval.
        config.downlink().tcp_rto_micros = Some(200_000);
        let mut received: [Vec<u16>; SEATS] = std::array::from_fn(|_| Vec::new());
        let report = run_demo_with(
            config,
            Replicator::default(),
            DEMO_HZ,
            |seat, _, session| {
                for due in session.events() {
                    if due.event.seat == seat && due.event.kind == 0 {
                        received[usize::from(seat)].push(due.event.index);
                    }
                }
            },
        );
        assert!(
            report
                .clients
                .iter()
                .all(|client| client.keyframes >= 2 && client.missing_baselines == 0)
        );
        for seat in received {
            assert_eq!(seat, [1, 2, 3, 4, 5]);
        }
    }
}
