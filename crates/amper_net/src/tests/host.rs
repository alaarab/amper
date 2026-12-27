//! What a host can see of a step and hand to one: engine closes, per-seat
//! input state, a start it chooses, host commands, the journal record, the
//! replica's view of that record and the tail after the match ends.

use super::*;
use crate::{
    server::{Closed, Detach, Dropped, Role, SeatLink, ServerLoop, Timeouts},
    transport::{ServerEvent, close_code},
};
use arrayvec::ArrayVec;
use std::sync::{Arc, Mutex};

type Commands = ArrayVec<u8, 4>;

/// A world that takes host commands and keeps what its last step applied.
#[derive(Clone, Default)]
struct Ledger {
    tick: Tick,
    sum: u64,
    queued: Commands,
    applied: Commands,
    ends_at: Option<Tick>,
}

impl Rules for Ledger {
    type Config = ();
    type Input = u8;
    type Event = u32;

    fn new(_: &(), _: u64) -> Self {
        Self::default()
    }

    fn step(&mut self, inputs: &[u8], events: &mut Vec<u32>) {
        self.applied = std::mem::take(&mut self.queued);
        for &value in inputs.iter().chain(&self.applied) {
            self.sum = self.sum.wrapping_mul(31).wrapping_add(u64::from(value) + 1);
        }
        self.tick += 1;
        events.push(self.tick);
    }

    fn tick(&self) -> Tick {
        self.tick
    }

    fn hash(&self) -> u64 {
        self.sum
    }
}

#[derive(Debug, PartialEq)]
enum Hook {
    Attached(Seat),
    Detached(Seat, Detach),
}

#[derive(Default)]
struct Desk {
    hooks: Vec<Hook>,
    /// Steps in which seats were served.
    served: u32,
}

impl Replicate<Ledger> for Desk {
    type Fixed = (Option<u32>, Option<u16>);
    type Unit = Actor;
    type Effect = Actor;
    type Event = u32;
    type Input = u8;
    type Press = bool;
    type Request = u8;

    fn snapshot_interval_ticks(&self, _: &Ledger, _: Seat) -> u8 {
        1
    }

    fn fill(&mut self, world: &Ledger, _: Recipient, out: &mut Source<Ledger, Self>) {
        out.fixed = (Some(world.tick), None);
        out.units.push((1, world.tick as i32));
    }

    fn events(&mut self, _: &Ledger, _: Seat, _: &[u32], _: &mut dyn FnMut(ReplicatedEvent<u32>)) {
        self.served += 1;
    }

    fn neutral(_: u8) -> u8 {
        0
    }

    fn input(held: u8, _: Option<SequencedInput<bool>>, _: &[SequencedInput<u8>]) -> u8 {
        held
    }

    fn is_neutral(held: u8) -> bool {
        held == 0
    }

    fn attached(&mut self, _: &mut Ledger, seat: Seat) {
        self.hooks.push(Hook::Attached(seat));
    }

    /// The seat's number becomes a host command for the next step.
    fn detached(&mut self, world: &mut Ledger, seat: Seat, why: Detach) {
        world.queued.push(seat);
        self.hooks.push(Hook::Detached(seat, why));
    }

    fn ended(&self, world: &Ledger) -> bool {
        world.ends_at == Some(world.tick)
    }
}

struct Gallery;

impl Spectate<Ledger, Desk> for Gallery {
    fn fill(&mut self, world: &Ledger, _: SpectatorRecipient, out: &mut Source<Ledger, Desk>) {
        out.units.push((1, world.tick as i32));
    }
}

type Office = ServerMatch<Ledger, Desk, 32, 4>;

/// What the journal keeps of one step.
#[derive(Debug, PartialEq)]
struct Entry {
    tick: Tick,
    applied: Commands,
    digest: u64,
}

fn journal(office: &mut Office, capacity: usize) -> rtrb::Consumer<Entry> {
    let (writer, reader) = rtrb::RingBuffer::new(capacity);
    office.set_journal(writer, |world: &Ledger, tick, _| Entry {
        tick,
        applied: world.applied.clone(),
        digest: world.hash(),
    });
    reader
}

fn input(seq: u16, tick: Tick, held: u8) -> ArrayVec<u8, MAX_DATAGRAM> {
    let packet = InputPacket::<u8, bool, u8> {
        header: InputHeader {
            seq,
            ack: Ack { seq: 0, bits: 0 },
            tick,
            count: 1,
            stamp: None,
            sampled: true,
        },
        held: [held].into_iter().collect(),
        presses: ArrayVec::new(),
        requests: ArrayVec::new(),
    };
    let mut bytes = [0; MAX_DATAGRAM];
    let len = packet
        .write(&mut bytes, CONFIG.protocol, &CONFIG.wire)
        .unwrap();
    bytes[..len].iter().copied().collect()
}

fn close_seen(client: &mut MemTransport) -> Option<Close> {
    let mut seen = None;
    client.poll(&mut |received| {
        if let Received::Closed(close) = received {
            seen = Some(close);
        }
    });
    seen
}

#[test]
fn the_host_hears_each_engine_close_once_with_its_cause_and_the_game_can_answer_it_in_the_next_step()
 {
    let mut server = MemServer::for_attached_sessions();
    let mut office = Office::new(Ledger::default(), Desk::default(), 0, 2, Duration::ZERO);
    office.reserve_spectators(1);
    let source = office.add_spectator_source(Gallery, SpectatorSource::Live);
    office.set_timeouts(
        Timeouts::default()
            .with_release(Duration::from_millis(500))
            .with_close(Duration::from_secs(1))
            .with_spectator(Duration::from_secs(2)),
    );
    let mut entries = journal(&mut office, 256);
    let (seat, mut seat_link) = server.connect();
    let (watcher, mut watcher_link) = server.connect();
    office.attach(seat, 1, CONFIG, Duration::ZERO).unwrap();
    office
        .attach_spectator(watcher, 0, spectator_config(source), Duration::ZERO)
        .unwrap();

    let mut closed = Vec::new();
    for step in 0..=130 {
        let now = time(step);
        server.advance_to(now);
        office.advance(&mut server, now);
        closed.extend(office.drain_closed().map(|closed| (step, closed)));
    }
    // Neither client ever sent anything: each is closed on the first step at
    // its own limit, and reported once.
    assert_eq!(
        closed,
        [
            (
                60,
                Closed {
                    conn: seat,
                    role: Role::Seat(1),
                    cause: Dropped::InputTimeout
                }
            ),
            (
                120,
                Closed {
                    conn: watcher,
                    role: Role::Spectator(0),
                    cause: Dropped::FeedbackTimeout
                }
            ),
        ]
    );
    assert_eq!(Dropped::InputTimeout.code(), close_code::IDLE);
    assert_eq!(
        close_seen(&mut seat_link),
        Some(Close::from_code(close_code::IDLE))
    );
    assert_eq!(
        close_seen(&mut watcher_link),
        Some(Close::from_code(close_code::IDLE))
    );
    assert_eq!((office.seat_link(1), office.role(seat)), (None, None));
    assert_eq!(
        office.replication().hooks,
        [
            Hook::Attached(1),
            Hook::Detached(1, Detach::Engine(Dropped::InputTimeout))
        ]
    );
    // The command the game queued from `detached` is in the very step that
    // found the seat silent, and in no other.
    let applied: Vec<_> = std::iter::from_fn(|| entries.pop().ok())
        .filter(|entry| !entry.applied.is_empty())
        .map(|entry| (entry.tick, entry.applied))
        .collect();
    assert_eq!(applied, [(60, Commands::from_iter([1]))]);
}

#[test]
fn a_host_detach_and_a_transport_close_reach_the_game_with_their_own_reasons() {
    let mut server = MemServer::for_attached_sessions();
    let mut office = Office::new(Ledger::default(), Desk::default(), 0, 2, Duration::ZERO);
    let (first, _first_link) = server.connect();
    let (second, mut second_link) = server.connect();
    office.attach(first, 0, CONFIG, Duration::ZERO).unwrap();
    office.attach(second, 1, CONFIG, Duration::ZERO).unwrap();
    assert!(office.detach(first));
    second_link.close(close_code::NORMAL, "left");
    server.advance_to(Duration::ZERO);
    office.poll(&mut server, Duration::ZERO, |_, _, _| {});
    assert_eq!(
        office.replication().hooks,
        [
            Hook::Attached(0),
            Hook::Attached(1),
            Hook::Detached(0, Detach::Host),
            Hook::Detached(1, Detach::Transport),
        ]
    );
    // Neither was the engine's doing, so the host is told nothing new.
    assert_eq!(office.drain_closed().count(), 0);
}

#[test]
fn a_seat_link_reports_silence_the_newest_sequence_and_the_last_real_input() {
    let mut server = MemServer::for_attached_sessions();
    let mut office = Office::new(Ledger::default(), Desk::default(), 0, 1, Duration::ZERO);
    let (conn, mut client) = server.connect();
    office.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut seen = Vec::new();
    // (step, sequence, held): neutral, real, neutral, then the real one again, late.
    for (step, seq, held) in [(10, 0, 0), (20, 1, 7), (30, 2, 0), (40, 1, 7)] {
        let now = time(step);
        client
            .send_datagram(&input(seq, step as Tick, held))
            .unwrap();
        server.advance_to(now);
        office.poll(&mut server, now, |_, _, _| {});
        seen.push(office.seat_link(0).unwrap());
    }
    let link = |received, active, sequence| SeatLink {
        conn,
        last_received: time(received),
        last_active: time(active),
        input_sequence: Some(sequence),
    };
    assert_eq!(
        seen,
        [
            link(10, 0, 0),
            link(20, 20, 1),
            link(30, 20, 2),
            link(40, 20, 2)
        ]
    );
    assert_eq!(seen[3].silence(time(46)), time(46) - time(40));
    assert_eq!(seen[3].inactivity(time(46)), time(46) - time(20));
    let counters = office.connection_counters(0).unwrap();
    assert_eq!((counters.inputs_expected, counters.inputs_received), (3, 3));
}

/// Counts what a match reports to its transport.
struct Reports<'a>(&'a mut MemServer, u32);

impl ServerTransport for Reports<'_> {
    fn poll(&mut self, sink: &mut dyn FnMut(ConnId, ServerEvent<'_>)) {
        self.0.poll(sink);
    }
    fn send_datagram(&mut self, conn: ConnId, payload: &[u8]) -> Result<(), SendError> {
        self.0.send_datagram(conn, payload)
    }
    fn send_frame(
        &mut self,
        conn: ConnId,
        channel: Channel,
        payload: &[u8],
    ) -> Result<(), SendError> {
        self.0.send_frame(conn, channel, payload)
    }
    fn close(&mut self, conn: ConnId, code: u16, reason: &str) {
        self.0.close(conn, code, reason);
    }
    fn stats(&self, conn: ConnId) -> TransportStats {
        self.0.stats(conn)
    }
    fn report_malformed_datagram(&mut self, _: ConnId) {
        self.1 += 1;
    }
}

#[test]
fn a_created_match_runs_no_clock_until_the_host_starts_it() {
    const OPENED: Duration = Duration::from_secs(100);
    const START: Duration = Duration::from_secs(110);
    let mut server = MemServer::for_attached_sessions();
    let mut office = Office::created(Ledger::default(), Desk::default(), 0, 1);
    let (conn, mut client) = server.connect();
    office.attach(conn, 0, CONFIG, OPENED).unwrap();
    assert!(!office.started());
    assert_eq!(office.next_deadline(), Duration::MAX);

    // Ten seconds of the host's raw clock pass before the start: no step is
    // taken and the silent seat is not timed out.
    server.advance_to(START);
    assert_eq!(office.advance(&mut server, START), 0);
    assert_eq!(office.drain_closed().count(), 0);

    // A malformed datagram that arrives while waiting is still reported by
    // the next advance, with no separate call.
    client.send_datagram(&input(0, 0, 0)[..4]).unwrap();
    let mut polled = Vec::new();
    server.poll(&mut |conn, event| {
        if let ServerEvent::Datagram(bytes) = event {
            polled.push((conn, bytes.to_vec()));
        }
    });
    for (conn, bytes) in polled {
        assert!(office.receive(START, conn, &ServerEvent::Datagram(&bytes)));
    }
    let mut reports = Reports(&mut server, 0);
    assert_eq!(office.advance(&mut reports, START), 0);
    assert_eq!(reports.1, 1);

    assert!(office.start(START));
    assert!(!office.start(START + Duration::from_secs(1)));
    assert_eq!(office.next_deadline(), START);
    // The seat's silence is counted from the start, on the same raw clock:
    // it is closed five seconds after it, not five seconds after it attached.
    let mut closed_at = None;
    for step in 0..=310 {
        let now = START + time(step);
        server.advance_to(now);
        assert_eq!(office.advance(&mut server, now), 1);
        if closed_at.is_none() && office.drain_closed().count() == 1 {
            closed_at = Some(step);
        }
    }
    assert_eq!(closed_at, Some(300));
    assert_eq!(office.world().tick(), 311);
}

#[test]
fn the_loop_routes_connections_and_steps_only_matches_that_have_started() {
    let mut server = MemServer::for_attached_sessions();
    let mut offices = ServerLoop::<Ledger, Desk, 32, 4>::with_capacity(2);
    for generation in [7, 8] {
        assert!(offices.insert(Office::created(
            Ledger::default(),
            Desk::default(),
            generation,
            1
        )));
    }
    let config = |generation| SessionConfig {
        protocol: Protocol {
            generation,
            ..CONFIG.protocol
        },
        ..CONFIG
    };
    let (waiting, _waiting_link) = server.connect();
    let (playing, mut playing_link) = server.connect();
    let now = Duration::from_secs(50);
    offices
        .get_mut(7)
        .unwrap()
        .attach(waiting, 0, config(7), now)
        .unwrap();
    offices
        .get_mut(8)
        .unwrap()
        .attach(playing, 0, config(8), now)
        .unwrap();
    assert_eq!(
        (
            offices.route(waiting),
            offices.route(playing),
            offices.route(ConnId(99))
        ),
        (Some(7), Some(8), None)
    );
    assert_eq!(offices.next_deadline(), None);

    assert!(offices.get_mut(8).unwrap().start(now));
    assert_eq!(offices.next_deadline(), Some(now));
    let mut closed = Vec::new();
    for step in 0..=300 {
        let now = now + time(step);
        server.advance_to(now);
        let stepped = offices.advance(&mut server, now, |generation, item| {
            closed.push((step, generation, item.conn, item.cause));
        });
        assert_eq!(stepped, 1);
    }
    // Only the started match stepped and timed its silent seat out; the
    // waiting match's seat sat through the same five seconds untouched.
    assert_eq!(closed, [(300, 8, playing, Dropped::InputTimeout)]);
    assert_eq!(
        close_seen(&mut playing_link),
        Some(Close::from_code(close_code::IDLE))
    );
    assert_eq!(offices.get_mut(7).unwrap().world().tick(), 0);
    assert_eq!(offices.route(waiting), Some(7));
    // A datagram goes to the match that owns its connection.
    let bytes = input(0, 0, 3);
    assert_eq!(
        offices.receive(now, waiting, &ServerEvent::Datagram(&bytes)),
        Some(7)
    );
    assert_eq!(
        offices.receive(now, playing, &ServerEvent::Datagram(&bytes)),
        None
    );
}

#[test]
fn the_journal_record_is_what_the_step_applied_and_the_engine_counts_what_it_lost() {
    let mut server = MemServer::for_attached_sessions();
    let mut office = Office::new(Ledger::default(), Desk::default(), 0, 1, Duration::ZERO);
    let mut entries = journal(&mut office, 3);
    let mut shadow = Ledger::default();
    for step in 0..3 {
        // A host command handed to the world between steps is in the next
        // step's record, with the digest of the state it produced.
        if step == 1 {
            office.world_mut().queued.push(9);
            shadow.queued.push(9);
        }
        office.advance(&mut server, time(step));
        shadow.step(&[0], &mut Vec::new());
        let entry = entries.pop().unwrap();
        assert_eq!(
            entry,
            Entry {
                tick: step as Tick,
                applied: shadow.applied.clone(),
                digest: shadow.hash(),
            }
        );
        assert_eq!(entry.applied.is_empty(), step != 1);
    }
    // The reader stops. Three more steps fit; the fourth and every later one are counted.
    for step in 3..9 {
        office.advance(&mut server, time(step));
    }
    assert_eq!(office.counters().journal_truncated_at, Some(6));
    assert_eq!(office.counters().writer_dropped, 3);
    assert_eq!(
        std::iter::from_fn(|| entries.pop().ok().map(|entry| entry.tick)).collect::<Vec<_>>(),
        [3, 4, 5]
    );

    // A journal the host stops itself is not a loss.
    let mut office = Office::new(Ledger::default(), Desk::default(), 0, 1, Duration::ZERO);
    let mut entries = journal(&mut office, 1);
    office.advance(&mut server, time(0));
    office.stop_journal();
    assert_eq!(entries.pop().unwrap().tick, 0);
    office.advance(&mut server, time(1));
    assert!(entries.is_abandoned() && entries.pop().is_err());
    assert_eq!(office.counters().writer_dropped, 0);
    assert_eq!(office.counters().journal_truncated_at, None);
}

/// Replays the authority's applied steps `delay` ticks late.
struct Echo {
    delay: Tick,
    world: Ledger,
    pending: VecDeque<(Commands, u8)>,
    events: Vec<u32>,
    /// The replica's tick and digest after every call, by the match's tick.
    seen: Arc<Mutex<Vec<(Tick, Tick, u64)>>>,
}

impl SpectatorReplica<Ledger> for Echo {
    fn follow(&mut self, tick: Tick, live: Option<(&Ledger, &[u8])>) {
        if let Some((live, inputs)) = live {
            self.pending.push_back((live.applied.clone(), inputs[0]));
        }
        self.events.clear();
        if tick >= self.delay
            && let Some((applied, input)) = self.pending.pop_front()
        {
            self.world.queued = applied;
            self.world.step(&[input], &mut self.events);
        }
        self.seen
            .lock()
            .unwrap()
            .push((tick + 1, self.world.tick, self.world.hash()));
    }

    fn frame(&self) -> Option<(&Ledger, &[u32])> {
        Some((&self.world, &self.events))
    }
}

#[test]
fn a_replica_follows_what_the_world_applied_and_plays_out_the_tail_after_the_end() {
    const DELAY: Tick = 8;
    const END: Tick = 20;
    let mut server = MemServer::for_attached_sessions();
    let world = Ledger {
        ends_at: Some(END),
        ..Ledger::default()
    };
    let mut office = Office::new(world, Desk::default(), 0, 1, Duration::ZERO);
    let seen = Arc::new(Mutex::new(Vec::new()));
    office.add_spectator_source(
        Gallery,
        SpectatorSource::Replica {
            delay_ticks: DELAY,
            replica: Box::new(Echo {
                delay: DELAY,
                world: Ledger::default(),
                pending: VecDeque::with_capacity(DELAY as usize + 1),
                events: Vec::with_capacity(8),
                seen: seen.clone(),
            }),
        },
    );
    let mut entries = journal(&mut office, 64);
    let (conn, _client) = server.connect();
    office.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();

    // One advance is behind by four ticks when the match ends on its second
    // step, so two of its steps are already tail steps.
    let mut step = 0;
    while office.tick() < END + DELAY {
        if office.world().tick() == 5 {
            office.world_mut().queued.push(42);
        }
        let now = if office.world().tick() == END - 2 {
            step += 3;
            time(step)
        } else {
            time(step)
        };
        server.advance_to(now);
        office.advance(&mut server, now);
        step += 1;
    }
    assert_eq!(office.ended_at(), Some(END));
    // The world stopped at the end; the schedule went on through the delay.
    assert_eq!(
        (
            office.world().tick(),
            office.tick(),
            office.counters().steps
        ),
        (END, END + DELAY, u64::from(END))
    );
    let journaled: Vec<_> = std::iter::from_fn(|| entries.pop().ok()).collect();
    assert_eq!(journaled.len(), END as usize);
    assert_eq!(journaled[5].applied, Commands::from_iter([42]));
    // The replica reaches every tick exactly DELAY late with the authority's
    // own digest, which it can only have if it applied the host command too,
    // and it reaches the final tick during the tail.
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), (END + DELAY) as usize);
    for &(live, tick, digest) in seen.iter().filter(|(live, ..)| *live >= DELAY) {
        assert_eq!(tick, live - DELAY);
        if tick > 0 {
            assert_eq!(digest, journaled[tick as usize - 1].digest, "tick {tick}");
        }
    }
    assert_eq!(seen.last().unwrap().2, office.world().hash());
    // The seat was served in every step of the match and in none of the tail.
    assert_eq!(office.replication().served, END);
}

struct Follower {
    delay: Tick,
    world: World,
    events: Vec<u32>,
    pending: VecDeque<<World as Rules>::Input>,
}

impl SpectatorReplica<World> for Follower {
    fn follow(&mut self, tick: Tick, live: Option<(&World, &[<World as Rules>::Input])>) {
        if let Some((_, inputs)) = live {
            self.pending.push_back(inputs[0]);
        }
        self.events.clear();
        if tick >= self.delay
            && let Some(input) = self.pending.pop_front()
        {
            self.world.step(&[input], &mut self.events);
        }
    }

    fn frame(&self) -> Option<(&World, &[u32])> {
        Some((&self.world, &self.events))
    }
}

#[test]
fn a_delayed_spectator_is_sent_the_final_frame_on_the_tick_the_match_names() {
    const DELAY: Tick = 12;
    const END: Tick = 21;
    // A generation that is not a multiple of the interval, so the snapshot
    // phase is not simply "every fourth tick".
    const GENERATION: u32 = 7;
    let config = SessionConfig {
        protocol: Protocol {
            generation: GENERATION,
            ..CONFIG.protocol
        },
        ..CONFIG
    };
    let mut authority: Authority = ServerMatch::new(
        World::default(),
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
        GENERATION,
        1,
        Duration::ZERO,
    );
    authority.reserve_spectators(1);
    let source = authority.add_spectator_source(
        SpectatorFixture,
        SpectatorSource::Replica {
            delay_ticks: DELAY,
            replica: Box::new(Follower {
                delay: DELAY,
                world: World::default(),
                events: Vec::with_capacity(256),
                pending: VecDeque::with_capacity(DELAY as usize + 1),
            }),
        },
    );
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect();
    authority
        .attach_spectator(
            conn,
            0,
            SpectatorConfig {
                session: config,
                ..spectator_config(source)
            },
            Duration::ZERO,
        )
        .unwrap();
    let mut spectator: Session = ClientSession::new_spectator(config, Bounds::default(), [0; 2]);

    let mut final_frame = None;
    let mut newest = Vec::new();
    for step in 0..64 {
        if authority.world().tick() == END {
            authority.finish();
            final_frame
                .get_or_insert_with(|| authority.spectator_snapshot_tick(0, END + DELAY).unwrap());
        }
        if final_frame.is_some_and(|tick| authority.tick() >= tick) {
            break;
        }
        pump(&mut authority, &mut server, &mut link, &mut spectator, step);
        newest.push((
            authority.tick(),
            spectator.snapshots().newest().map(|frame| frame.tick),
        ));
    }
    // 33 is the first tick the delayed final frame may be shown; 35 is the
    // first after it in this match's phase (35 % 4 == 7 % 4).
    assert_eq!(final_frame, Some(35));
    assert_eq!(authority.next_snapshot_tick(4, 35), 35);
    assert_eq!(authority.next_snapshot_tick(4, 36), 39);
    assert_eq!((authority.world().tick(), authority.tick()), (END, 35));
    // The spectator holds the final tick exactly from the named tick on, and
    // held an earlier one on the tick before.
    let held = |tick| {
        newest
            .iter()
            .find(|(at, _)| *at == tick)
            .and_then(|(_, frame)| *frame)
    };
    assert_eq!(held(35), Some(END));
    assert!(held(34).is_some_and(|tick| tick < END), "{newest:?}");
}

#[test]
fn the_host_is_told_the_size_of_every_snapshot_each_connection_was_sent() {
    let mut server = MemServer::for_attached_sessions();
    let mut authority = authority(2, false, false);
    authority.reserve_spectators(1);
    let source = authority.add_spectator_source(SpectatorFixture, SpectatorSource::Live);
    let (seat, mut seat_link, seat_packets) = recording_client(&mut server);
    let (watcher, mut watcher_link, watcher_packets) = recording_client(&mut server);
    authority.attach(seat, 0, CONFIG, Duration::ZERO).unwrap();
    authority
        .attach_spectator(watcher, 0, spectator_config(source), Duration::ZERO)
        .unwrap();
    let mut player = session();
    let mut spectator = spectator_session();

    let mut told = Vec::new();
    let mut most_in_one_advance = 0;
    let mut step = 0;
    while step < 80 {
        // Once, the host wakes three ticks late and the match catches up
        // with four steps in one advance.
        if step == 40 {
            step += 3;
        }
        let now = time(step);
        server.advance_to(now);
        authority.poll(&mut server, now, |_, _, _| {});
        let steps = authority.advance(&mut server, now);
        assert_eq!(steps, if step == 43 { 4 } else { 1 });
        let sent = authority.sent();
        most_in_one_advance = most_in_one_advance.max(
            sent.iter()
                .filter(|sent| sent.role == Role::Seat(0))
                .count(),
        );
        for sent in sent {
            assert_eq!(
                sent.transport.max_datagram,
                server.stats(sent.conn).max_datagram
            );
            told.push((sent.conn, sent.role, sent.bytes));
        }
        player.frame(&mut seat_link, now, neutral_sample, |_| {});
        spectator.frame(&mut watcher_link, now, neutral_sample, |_| {});
        step += 1;
    }

    // What the host was told is exactly the snapshot datagrams that went out
    // to each connection, in order, and nothing else: keyframes are frames.
    for (conn, role, packets) in [
        (seat, Role::Seat(0), seat_packets),
        (watcher, Role::Spectator(0), watcher_packets),
    ] {
        let on_the_wire: Vec<_> = packets
            .take()
            .into_iter()
            .filter(|(_, channel, _)| channel.is_none())
            .map(|(_, _, bytes)| bytes.len())
            .collect();
        let told: Vec<_> = told
            .iter()
            .filter(|told| told.0 == conn)
            .map(|&(_, told_role, bytes)| {
                assert_eq!(told_role, role);
                bytes
            })
            .collect();
        assert!(told.len() > 10, "{role:?} got {} snapshots", told.len());
        assert_eq!(told, on_the_wire, "{role:?}");
    }
    // The catch-up advance listed both of the seat's snapshots, not only the last.
    assert_eq!(most_in_one_advance, 2);
}

#[test]
fn a_seat_handed_back_by_a_bot_does_not_repeat_the_input_from_before_it() {
    const HELD: u8 = 7;
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut client) = server.connect();
    let mut game = authority(1, false, false);
    game.replicator().flags = |tick| SnapshotFlags::new().with_bot((4..14).contains(&tick));
    let (writer, mut steps) = rtrb::RingBuffer::new(64);
    game.set_writer(writer);
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    client.send_datagram(&input(0, 3, HELD)).unwrap();
    for step in 0..20 {
        let now = time(step);
        server.advance_to(now);
        game.poll(&mut server, now, |_, _, _| {});
        game.advance(&mut server, now);
    }
    let held: Vec<_> = std::iter::from_fn(|| steps.pop().ok())
        .filter(|step| step.inputs[0].0 != 0)
        .map(|step| step.tick)
        .collect();
    assert_eq!(held, [3]);
}
