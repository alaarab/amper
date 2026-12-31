use crate::{
    baseline::{BASELINES, Baseline, Baselines, LOOKUPS},
    client::{
        ClientSession, EventSource, Join, JoinState, LINK_LOST, LINK_STALLED, LinkHealth,
        LinkState,
        clock::{Clock, TICK_HZ},
        input::{InputPacket, Sample},
        interpolation::{Bounds, Interpolated, Motion},
    },
    event_ring::{EVENT_BUDGET, EVENT_CAPACITY, EventWire, Timed, read_overflow},
    frame::{Cue, Entity, Frame, read_keyframe, read_snapshot},
    header::{Ack, InputHeader, Protocol, SnapshotFlags, SnapshotPrefix, SpectatorFeedback},
    replicate::{
        InputAcks, PredictReplication, Recipient, Replicate, ReplicatedEvent, SequencedInput,
        SessionConfig, Source, View,
    },
    server::{
        SeatHost, ServerMatch, Spectate, SpectatorConfig, SpectatorRecipient, SpectatorReplica,
        SpectatorSource, SpectatorSourceId, StepSample, writer_queue,
    },
    transport::{
        Channel, Close, ConnId, Direction, JoinProtocol, KEEPALIVE_LIMIT, MAX_DATAGRAM, MemAction,
        MemPacket, MemServer, MemTransport, Received, SendError, ServerTransport, Transport,
        TransportKind, TransportStats, close_code,
    },
};
use amper_core::{
    Predicted, Rules, Seat, Tick, Vec2,
    wire::{Bad, BitReader, BitWriter, Full, Wire, WireCx},
};
use std::{cell::RefCell, collections::VecDeque, num::NonZeroU8, rc::Rc, time::Duration};

mod ending;
mod host;

type Actor = (u32, i32);

impl Entity for Actor {
    fn net_id(&self) -> u32 {
        self.0
    }

    fn priority(&self, _: [u16; 2]) -> f32 {
        1.0
    }

    fn motion(&self, _: Tick) -> Option<Motion> {
        Some(Motion {
            position: Vec2::new(self.1 as f32, 0.0),
            ..Motion::default()
        })
    }
}

#[derive(amper_derive::Wire)]
struct Age(#[wire(var(2, 4, 8), abs = 24)] u32);

// This event carries an extra block of data in its snapshot representation.
const LARGE_EVENT: u32 = 1 << 25;
const AGING_EVENT: u32 = LARGE_EVENT + 1;

impl EventWire for u32 {
    fn write_timed(&self, age: Tick, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        Age(age).write(w, cx)?;
        self.write(w, cx)?;
        if *self == LARGE_EVENT {
            w.write_stream(&[0; EVENT_BUDGET], EVENT_BUDGET * 8)?;
        } else if *self == AGING_EVENT {
            // With the event id, this is a 252-byte payload.
            w.write_stream(&[0; 248], 248 * 8)?;
        }
        Ok(())
    }

    fn read_timed(r: &mut BitReader<'_>, cx: &WireCx) -> Result<(Tick, Self), Bad> {
        let age = Age::read(r, cx)?.0;
        let event = Self::read(r, cx)?;
        if event == LARGE_EVENT {
            for _ in 0..EVENT_BUDGET {
                r.read_bits(8)?;
            }
        }
        if event == AGING_EVENT {
            for _ in 0..248 {
                r.read_bits(8)?;
            }
        }
        Ok((age, event))
    }
}

#[derive(Default)]
pub(crate) struct World(Tick);

impl Rules for World {
    type Config = ();
    type Input = (u8, Option<u8>);
    type Event = u32;

    fn new(_: &(), _: u64) -> Self {
        Self::default()
    }

    fn step(&mut self, inputs: &[Self::Input], events: &mut Vec<u32>) {
        self.0 += 1;
        events.push(self.0);
        events.extend(
            inputs
                .iter()
                .filter_map(|&(_, buy)| Some(10_000 + u32::from(buy?))),
        );
        if self.0 == 18 {
            events.extend(1000..1000 + EVENT_CAPACITY as u32 + 3);
        }
    }

    fn tick(&self) -> Tick {
        self.0
    }

    fn hash(&self) -> u64 {
        self.0.into()
    }
}

impl Predicted for World {
    type Checkpoint = u32;
    type Context = ();

    fn capture(&self, _: Seat, out: &mut u32) {
        *out = self.0;
    }

    fn restore(&mut self, _: Seat, tick: Tick, checkpoint: &u32, _: &()) {
        assert_eq!(tick, *checkpoint);
        self.0 = tick;
    }

    fn position_error(_: &u32, _: &u32) -> f32 {
        0.0
    }

    fn discontinuity(_: &u32, _: &u32) -> bool {
        false
    }
}

pub(crate) struct Fixture {
    end: Option<Tick>,
    interval: u8,
    disorder: bool,
    crowd: bool,
    /// Held input for a connected seat with no input yet, and for a seat with no connection.
    unsupplied: (u8, u8),
    flags: fn(Tick) -> SnapshotFlags,
    /// From this tick on, a crowd's first unit is gone and a new one stands in for it.
    relief: Option<Tick>,
    /// From this tick on, there are more units than a keyframe can hold.
    flood: Option<Tick>,
}

impl Replicate<World> for Fixture {
    type Fixed = (Option<u32>, Option<u16>);
    type Unit = Actor;
    type Effect = Actor;
    type Event = u32;
    type Input = u8;
    type Press = bool;
    type Request = u8;

    fn ended(&self, world: &World) -> bool {
        self.end == Some(world.0)
    }

    fn flags(&self, world: &World, _: Seat) -> SnapshotFlags {
        (self.flags)(world.0)
    }

    fn request_kind(_request: u8) -> Option<u8> {
        Some(0)
    }

    fn snapshot_interval_ticks(&self, _: &World, _: Seat) -> u8 {
        self.interval
    }

    fn fill(&mut self, world: &World, recipient: Recipient, out: &mut Source<World, Self>) {
        out.fixed = (Some(world.0), Some(recipient.input_acks.request));
        let position = world.0 as i32;
        if self.flood.is_some_and(|tick| world.0 >= tick) {
            out.units.extend((1..4096).map(|id| (id, position)));
        } else if self.crowd {
            let first = 1 + u32::from(self.relief.is_some_and(|tick| world.0 >= tick));
            out.units
                .extend((first..first + 32).map(|id| (id, position)));
        } else if self.disorder && world.0 > 1 {
            out.units
                .extend([(3, position), (1, position), (2, position), (1, position)]);
            out.effects
                .extend([(6, position), (5, position), (6, position)]);
        } else {
            out.units
                .extend([(1, position), (2, position), (3, position)]);
            out.effects.extend([(5, position), (6, position)]);
        }
    }

    fn events(
        &mut self,
        world: &World,
        _: Seat,
        events: &[u32],
        emit: &mut dyn FnMut(ReplicatedEvent<u32>),
    ) {
        for &event in events {
            emit(ReplicatedEvent::Reliable(Timed {
                tick: world.0,
                event,
            }));
        }
    }

    fn neutral(_: u8) -> u8 {
        0
    }

    fn input(
        held: u8,
        _: Option<SequencedInput<bool>>,
        requests: &[SequencedInput<u8>],
    ) -> <World as Rules>::Input {
        (held, requests.last().map(|request| request.value))
    }

    fn idle_input(&mut self, _: &World, _: Seat) -> <World as Rules>::Input {
        (self.unsupplied.0, None)
    }

    fn detached_input(&mut self, _: &World, _: Seat) -> <World as Rules>::Input {
        (self.unsupplied.1, None)
    }
}

impl<const NU: usize, const NX: usize> PredictReplication<World, NU, NX> for Fixture {
    fn checkpoint(fixed: &Self::Fixed) -> Option<&u32> {
        fixed.0.as_ref()
    }

    fn input_acks(fixed: &Self::Fixed) -> InputAcks {
        InputAcks {
            request: fixed.1.unwrap_or(u16::MAX),
            ..InputAcks::default()
        }
    }

    fn position(_: &u32) -> Vec2 {
        Vec2::ZERO
    }

    fn context(_: &View<World, Self, NU, NX>) {}

    fn is_receipt(_: &u32, _: Seat) -> bool {
        true
    }

    fn predicted_key(event: &u32, _: Seat) -> Option<u64> {
        KEYS.get()[0](*event)
    }

    fn receipt_key(event: &u32, _: Seat) -> Option<u64> {
        KEYS.get()[1](*event)
    }
}

fn no_flags(_: Tick) -> SnapshotFlags {
    SnapshotFlags::new()
}

type Key = fn(u32) -> Option<u64>;

thread_local! {
    /// The fixture's predicted and receipt keys. Unkeyed unless a test sets them.
    static KEYS: std::cell::Cell<[Key; 2]> = const { std::cell::Cell::new([no_key, no_key]) };
}

fn no_key(_: u32) -> Option<u64> {
    None
}

/// Keys each tick's event by its tick. Bulk events (1000 and up) stay unkeyed.
fn tick_key(event: u32) -> Option<u64> {
    (event < 1000).then_some(u64::from(event))
}

pub(crate) const CONFIG: SessionConfig = SessionConfig::new(
    Protocol {
        version: 1,
        generation: 0,
    },
    WireCx {
        id_bits: 12,
        pos_bits: [16, 16],
    },
);

type Authority = ServerMatch<World, Fixture, 32, 4>;
type Session = ClientSession<World, Fixture, 32, 4>;

pub(crate) fn authority(interval: u8, disorder: bool, crowd: bool) -> Authority {
    authority_with_seats(interval, disorder, crowd, 1)
}

fn authority_with_seats(interval: u8, disorder: bool, crowd: bool, seats: usize) -> Authority {
    ServerMatch::new(
        World::default(),
        Fixture {
            end: None,
            interval,
            disorder,
            crowd,
            unsupplied: (0, 0),
            flags: no_flags,
            relief: None,
            flood: None,
        },
        CONFIG.protocol.generation,
        seats,
        Duration::ZERO,
    )
}

fn session() -> Session {
    ClientSession::new(CONFIG, Some((World::default(), 0, 1)), Bounds::default())
}

/// Joining passes a session by value from function to function. What is large belongs on the heap.
#[test]
fn a_client_session_is_small_enough_for_the_stack_of_a_phone() {
    let size = size_of::<ClientSession<World, Fixture>>();
    assert!(size < 6 * 1024, "ClientSession is {size} bytes");
}

#[test]
fn deadline_misses_count_ticks_a_full_period_late() {
    let mut server = MemServer::for_attached_sessions();
    let mut authority = authority(1, false, false);
    for _ in 0..60 {
        let wake = authority.next_deadline() + Duration::from_micros(200);
        assert_eq!(authority.advance(&mut server, wake), 1);
    }
    assert_eq!(authority.counters().deadline_misses, 0);

    // Seven ticks are due at this wake. Only the latest is still in its slot.
    let wake = Duration::from_millis(1_100);
    assert_eq!(authority.advance(&mut server, wake), 4);
    assert_eq!(authority.counters().deadline_misses, 4);
    assert_eq!(authority.advance(&mut server, wake), 3);
    assert_eq!(authority.counters().deadline_misses, 6);
    assert_eq!(authority.advance(&mut server, wake), 0);

    // A long stall discards the old backlog and restarts cadence at this wake.
    let wake = Duration::from_millis(2_250);
    assert_eq!(authority.advance(&mut server, wake), 1);
    assert_eq!(authority.counters().stalls, 1);
    assert_eq!(authority.counters().deadline_misses, 74);
    assert_eq!(authority.advance(&mut server, wake), 0);
}

fn neutral_sample(_: Tick) -> Sample<u8, bool, u8> {
    Sample {
        held: 0,
        press: None,
        request: None,
    }
}

#[test]
fn two_late_buys_enter_separate_steps_and_are_acknowledged_in_order() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut client) = server.connect();
    let mut authority = authority(1, false, false);
    let mut session = session();
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    for step in 0..4 {
        pump(&mut authority, &mut server, &mut client, &mut session, step);
    }
    let packet = InputPacket::<u8, bool, u8> {
        header: InputHeader {
            seq: 4,
            ack: Ack {
                seq: session.snapshots().newest().unwrap().seq,
                bits: 0,
            },
            tick: 3,
            count: 1,
            stamp: None,
            sampled: true,
        },
        held: [0].into_iter().collect(),
        presses: Default::default(),
        requests: [
            SequencedInput {
                seq: 0,
                tick: 1,
                value: 42,
            },
            SequencedInput {
                seq: 1,
                tick: 2,
                value: 73,
            },
        ]
        .into_iter()
        .collect(),
    };
    let mut bytes = [0; MAX_DATAGRAM];
    let len = packet
        .write(&mut bytes, CONFIG.protocol, &CONFIG.wire)
        .unwrap();
    for (step, purchased) in [(4, 42), (5, 73), (6, 0)] {
        client.send_datagram(&bytes[..len]).unwrap();
        pump(&mut authority, &mut server, &mut client, &mut session, step);
        let ack = session.snapshots().newest().unwrap().view.fixed.1;
        let buys: Vec<_> = session
            .events()
            .iter()
            .filter_map(|due| due.event.checked_sub(10_000))
            .collect();
        assert_eq!(buys, (purchased != 0).then_some(purchased).as_slice());
        assert_eq!(ack, Some(if step == 4 { 0 } else { 1 }));
    }
}

fn time(step: u64) -> Duration {
    Duration::from_nanos((step * 1_000_000_000).div_ceil(60))
}

struct SpectatorFixture;

impl Spectate<World, Fixture> for SpectatorFixture {
    fn fill(
        &mut self,
        world: &World,
        recipient: SpectatorRecipient,
        out: &mut Source<World, Fixture>,
    ) {
        out.units
            .extend([(1, world.0 as i32), (2, i32::from(recipient.focus[0]))]);
    }

    fn events(
        &mut self,
        world: &World,
        _: SpectatorRecipient,
        events: &[u32],
        emit: &mut dyn FnMut(ReplicatedEvent<u32>),
    ) {
        for &event in events {
            emit(ReplicatedEvent::Reliable(Timed {
                tick: world.0,
                event,
            }));
        }
        emit(ReplicatedEvent::Cue(Cue {
            item: Timed {
                tick: world.0,
                event: world.0 + 20_000,
            },
            priority: 1.0,
        }));
    }
}

fn spectator_config(source: SpectatorSourceId) -> SpectatorConfig {
    SpectatorConfig {
        session: CONFIG,
        source,
        snapshot_interval_ticks: NonZeroU8::new(4).unwrap(),
        focus: [0; 2],
    }
}

fn spectator_session() -> Session {
    ClientSession::new_spectator(CONFIG, Bounds::default(), [0; 2])
}

type PacketLog = Rc<RefCell<Vec<(Duration, Option<Channel>, Vec<u8>)>>>;

fn recording_client(server: &mut MemServer) -> (crate::transport::ConnId, MemTransport, PacketLog) {
    let packets = PacketLog::default();
    let log = packets.clone();
    let (conn, transport) = server.connect_with(MAX_DATAGRAM, move |packet| {
        if packet.direction == Direction::ToClient {
            log.borrow_mut()
                .push((packet.now, packet.channel, packet.payload.to_vec()));
        }
        MemAction::DeliverAfter(Duration::ZERO)
    });
    (conn, transport, packets)
}

#[test]
fn spectator_camera_and_15_hz_snapshots_leave_two_60_hz_seat_streams_unchanged() {
    let run = |with_spectator: bool| {
        let mut server = MemServer::for_attached_sessions();
        let mut authority = authority_with_seats(1, false, false, 2);
        let mut seats = [0, 1].map(|seat| {
            let (conn, link, log) = recording_client(&mut server);
            authority
                .attach(conn, seat, CONFIG, Duration::ZERO)
                .unwrap();
            (link, session(), log)
        });
        let mut spectator = None;
        let mut snapshot_ticks = Vec::new();
        let mut camera_at = Vec::new();
        for step in 0..72 {
            let now = time(step);
            server.advance_to(now);
            if step == 7 && with_spectator {
                authority.reserve_spectators(1);
                let source =
                    authority.add_spectator_source(SpectatorFixture, SpectatorSource::Live);
                let camera_log = Rc::new(RefCell::new(Vec::new()));
                let log = camera_log.clone();
                let (conn, link) = server.connect_with(MAX_DATAGRAM, move |packet| {
                    if packet.direction == Direction::ToServer {
                        let feedback =
                            SpectatorFeedback::read(packet.payload, CONFIG.protocol).unwrap();
                        log.borrow_mut().push((packet.now, feedback.focus));
                        if packet.now == time(13) {
                            return MemAction::DeliverAfter(Duration::from_millis(130));
                        }
                    }
                    MemAction::DeliverAfter(Duration::ZERO)
                });
                authority
                    .attach_spectator(conn, 0, spectator_config(source), now)
                    .unwrap();
                spectator = Some((link, spectator_session(), camera_log));
            }
            if step == 67
                && let Some((mut link, _, log)) = spectator.take()
            {
                link.close(0, "left");
                camera_at = log.take();
            }
            authority.poll(&mut server, now, |_, _, _| {});
            assert_eq!(authority.advance(&mut server, now), 1);
            for (link, client, _) in &mut seats {
                client.frame(link, now, neutral_sample, |_| {});
                assert_eq!(client.snapshots().newest().unwrap().tick, step as Tick + 1);
            }
            if let Some((link, client, _)) = &mut spectator {
                client.set_spectator_focus([step as u16, 0]);
                client.frame(
                    link,
                    now,
                    |_| panic!("spectator sampled seat inputs"),
                    |_| {},
                );
                if let Some(frame) = client.snapshots().newest()
                    && snapshot_ticks.last() != Some(&frame.tick)
                {
                    snapshot_ticks.push(frame.tick);
                    assert_eq!(frame.view.fixed, (None, None));
                    if step > 7 {
                        let last_camera = match 7 + (step - 8) / 6 * 6 {
                            13 => 7,
                            tick => tick,
                        };
                        assert_eq!(frame.view.units.entities[1], Some((2, last_camera as i32)));
                    }
                }
            }
        }
        if with_spectator {
            assert_eq!(snapshot_ticks, (8..=64).step_by(4).collect::<Vec<_>>());
            assert_eq!(
                camera_at,
                (7..67)
                    .step_by(6)
                    .map(|step| (time(step), [step as u16, 0]))
                    .collect::<Vec<_>>()
            );
        }
        seats.map(|(_, _, log)| log.take())
    };
    assert_eq!(run(true), run(false));
}

struct DelayedWorld {
    delay: Tick,
    world: World,
    events: Vec<u32>,
    journal: VecDeque<<World as Rules>::Input>,
}

impl SpectatorReplica<World> for DelayedWorld {
    fn advance(&mut self, tick: Tick, inputs: &[<World as Rules>::Input]) {
        self.journal.push_back(inputs[0]);
        if let Some(delayed_tick) = tick.checked_sub(self.delay) {
            assert_eq!(delayed_tick, self.world.tick());
            self.events.clear();
            self.world
                .step(&[self.journal.pop_front().unwrap()], &mut self.events);
        }
    }

    fn frame(&self) -> Option<(&World, &[u32])> {
        Some((&self.world, &self.events))
    }
}

#[test]
fn delayed_spectator_only_receives_replica_frames_and_events() {
    const DELAY: Tick = 12;
    let mut authority = authority(1, false, false);
    authority.reserve_spectators(1);
    let source = authority.add_spectator_source(
        SpectatorFixture,
        SpectatorSource::Replica {
            delay_ticks: DELAY,
            replica: Box::new(DelayedWorld {
                delay: DELAY,
                world: World::default(),
                events: Vec::with_capacity(256),
                journal: VecDeque::with_capacity(DELAY as usize + 1),
            }),
        },
    );
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link, packets) = recording_client(&mut server);
    authority
        .attach_spectator(conn, 0, spectator_config(source), Duration::ZERO)
        .unwrap();
    let mut spectator = spectator_session();
    for step in 0..64 {
        pump(&mut authority, &mut server, &mut link, &mut spectator, step);
    }

    let mut baselines = Baselines::<View<World, Fixture, 32, 4>>::default();
    let mut received_ticks = Vec::new();
    let mut overflow = 0;
    let mut received_events = 0;
    let mut received_cues = 0;
    for (sent_at, channel, bytes) in packets.take() {
        let live_tick = (sent_at.as_nanos() * 60 / 1_000_000_000) as Tick + 1;
        let limit = live_tick
            .checked_sub(DELAY)
            .expect("no packets during delay warm-up");
        let check_event = |item: &Timed<u32>| {
            assert!(item.tick <= limit);
            if item.event >= 20_000 {
                assert_eq!(item.event - 20_000, item.tick);
            } else if item.event < 1000 {
                assert_eq!(item.event, item.tick);
            } else {
                assert_eq!(item.tick, 18);
            }
        };
        let (seq, tick, view) = match channel {
            Some(Channel::Control) => {
                let event = read_overflow(&bytes, CONFIG.protocol.version, &CONFIG.wire).unwrap();
                check_event(&event.item);
                overflow += 1;
                continue;
            }
            Some(Channel::Keyframe) => {
                read_keyframe(&bytes, CONFIG.protocol.version, &CONFIG.wire).unwrap()
            }
            None => {
                let prefix =
                    SnapshotPrefix::read(&mut BitReader::new(&bytes), CONFIG.protocol).unwrap();
                let base = baselines.get(prefix.base).unwrap();
                let (header, snapshot) =
                    read_snapshot(&bytes, CONFIG.protocol, base.tick, &base.view, &CONFIG.wire)
                        .unwrap();
                for event in snapshot.events {
                    check_event(&event.item);
                    received_events += 1;
                }
                for cue in snapshot.cues {
                    check_event(&cue);
                    received_cues += 1;
                }
                (header.seq, header.tick, snapshot.view)
            }
        };
        assert_eq!(tick, limit);
        assert_eq!(view.fixed, (None, None));
        assert_eq!(view.units.entities[0], Some((1, tick as i32)));
        assert!(baselines.insert(Baseline {
            seq,
            tick,
            view,
            last_event: None,
            acknowledged: false
        }));
        received_ticks.push(tick);
    }
    assert_eq!(received_ticks, (0..=52).step_by(4).collect::<Vec<_>>());
    assert!(overflow > 0 && received_events > 0 && received_cues > 0);
}

#[test]
fn spectator_reconnect_starts_a_fresh_baseline_and_reliable_event_stream() {
    let mut authority = authority(1, false, false);
    authority.reserve_spectators(1);
    let source = authority.add_spectator_source(SpectatorFixture, SpectatorSource::Live);
    let config = spectator_config(source);
    let mut server = MemServer::for_attached_sessions();
    let (old, mut first) = server.connect();
    authority
        .attach_spectator(old, 0, config, Duration::ZERO)
        .unwrap();
    let mut spectator = spectator_session();
    for step in 0..32 {
        pump(
            &mut authority,
            &mut server,
            &mut first,
            &mut spectator,
            step,
        );
    }
    assert!(spectator.snapshots().newest().unwrap().seq > 0);
    let (new, mut second) = server.connect();
    assert_eq!(
        authority.attach_spectator(new, 0, config, time(32)),
        Ok(Some(old))
    );
    server.close(old, 4, "replaced");
    spectator.rejoin();
    for step in 32..36 {
        pump(
            &mut authority,
            &mut server,
            &mut second,
            &mut spectator,
            step,
        );
    }
    let frame = spectator.snapshots().newest().unwrap();
    assert_eq!((frame.seq, frame.tick), (0, 36));
    let mut reliable = Vec::new();
    for step in 36..64 {
        pump(
            &mut authority,
            &mut server,
            &mut second,
            &mut spectator,
            step,
        );
        reliable.extend(
            spectator
                .events()
                .iter()
                .filter(|event| event.event < 20_000)
                .map(|event| event.tick),
        );
    }
    assert_eq!(
        reliable,
        (33..=reliable.last().copied().unwrap()).collect::<Vec<_>>()
    );
    assert!(reliable.contains(&56));
    assert!(spectator.closed().is_none());
}

fn pump(
    authority: &mut Authority,
    server: &mut MemServer,
    client: &mut MemTransport,
    session: &mut Session,
    step: u64,
) {
    let now = time(step);
    server.advance_to(now);
    authority.poll(server, now, |_, _, _| {});
    assert_eq!(authority.advance(server, now), 1);
    session.frame(client, now, neutral_sample, |_| {});
}

#[test]
fn final_view_and_events_arrive_between_snapshots_and_despite_datagram_loss() {
    for end in [5, 6] {
        let mut server = MemServer::for_attached_sessions();
        let (conn, mut link) = server.connect_with(MAX_DATAGRAM, move |packet| {
            if packet.direction == Direction::ToClient && packet.now == time(end - 1) {
                MemAction::Drop
            } else {
                MemAction::DeliverAfter(Duration::ZERO)
            }
        });
        let mut game = authority(2, false, false);
        game.replicator().end = Some(end as Tick);
        game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
        let mut player = session();
        let mut received = Vec::new();
        for step in 0..end {
            pump(&mut game, &mut server, &mut link, &mut player, step);
            received.extend(player.events().iter().map(|due| due.event));
        }
        assert_eq!(
            player.snapshots().newest().unwrap().view.fixed.0,
            Some(end as Tick)
        );
        assert_eq!(received, (1..=end as Tick).collect::<Vec<_>>());
    }
}

#[test]
fn players_receive_the_final_state_and_events_on_every_snapshot_phase() {
    // End before the first scheduled keyframe, on a burst larger than the
    // snapshot budget, and on each phase after synchronizing.
    for end in [1, 18, 100, 101, 102, 103] {
        let mut server = MemServer::for_attached_sessions();
        let (conn, mut link) = server.connect();
        let mut authority = authority(4, false, false);
        authority.replicator().end = Some(end);
        authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
        let mut session = session();
        let mut events = Vec::new();
        for step in 0..u64::from(end) + 4 {
            pump(&mut authority, &mut server, &mut link, &mut session, step);
            events.extend(session.events().iter().map(|due| due.event));
        }
        assert_eq!(authority.world().tick(), end);
        assert_eq!(session.snapshots().newest().unwrap().tick, end);
        let mut expected: Vec<_> = (1..=end).collect();
        if end >= 18 {
            expected.splice(18..18, 1000..1000 + EVENT_CAPACITY as u32 + 3);
        }
        assert_eq!(events, expected);
    }
}

#[test]
fn completion_survives_a_pending_join_and_reconnect_on_every_snapshot_phase() {
    for phase in 0..4 {
        let end = 8 + phase;
        let mut server = MemServer::for_attached_sessions();
        let (first, mut link) = server.connect_with(MAX_DATAGRAM, move |packet| {
            if packet.channel == Some(Channel::Keyframe) && packet.now < time(end - 1) {
                MemAction::DeliverAfter(time(20))
            } else {
                MemAction::DeliverAfter(Duration::ZERO)
            }
        });
        let mut game = authority(4, false, false);
        game.replicator().end = Some(end as Tick);
        game.attach(first, 0, CONFIG, Duration::ZERO).unwrap();
        let mut player = session();
        for step in 0..end {
            pump(&mut game, &mut server, &mut link, &mut player, step);
        }
        let final_view = player.snapshots().newest().unwrap();
        assert_eq!(final_view.tick, end as Tick);
        assert_eq!(final_view.view.fixed.0, Some(end as Tick));
        assert_eq!(
            player
                .events()
                .iter()
                .map(|due| due.event)
                .collect::<Vec<_>>(),
            (1..=end as Tick).collect::<Vec<_>>()
        );

        let (replacement, mut second) = server.connect();
        assert_eq!(
            game.attach(replacement, 0, CONFIG, time(end)).unwrap(),
            Some(first)
        );
        player.rejoin();
        pump(&mut game, &mut server, &mut second, &mut player, end);
        let restored = player.snapshots().newest().unwrap();
        assert_eq!((restored.seq, restored.tick), (0, end as Tick));
        assert_eq!(restored.view.fixed.0, Some(end as Tick));
        assert!(player.events().is_empty());
        assert_eq!(game.counters().steps, end);
    }
}

#[test]
fn explicit_finish_delivers_the_last_step_once_without_advancing_the_world() {
    for end in [5, 6] {
        let mut server = MemServer::for_attached_sessions();
        let (conn, mut link) = server.connect();
        let mut game = authority(2, false, false);
        game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
        let mut player = session();
        let mut received = Vec::new();
        for step in 0..end + 20 {
            if step == end {
                game.finish();
            }
            pump(&mut game, &mut server, &mut link, &mut player, step);
            received.extend(player.events().iter().map(|due| due.event));
        }
        assert_eq!(received, (1..=end as Tick).collect::<Vec<_>>());
        assert_eq!(player.snapshots().newest().unwrap().tick, end as Tick);
        assert_eq!(player.counters().malformed, 0);
        assert_eq!(game.counters().steps, end);
    }
}

/// Refuses reliable frames while `refuse` is set, keyframes while `refuse_keyframes` is and
/// datagrams while `refuse_datagrams` is, without closing the link.
struct RefusingFrames {
    inner: MemServer,
    refuse: bool,
    refuse_keyframes: bool,
    refuse_datagrams: bool,
}

impl ServerTransport for RefusingFrames {
    fn poll(&mut self, sink: &mut dyn FnMut(ConnId, crate::transport::ServerEvent<'_>)) {
        self.inner.poll(sink);
    }
    fn send_datagram(&mut self, conn: ConnId, payload: &[u8]) -> Result<(), SendError> {
        if self.refuse_datagrams {
            return Err(SendError::Full);
        }
        self.inner.send_datagram(conn, payload)
    }
    fn send_frame(
        &mut self,
        conn: ConnId,
        channel: Channel,
        payload: &[u8],
    ) -> Result<(), SendError> {
        if self.refuse || self.refuse_keyframes && channel == Channel::Keyframe {
            return Err(SendError::TooLarge);
        }
        self.inner.send_frame(conn, channel, payload)
    }
    fn close(&mut self, conn: ConnId, code: u16, reason: &str) {
        self.inner.close(conn, code, reason);
    }
    fn stats(&self, conn: ConnId) -> TransportStats {
        self.inner.stats(conn)
    }
}

#[test]
fn a_failed_final_send_keeps_the_player_and_is_tried_again() {
    // End on a pending join, with pending events, and once synchronized. Step
    // 18 emits more events than the queue holds, which drops the player as in
    // any other step when the overflow cannot be sent.
    for end in [1, 17, 101] {
        let mut server = RefusingFrames {
            inner: MemServer::for_attached_sessions(),
            refuse: false,
            refuse_keyframes: false,
            refuse_datagrams: false,
        };
        let (conn, mut link) = server.inner.connect();
        let mut game = authority(4, false, false);
        game.replicator().end = Some(end);
        game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
        let mut player = session();
        let mut received = Vec::new();
        for step in 0..u64::from(end) + 60 {
            let now = time(step);
            server.refuse = (u64::from(end) - 1..u64::from(end) + 20).contains(&step);
            server.inner.advance_to(now);
            game.poll(&mut server, now, |_, _, _| {});
            game.advance(&mut server, now);
            assert_eq!(
                game.role(conn),
                Some(crate::server::Role::Seat(0)),
                "step {step}"
            );
            assert_eq!(game.drain_closed().count(), 0, "step {step}");
            player.frame(&mut link, now, neutral_sample, |_| {});
            received.extend(player.events().iter().map(|due| due.event));
        }
        assert!(player.closed().is_none());
        assert_eq!(player.snapshots().newest().unwrap().tick, end);
        let mut expected: Vec<_> = (1..=end).collect();
        if end >= 18 {
            expected.splice(18..18, 1000..1000 + EVENT_CAPACITY as u32 + 3);
        }
        assert_eq!(received, expected);
    }
}

#[test]
fn a_player_who_left_after_the_end_is_not_closed_by_the_match() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, link) = server.connect();
    let mut game = authority(2, false, false);
    game.replicator().end = Some(6);
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    for step in 0..6 {
        server.advance_to(time(step));
        game.advance(&mut server, time(step));
    }
    drop(link);
    server.close(conn, 0, "left");
    for step in 6..120 {
        server.advance_to(time(step));
        game.advance(&mut server, time(step));
    }
    // The transport tells the host about the close; the match adds nothing.
    assert_eq!(game.drain_closed().count(), 0);
}

#[test]
fn reliable_events_with_24_bit_ages_arrive_in_snapshots() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect();
    link.set_rtt(Duration::from_millis(1));
    let mut authority = authority(1, false, false);
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut session = session();
    pump(&mut authority, &mut server, &mut link, &mut session, 0);
    assert_eq!(authority.connection_counters(0).unwrap().event_overflow, 0);

    // The first event waits for the initial keyframe acknowledgement.
    pump(&mut authority, &mut server, &mut link, &mut session, 1);
    assert_eq!(authority.connection_counters(0).unwrap().event_overflow, 0);
    let first = &session.events()[0];
    assert_eq!((first.tick, first.event), (1, 1));
}

#[test]
fn an_event_that_outgrows_the_budget_with_age_releases_its_successors() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect_with(MAX_DATAGRAM, |packet| {
        if packet.direction == Direction::ToClient
            && packet.channel.is_none()
            && packet.now < time(16)
        {
            MemAction::Drop
        } else {
            MemAction::DeliverAfter(Duration::ZERO)
        }
    });
    let mut game = authority(1, false, false);
    game.world_mut().0 = AGING_EVENT - 1;
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut player = session();
    let mut received = Vec::new();
    for step in 0..18 {
        pump(&mut game, &mut server, &mut link, &mut player, step);
        received.extend(player.events().iter().map(|due| due.event));
    }
    assert_eq!(game.connection_counters(0).unwrap().event_overflow, 1);
    assert_eq!(
        received,
        (AGING_EVENT..AGING_EVENT + 18).collect::<Vec<_>>()
    );
}

#[test]
fn an_oversized_reliable_event_still_uses_the_control_stream() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect();
    let mut authority = authority(1, false, false);
    authority.world_mut().0 = LARGE_EVENT - 1;
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    assert_eq!(authority.advance(&mut server, Duration::ZERO), 1);
    assert_eq!(authority.connection_counters(0).unwrap().event_overflow, 1);
    let mut received = None;
    link.poll(&mut |message| {
        if let Received::Frame(Channel::Control, bytes) = message {
            let event = read_overflow::<u32>(bytes, CONFIG.protocol.version, &CONFIG.wire).unwrap();
            received = Some(event.item.event);
        }
    });
    assert_eq!(received, Some(LARGE_EVENT));
}

#[test]
fn same_session_rejoins_and_delivers_each_reliable_event_once() {
    let mut server = MemServer::for_attached_sessions();
    let mut authority = authority(1, false, false);
    let mut session = session();
    let (old, mut first) = server.connect();
    first.set_rtt(Duration::from_millis(1));
    authority.attach(old, 0, CONFIG, Duration::ZERO).unwrap();
    let mut delivered = Vec::new();
    for step in 0..12 {
        pump(&mut authority, &mut server, &mut first, &mut session, step);
        delivered.extend(session.events().iter().map(|due| due.event));
    }
    assert_eq!(delivered, (1..=12).collect::<Vec<_>>());
    assert!(session.snapshots().newest().unwrap().seq > 0);
    server.close(old, 4, "replaced");
    session.frame(&mut first, time(11), neutral_sample, |_| {});
    assert!(session.closed().is_some());

    let (replacement, mut second) = server.connect_with(1100, |packet| {
        if packet.direction == Direction::ToClient && packet.channel.is_none() {
            MemAction::Duplicate {
                first: Duration::ZERO,
                second: Duration::from_millis(1),
            }
        } else {
            MemAction::DeliverAfter(Duration::ZERO)
        }
    });
    second.set_rtt(Duration::from_millis(1));
    assert_eq!(
        authority.attach(replacement, 0, CONFIG, time(12)),
        Ok(Some(old))
    );
    session.rejoin();
    assert!(session.closed().is_none());
    assert!(session.events().is_empty());
    pump(&mut authority, &mut server, &mut second, &mut session, 12);
    assert_eq!(session.snapshots().newest().unwrap().seq, 0);
    assert_eq!(session.predictor().unwrap().authoritative_tick(), Some(13));
    for step in 13..32 {
        pump(&mut authority, &mut server, &mut second, &mut session, step);
        delivered.extend(session.events().iter().map(|due| due.event));
    }
    let expected: Vec<_> = (1..=18)
        .chain(1000..1000 + EVENT_CAPACITY as u32 + 3)
        .chain(19..=32)
        .collect();
    assert_eq!(delivered, expected);
    assert!(session.counters().duplicates > 0);
    assert!(authority.connection_counters(0).unwrap().event_overflow > 0);
}

#[test]
fn a_rejoin_first_poll_anchors_at_the_new_keyframe_arrival() {
    const HELD: Duration = Duration::from_millis(40);
    let mut server = MemServer::for_attached_sessions();
    let (old, mut first) = server.connect();
    let mut authority = authority(1, false, false);
    authority.attach(old, 0, CONFIG, Duration::ZERO).unwrap();
    let mut session = session();
    pump(&mut authority, &mut server, &mut first, &mut session, 0);
    assert!(session.clock().started());

    let (replacement, mut second) = server.connect();
    assert_eq!(
        authority.attach(replacement, 0, CONFIG, time(1)),
        Ok(Some(old))
    );

    // The replacement keyframe is buffered before the old session's last poll,
    // like admission.
    server.advance_to(time(1));
    assert_eq!(authority.advance(&mut server, time(1)), 1);

    // The old session polls once more after that keyframe arrives. A stale
    // `last_frame` would then sit at this poll, and the next poll's interval
    // (half the keyframe's age) would clip the age to it; clearing it in
    // `rejoin()` keeps the keyframe's real arrival as the anchor.
    let old_poll = time(1) + HELD / 2;
    server.advance_to(old_poll);
    session.frame(&mut first, old_poll, neutral_sample, |_| {});

    session.rejoin();
    assert!(!session.clock().started());

    let now = time(1) + HELD;
    server.advance_to(now);
    session.frame(&mut second, now, neutral_sample, |_| {});

    let (anchor, _) = session
        .clock()
        .last_sample()
        .expect("the keyframe starts the clock");
    assert_eq!(
        anchor,
        time(1),
        "a rejoin first poll discarded the keyframe's age"
    );
}

#[test]
fn unsorted_duplicate_sources_keep_the_original_slots() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut client) = server.connect();
    let mut authority = authority(1, true, false);
    let mut session = session();
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    for step in 0..2 {
        pump(&mut authority, &mut server, &mut client, &mut session, step);
        let view = &session.snapshots().newest().unwrap().view;
        let ids = |entries: &[Option<Actor>]| {
            entries
                .iter()
                .flatten()
                .map(|actor| actor.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&view.units.entities), [1, 2, 3]);
        assert_eq!(ids(&view.effects.entities), [5, 6]);
        assert!(view.units.despawned.iter().all(Option::is_none));
        assert!(view.effects.despawned.iter().all(Option::is_none));
    }
    assert_eq!(
        authority.connection_counters(0).unwrap().duplicate_view_ids,
        2
    );
}

#[test]
fn a_full_journal_reports_the_first_missing_tick_and_stops_writing() {
    let mut authority = authority(1, false, false);
    let mut server = MemServer::for_attached_sessions();
    let (writer, mut journal) = writer_queue(1);
    authority.set_writer(writer);
    authority.advance(&mut server, time(1));
    assert_eq!(journal.pop().unwrap().tick, 0);
    assert_eq!(authority.counters().journal_truncated_at, Some(1));
    authority.advance(&mut server, time(2));
    assert!(journal.pop().is_err());
    assert!(journal.is_abandoned());
    assert_eq!(authority.counters().writer_dropped, 2);
    assert_eq!(authority.world().tick(), 3);
}

#[test]
fn snapshot_cadence_fits_the_substitution_window() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut client) = server.connect();
    let mut authority = authority(6, false, false);
    let mut session = session();
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut ticks = Vec::new();
    for step in 0..12 {
        pump(&mut authority, &mut server, &mut client, &mut session, step);
        if let Some(snapshot) = session.snapshots().newest()
            && ticks.last() != Some(&snapshot.tick)
        {
            ticks.push(snapshot.tick);
        }
    }
    assert_eq!(ticks, [4, 8, 12]);
}

#[test]
fn a_backwards_frame_leaves_the_clock_at_its_high_water_mark() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut client) = server.connect();
    let mut authority = authority(1, false, false);
    let mut session = session();
    authority.attach(conn, 0, CONFIG, time(0)).unwrap();
    for step in 0..3 {
        pump(&mut authority, &mut server, &mut client, &mut session, step);
    }
    let render = session.clock().render();
    session.frame(&mut client, time(0), neutral_sample, |_| {});
    assert_eq!(session.clock().render(), render);
    session.frame(&mut client, time(2), neutral_sample, |_| {});
    assert_eq!(session.clock().render(), render);
    pump(&mut authority, &mut server, &mut client, &mut session, 3);
    assert!(session.clock().render() > render);
}

#[test]
fn advancing_the_clock_backwards_keeps_the_original_time_anchor() {
    let mut clock = Clock::default();
    clock.start(time(120), 120);
    let tick = clock.server();
    assert!(!clock.advance(time(0), None));
    assert!(!clock.advance(time(120), None));
    assert_eq!(clock.server(), tick);
    assert!(!clock.advance(time(121), None));
    assert!((clock.server() - tick - 1.0).abs() < 0.001);
}

/// Runs a session on a transport that is polled 10 ms after each snapshot
/// arrives, and returns it with the last snapshot's arrival time and tick.
fn lagged_session(
    server: &mut MemServer,
    conn: ConnId,
    transport: &mut (impl Transport + ?Sized),
) -> (Session, Duration, Tick) {
    const POLL_LAG: Duration = Duration::from_millis(10);
    let mut authority = authority(1, false, false);
    let mut session = session();
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();

    let mut last = None;
    for step in 0..=240u64 {
        let server_now = time(step);
        server.advance_to(server_now);
        authority.poll(server, server_now, |_, _, _| {});
        let _ = authority.advance(server, server_now);
        let poll = server_now + POLL_LAG;
        server.advance_to(poll);
        let before = session.snapshots().newest().map(|baseline| baseline.seq);
        session.frame(transport, poll, neutral_sample, |_| {});
        let newest = session.snapshots().newest().unwrap();
        if before != Some(newest.seq) {
            last = Some((server_now, newest.tick));
        }
    }
    let (arrival, tick) = last.expect("a snapshot arrived");
    (session, arrival, tick)
}

#[test]
fn echo_rtt_and_clock_samples_use_the_arrival_time() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut client) = server.connect();
    let (session, arrival, tick) = lagged_session(&mut server, conn, &mut client);

    // The snapshot clock sample is stamped with the arrival, not this poll.
    let (sample_at, sample) = session.clock().last_sample().expect("clock sample");
    assert_eq!(sample_at, arrival);
    assert!((sample - (arrival.as_secs_f64() * TICK_HZ - f64::from(tick))).abs() < 1e-9);

    // The round trip is far below the 16.7 ms poll interval: one frame from
    // send to the server's next tick, minus the 10 ms poll lag.
    let rtt = session.clock().rtt().expect("echo round trip");
    assert!(
        rtt > Duration::from_millis(5) && rtt < Duration::from_millis(10),
        "echo RTT {rtt:?} included the poll lag"
    );
}

#[test]
fn a_first_poll_anchors_the_clock_at_a_buffered_keyframe_arrival() {
    const HELD: Duration = Duration::from_millis(40);
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut client) = server.connect();
    let mut authority = authority(1, false, false);
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();

    // The server writes the admission keyframe, but the transport holds it
    // until the session's first poll.
    let keyframe_at = time(1);
    server.advance_to(keyframe_at);
    assert!(authority.advance(&mut server, keyframe_at) > 0);
    let now = keyframe_at + HELD;
    server.advance_to(now);

    let mut session = session();
    session.frame(&mut client, now, neutral_sample, |_| {});
    let (anchor, _) = session
        .clock()
        .last_sample()
        .expect("the keyframe starts the clock");
    assert_eq!(
        anchor, keyframe_at,
        "first poll discarded the keyframe's age"
    );
}

/// A transport that implements only the required `poll`, like a game wrapper
/// that holds handshake messages before forwarding them.
struct PollOnly<'a>(&'a mut MemTransport);

impl Transport for PollOnly<'_> {
    fn kind(&self) -> TransportKind {
        self.0.kind()
    }

    fn is_open(&self) -> bool {
        self.0.is_open()
    }

    fn max_datagram(&self) -> usize {
        self.0.max_datagram()
    }

    fn send_datagram(&mut self, payload: &[u8]) -> Result<(), SendError> {
        self.0.send_datagram(payload)
    }

    fn send_frame(&mut self, channel: Channel, payload: &[u8]) -> Result<(), SendError> {
        self.0.send_frame(channel, payload)
    }

    fn poll(&mut self, sink: &mut dyn FnMut(Received<'_>)) {
        self.0.poll(sink);
    }

    fn stats(&self) -> TransportStats {
        self.0.stats()
    }

    fn close(&mut self, code: u16, reason: &str) {
        self.0.close(code, reason);
    }
}

#[test]
fn a_clipped_echo_keeps_the_clamped_sample_and_poll_time_rtt() {
    // A 5 ms uplink gives the server 5 ms of hold on the echoed input.
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut client) = server.connect_with(MAX_DATAGRAM, |packet| {
        if packet.direction == Direction::ToServer && packet.channel.is_none() {
            MemAction::DeliverAfter(Duration::from_millis(5))
        } else {
            MemAction::DeliverAfter(Duration::ZERO)
        }
    });
    let mut authority = authority(1, false, false);
    let mut session = session();
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();

    let mut poll = Duration::ZERO;
    for step in 0..=240u64 {
        let server_now = time(step);
        server.advance_to(server_now);
        authority.poll(&mut server, server_now, |_, _, _| {});
        let _ = authority.advance(&mut server, server_now);
        poll = server_now + Duration::from_millis(10);
        server.advance_to(poll);
        session.frame(&mut client, poll, neutral_sample, |_| {});
    }
    assert!(session.clock().rtt().is_some());

    // Let the server keep its cadence while the client waits 260 ms, so the
    // next input carries an echo stamp (the stamp interval is 250 ms).
    let poll = poll + Duration::from_millis(260);
    let mut tick = 241u64;
    while time(tick) <= poll {
        server.advance_to(time(tick));
        authority.poll(&mut server, time(tick), |_, _, _| {});
        let _ = authority.advance(&mut server, time(tick));
        tick += 1;
    }
    server.advance_to(poll);
    session.frame(&mut client, poll, neutral_sample, |_| {});

    // The server answers that input with 5 ms of hold, then the client hides:
    // wall time runs for two seconds while presentation advances one 10 ms
    // frame. The wall age is clipped, dating the snapshot at the previous poll,
    // but the echo's round trip must still be poll_now - sent - hold.
    let polled = poll + Duration::from_millis(10);
    server.advance_to(polled);
    authority.poll(&mut server, polled, |_, _, _| {});
    let _ = authority.advance(&mut server, polled + Duration::from_millis(5));
    server.advance_to(polled + Duration::from_secs(2));

    let before = session.snapshots().newest().map(|baseline| baseline.seq);
    session.frame(&mut client, polled, neutral_sample, |_| {});
    let newest = session.snapshots().newest().unwrap();
    assert_ne!(before, Some(newest.seq), "stall delivered a snapshot");

    let (sample_at, _) = session.clock().last_sample().expect("clock sample");
    assert_eq!(sample_at, poll, "clamped sample stays at the previous poll");
    let echo = session.clock().last_echo().expect("echo sample");
    assert_eq!(
        echo,
        Duration::from_millis(5),
        "a clipped echo must take its round trip at poll time"
    );
}

#[test]
fn a_transport_without_timed_poll_keeps_the_session_on_poll_time() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut client) = server.connect();
    let mut wrapped = PollOnly(&mut client);
    let (session, _, _) = lagged_session(&mut server, conn, &mut wrapped);

    // The default `poll_timed` reports zero age, so the 10 ms poll lag lands
    // in the echo round trip exactly as it did before arrival timing existed.
    let rtt = session.clock().rtt().expect("echo round trip");
    assert!(
        rtt > Duration::from_millis(16),
        "echo RTT {rtt:?} did not fall back to poll time"
    );
}

#[test]
fn a_pending_keyframe_is_sent_once_and_a_stale_one_is_replaced() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut client) = server.connect_with(1100, |packet| {
        if packet.channel == Some(Channel::Keyframe) {
            MemAction::DeliverAfter(Duration::from_secs(1))
        } else {
            MemAction::DeliverAfter(Duration::ZERO)
        }
    });
    let mut authority = authority(1, false, false);
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    for step in 0..60 {
        server.advance_to(time(step));
        authority.advance(&mut server, time(step));
    }
    assert_eq!(authority.connection_counters(0).unwrap().keyframes, 1);

    let mut delivered = Vec::new();
    for step in 60..=200 {
        server.advance_to(time(step));
        client.poll(&mut |event| {
            if let Received::Frame(Channel::Keyframe, bytes) = event {
                // A keyframe header starts with version, tag and its sequence.
                delivered.push(u16::from_le_bytes([bytes[2], bytes[3]]));
            }
        });
        authority.advance(&mut server, time(step));
    }
    assert_eq!((delivered.first(), delivered.last()), (Some(&0), Some(&1)));
}

/// When each keyframe (true) and each snapshot went to a client.
type SendLog = Rc<RefCell<Vec<(Duration, bool)>>>;

/// A seat whose transport holds the first keyframe for a second, four times
/// the resend delay, and loses the client's datagrams before `acks_from`.
fn seat_with_a_held_keyframe(
    server: &mut MemServer,
    acks_from: Duration,
) -> (Authority, MemTransport, SendLog) {
    let log = Rc::new(RefCell::new(Vec::new()));
    let wire = log.clone();
    let (conn, mut client) = server.connect_with(MAX_DATAGRAM, move |packet| {
        let delay = match (packet.direction, packet.channel) {
            (Direction::ToServer, None) if packet.now < acks_from => return MemAction::Drop,
            (Direction::ToClient, Some(Channel::Keyframe)) => {
                let first = wire.borrow().is_empty();
                wire.borrow_mut().push((packet.now, true));
                Duration::from_secs(u64::from(first))
            }
            (Direction::ToClient, None) => {
                wire.borrow_mut().push((packet.now, false));
                Duration::ZERO
            }
            _ => Duration::ZERO,
        };
        MemAction::DeliverAfter(delay)
    });
    client.set_rtt(Duration::from_millis(20));
    let mut authority = authority(1, false, false);
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    (authority, client, log)
}

#[test]
fn a_keyframe_the_transport_still_holds_stops_resends_and_snapshots() {
    let mut server = MemServer::for_attached_sessions();
    let (mut authority, mut client, log) = seat_with_a_held_keyframe(&mut server, Duration::ZERO);
    let mut session = session();
    // The keyframe leaves the transport when the client reads it in step 60.
    for step in 0..=60 {
        pump(&mut authority, &mut server, &mut client, &mut session, step);
    }
    assert_eq!(*log.borrow(), [(time(0), true)]);

    // Its acknowledgement is back before the resend delay: the stream goes on
    // from that keyframe with one snapshot a step.
    for step in 61..=90 {
        pump(&mut authority, &mut server, &mut client, &mut session, step);
    }
    let snapshots: Vec<_> = (61..=90).map(|step| (time(step), false)).collect();
    assert_eq!(log.borrow()[1..], snapshots);
    assert_eq!(
        session.predictor().unwrap().authoritative_tick(),
        Some(authority.world().tick())
    );
}

#[test]
fn a_keyframe_the_transport_let_go_waits_the_resend_delay_for_its_ack() {
    let mut server = MemServer::for_attached_sessions();
    // The client's acknowledgements are lost until 1.3 s.
    let (mut authority, mut client, log) = seat_with_a_held_keyframe(&mut server, time(78));
    let mut session = session();
    for step in 0..=90 {
        pump(&mut authority, &mut server, &mut client, &mut session, step);
    }
    // The transport still held the keyframe in step 60. The second copy waits
    // 250 ms from then, not from the first send a second earlier.
    let log = log.borrow();
    let keyframes: Vec<_> = log
        .iter()
        .filter(|sent| sent.1)
        .map(|sent| sent.0)
        .collect();
    assert_eq!(keyframes, [time(0), time(75)]);
    assert_eq!(log.iter().find(|sent| !sent.1), Some(&(time(79), false)));
    assert_eq!(
        session.predictor().unwrap().authoritative_tick(),
        Some(authority.world().tick())
    );
}

#[test]
fn replacement_keyframe_holds_the_previous_presentation_until_due() {
    let mut history = Baselines::default();
    let mut remote = Interpolated::default();
    for tick in [96, 100] {
        history.clear();
        let mut view = Frame::<u32, Actor, Actor, 1, 1> {
            fixed: tick,
            ..Frame::default()
        };
        view.units.entities[0] = Some((1, tick as i32));
        if tick == 96 {
            view.effects.entities[0] = Some((2, 0));
        }
        history.insert(Baseline {
            seq: tick as u16,
            tick,
            view,
            acknowledged: false,
            last_event: None,
        });
        remote.sample(&history, 96.0, Bounds::default());
    }
    assert_eq!(remote.fixed, Some(96));
    assert!(remote.units[0].as_ref().unwrap().held);
    assert!(remote.effects[0].as_ref().unwrap().held);
    assert!(remote.despawned.is_empty() && remote.spawned.is_empty());
    remote.sample(&history, 100.0, Bounds::default());
    assert_eq!(remote.fixed, Some(100));
    assert_eq!(remote.despawned, [2]);
    assert!(remote.spawned.is_empty());
}

#[test]
fn interpolation_crosses_stale_runs_and_stops_at_despawn() {
    let mut history = Baselines::default();
    for (seq, (tick, entity, stale)) in [
        (10, Some((1, 10)), false),
        (12, Some((1, 10)), true),
        (14, Some((1, 14)), false),
        (16, None, false),
        (18, Some((2, 18)), false),
    ]
    .into_iter()
    .enumerate()
    {
        let mut view = Frame::<u32, Actor, Actor, 32, 0> {
            fixed: tick,
            ..Frame::default()
        };
        view.units.entities[0] = entity;
        view.units.stale[0] = stale;
        assert!(history.insert(Baseline {
            seq: seq as u16,
            tick,
            view,
            acknowledged: false,
            last_event: None
        }));
    }
    let mut remote = Interpolated::default();
    LOOKUPS.set(0);
    remote.sample(&history, 12.5, Bounds::default());
    assert!(LOOKUPS.get() <= BASELINES);
    assert_eq!(remote.fixed, Some(12));
    assert_eq!(
        remote.units[0].as_ref().unwrap().motion.unwrap().position.x,
        12.5
    );
    remote.sample(&history, 15.5, Bounds::default());
    assert_eq!(
        remote.units[0].as_ref().unwrap().motion.unwrap().position.x,
        14.0
    );
    remote.sample(&history, 16.0, Bounds::default());
    assert_eq!(remote.despawned, [1]);
    assert!(remote.units[0].is_none());
    remote.sample(&history, 18.0, Bounds::default());
    assert_eq!(remote.spawned, [2]);
}

#[test]
fn an_entity_that_takes_over_a_slot_is_not_blended_with_the_one_that_left() {
    let mut history = Baselines::default();
    // The snapshot with the empty slot between the two was lost.
    for (seq, (tick, entity)) in [(10, (1, 10)), (12, (1, 12)), (14, (2, 100))]
        .into_iter()
        .enumerate()
    {
        let mut view = Frame::<u32, Actor, Actor, 32, 0> {
            fixed: tick,
            ..Frame::default()
        };
        view.units.entities[0] = Some(entity);
        assert!(history.insert(Baseline {
            seq: seq as u16,
            tick,
            view,
            acknowledged: false,
            last_event: None
        }));
    }
    let mut remote = Interpolated::default();
    let mut at = |tick| {
        remote.sample(&history, tick, Bounds::default());
        let unit = remote.units[0].as_ref().unwrap();
        let x = unit.motion.unwrap().position.x;
        (
            unit.entity.0,
            x,
            remote.spawned.clone(),
            remote.despawned.clone(),
        )
    };
    assert_eq!(at(11.0), (1, 11.0, vec![1], vec![]));
    // The next sample is another entity's: the old one waits where it was last seen.
    assert_eq!(at(13.0), (1, 12.0, vec![], vec![]));
    // Past the newest snapshot, the new one takes no speed from the old one's place.
    assert_eq!(at(15.0), (2, 100.0, vec![2], vec![1]));
}

const HELD: u8 = 7;

fn held_sample(_: Tick) -> Sample<u8, bool, u8> {
    Sample {
        held: HELD,
        press: None,
        request: None,
    }
}

/// One seated client holding [HELD], on the server's virtual clock.
struct Seated {
    server: MemServer,
    authority: Authority,
    client: MemTransport,
    session: Session,
    journal: rtrb::Consumer<StepSample<<World as Rules>::Input>>,
    /// The seat's held input in every server step, by tick.
    stepped: Vec<(Tick, u8)>,
    /// False hides the keepalive from the transport, as a wrapper that does
    /// not forward it would.
    forward: bool,
}

impl Seated {
    fn new(forward: bool) -> Self {
        Self::on_link(forward, |_| MemAction::DeliverAfter(Duration::ZERO))
    }

    /// As [Seated::new], over a link with the given impairment.
    fn on_link(forward: bool, impair: impl FnMut(MemPacket<'_>) -> MemAction + 'static) -> Self {
        let mut server = MemServer::for_attached_sessions();
        let (conn, mut client) = server.connect_with(MAX_DATAGRAM, impair);
        client.set_rtt(Duration::from_millis(20));
        let mut authority = authority(2, false, false);
        let (writer, journal) = writer_queue(1024);
        authority.set_writer(writer);
        authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
        Self {
            server,
            authority,
            client,
            session: session(),
            journal,
            stepped: Vec::new(),
            forward,
        }
    }

    fn serve(&mut self, now: Duration) {
        self.server.advance_to(now);
        self.authority.poll(&mut self.server, now, |_, _, _| {});
        self.authority.advance(&mut self.server, now);
        while let Ok(sample) = self.journal.pop() {
            self.stepped.push((sample.tick, sample.inputs[0].0));
        }
    }

    /// One client frame at presentation time `now`. Returns the ticks it sampled.
    fn frame(&mut self, now: Duration) -> u32 {
        let mut sampled = 0;
        let sample = |tick| {
            sampled += 1;
            held_sample(tick)
        };
        if self.forward {
            self.session.frame(&mut self.client, now, sample, |_| {});
        } else {
            let mut hidden = PollOnly(&mut self.client);
            self.session.frame(&mut hidden, now, sample, |_| {});
        }
        sampled
    }

    /// The server's tick less the client's estimate of it.
    fn clock_error(&self) -> f64 {
        f64::from(self.authority.world().tick()) - self.session.clock().server()
    }

    /// The seat's held input for server ticks in `ticks`.
    fn held(&self, ticks: std::ops::Range<Tick>) -> impl Iterator<Item = u8> + '_ {
        self.stepped
            .iter()
            .filter(move |(tick, _)| ticks.contains(tick))
            .map(|&(_, held)| held)
    }
}

/// What a frame stall did to one seat.
struct Stall {
    seated: Seated,
    /// The first server tick after the last frame before the stall.
    stalled_at: Tick,
    /// How long after the stall began the server dropped the client.
    dropped_after: Option<Duration>,
    resumed_at: Tick,
    /// The clock error in the last frame before the stall.
    steady: f64,
    /// The frames after the stall.
    resumed: Recovery,
}

const LIVE: u64 = 120;

/// Runs a seated client holding [HELD] for 2 s, stops its frames for 10 s
/// while the server keeps stepping, then resumes them for 2 s on a presentation
/// clock that paused through the stall, as a hidden browser tab's does. With
/// `forward` false the session's transport drops its keepalive. `limit` is the
/// transport's keepalive limit, if not the default.
fn stall_frames(forward: bool, limit: Option<Duration>) -> Stall {
    stall_frames_on(forward, limit, true)
}

/// As [stall_frames]. With `paused` false the presentation clock ran through
/// the stall, as a native window's does.
fn stall_frames_on(forward: bool, limit: Option<Duration>, paused: bool) -> Stall {
    const STALL: u64 = 600;
    let mut seated = Seated::new(forward);
    if let Some(limit) = limit {
        seated.client.set_keepalive_limit(limit);
    }
    for step in 0..LIVE {
        seated.serve(time(step));
        seated.frame(time(step));
    }
    let steady = seated.clock_error();
    let stalled_at = seated.authority.world().tick();
    let mut dropped_after = None;
    for step in LIVE..LIVE + STALL {
        seated.serve(time(step));
        if dropped_after.is_none() && !seated.client.is_open() {
            dropped_after = Some(time(step) - time(LIVE - 1));
        }
    }
    let resumed_at = seated.authority.world().tick();
    let resume = time(if paused { LIVE - 1 } else { LIVE + STALL - 1 });
    let mut resumed = Recovery::default();
    for step in 0..LIVE {
        seated.serve(time(LIVE + STALL + step));
        resumed.frame(&mut seated, resume + time(step + 1));
    }
    Stall {
        seated,
        stalled_at,
        dropped_after,
        resumed_at,
        steady,
        resumed,
    }
}

#[test]
fn a_ten_second_frame_stall_keeps_the_seat_and_releases_its_input() {
    let stall = stall_frames(true, None);
    assert_eq!(stall.dropped_after, None, "the keepalive covers the stall");
    assert_eq!(stall.seated.session.closed(), None);
    let held = |from: Tick, to: Tick| stall.seated.held(from..to);
    assert!(held(60, stall.stalled_at).all(|held| held == HELD));
    // Inputs already sent ahead, then six repeated ticks, then neutral until
    // frames resume: the stall releases the key instead of repeating it.
    let released = stall.stalled_at + 12;
    assert!(held(stall.stalled_at, released).any(|held| held == HELD));
    assert!(
        held(released, stall.resumed_at).all(|held| held == 0),
        "held input repeated through the stall"
    );
    // The session recovers its baseline and its input reaches the server again.
    let resumed = held(stall.resumed_at, u32::MAX).collect::<Vec<_>>();
    assert!(
        resumed.ends_with(&[HELD; 30]),
        "input after resuming: {resumed:?}"
    );
    // The first frame back reanchors the clock and samples input again, and
    // the server steps the held input within four ticks.
    assert!(stall.resumed.sampled[0] >= 1 && stall.resumed.longest_gap() <= 1);
    assert!(stall.resumed.settled(stall.steady) <= Some(1));
    let resumed: Vec<u8> = stall.seated.held(stall.resumed_at + 4..u32::MAX).collect();
    assert!(resumed.iter().all(|&held| held == HELD), "{resumed:?}");
    let newest = stall.seated.session.snapshots().newest().unwrap().tick;
    assert!(
        newest + 10 >= stall.seated.stepped.last().unwrap().0,
        "{newest}"
    );
}

#[test]
fn input_flows_in_the_first_frame_after_a_stall_on_a_running_clock() {
    let stall = stall_frames_on(true, None, false);
    assert_eq!(stall.dropped_after, None);
    assert!(stall.resumed.sampled[0] >= 1 && stall.resumed.longest_gap() <= 1);
    assert!(stall.resumed.settled(stall.steady) <= Some(1));
    let resumed: Vec<u8> = stall.seated.held(stall.resumed_at + 4..u32::MAX).collect();
    assert!(resumed.iter().all(|&held| held == HELD), "{resumed:?}");
}

#[test]
fn without_a_keepalive_a_silent_seat_is_closed_after_five_seconds() {
    let stall = stall_frames(false, None);
    let dropped = stall
        .dropped_after
        .expect("the server closes a silent seat");
    assert!(
        (Duration::from_secs(5)..Duration::from_millis(5_050)).contains(&dropped),
        "{dropped:?}"
    );
    assert_eq!(stall.seated.session.closed(), Some(Close::from_code(6)));
}

#[test]
fn a_stall_past_the_keepalive_limit_is_closed_five_seconds_after_it() {
    // The default limit covers the same stall.
    assert_eq!(KEEPALIVE_LIMIT, Duration::from_secs(120));
    let limit = Duration::from_secs(2);
    let stall = stall_frames(true, Some(limit));
    let dropped = stall
        .dropped_after
        .expect("the keepalive stops at its limit");
    // The last keepalive leaves in the 250 ms before the limit, and the server
    // closes after 5 s of silence.
    assert!(
        (limit + Duration::from_millis(4_750)..=limit + Duration::from_millis(5_050))
            .contains(&dropped),
        "{dropped:?}"
    );
    assert_eq!(stall.seated.session.closed(), Some(Close::from_code(6)));
    // The seat's input was already neutral, and the release at 3 s keeps it so.
    assert!(
        stall
            .seated
            .held(stall.stalled_at + 30..u32::MAX)
            .all(|held| held == 0)
    );
}

/// How a client's frames went after an interruption.
#[derive(Default)]
struct Recovery {
    /// Ticks each frame sampled.
    sampled: Vec<u32>,
    /// [Seated::clock_error] after each frame.
    error: Vec<f64>,
}

impl Recovery {
    fn frame(&mut self, seated: &mut Seated, now: Duration) {
        self.sampled.push(seated.frame(now));
        self.error.push(seated.clock_error());
    }

    /// Frames until the clock error stays within a tick of `steady`.
    fn settled(&self, steady: f64) -> Option<usize> {
        self.error
            .iter()
            .rposition(|error| (error - steady).abs() > 1.0)
            .map_or(Some(0), |last| {
                (last + 1 < self.error.len()).then_some(last + 1)
            })
    }

    /// The longest run of frames that sampled no input.
    fn longest_gap(&self) -> usize {
        self.sampled
            .split(|&sampled| sampled != 0)
            .map(<[u32]>::len)
            .max()
            .unwrap_or(0)
    }
}

/// A seated client in step with the server for 2 s, which then runs `frames`
/// frames of a fixed 1/60 s each while the server steps on wall time. `miss`
/// says which server steps pass with no client frame: each one leaves the
/// client's clock a tick further behind, as a headless client under load is.
/// The client's first frame after the 2 s is `skip` ticks longer than the rest,
/// as a hitched frame is whose elapsed time amper_client caps.
/// Returns the server tick where that began and the clock error before it.
fn fixed_step_client(
    mut seated: Seated,
    frames: u64,
    skip: u64,
    miss: impl Fn(u64) -> bool,
) -> (Seated, Tick, f64, Recovery) {
    for step in 0..LIVE {
        seated.serve(time(step));
        seated.frame(time(step));
    }
    let steady = seated.clock_error();
    let began = seated.authority.world().tick();
    let mut recovery = Recovery::default();
    let mut frame = LIVE + skip;
    for step in LIVE.. {
        if recovery.sampled.len() as u64 == frames {
            break;
        }
        seated.serve(time(step));
        if !miss(step - LIVE) {
            recovery.frame(&mut seated, time(frame));
            frame += 1;
        }
    }
    (seated, began, steady, recovery)
}

/// Issue #91: with its clock 3 to 15 ticks behind, the session restored the
/// predictor to a snapshot already past the prediction target, stepped
/// nothing and so sampled and sent no input, while the clock slewed 2 %.
#[test]
fn a_clock_behind_the_server_keeps_sampling_input_and_recovers_in_one_frame() {
    // (server ticks missed, ticks the hitched frame's own time covered)
    for (lag, skip) in [(4, 0), (10, 0), (14, 0), (25, 15)] {
        let behind = lag - skip;
        let (seated, began, steady, recovery) =
            fixed_step_client(Seated::new(true), 600, skip, |step| step < lag);
        let case = format!("{behind} ticks behind after {lag} missed");
        // Before the fix: 26, 248 and 448 frames in a row sampled nothing.
        assert!(recovery.sampled[0] >= 1, "{case}: {:?}", recovery.sampled);
        assert!(
            recovery.longest_gap() <= 1,
            "{case}: {:?}",
            recovery.sampled
        );
        assert_eq!(recovery.settled(steady), Some(0), "{case}");
        assert_eq!(seated.session.clock().counters().resyncs, 1, "{case}");
        // The server misses input only for the ticks no frame ran in, less
        // the six it repeats, and for at most two ticks after.
        let stepped: Vec<u8> = seated.held(began..u32::MAX).collect();
        let neutral = stepped
            .iter()
            .rposition(|&held| held != HELD)
            .map_or(0, |last| last as u64 + 1);
        assert!(neutral <= lag + 2, "{case}: neutral for {neutral} ticks");
    }
}

/// The game's failing case: a headless client stepping a fixed 1/60 s that
/// runs 5 % slow under load, faster than the clock's 2 % slew can follow.
#[test]
fn a_client_running_slower_than_the_server_keeps_its_input_held() {
    let (seated, began, _, recovery) =
        fixed_step_client(Seated::new(true), 1800, 0, |step| step % 20 == 19);
    // Before the fix 1387 of the 1800 frames sampled nothing and the server
    // stepped neutral input for 1513 of 1894 ticks.
    assert!(recovery.longest_gap() <= 1, "{:?}", recovery.sampled);
    let unsampled = recovery.sampled.iter().filter(|&&ticks| ticks == 0).count();
    assert!(unsampled <= 4, "{unsampled} frames sampled nothing");
    assert!(seated.held(began..u32::MAX).all(|held| held == HELD));
    // The clock never reaches the 15 ticks of error that reanchor it.
    let worst = recovery.error.iter().copied().fold(0.0, f64::max);
    assert!(worst < 12.0, "{worst}");
}

/// Late, reordered and occasional early snapshots alone never trigger the
/// forward jump, and after one hitch it fires once and the clock stays put.
#[test]
fn jittered_and_reordered_snapshots_do_not_move_the_clock() {
    let (seated, began, steady, recovery) = fixed_step_client(jittered(), 1800, 0, |_| false);
    assert_eq!(seated.session.clock().counters().resyncs, 0);
    assert_eq!(recovery.settled(steady), Some(0));
    assert!(recovery.longest_gap() <= 1, "{:?}", recovery.sampled);
    assert!(seated.held(began..u32::MAX).all(|held| held == HELD));
    assert!(seated.session.counters().snapshots > 800);

    let (seated, began, steady, recovery) =
        fixed_step_client(jittered(), 1800, 0, |step| step < 10);
    assert_eq!(seated.session.clock().counters().resyncs, 1);
    assert!(recovery.longest_gap() <= 1, "{:?}", recovery.sampled);
    // The jump lands within three ticks, on the window's fastest snapshot,
    // and the rest slews out without overshooting.
    let (first, last) = (recovery.error[0], recovery.error[recovery.error.len() - 1]);
    assert!((first - steady).abs() < 3.0, "{first} against {steady}");
    assert!((last - steady).abs() < 1.0, "{last} against {steady}");
    let steps = recovery
        .error
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).abs());
    assert!(steps.fold(0.0, f64::max) < 0.1, "the clock jumped again");
    let neutral = seated
        .held(began + 20..u32::MAX)
        .filter(|&held| held != HELD);
    assert_eq!(neutral.count(), 0);
}

/// A link whose snapshots take 20 to 60 ms, so that they often arrive out of
/// order, with one in 50 taking only 5 ms.
fn jittered() -> Seated {
    let mut seed = 0x9e37_79b9_u32;
    Seated::on_link(true, move |packet| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let roll = seed >> 8;
        MemAction::DeliverAfter(match packet.direction {
            Direction::ToServer => Duration::from_millis(20),
            Direction::ToClient if roll.is_multiple_of(50) => Duration::from_millis(5),
            Direction::ToClient => Duration::from_micros(20_000 + u64::from(roll % 40_000)),
        })
    })
}

#[test]
fn a_spectator_keeps_its_slot_through_a_ten_second_frame_stall() {
    let watch = |forward: bool| {
        let mut server = MemServer::for_attached_sessions();
        let mut authority = authority(1, false, false);
        authority.reserve_spectators(1);
        let source = authority.add_spectator_source(SpectatorFixture, SpectatorSource::Live);
        let (conn, mut link) = server.connect();
        authority
            .attach_spectator(conn, 0, spectator_config(source), Duration::ZERO)
            .unwrap();
        let mut session = spectator_session();
        let mut dropped_at = None;
        for step in 0..60 * 14 {
            let now = time(step);
            server.advance_to(now);
            authority.poll(&mut server, now, |_, _, _| {});
            authority.advance(&mut server, now);
            // Frames stop from 1 s to 11 s, then resume on a paused clock.
            let frame = match step {
                ..60 => Some(now),
                660.. => Some(time(step - 600)),
                _ => None,
            };
            if let Some(frame) = frame {
                if forward {
                    session.frame(&mut link, frame, neutral_sample, |_| {});
                } else {
                    session.frame(&mut PollOnly(&mut link), frame, neutral_sample, |_| {});
                }
            }
            if dropped_at.is_none() && !link.is_open() {
                dropped_at = Some(step);
            }
        }
        (dropped_at, session, authority.world().tick())
    };

    let (dropped_at, session, tick) = watch(true);
    assert_eq!(dropped_at, None);
    assert_eq!(session.closed(), None);
    let newest = session.snapshots().newest().unwrap().tick;
    assert!(
        newest + 10 >= tick,
        "spectator view at {newest}, match at {tick}"
    );

    let (dropped_at, session, _) = watch(false);
    // Feedback goes out at 10 Hz, so the last one left in the final 100 ms of
    // frames, 5 s (300 steps) before the close.
    let dropped_at = dropped_at.expect("the server closes a silent spectator");
    assert!((54 + 300..=60 + 300).contains(&dropped_at), "{dropped_at}");
    assert_eq!(session.closed(), Some(Close::from_code(6)));
}

#[allow(unsafe_code)]
pub(crate) mod allocation {
    use super::*;
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        cell::Cell,
    };

    thread_local! {
        static COUNT: Cell<Option<HeapOps>> = const { Cell::new(None) };
    }

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    struct HeapOps {
        allocations: usize,
        deallocations: usize,
        allocated_bytes: usize,
        freed_bytes: usize,
    }

    fn measure<T>(run: impl FnOnce() -> T) -> (T, HeapOps) {
        COUNT.with(|count| count.set(Some(HeapOps::default())));
        let result = run();
        (result, COUNT.with(|count| count.take().unwrap()))
    }

    #[cfg(all(not(target_arch = "wasm32"), feature = "server"))]
    #[track_caller]
    pub(crate) fn assert_no_heap<T>(run: impl FnOnce() -> T) -> T {
        let (result, ops) = measure(run);
        assert_eq!(ops, HeapOps::default());
        result
    }

    struct Probe;

    #[global_allocator]
    static PROBE: Probe = Probe;

    // SAFETY: The probe forwards each allocation and deallocation unchanged.
    unsafe impl GlobalAlloc for Probe {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = COUNT.try_with(|count| {
                if let Some(mut ops) = count.get() {
                    ops.allocations += 1;
                    ops.allocated_bytes += layout.size();
                    count.set(Some(ops));
                }
            });
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            let _ = COUNT.try_with(|count| {
                if let Some(mut ops) = count.get() {
                    ops.deallocations += 1;
                    ops.freed_bytes += layout.size();
                    count.set(Some(ops));
                }
            });
            unsafe { System.dealloc(pointer, layout) }
        }
    }

    // Keep the usual test loop short. The long run wraps snapshot sequences three times.
    fn soak(short: u64, long: u64, mut step: impl FnMut(u64)) {
        let extended = std::env::var_os("AMPER_NET_SOAK").is_some();
        let end = if extended { long } else { short };
        for tick in 0..120 {
            step(tick);
        }
        let (_, ops) = measure(|| {
            for tick in 120..end {
                step(tick);
            }
        });
        assert_eq!(ops.allocations, ops.deallocations, "{ops:?}");
        assert_eq!(ops.allocated_bytes, ops.freed_bytes, "{ops:?}");
        if extended {
            eprintln!("{end} steps including warmup, {ops:?} after warmup");
        }
    }

    #[test]
    fn soak_play_keeps_delivering_snapshots_without_heap_growth() {
        let mut server = MemServer::for_attached_sessions();
        let (id, mut client) = server.connect();
        let mut game = authority(1, false, false);
        game.attach(id, 0, CONFIG, Duration::ZERO).unwrap();
        let mut player = session();
        soak(600, 60 * 60 * 60, |step| {
            pump(&mut game, &mut server, &mut client, &mut player, step);
            assert_eq!(player.closed(), None);
            assert_eq!(player.snapshots().newest().unwrap().tick, step as Tick + 1);
        });
    }

    #[test]
    fn soak_reusing_one_seat_releases_each_session() {
        use crate::transport::{ControlPolicy, ServerEvent};
        let mut server = MemServer::new(ControlPolicy::without_chat(HANDSHAKE.join));
        let mut game = authority(1, false, false);
        let mut host = SeatHost::new(HANDSHAKE, 1);
        soak(180, 3000, |step| {
            let now = time(step);
            server.advance_to(now);
            let (id, client) = server.connect();
            let mut join = Join::with_clock(Box::new(client), HANDSHAKE, move || now);
            assert_eq!(join.poll(), Ok(JoinState::Waiting));
            game.poll(&mut server, now, |game, conn, event| {
                if let ServerEvent::Frame(Channel::Control, frame) = event {
                    assert!(host.is_join(frame));
                    assert_eq!(host.join(game, conn), Some(0));
                }
            });
            assert!(host.flush(&mut server).is_empty());
            assert_eq!(join.poll(), Ok(JoinState::Seat(0)));
            let mut client = join.ready().unwrap();
            game.poll(&mut server, now, |game, conn, event| {
                if let ServerEvent::Frame(Channel::Control, frame) = event {
                    assert!(host.is_ready(frame));
                    game.attach(conn, host.ready(conn).unwrap(), CONFIG, now)
                        .unwrap();
                }
            });
            assert_eq!(game.advance(&mut server, now), 1);
            let mut player = session();
            player.frame(client.as_mut(), now, neutral_sample, |_| {});
            assert_eq!(player.counters().keyframes, 1);
            drop(client);
            game.poll(&mut server, now, |_, conn, event| {
                if matches!(event, ServerEvent::Closed(_)) {
                    assert_eq!(host.forget(conn), Some(0));
                }
            });
            assert_eq!(game.role(id), None);
            assert_eq!(host.free_seat(&game), Some(0));
        });
    }

    #[test]
    fn tight_budget_recovery_and_four_spectators_do_not_allocate_on_sim_thread() {
        let mut server = MemServer::for_attached_sessions();
        let (conn, mut client) = server.connect_with(240, |packet| {
            if packet.direction == Direction::ToServer
                && packet.channel.is_none()
                && (Duration::from_secs(1)..Duration::from_millis(2300)).contains(&packet.now)
            {
                MemAction::Drop
            } else {
                MemAction::DeliverAfter(Duration::ZERO)
            }
        });
        let mut authority = authority(1, false, true);
        let mut session = session();
        authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
        authority.reserve_spectators(4);
        let source = authority.add_spectator_source(SpectatorFixture, SpectatorSource::Live);
        let mut spectators = std::array::from_fn::<_, 4, _>(|slot| {
            let (conn, link) = server.connect();
            authority
                .attach_spectator(conn, slot, spectator_config(source), Duration::ZERO)
                .unwrap();
            (link, spectator_session())
        });
        let mut allocations = 0;
        for step in 0..10_000 {
            let now = time(step);
            server.advance_to(now);
            let (advanced, ops) = measure(|| {
                authority.poll(&mut server, now, |_, _, _| {});
                authority.advance(&mut server, now)
            });
            allocations += ops.allocations;
            assert_eq!(advanced, 1);
            session.frame(&mut client, now, neutral_sample, |_| {});
            for (link, spectator) in &mut spectators {
                spectator.frame(link, now, neutral_sample, |_| {});
            }
        }
        let counters = authority.connection_counters(0).unwrap();
        assert!(counters.deferred > 0);
        assert!(counters.keyframes > 1);
        assert!(counters.event_overflow > 0);
        for (slot, (_, spectator)) in spectators.iter().enumerate() {
            assert_eq!(spectator.snapshots().newest().unwrap().tick, 10_000);
            assert_eq!(authority.spectator_counters(slot).unwrap().snapshots, 2499);
        }
        assert_eq!(allocations, 0);
    }
}

#[test]
fn presentation_copy_bytes_grow_with_reserved_snapshot_slots() {
    let small = ClientSession::<World, Fixture, 1, 1>::new(CONFIG, None, Bounds::default());
    let large = ClientSession::<World, Fixture, 32, 4>::new(CONFIG, None, Bounds::default());
    assert!(small.presentation_copy_bytes() > 0);
    assert!(large.presentation_copy_bytes() > small.presentation_copy_bytes());
}

#[test]
fn config_constructors_fill_the_documented_defaults() {
    let session = SessionConfig::new(Protocol::new(3, 9), CONFIG.wire);
    assert_eq!(
        (session.protocol.version, session.protocol.generation),
        (3, 9)
    );
    let source =
        authority(1, false, false).add_spectator_source(SpectatorFixture, SpectatorSource::Live);
    let spectator = SpectatorConfig::new(session, source, [1, 2]);
    assert_eq!(spectator.snapshot_interval_ticks.get(), 4);
    assert_eq!(
        spectator
            .with_snapshot_interval_ticks(NonZeroU8::new(2).unwrap())
            .snapshot_interval_ticks
            .get(),
        2
    );
    let flags = crate::header::SnapshotFlags::new().with_finished(true);
    assert!(flags.finished && !flags.waiting && !flags.bot);
    assert_eq!(
        crate::header::SnapshotFlags::new(),
        crate::header::SnapshotFlags::default()
    );
    let policy = crate::transport::ControlPolicy::new(1, 2).with_additional_first_kinds(&[7]);
    assert_eq!(
        (
            policy.join_kind,
            policy.chat_kind,
            policy.additional_first_kinds
        ),
        (1, 2, &[7][..])
    );
    assert!(policy.chat_refused.is_none());
}

#[test]
fn link_health_follows_a_stalled_link_to_lost_and_back() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut client) = server.connect();
    client.set_rtt(Duration::from_millis(1));
    let mut authority = authority(2, false, false);
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut session = session();
    assert_eq!(
        session.link(),
        LinkHealth {
            state: LinkState::Joining,
            since_snapshot: None,
            since_heard: None,
        }
    );

    const LIVE: u64 = 30;
    for step in 0..LIVE {
        pump(&mut authority, &mut server, &mut client, &mut session, step);
        // The first keyframe goes out with the second step.
        let expected = if step == 0 {
            LinkState::Joining
        } else {
            LinkState::Live
        };
        assert_eq!(session.link().state, expected, "step {step}");
    }
    // A snapshot every second tick: the newest arrived in one of the last two frames.
    let last = time(LIVE - 1);
    assert!(session.link().since_snapshot.unwrap() <= time(1));

    // The server stops. Frames go on at the same presentation times.
    let frame = |session: &mut Session, client: &mut MemTransport, server: &mut MemServer, at| {
        server.advance_to(at);
        session.frame(client, at, neutral_sample, |_| {});
        session.link()
    };
    let quiet = Duration::from_millis(400);
    assert_eq!(
        frame(&mut session, &mut client, &mut server, last + quiet).state,
        LinkState::Live
    );
    let silent = frame(
        &mut session,
        &mut client,
        &mut server,
        last + LINK_STALLED + time(1),
    );
    assert_eq!(silent.state, LinkState::Silent);
    assert!(silent.since_heard.unwrap() >= LINK_STALLED);

    // A datagram the session cannot use (another match generation) shows the
    // server is there without moving the newest snapshot.
    let heard = last + LINK_STALLED + time(2);
    server.advance_to(heard);
    server
        .send_datagram(conn, &[CONFIG.protocol.version, 0, 9, 0])
        .unwrap();
    let recovering = frame(&mut session, &mut client, &mut server, heard);
    assert_eq!(recovering.state, LinkState::Recovering);
    assert_eq!(recovering.since_heard, Some(Duration::ZERO));
    assert_eq!(
        recovering.since_snapshot,
        silent.since_snapshot.map(|quiet| quiet + time(1))
    );

    // One frame short of the limit it is not lost; at the limit it is.
    let almost = frame(
        &mut session,
        &mut client,
        &mut server,
        last + LINK_LOST - time(2),
    );
    assert_eq!(almost.state, LinkState::Silent);
    let lost = frame(
        &mut session,
        &mut client,
        &mut server,
        last + LINK_LOST + time(1),
    );
    assert_eq!(lost.state, LinkState::Lost);
    assert!(lost.since_snapshot.unwrap() >= LINK_LOST);

    // The server resumes: its acknowledgements are stale, so it sends a keyframe.
    let resume = last + LINK_LOST + time(2);
    let mut live_after = None;
    for step in 0..120 {
        let now = resume + time(step);
        server.advance_to(now);
        authority.poll(&mut server, now, |_, _, _| {});
        authority.advance(&mut server, now);
        session.frame(&mut client, now, neutral_sample, |_| {});
        if session.link().state == LinkState::Live {
            live_after = Some(step);
            break;
        }
    }
    assert!(live_after.is_some(), "the link never recovered");

    let end = resume + time(121);
    server.close(conn, 4, "replaced");
    server.advance_to(end);
    session.frame(&mut client, end, neutral_sample, |_| {});
    assert_eq!(session.link().state, LinkState::Closed);
    session.rejoin();
    assert_eq!(session.link().state, LinkState::Joining);
}

#[test]
fn a_seat_without_input_and_a_seat_without_a_connection_ask_different_hooks() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, _client) = server.connect();
    let mut authority = authority_with_seats(2, false, false, 2);
    authority.replicator().unsupplied = (3, 9);
    let (writer, mut journal) = writer_queue(8);
    authority.set_writer(writer);
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    for step in 0..2 {
        assert_eq!(authority.advance(&mut server, time(step)), 1);
    }
    // Seat 0 is connected and has sent nothing; seat 1 has no connection.
    let stepped: Vec<_> = std::iter::from_fn(|| journal.pop().ok())
        .map(|sample| (sample.inputs[0].0, sample.inputs[1].0))
        .collect();
    assert_eq!(stepped, [(3, 9), (3, 9)]);

    authority.detach(conn);
    assert_eq!(authority.advance(&mut server, time(2)), 1);
    let sample = journal.pop().unwrap();
    assert_eq!((sample.inputs[0].0, sample.inputs[1].0), (9, 9));
}

#[test]
fn prediction_and_replay_match_the_authority_at_the_stall_limit() {
    use amper_core::{
        predictor::MAX_PENDING,
        replay::{Header, Player, Recorder, Replay},
    };
    const LAST_SEEN: Tick = 100;
    const END: Tick = LAST_SEEN + MAX_PENDING;
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect_with(MAX_DATAGRAM, |packet| {
        if packet.direction == Direction::ToClient && packet.now >= time(u64::from(LAST_SEEN)) {
            if packet.channel.is_none() {
                return MemAction::Drop;
            }
            if packet.channel == Some(Channel::Keyframe) {
                return MemAction::DeliverAfter(Duration::from_secs(2));
            }
        }
        MemAction::DeliverAfter(Duration::ZERO)
    });
    let mut authority = authority(2, false, false);
    authority.replicator().end = Some(END);
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let (writer, mut steps) = rtrb::RingBuffer::new(END as usize);
    authority.set_replay_writer(writer, 1);
    let mut session = session();
    let mut wins = 0;
    for step in 0..u64::from(END) + 8 {
        pump(&mut authority, &mut server, &mut link, &mut session, step);
        wins += session
            .events()
            .iter()
            .filter(|due| due.event == END)
            .count();
    }
    assert_eq!(
        wins, 1,
        "the final event survives loss of the last datagram"
    );
    let predictor = session.predictor().unwrap();
    assert_eq!(predictor.authoritative_tick(), Some(LAST_SEEN));
    assert_eq!(
        (*predictor.previous(), *predictor.current()),
        (END - 1, END)
    );
    assert!(session.clock().input() > f64::from(END));
    assert_eq!(authority.world().tick(), END);
    assert_eq!(predictor.world().hash(), authority.world().hash());

    let mut recorder = Recorder::new(Header::new(0, 0, 1, Vec::new()), 1);
    for _ in 0..END {
        steps.pop().unwrap().record(&mut recorder).unwrap();
    }
    let replay = Replay::from_bytes(&recorder.finish(authority.world().hash()).to_bytes()).unwrap();
    let mut player = Player::<World>::new(&replay, &()).unwrap();
    assert_eq!(player.play_to_end(), Ok(END));
    assert_eq!(player.world().hash(), predictor.world().hash());
}

#[test]
fn a_replay_writer_records_the_stepped_inputs_for_unpaced_playback() {
    use amper_core::replay::{Header, Player, Recorder, Replay, ReplayError};
    let mut server = MemServer::for_attached_sessions();
    let (conn, _client) = server.connect();
    let mut authority = authority_with_seats(2, false, false, 2);
    authority.replicator().unsupplied = (3, 9);
    let (writer, mut steps) = rtrb::RingBuffer::new(64);
    authority.set_replay_writer(writer, 2);
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    for step in 0..3 {
        assert_eq!(authority.advance(&mut server, time(step)), 1);
    }
    authority.detach(conn);
    for step in 3..5 {
        assert_eq!(authority.advance(&mut server, time(step)), 1);
    }
    let mut recorder = Recorder::new(Header::new(0, 0, 2, Vec::new()), 2);
    let mut skipped = None;
    while let Ok(step) = steps.pop() {
        if step.tick == 1 {
            skipped = Some(step.clone());
        }
        step.record(&mut recorder).unwrap();
    }
    // A step out of order is refused rather than recorded at the wrong tick.
    assert_eq!(
        skipped.unwrap().record(&mut recorder),
        Err(ReplayError::Gap {
            expected: 5,
            found: 1
        })
    );
    let replay = Replay::from_bytes(&recorder.finish(authority.world().hash()).to_bytes()).unwrap();
    assert_eq!(replay.ticks, 5);
    assert_eq!(replay.hashes, [(2, 2), (4, 4)]);
    let mut player = Player::<World>::new(&replay, &()).unwrap();
    player.seek(3).unwrap();
    assert_eq!(player.inputs(), [(3, None), (9, None)]);
    assert_eq!(player.play_to_end().unwrap(), 5);
    assert_eq!(player.inputs(), [(9, None), (9, None)]);
}

#[test]
fn pulses_before_the_first_sample_are_marked_unsampled_and_counted() {
    let mut server = MemServer::for_attached_sessions();
    let sent: Rc<RefCell<Vec<Vec<u8>>>> = Rc::default();
    let log = sent.clone();
    let (conn, mut client) = server.connect_with(MAX_DATAGRAM, move |packet| {
        if packet.direction == Direction::ToServer && packet.channel.is_none() {
            log.borrow_mut().push(packet.payload.to_vec());
        }
        MemAction::DeliverAfter(Duration::ZERO)
    });
    let mut authority = authority(1, false, false);
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut session = session();
    let mut first_sample = None;
    // Without a transport round trip the session waits for an echo before it
    // predicts, so its first datagrams are acknowledgement pulses.
    for step in 0..40 {
        let now = time(step);
        server.advance_to(now);
        authority.poll(&mut server, now, |_, _, _| {});
        assert_eq!(authority.advance(&mut server, now), 1);
        let before = sent.borrow().len();
        session.frame(
            &mut client,
            now,
            |tick| {
                first_sample.get_or_insert((before, tick));
                held_sample(tick)
            },
            |_| {},
        );
    }
    let (first_sampled_packet, _) = first_sample.expect("the session never sampled");
    assert!(
        first_sampled_packet > 0,
        "no pulse preceded the first sample"
    );
    let sent = sent.borrow();
    for (index, bytes) in sent.iter().enumerate() {
        let packet = InputPacket::<u8, bool, u8>::read(bytes, CONFIG.protocol, &CONFIG.wire)
            .expect("the session sent a valid input datagram");
        if index < first_sampled_packet {
            assert!(!packet.header.sampled, "datagram {index}");
            assert_eq!(packet.held.as_slice(), [0]);
        } else {
            assert!(packet.header.sampled, "datagram {index}");
            assert_eq!(packet.held[0], HELD);
        }
    }
    // The last frame's datagram is still in flight.
    server.advance_to(time(40));
    authority.poll(&mut server, time(40), |_, _, _| {});
    assert_eq!(
        authority.connection_counters(0).unwrap().unsampled_inputs,
        first_sampled_packet as u64
    );
}

#[test]
fn join_progress_preserves_a_refusal_and_reports_session_deadlines() {
    use crate::client::{Failure, JoinAssets, JoinProgress, JoinTask};
    let mut server = MemServer::for_attached_sessions();
    let (conn, client) = server.connect();
    let mut join = Join::new(Box::new(client), HANDSHAKE);
    assert_eq!(
        join.poll_progress(Duration::MAX),
        JoinProgress::Connecting(JoinTask::Welcome)
    );
    server.close(conn, close_code::INCOMPATIBLE, "version");
    server.advance_to(time(1));
    assert_eq!(
        join.poll_progress(Duration::MAX),
        JoinProgress::Error(Failure::Closed(Close::from_code(close_code::INCOMPATIBLE)))
    );
    let session = session();
    assert_eq!(
        session.join_progress(false, JoinAssets::Ready, false, Duration::ZERO),
        JoinProgress::Error(Failure::Timeout)
    );
    assert_eq!(session.link().state, LinkState::Joining);
}

/// The control kinds these tests use: a version byte, then Join, Welcome and Ready.
const HANDSHAKE: JoinProtocol = JoinProtocol::new(1, 1, 2, 3);

#[test]
fn the_join_helper_sends_join_and_keeps_what_arrived_before_the_session() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, client) = server.connect();
    // A game's join body follows the version and kind bytes of `Join`.
    let mut join = Join::new(Box::new(client), HANDSHAKE).with_body(&[0xAB]);

    // Join goes out on the first poll after the connection opens.
    assert_eq!(join.poll().unwrap(), JoinState::Waiting);
    server.advance_to(time(1));
    let mut saw_join = false;
    server.poll(&mut |id, event| {
        if id == conn {
            saw_join |=
                event == crate::transport::ServerEvent::Frame(Channel::Control, &[1, 1, 0xAB]);
        }
    });
    assert!(saw_join, "the client sent no Join");

    // The Welcome and a frame the game will want arrive together. The helper
    // returns the seat and keeps the other frame for the session.
    server
        .send_frame(conn, Channel::Control, &[1, 2, 0])
        .unwrap();
    server
        .send_frame(conn, Channel::Control, &[1, 9, 42])
        .unwrap();
    server.advance_to(time(2));
    assert_eq!(join.poll().unwrap(), JoinState::Seat(0));
    // The seat is parsed out, and the whole welcome is kept for a game whose
    // welcome carries more.
    assert_eq!(join.seat(), Some(0));
    assert_eq!(join.welcome(), Some(&[1, 2, 0][..]));

    let mut transport = join.ready().expect("the server offered a seat");
    server.advance_to(time(3));
    let mut saw_ready = false;
    server.poll(&mut |id, event| {
        if id == conn {
            saw_ready |= event == crate::transport::ServerEvent::Frame(Channel::Control, &[1, 3]);
        }
    });
    assert!(saw_ready, "the client sent no Ready");

    // The first frame of the session sees the frame the handshake read.
    let mut session: ClientSession<World, Fixture> =
        ClientSession::new(CONFIG, None, Bounds::default());
    let mut early = Vec::new();
    session.frame(transport.as_mut(), time(4), neutral_sample, |frame| {
        early.push(frame.to_vec());
    });
    assert_eq!(early, [vec![1, 9, 42]]);
}

#[test]
fn a_connection_that_joins_again_after_ready_gets_no_second_seat() {
    let mut authority = authority_with_seats(2, false, false, 3);
    let mut host = SeatHost::new(HANDSHAKE, 3);
    assert_eq!(host.join(&authority, ConnId(1)), Some(0));
    assert_eq!(host.ready(ConnId(1)), Some(0));
    for _ in 0..3 {
        assert_eq!(host.join(&authority, ConnId(1)), Some(0));
        assert_eq!(host.admit(&authority, ConnId(1), 2), Some(0));
        // It has readied already, so there is nothing to attach again.
        assert_eq!(host.ready(ConnId(1)), None);
    }
    authority
        .attach(ConnId(1), 0, CONFIG, Duration::ZERO)
        .unwrap();
    assert_eq!(host.join(&authority, ConnId(1)), Some(0));
    assert_eq!(host.free_seat(&authority), Some(1));
    assert_eq!(host.forget(ConnId(1)), Some(0));
}

#[test]
fn the_seat_host_holds_a_seat_from_join_to_ready_and_refuses_when_full() {
    let mut authority = authority_with_seats(2, false, false, 2);
    let mut host = SeatHost::new(HANDSHAKE, 2);
    assert!(host.is_join(&[1, 1]) && !host.is_join(&[1, 3]));
    assert!(host.is_ready(&[1, 3]) && !host.is_ready(&[1, 1]));
    assert_eq!(authority.free_seat(), Some(0));

    // A seat is held from Join to Ready even though the match has not
    // attached it, so the next join takes the other one.
    assert_eq!(host.join(&authority, ConnId(1)), Some(0));
    assert_eq!(host.free_seat(&authority), Some(1));
    assert_eq!(host.join(&authority, ConnId(2)), Some(1));
    assert_eq!(host.join(&authority, ConnId(3)), None);
    assert_eq!(host.offered(ConnId(3)), None);
    assert_eq!(host.admit(&authority, ConnId(4), 0), None, "seat 0 is held");

    // Ready releases the hold; attaching the seat to the match frees it from both.
    assert_eq!(host.ready(ConnId(1)), Some(0));
    assert_eq!(host.offered(ConnId(1)), None);
    authority
        .attach(ConnId(1), 0, CONFIG, Duration::ZERO)
        .unwrap();
    assert_eq!(authority.free_seat(), Some(1));
    assert_eq!(host.free_seat(&authority), None, "seat 1 is still held");

    // A host picks a seat itself for a rejoin, and a repeat keeps it.
    assert_eq!(host.forget(ConnId(2)), Some(1));
    assert_eq!(
        host.admit(&authority, ConnId(5), 0),
        None,
        "seat 0 is attached"
    );
    assert_eq!(host.admit(&authority, ConnId(5), 1), Some(1));
    assert_eq!(host.admit(&authority, ConnId(5), 1), Some(1));
    assert_eq!(host.forget(ConnId(5)), Some(1));
    // A readied connection's seat is still known, so its close can name it.
    assert_eq!(host.seat(ConnId(1)), Some(0));
    assert_eq!(host.forget(ConnId(1)), Some(0));
    assert_eq!(host.seat(ConnId(1)), None);
    assert_eq!(host.free_seat(&authority), Some(1));

    // The queued replies: a Welcome to the offered connection and a close to
    // the one the full match refused.
    let mut server = MemServer::for_attached_sessions();
    let (accepted, mut accepted_client) = server.connect();
    let (refused, mut refused_client) = server.connect();
    let mut one = authority_with_seats(2, false, false, 1);
    let mut host = SeatHost::new(HANDSHAKE, 1);
    assert_eq!(host.join(&one, accepted), Some(0));
    assert_eq!(host.ready(accepted), Some(0));
    one.attach(accepted, 0, CONFIG, Duration::ZERO).unwrap();
    assert_eq!(host.join(&one, refused), None);
    assert!(host.flush(&mut server).is_empty());
    server.advance_to(time(1));
    let mut welcome = None;
    accepted_client.poll(&mut |received| {
        if let Received::Frame(channel, bytes) = received {
            welcome = Some((channel, bytes.to_vec()));
        }
    });
    assert_eq!(welcome, Some((Channel::Control, vec![1, 2, 0])));
    let mut refused_close = None;
    refused_client.poll(&mut |received| {
        if let Received::Closed(close) = received {
            refused_close = Some(close);
        }
    });
    assert_eq!(refused_close, Some(Close::from_code(close_code::REFUSED)));
}

#[cfg(all(
    feature = "server",
    feature = "client-native",
    not(target_arch = "wasm32")
))]
mod join_loopback {
    use super::*;
    use crate::transport::{
        CertificateConfig, ConnectConfig, ControlPolicy, QuicServer, ServerConfig,
    };
    use std::{
        net::{Ipv4Addr, SocketAddr},
        time::Instant,
    };

    /// A bound no healthy loopback exchange reaches.
    const WAIT: Duration = Duration::from_secs(60);

    #[test]
    #[allow(clippy::disallowed_methods)] // A loopback test's deadline, not rules.
    fn two_clients_get_different_seats_and_each_session_starts_from_the_keyframe() {
        run(false);
    }

    #[test]
    fn timed_two_client_start() {
        run(true);
    }

    #[allow(clippy::disallowed_methods)]
    fn run(timed: bool) {
        use crate::client::JoinTiming;
        let compat = crate::status::Compat {
            protocol: 1,
            fingerprint: [1; 32],
        };
        let policy = ControlPolicy::without_chat(HANDSHAKE.join);
        let mut transport = QuicServer::bind(ServerConfig::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            CertificateConfig::dev(),
            if timed {
                policy.with_compat(compat)
            } else {
                policy
            },
        ))
        .expect("a dev QUIC server binds");
        let mut authority: Authority = ServerMatch::created(
            World::default(),
            Fixture {
                end: None,
                interval: if timed { 4 } else { 2 },
                disorder: false,
                crowd: false,
                unsupplied: (0, 0),
                flags: no_flags,
                relief: None,
                flood: None,
            },
            CONFIG.protocol.generation,
            2,
        );
        if !timed {
            authority.start(Duration::ZERO);
        }
        let mut host = SeatHost::new(HANDSHAKE, 2);
        let mut dial = ConnectConfig::new(transport.local_addr().to_string());
        dial.cert_hash = transport.cert_hash();
        assert!(dial.cert_hash.is_some(), "a dev server publishes a pin");

        let mut timers = Vec::new();
        let mut pending: Vec<_> = (0..2)
            .map(|_| {
                let timer = timed.then(JoinTiming::start);
                let mut join = Join::connect(&dial, HANDSHAKE);
                if let Some(t) = &timer {
                    timers.push(t.clone());
                    join = join.with_compat(compat).with_timing(t.clone());
                }
                (join, timer)
            })
            .collect();
        let mut sessions: Vec<(Seat, Session, Box<dyn Transport>)> = Vec::new();
        // wall-clock: epoch for the match clock over a real loopback transport, and a hang guard
        let start = Instant::now();
        loop {
            assert!(
                start.elapsed() < WAIT,
                "the loopback handshake did not finish"
            );
            let now = start.elapsed();
            authority.poll(&mut transport, now, |authority, conn, event| match event {
                crate::transport::ServerEvent::Frame(Channel::Control, frame)
                    if host.is_join(frame) =>
                {
                    host.join(authority, conn);
                }
                crate::transport::ServerEvent::Frame(Channel::Control, frame)
                    if host.is_ready(frame) =>
                {
                    if let Some(seat) = host.ready(conn) {
                        let previous = authority
                            .attach(conn, seat, CONFIG, now)
                            .expect("the host offered a free seat");
                        host.replaced(previous);
                    }
                }
                crate::transport::ServerEvent::Closed(_) => {
                    host.forget(conn);
                }
                _ => {}
            });
            let failed = host.flush(&mut transport);
            assert!(failed.is_empty(), "a handshake reply failed: {failed:?}");
            if timed && !authority.started() && (0..2).all(|s| authority.seat_link(s).is_some()) {
                authority.start(now);
                for t in &timers {
                    t.match_started();
                }
            }
            authority.advance(&mut transport, now);

            let mut waiting = Vec::new();
            for (mut join, timer) in pending.drain(..) {
                match join.poll().expect("the join handshake") {
                    JoinState::Seat(seat) => {
                        let mut session: Session = ClientSession::new(
                            CONFIG,
                            Some((World::default(), seat, 2)),
                            Bounds::default(),
                        );
                        if let Some(t) = timer {
                            session.track_join(t);
                        }
                        let transport = join.ready().expect("the server offered a seat");
                        sessions.push((seat, session, transport));
                    }
                    JoinState::Closed(close) => panic!("a join closed: {close:?}"),
                    JoinState::Connecting | JoinState::Waiting => waiting.push((join, timer)),
                }
            }
            pending = waiting;
            for (_, session, transport) in &mut sessions {
                session.frame(transport.as_mut(), now, neutral_sample, |_| {});
            }
            if pending.is_empty()
                && sessions
                    .iter()
                    .all(|(_, session, _)| session.counters().keyframes > 0)
            {
                break;
            }
            // wall-clock: poll backoff
            std::thread::sleep(Duration::from_millis(1));
        }

        for t in timers {
            let report = t.report();
            assert!(report.transport_open <= report.handshake_sent);
            assert!(report.compatible.is_some());
            assert_eq!(report.compatible, report.room_joined);
            assert!(report.match_start.is_some());
            assert!(report.first_snapshot.is_some());
            assert!(report.first_frame.is_none());
            eprintln!("headless {report:?}");
        }
        let mut seats: Vec<Seat> = sessions.iter().map(|&(seat, ..)| seat).collect();
        seats.sort_unstable();
        assert_eq!(seats, [0, 1], "the server assigned both seats");
        for (seat, session, _) in &sessions {
            assert!(
                session.counters().keyframes > 0,
                "seat {seat} never saw a keyframe"
            );
            assert!(
                session
                    .predictor()
                    .is_some_and(|predictor| predictor.authoritative_tick().is_some()),
                "seat {seat} never anchored to the server's tick"
            );
        }
    }
}

#[test]
fn first_step_keyframe_is_opt_in_and_resets_on_replacement() {
    for fast in [false, true] {
        let mut server = MemServer::for_attached_sessions();
        let mut game = authority(4, false, false);
        if fast {
            game.set_first_step_keyframe(true);
        }
        let (conn, _client) = server.connect();
        game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
        for step in 1..=4 {
            game.advance(&mut server, game.next_deadline());
            assert_eq!(
                game.connection_counters(0).unwrap().keyframes,
                u64::from(fast || step == 4)
            );
        }
        let (next, _replacement) = server.connect();
        game.attach(next, 0, CONFIG, game.next_deadline()).unwrap();
        game.advance(&mut server, game.next_deadline());
        assert_eq!(
            game.connection_counters(0).unwrap().keyframes,
            u64::from(fast)
        );
    }
}

#[test]
fn late_fast_join_leaves_existing_seat_and_spectator_on_cadence() {
    let mut game = authority_with_seats(4, false, false, 2);
    game.set_first_step_keyframe(true);
    game.reserve_spectators(1);
    let source = game.add_spectator_source(SpectatorFixture, SpectatorSource::Live);
    let mut server = MemServer::for_attached_sessions();
    let (first, _first_link) = server.connect();
    game.attach(first, 0, CONFIG, Duration::ZERO).unwrap();
    for _ in 0..8 {
        game.advance(&mut server, game.next_deadline());
    }
    let now = game.next_deadline();
    let (late, _late_link) = server.connect();
    let (viewer, _viewer_link) = server.connect();
    game.attach(late, 1, CONFIG, now).unwrap();
    game.attach_spectator(viewer, 0, spectator_config(source), now)
        .unwrap();
    game.advance(&mut server, now);
    assert_eq!(game.connection_counters(0).unwrap().keyframes, 1);
    assert_eq!(game.connection_counters(1).unwrap().keyframes, 1);
    assert_eq!(game.spectator_counters(0).unwrap().keyframes, 0);
    for _ in 0..3 {
        game.advance(&mut server, game.next_deadline());
    }
    assert_eq!(game.spectator_counters(0).unwrap().keyframes, 1);
}

#[test]
fn replication_crosses_24_bits_and_resumes_from_a_restored_world() {
    let mut world = World((1 << 24) - 8);
    for _ in 0..2 {
        let mut server = MemServer::for_attached_sessions();
        let start = world.tick();
        let mut authority = Authority::new(
            world,
            Fixture {
                end: None,
                interval: 1,
                disorder: false,
                crowd: false,
                unsupplied: (0, 0),
                flags: no_flags,
                relief: None,
                flood: None,
            },
            CONFIG.protocol.generation,
            1,
            Duration::ZERO,
        );
        // Lose acknowledgements long enough to force a replacement baseline.
        let (conn, mut client) = server.connect_with(MAX_DATAGRAM, |packet| {
            if packet.direction == Direction::ToServer
                && packet.channel.is_none()
                && (time(16)..time(68)).contains(&packet.now)
            {
                MemAction::Drop
            } else {
                MemAction::DeliverAfter(Duration::ZERO)
            }
        });
        let mut player = session();
        authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
        authority.reserve_spectators(1);
        let source = authority.add_spectator_source(SpectatorFixture, SpectatorSource::Live);
        let (conn, mut link) = server.connect();
        authority
            .attach_spectator(conn, 0, spectator_config(source), Duration::ZERO)
            .unwrap();
        let mut spectator = spectator_session();
        let mut sent = false;
        for step in 0..96 {
            let now = time(step);
            server.advance_to(now);
            authority.poll(&mut server, now, |_, _, _| {});
            authority.advance(&mut server, now);
            player.frame(
                &mut client,
                now,
                |tick| {
                    let request = if step >= 72 && !sent {
                        sent = true;
                        Some(42)
                    } else {
                        None
                    };
                    Sample {
                        request,
                        ..neutral_sample(tick)
                    }
                },
                |_| {},
            );
            if step == 12 {
                assert_eq!(player.snapshots().newest().unwrap().tick, start + 13);
                assert_eq!(authority.connection_counters(0).unwrap().event_overflow, 0);
                assert_eq!(authority.spectator_counters(0).unwrap().event_overflow, 0);
            }
            spectator.frame(&mut link, now, neutral_sample, |_| {});
        }
        for peer in [&player, &spectator] {
            assert_eq!(peer.snapshots().newest().unwrap().tick, start + 96);
        }
        assert_eq!(player.snapshots().newest().unwrap().view.fixed.1, Some(0));
        assert!(authority.connection_counters(0).unwrap().keyframes > 1);
        world = World(authority.world().tick());
    }
}

#[test]
fn keyed_events_confirm_predictions_on_arrival() {
    KEYS.set([tick_key, tick_key]);
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect();
    link.set_rtt(Duration::from_millis(1));
    let mut authority = authority(2, false, false);
    authority.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut session = session();
    let mut predicted = std::collections::BTreeSet::new();
    let (mut confirmed, mut receipts) = (0, 0);
    for step in 0..40 {
        pump(&mut authority, &mut server, &mut link, &mut session, step);
        predicted.extend(session.predicted_events().iter().map(|due| due.event));
        for due in session.events() {
            match (due.source, tick_key(due.event)) {
                (EventSource::Confirmed, Some(_)) => {
                    assert!(predicted.contains(&due.event));
                    // Delivered on arrival, ahead of the render clock.
                    assert!(f64::from(due.tick) > session.clock().render());
                    confirmed += 1;
                }
                // The ticks before prediction started, and unkeyed receipts.
                (EventSource::Receipt, key) => {
                    assert!(key.is_none() || !predicted.contains(&due.event));
                    receipts += 1;
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(session.mispredicted().is_empty());
    }
    assert!(confirmed > 25, "{confirmed} confirmed");
    assert!(receipts > 0);
    assert_eq!(session.counters().predictions_confirmed, confirmed);
    assert_eq!(session.counters().predictions_mispredicted, 0);
}

#[test]
fn unconfirmed_predictions_are_reported_once_after_the_timeout_and_forgotten_on_rejoin() {
    const TIMEOUT: Tick = 10;
    // Predictions are keyed but the server's copies are not, so none confirm.
    KEYS.set([tick_key, no_key]);
    let config = CONFIG.with_prediction_timeout(TIMEOUT);
    let mut server = MemServer::for_attached_sessions();
    let (old, mut first) = server.connect();
    first.set_rtt(Duration::from_millis(1));
    let mut authority = authority(1, false, false);
    authority.attach(old, 0, config, Duration::ZERO).unwrap();
    let mut session = Session::new(config, Some((World::default(), 0, 1)), Bounds::default());
    let mut predicted = std::collections::BTreeSet::new();
    let mut reported = std::collections::BTreeSet::new();
    let mut previous_newest = 0;
    for step in 0..40 {
        pump(&mut authority, &mut server, &mut first, &mut session, step);
        predicted.extend(
            session
                .predicted_events()
                .iter()
                .filter(|due| tick_key(due.event).is_some())
                .map(|due| due.tick),
        );
        let newest = session.snapshots().newest().unwrap().tick;
        for missed in session.mispredicted() {
            assert_eq!(missed.key, u64::from(missed.tick));
            assert!(newest - missed.tick >= TIMEOUT);
            assert!(previous_newest < missed.tick + TIMEOUT, "reported late");
            assert!(reported.insert(missed.tick), "reported twice");
        }
        previous_newest = newest;
    }
    let due: std::collections::BTreeSet<_> = predicted
        .iter()
        .copied()
        .filter(|&tick| tick + TIMEOUT <= previous_newest)
        .collect();
    assert!(due.len() > 15);
    assert_eq!(reported, due);
    assert_eq!(
        session.counters().predictions_mispredicted,
        reported.len() as u64
    );

    // The match runs on while the seat is away, so every prediction still
    // pending is far past its timeout when the replacement keyframe arrives.
    server.close(old, 4, "replaced");
    session.frame(&mut first, time(40), neutral_sample, |_| {});
    for step in 40..100 {
        server.advance_to(time(step));
        authority.poll(&mut server, time(step), |_, _, _| {});
        authority.advance(&mut server, time(step));
    }
    let (replacement, mut second) = server.connect();
    second.set_rtt(Duration::from_millis(1));
    authority.attach(replacement, 0, config, time(100)).unwrap();
    session.rejoin();
    pump(&mut authority, &mut server, &mut second, &mut session, 100);
    assert!(session.snapshots().newest().unwrap().tick > 100);
    assert!(session.mispredicted().is_empty());
    let before = session.counters().predictions_mispredicted;
    for step in 101..130 {
        pump(&mut authority, &mut server, &mut second, &mut session, step);
        assert!(
            session
                .mispredicted()
                .iter()
                .all(|missed| missed.tick > 100)
        );
    }
    assert!(session.counters().predictions_mispredicted > before);
}
