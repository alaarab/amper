//! Server match simulation and replication. Time and transport are supplied by the host.

mod connection;
pub mod input;
mod join;
pub mod rooms;
mod spectator;

pub use connection::{ConnectionCounters, Detach, Dropped, SeatLink, Timeouts};
pub use join::SeatHost;
pub use spectator::{
    Spectate, SpectatorConfig, SpectatorRecipient, SpectatorReplica, SpectatorSource,
    SpectatorSourceId,
};

use crate::{
    replicate::{Decoded, PressDisposition, Replicate, SessionConfig, Source, ViewSource},
    transport::{ConnId, ServerEvent, ServerTransport, TransportStats},
};
use amper_core::{Rules, Seat, Tick};
use connection::{Connection, Views};
use spectator::{Audience, Feed, Slot};
use std::{io::Write, time::Duration};

const HZ: u128 = 60;
const MAX_CATCH_UP: u32 = 4;
const EVENT_CAPACITY: usize = 256;
const MAX_SEATS: usize = u8::MAX as usize + 1;

#[derive(Clone, Copy, Debug, Default)]
pub struct MatchCounters {
    pub steps: u64,
    pub stalls: u64,
    /// Scheduled ticks still unprocessed when the following tick became due.
    pub deadline_misses: u64,
    pub deferred_steps: u64,
    pub writer_dropped: u64,
    /// Snapshots sent but left out of [`ServerMatch::sent`] because its list was full.
    pub sent_overflow: u64,
    /// First omitted tick in the current journal, if its writer fell behind.
    pub journal_truncated_at: Option<Tick>,
}

#[derive(Clone)]
pub struct StepSample<I: Copy> {
    pub tick: Tick,
    pub inputs: arrayvec::ArrayVec<I, MAX_SEATS>,
}

/// One step for an [`amper_core::replay::Recorder`]: the pre-step tick, the inputs the world
/// stepped with and, when due, the hash of the state after the step. Made by
/// [`ServerMatch::set_replay_writer`].
#[derive(Clone)]
pub struct ReplayStep<I: Copy> {
    /// The tick this step simulated.
    pub tick: Tick,
    /// Each seat's input for the tick, in seat order.
    pub inputs: arrayvec::ArrayVec<I, MAX_SEATS>,
    /// The state hash after the step, on ticks the recording checks.
    pub hash: Option<u64>,
}

impl<I: amper_core::wire::Wire + Copy + Default + PartialEq> ReplayStep<I> {
    /// Adds this step to a recording that started at tick zero.
    ///
    /// # Errors
    ///
    /// Reports a step that does not follow the recorder's last one, a seat count that differs
    /// from the recorder's header and an input that does not fit its wire encoding.
    pub fn record(
        &self,
        recorder: &mut amper_core::replay::Recorder<I>,
    ) -> Result<(), amper_core::replay::ReplayError> {
        if self.tick != recorder.ticks() {
            return Err(amper_core::replay::ReplayError::Gap {
                expected: recorder.ticks(),
                found: self.tick,
            });
        }
        recorder.push(&self.inputs, self.hash)
    }
}

/// The writer drains the consumer on its own thread. On overflow the server
/// reports the first lost tick and ends the stream at a contiguous prefix.
pub fn writer_queue<I: Copy>(
    capacity: usize,
) -> (rtrb::Producer<StepSample<I>>, rtrb::Consumer<StepSample<I>>) {
    rtrb::RingBuffer::new(capacity)
}

/// Which recipient of a match a connection is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Seat(Seat),
    /// The host's stable spectator slot.
    Spectator(usize),
}

/// A connection the match closed by itself. The transport is already told;
/// the host hears it from [`ServerMatch::drain_closed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Closed {
    pub conn: ConnId,
    pub role: Role,
    pub cause: Dropped,
}

/// One snapshot datagram the match sent.
#[derive(Clone, Copy, Debug)]
pub struct Sent {
    pub conn: ConnId,
    pub role: Role,
    /// Length of the datagram.
    pub bytes: usize,
    /// The connection's transport statistics right after the send.
    pub transport: TransportStats,
}

type Journal<R> = Box<dyn FnMut(&R, Tick, &[<R as Rules>::Input]) -> bool + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachError {
    UnknownSeat,
    ConnectionInUse,
    WrongGeneration,
    UnknownSpectatorSlot,
    UnknownSpectatorSource,
}

/// One match with a fixed seat count. Hosts use the same loop for a dedicated server and in-process practice.
pub struct ServerMatch<R: Rules, P: Replicate<R>, const NU: usize = 128, const NX: usize = 128> {
    world: R,
    replicator: P,
    generation: u32,
    seats: Vec<Connection<R, P, NU, NX>>,
    spectators: Vec<Slot<R, P, NU, NX>>,
    spectator_feeds: Vec<Feed<R, P>>,
    commands: Vec<R::Input>,
    events: Vec<R::Event>,
    source: Box<Source<R, P>>,
    views: Views<R, P, NU, NX>,
    start: Option<Duration>,
    first_step_keyframe: bool,
    scheduled_steps: u64,
    counters: MatchCounters,
    journal: Option<Journal<R>>,
    timeouts: Timeouts,
    closed: Vec<Closed>,
    sent: Vec<Sent>,
    ended_at: Option<Tick>,
    tail_steps: Tick,
    shadow: Option<Box<Decoded<R, P, NU, NX>>>,
}

impl<R: Rules, P: Replicate<R>, const NU: usize, const NX: usize> ServerMatch<R, P, NU, NX> {
    /// Send each newly attached seat its first keyframe after the next
    /// simulation step, even off cadence. This can add a snapshot build on
    /// that step. Later snapshots and spectators keep their normal schedule.
    /// Disabled by default. Also applies to replacement connections.
    pub fn set_first_step_keyframe(&mut self, enabled: bool) {
        self.first_step_keyframe = enabled;
    }

    /// A match whose schedule starts at `start`.
    pub fn new(world: R, replicator: P, generation: u32, seats: usize, start: Duration) -> Self {
        let mut created = Self::created(world, replicator, generation, seats);
        created.start = Some(start);
        created
    }

    /// A match that is not running yet. Connections can attach and send, but
    /// no step is due and no silence timer runs until [`Self::start`], so the
    /// host can pass the same clock to every call from the first one.
    pub fn created(world: R, replicator: P, generation: u32, seats: usize) -> Self {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        assert!(seats <= MAX_SEATS);
        Self {
            world,
            replicator,
            generation,
            seats: (0..seats).map(|_| Connection::default()).collect(),
            spectators: Vec::new(),
            spectator_feeds: Vec::new(),
            commands: vec![R::Input::default(); seats],
            events: Vec::with_capacity(EVENT_CAPACITY),
            source: Box::new(ViewSource::with_capacity(NU, NX)),
            views: Views::default(),
            start: None,
            first_step_keyframe: false,
            scheduled_steps: 0,
            counters: MatchCounters::default(),
            journal: None,
            timeouts: Timeouts::default(),
            closed: Vec::with_capacity(closed_capacity(seats)),
            sent: Vec::with_capacity(sent_capacity(seats)),
            ended_at: None,
            tail_steps: 0,
            shadow: cfg!(debug_assertions).then(Box::default),
        }
    }

    /// Start the schedule: the first step is due at `now`, and every attached
    /// connection's silence is counted from `now`. Returns false, changing
    /// nothing, if the match had already started.
    pub fn start(&mut self, now: Duration) -> bool {
        if self.start.is_some() {
            return false;
        }
        self.start = Some(now);
        for entry in self.connections_mut() {
            entry.touch(now);
        }
        true
    }

    pub fn started(&self) -> bool {
        self.start.is_some()
    }

    pub fn world(&self) -> &R {
        &self.world
    }
    /// The world between steps, for host commands the next step applies.
    /// Change only what the step itself records: replicas and journals see
    /// the step, not this call.
    pub fn world_mut(&mut self) -> &mut R {
        &mut self.world
    }
    pub fn replicator(&mut self) -> &mut P {
        &mut self.replicator
    }
    pub fn replication(&self) -> &P {
        &self.replicator
    }

    pub fn timeouts(&self) -> Timeouts {
        self.timeouts
    }
    pub fn set_timeouts(&mut self, timeouts: Timeouts) {
        self.timeouts = timeouts;
    }

    /// The match's schedule tick: the world's tick while it is stepped, and
    /// one more for every tail step after the match ended.
    pub fn tick(&self) -> Tick {
        self.world.tick() + self.tail_steps
    }

    /// End the match where the world stands. From the next step on the world
    /// and its seats are no longer stepped or timed out. Advance once to send
    /// the final view and events. Further advances retry the view until acknowledged.
    /// The schedule tick keeps counting and spectator sources keep being served,
    /// so a delayed replica can play out what it has. The host stops calling
    /// [`Self::advance`] once it has seen enough, such as
    /// `tick() >= next_snapshot_tick(interval, ended_at + delay)`.
    pub fn finish(&mut self) {
        self.ended_at.get_or_insert(self.world.tick());
    }

    /// The world tick the match ended at, by [`Self::finish`] or [`Replicate::ended`].
    pub fn ended_at(&self) -> Option<Tick> {
        self.ended_at
    }

    /// The first schedule tick at or after `from` on which a recipient with
    /// this snapshot interval is sent a snapshot.
    pub fn next_snapshot_tick(&self, interval_ticks: u8, from: Tick) -> Tick {
        next_snapshot_tick(self.generation, interval_ticks, from)
    }

    /// [`Self::next_snapshot_tick`] for an admitted spectator slot.
    pub fn spectator_snapshot_tick(&self, slot: usize, from: Tick) -> Option<Tick> {
        let config = self.spectators.get(slot)?.config?;
        Some(self.next_snapshot_tick(config.snapshot_interval_ticks.get(), from))
    }

    fn snapshot_due(&self, interval_ticks: u8, tick: Tick) -> bool {
        self.next_snapshot_tick(interval_ticks, tick) == tick
    }

    /// The seat's connection and what its input stream last did.
    pub fn seat_link(&self, seat: Seat) -> Option<SeatLink> {
        self.seats.get(usize::from(seat))?.link()
    }

    /// The lowest seat with no attached connection, or `None` when every seat
    /// is taken.
    ///
    /// A seat the match steps without a connection (a bot, a stand-in) has no
    /// link and reads as free, so a host that fills those seats pairs this with
    /// its own record of them. [`SeatHost`] adds the seats it has promised to
    /// connections that have joined but not readied.
    pub fn free_seat(&self) -> Option<Seat> {
        (0..self.seats.len())
            .map(|seat| seat as Seat)
            .find(|&seat| self.seat_link(seat).is_none())
    }

    /// The spectator slot's connection. `last_active` and `input_sequence`
    /// are not tracked for spectators.
    pub fn spectator_link(&self, slot: usize) -> Option<SeatLink> {
        self.spectators.get(slot)?.connection.link()
    }

    /// Which recipient of this match the connection is attached as.
    pub fn role(&self, conn: ConnId) -> Option<Role> {
        let has = |entry: &Connection<R, P, NU, NX>| {
            entry.peer.as_ref().is_some_and(|peer| peer.conn == conn)
        };
        (self
            .seats
            .iter()
            .position(has)
            .map(|seat| Role::Seat(seat as Seat)))
        .or_else(|| {
            self.spectators
                .iter()
                .position(|slot| has(&slot.connection))
                .map(Role::Spectator)
        })
    }

    /// Connections the match closed since the last drain, each once. Drain
    /// after every [`Self::advance`]; undrained entries beyond a few per
    /// connection are forgotten.
    pub fn drain_closed(&mut self) -> impl Iterator<Item = Closed> + '_ {
        self.closed.drain(..)
    }

    /// Every snapshot datagram the latest [`Self::advance`] that stepped
    /// sent, in order: one entry per recipient per step that had a snapshot
    /// due and got it onto the transport. Keyframes and resends are not
    /// snapshots and are not listed. The list is sized for every connection
    /// in every step of an advance; [`MatchCounters::sent_overflow`] counts
    /// any snapshot it had no room for.
    pub fn sent(&self) -> &[Sent] {
        &self.sent
    }
    pub fn generation(&self) -> u32 {
        self.generation
    }
    pub fn counters(&self) -> &MatchCounters {
        &self.counters
    }
    pub fn connection_counters(&self, seat: Seat) -> Option<&ConnectionCounters> {
        self.seats
            .get(usize::from(seat))
            .map(|entry| &entry.counters)
    }

    pub fn spectator_counters(&self, slot: usize) -> Option<&ConnectionCounters> {
        self.spectators
            .get(slot)
            .map(|slot| &slot.connection.counters)
    }

    /// Allocate spectator slot buffers during match setup.
    pub fn reserve_spectators(&mut self, slots: usize) {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        self.spectators
            .resize_with(slots.max(self.spectators.len()), Slot::default);
        let capacity = closed_capacity(self.seats.len() + self.spectators.len());
        self.closed
            .reserve(capacity.saturating_sub(self.closed.len()));
        let capacity = sent_capacity(self.seats.len() + self.spectators.len());
        self.sent.reserve(capacity.saturating_sub(self.sent.len()));
    }

    /// Register a spectator filler with either a replica or the live source.
    /// A replica source publishes exclusively from the replica's frame.
    pub fn add_spectator_source(
        &mut self,
        filler: impl Spectate<R, P> + Send + 'static,
        source: SpectatorSource<R>,
    ) -> SpectatorSourceId {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        let id = SpectatorSourceId(self.spectator_feeds.len());
        self.spectator_feeds.push(Feed {
            filler: Box::new(filler),
            source,
            last_tick: None,
        });
        id
    }

    /// Journal the chosen inputs of every step.
    pub fn set_writer(&mut self, writer: rtrb::Producer<StepSample<R::Input>>)
    where
        R::Input: Send + 'static,
    {
        self.set_journal(writer, |_, tick, inputs| StepSample {
            tick,
            inputs: inputs.iter().copied().collect(),
        });
    }

    /// Journal every step as a [`ReplayStep`] for an [`amper_core::replay::Recorder`], with the
    /// state hash after every `hash_every` steps (zero: none). The match must have started
    /// from `R::new` at tick zero, with the seed and configuration in the recorder's header.
    /// Drain the consumer into the recorder with [`ReplayStep::record`] and finish it with the
    /// hash of [`Self::world`] once the match ends. Overflow truncates the journal as for
    /// [`Self::set_journal`].
    pub fn set_replay_writer(
        &mut self,
        writer: rtrb::Producer<ReplayStep<R::Input>>,
        hash_every: Tick,
    ) where
        R::Input: Send + 'static,
    {
        self.set_journal(writer, move |world, tick, inputs| ReplayStep {
            tick,
            inputs: inputs.iter().copied().collect(),
            hash: (hash_every != 0 && (tick + 1).is_multiple_of(hash_every)).then(|| world.hash()),
        });
    }

    /// Journal one record per step, made by `record` from the world right
    /// after the step, the step's pre-step tick and the inputs it was given.
    /// A world that keeps what it applied can put that and its state digest
    /// in the record. If the queue is full the journal ends at a contiguous
    /// prefix: [`MatchCounters::journal_truncated_at`] names the first lost
    /// tick and [`MatchCounters::writer_dropped`] counts every tick since.
    pub fn set_journal<J: Send + 'static>(
        &mut self,
        mut writer: rtrb::Producer<J>,
        mut record: impl FnMut(&R, Tick, &[R::Input]) -> J + Send + 'static,
    ) {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        self.journal = Some(Box::new(move |world, tick, inputs| {
            writer.push(record(world, tick, inputs)).is_ok()
        }));
        self.counters.journal_truncated_at = None;
    }

    /// Let go of the journal without counting later ticks as lost, for a host
    /// whose writer failed for its own reasons.
    pub fn stop_journal(&mut self) {
        self.journal = None;
    }
    pub fn shadow_decode(&mut self, enabled: bool) {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        if enabled || cfg!(debug_assertions) {
            self.shadow.get_or_insert_with(Box::default);
        } else {
            self.shadow = None;
        }
    }

    /// Call once the game's control protocol has admitted a connection.
    /// If replacing a seat, the host closes the returned connection with code 4.
    /// The client's replacement transport starts with fresh wire sequences.
    pub fn attach(
        &mut self,
        conn: ConnId,
        seat: Seat,
        config: SessionConfig,
        now: Duration,
    ) -> Result<Option<ConnId>, AttachError> {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        self.check_attach(conn, config)?;
        let entry = self
            .seats
            .get_mut(usize::from(seat))
            .ok_or(AttachError::UnknownSeat)?;
        let previous = entry.attach(conn, config, now, None);
        self.replicator.attached(&mut self.world, seat);
        Ok(previous)
    }

    /// Admit or replace a spectator in the host's stable slot. As for a seat,
    /// the host closes the returned connection and the client resets transport state.
    pub fn attach_spectator(
        &mut self,
        conn: ConnId,
        slot: usize,
        config: SpectatorConfig,
        now: Duration,
    ) -> Result<Option<ConnId>, AttachError> {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        self.check_attach(conn, config.session)?;
        if config.source.0 >= self.spectator_feeds.len() {
            return Err(AttachError::UnknownSpectatorSource);
        }
        let entry = self
            .spectators
            .get_mut(slot)
            .ok_or(AttachError::UnknownSpectatorSlot)?;
        entry.config = Some(config);
        Ok(entry
            .connection
            .attach(conn, config.session, now, Some(config.focus)))
    }

    fn check_attach(&self, conn: ConnId, config: SessionConfig) -> Result<(), AttachError> {
        if config.protocol.generation != self.generation {
            return Err(AttachError::WrongGeneration);
        }
        if self
            .seats
            .iter()
            .chain(self.spectators.iter().map(|slot| &slot.connection))
            .any(|entry| entry.peer.as_ref().is_some_and(|peer| peer.conn == conn))
        {
            return Err(AttachError::ConnectionInUse);
        }
        Ok(())
    }

    fn connections_mut(&mut self) -> impl Iterator<Item = &mut Connection<R, P, NU, NX>> {
        self.seats
            .iter_mut()
            .chain(self.spectators.iter_mut().map(|slot| &mut slot.connection))
    }

    /// Every attached connection, players first.
    pub fn connections(&self) -> impl Iterator<Item = ConnId> {
        self.seats
            .iter()
            .chain(self.spectators.iter().map(|slot| &slot.connection))
            .filter_map(|entry| entry.peer.as_ref().map(|peer| peer.conn))
    }

    pub fn detach(&mut self, conn: ConnId) -> bool {
        self.remove(conn, Detach::Host)
    }

    fn remove(&mut self, conn: ConnId, why: Detach) -> bool {
        match self.role(conn) {
            Some(Role::Seat(seat)) => {
                self.seats[usize::from(seat)].detach();
                self.replicator.detached(&mut self.world, seat, why);
            }
            Some(Role::Spectator(slot)) => {
                self.spectators[slot].connection.detach();
            }
            None => return false,
        }
        true
    }

    /// Dispatch one event from a process-wide transport poll.
    pub fn receive(&mut self, now: Duration, conn: ConnId, event: &ServerEvent<'_>) -> bool {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        match *event {
            ServerEvent::Datagram(bytes) => {
                let tick = self.world.tick();
                let Some(entry) = self
                    .connections_mut()
                    .find(|entry| entry.peer.as_ref().is_some_and(|peer| peer.conn == conn))
                else {
                    return false;
                };
                entry.datagram(tick, now, bytes);
                true
            }
            ServerEvent::Closed(_) => self.remove(conn, Detach::Transport),
            _ => false,
        }
    }

    /// Report malformed datagrams after transport polling, outside its borrowed-payload callbacks.
    /// [`Self::advance`] does this itself; a host only calls it to report sooner.
    pub fn report_malformed(&mut self, transport: &mut impl ServerTransport) {
        for entry in self.connections_mut() {
            if let Some(peer) = &entry.peer {
                for _ in 0..std::mem::take(&mut entry.malformed) {
                    transport.report_malformed_datagram(peer.conn);
                }
            }
        }
    }

    /// Poll the transport once and hand its events to the match.
    ///
    /// A datagram or close for an attached connection updates the match first;
    /// a close also detaches the seat before `control` runs, so
    /// [`Self::role`] no longer reports it there. `control` hears every other
    /// event: `Opened`, the control and keyframe frames, and any datagram no
    /// seat took.
    ///
    /// The callback runs while `transport` is borrowed for the poll, so a
    /// reply goes out after this returns. A host that answers frames queues
    /// them in its own state; [SeatHost] answers `Join` that way.
    pub fn poll(
        &mut self,
        transport: &mut impl ServerTransport,
        now: Duration,
        mut control: impl FnMut(&mut Self, ConnId, ServerEvent<'_>),
    ) {
        transport.poll(&mut |conn, event| {
            let handled = self.receive(now, conn, &event);
            if !handled || !matches!(event, ServerEvent::Datagram(_)) {
                control(self, conn, event);
            }
        });
        self.report_malformed(transport);
    }

    /// When the next step is due. `Duration::MAX` before the match starts.
    pub fn next_deadline(&self) -> Duration {
        let Some(start) = self.start else {
            return Duration::MAX;
        };
        start.saturating_add(Duration::from_nanos(
            (u128::from(self.scheduled_steps) * 1_000_000_000)
                .div_ceil(HZ)
                .min(u128::from(u64::MAX)) as u64,
        ))
    }

    /// Advance at 60 Hz, with at most four catch-up steps per call. Does
    /// nothing before [`Self::start`]. Reports malformed datagrams first.
    pub fn advance(&mut self, transport: &mut impl ServerTransport, now: Duration) -> u32 {
        self.report_malformed(transport);
        let Some(start) = self.start else {
            return 0;
        };
        let deadline = self.next_deadline();
        if now < deadline {
            return 0;
        }
        let elapsed_ticks = now.saturating_sub(start).as_nanos() * HZ / 1_000_000_000;
        let due = (elapsed_ticks + 1).min(u128::from(u64::MAX)) as u64;
        let mut pending = due.saturating_sub(self.scheduled_steps);
        if now.saturating_sub(deadline) > Duration::from_secs(1) {
            self.counters.stalls += 1;
            self.counters.deadline_misses += pending.saturating_sub(1);
            self.start = Some(now);
            self.scheduled_steps = 0;
            pending = 1;
        }
        let steps = pending.min(u64::from(MAX_CATCH_UP));
        self.sent.clear();
        for _ in 0..steps {
            self.step(transport, now);
        }
        self.scheduled_steps += steps;
        self.counters.deadline_misses += pending.saturating_sub(1).min(steps);
        self.counters.deferred_steps += pending - steps;
        steps as u32
    }

    fn step(&mut self, transport: &mut impl ServerTransport, now: Duration) {
        self.events.clear();
        if self.ended_at.is_some() {
            let tick = self.tick();
            self.tail_steps += 1;
            self.publish_seats(transport, now, false);
            self.step_spectators(transport, now, tick, false);
            return;
        }
        let tick = self.world.tick();
        let timeouts = self.timeouts;
        for (seat, (entry, chosen)) in self.seats.iter_mut().zip(&mut self.commands).enumerate() {
            let seat = seat as Seat;
            if let Some(peer) = &mut entry.peer {
                let silence = now.saturating_sub(peer.last_received);
                if silence >= timeouts.close {
                    entry.drop_peer(transport, Dropped::InputTimeout);
                } else if silence >= timeouts.release && !peer.released {
                    entry.inputs.release();
                    peer.released = true;
                }
            }
            if let Some((conn, cause)) = entry.dropped.take() {
                report(&mut self.closed, conn, Role::Seat(seat), cause);
                self.replicator
                    .detached(&mut self.world, seat, Detach::Engine(cause));
            }
            let connected = entry.peer.is_some();
            let flags = self.replicator.flags(&self.world, seat);
            entry.counters.input_margin = None;
            let stepped = if connected && !flags.bot {
                Some(
                    entry
                        .inputs
                        .step_with_request_kinds(tick, P::neutral, P::request_kind),
                )
            } else {
                None
            };
            *chosen = if let Some(stepped) = stepped {
                entry.counters.input_margin = Some(stepped.margin);
                entry.counters.unflagged_fallbacks +=
                    u64::from(stepped.held.is_none() && !stepped.substituted);
                for (press, disposition) in stepped.rejected {
                    self.replicator.press_result(
                        &self.world,
                        seat,
                        press,
                        disposition,
                        &mut self.events,
                    );
                }
                if let Some(press) = stepped.press {
                    self.replicator.press_result(
                        &self.world,
                        seat,
                        press,
                        PressDisposition::Apply,
                        &mut self.events,
                    );
                }
                if stepped.substituted {
                    entry.counters.substituted += 1;
                }
                match stepped.held {
                    Some(held) => P::input(held, stepped.press, &stepped.requests),
                    None if stepped.press.is_some() || !stepped.requests.is_empty() => {
                        P::input(P::Input::default(), stepped.press, &stepped.requests)
                    }
                    None => self.replicator.idle_input(&self.world, seat),
                }
            } else if connected {
                entry.inputs.skip_step(tick);
                entry.counters.substituted += 1;
                self.replicator.idle_input(&self.world, seat)
            } else {
                self.replicator.detached_input(&self.world, seat)
            };
        }
        self.world.step(&self.commands, &mut self.events);
        self.counters.steps += 1;
        if let Some(journal) = &mut self.journal {
            if !journal(&self.world, tick, &self.commands) {
                self.counters.writer_dropped += 1;
                self.counters.journal_truncated_at = Some(tick);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "match {} journal truncated at tick {tick}: writer queue full",
                    self.generation,
                );
                self.journal = None;
            }
        } else if self.counters.journal_truncated_at.is_some() {
            self.counters.writer_dropped += 1;
        }

        if self.replicator.ended(&self.world) {
            self.finish();
        }
        self.publish_seats(transport, now, true);
        self.step_spectators(transport, now, tick, true);
    }

    fn publish_seats(&mut self, transport: &mut impl ServerTransport, now: Duration, live: bool) {
        let terminal = self.ended_at.is_some();
        let tick = self.world.tick();
        let mut snapshot = [false; MAX_SEATS];
        for ((seat, connection), due) in self.seats.iter().enumerate().zip(&mut snapshot) {
            if let Some(peer) = &connection.peer {
                if terminal {
                    *due = !peer.terminal;
                    continue;
                }
                let interval = self
                    .replicator
                    .snapshot_interval_ticks(&self.world, seat as Seat)
                    .clamp(1, crate::header::SUBSTITUTION_TICKS as u8);
                *due = self.snapshot_due(interval, tick)
                    || (self.first_step_keyframe && connection.counters.keyframes == 0);
            }
        }
        if snapshot[..self.seats.len()].contains(&true) {
            self.replicator.begin(&self.world);
        }
        for ((seat, connection), due) in self.seats.iter_mut().enumerate().zip(snapshot) {
            if connection.peer.is_some() {
                let seat = seat as Seat;
                if live {
                    self.replicator
                        .events(&self.world, seat, &self.events, &mut |event| {
                            connection.collect(transport, tick, event);
                        });
                }
                if due || terminal {
                    let before = connection.counters.snapshots;
                    connection.snapshot(
                        transport,
                        &self.world,
                        Audience::Seat(&mut self.replicator, seat),
                        &mut self.source,
                        &mut self.views,
                        now,
                        self.shadow.as_deref_mut(),
                        terminal,
                    );
                    note_sent(
                        &mut self.sent,
                        &mut self.counters.sent_overflow,
                        transport,
                        connection,
                        before,
                        Role::Seat(seat),
                    );
                }
                // A seat closed while publishing is told to the game before
                // the next step chooses the seat's input.
                if let Some((conn, cause)) = connection.dropped.take() {
                    report(&mut self.closed, conn, Role::Seat(seat), cause);
                    self.replicator
                        .detached(&mut self.world, seat, Detach::Engine(cause));
                }
            }
        }
    }

    fn step_spectators(
        &mut self,
        transport: &mut impl ServerTransport,
        now: Duration,
        step_tick: Tick,
        live: bool,
    ) {
        for slot in &mut self.spectators {
            if let Some(peer) = &slot.connection.peer
                && now.saturating_sub(peer.last_received) >= self.timeouts.spectator
            {
                slot.connection
                    .drop_peer(transport, Dropped::FeedbackTimeout);
            }
        }
        let live_tick = self.tick();
        for (id, feed) in self.spectator_feeds.iter_mut().enumerate() {
            let (world, events) = match &mut feed.source {
                SpectatorSource::Live => (&self.world, self.events.as_slice()),
                SpectatorSource::Replica {
                    delay_ticks,
                    replica,
                } => {
                    replica.follow(
                        step_tick,
                        live.then_some((&self.world, self.commands.as_slice())),
                    );
                    let Some((world, events)) = replica.frame() else {
                        continue;
                    };
                    if live_tick
                        .checked_sub(*delay_ticks)
                        .is_none_or(|latest| world.tick() > latest)
                    {
                        continue;
                    }
                    (world, events)
                }
            };
            let tick = world.tick();
            let events = if feed.last_tick.is_none_or(|last| tick > last) {
                feed.last_tick = Some(tick);
                Some(events)
            } else {
                None
            };
            for (index, slot) in self.spectators.iter_mut().enumerate() {
                let Some(config) = slot.config.filter(|config| config.source.0 == id) else {
                    continue;
                };
                let interval = config.snapshot_interval_ticks.get();
                let due = next_snapshot_tick(self.generation, interval, live_tick) == live_tick;
                // The source has played the match to its end: no later snapshot can carry what
                // this one leaves out.
                let terminal = self.ended_at.is_some_and(|end| tick >= end);
                let before = slot.connection.counters.snapshots;
                slot.publish(
                    index,
                    transport,
                    now,
                    world,
                    events,
                    &mut *feed.filler,
                    &mut self.source,
                    &mut self.views,
                    due,
                    terminal,
                    self.shadow.as_deref_mut(),
                );
                note_sent(
                    &mut self.sent,
                    &mut self.counters.sent_overflow,
                    transport,
                    &slot.connection,
                    before,
                    Role::Spectator(index),
                );
            }
        }
        for (index, slot) in self.spectators.iter_mut().enumerate() {
            if let Some((conn, cause)) = slot.connection.dropped.take() {
                report(&mut self.closed, conn, Role::Spectator(index), cause);
            }
        }
    }
}

/// The one place the snapshot phase is decided: a recipient is sent a
/// snapshot on ticks congruent to the match generation modulo its interval.
fn next_snapshot_tick(generation: u32, interval_ticks: u8, from: Tick) -> Tick {
    let interval = Tick::from(interval_ticks.max(1));
    from + (generation % interval + interval - from % interval) % interval
}

fn sent_capacity(connections: usize) -> usize {
    connections.max(1) * MAX_CATCH_UP as usize
}

/// List the snapshot a connection just sent, if its count moved. The list is
/// sized for every connection in every catch-up step and never grows here.
fn note_sent<R: Rules, P: Replicate<R>, const NU: usize, const NX: usize>(
    sent: &mut Vec<Sent>,
    overflow: &mut u64,
    transport: &impl ServerTransport,
    connection: &Connection<R, P, NU, NX>,
    before: u64,
    role: Role,
) {
    if connection.counters.snapshots != before
        && let Some(peer) = &connection.peer
    {
        let entry = Sent {
            conn: peer.conn,
            role,
            bytes: connection.counters.last_snapshot_bytes,
            transport: transport.stats(peer.conn),
        };
        list_sent(sent, overflow, entry);
    }
}

/// A full list keeps what it has and counts the entry instead.
fn list_sent(sent: &mut Vec<Sent>, overflow: &mut u64, entry: Sent) {
    if sent.len() < sent.capacity() {
        sent.push(entry);
    } else {
        *overflow += 1;
    }
}

fn closed_capacity(connections: usize) -> usize {
    (connections * 2).max(8)
}

/// The list never grows on a step: a host that does not drain loses the newest.
fn report(closed: &mut Vec<Closed>, conn: ConnId, role: Role, cause: Dropped) {
    if closed.len() < closed.capacity() {
        closed.push(Closed { conn, role, cause });
    }
}

/// Process-wide driver for homogeneous matches sharing one transport poll.
pub struct ServerLoop<R: Rules, P: Replicate<R>, const NU: usize = 128, const NX: usize = 128> {
    matches: Vec<ServerMatch<R, P, NU, NX>>,
    isolated: bool,
    failed: Vec<rooms::Failed<u32>>,
}

impl<R: Rules, P: Replicate<R>, const NU: usize, const NX: usize> ServerLoop<R, P, NU, NX> {
    pub fn with_capacity(matches: usize) -> Self {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        Self {
            matches: Vec::with_capacity(matches),
            isolated: false,
            failed: Vec::new(),
        }
    }

    /// From now on a match that panics in [`Self::receive`], [`Self::advance`] or [`Self::pump`]
    /// is removed and the others go on. Read [`Self::take_failed`] after each of these calls and
    /// close what it names. Off by default, so a match inside a client reports its panic as one.
    pub fn isolate(&mut self) {
        self.isolated = true;
    }

    /// The matches that failed since the last call, by generation.
    #[must_use = "the players of a failed match still wait to be told"]
    pub fn take_failed(&mut self) -> Vec<rooms::Failed<u32>> {
        std::mem::take(&mut self.failed)
    }

    /// Calls into the match at `index`. `None` when it panicked and is gone.
    fn enter<T>(
        &mut self,
        index: usize,
        work: impl FnOnce(&mut ServerMatch<R, P, NU, NX>) -> T,
    ) -> Option<T> {
        let authority = &mut self.matches[index];
        if !self.isolated {
            return Some(work(authority));
        }
        // The match goes when it fails. The transport takes whole messages, so none is half sent.
        match rooms::contain(std::panic::AssertUnwindSafe(|| work(authority))) {
            Ok(result) => Some(result),
            Err(failure) => {
                let remains = self.matches.remove(index);
                let connections = remains.connections().collect();
                self.failed.push(rooms::fail(
                    remains.generation(),
                    remains,
                    connections,
                    failure,
                ));
                None
            }
        }
    }

    /// The generation of the match that took the event.
    fn hand(&mut self, now: Duration, conn: ConnId, event: &ServerEvent<'_>) -> Option<u32> {
        let index = self
            .matches
            .iter()
            .position(|authority| authority.role(conn).is_some())?;
        let generation = self.matches[index].generation();
        self.enter(index, |authority| authority.receive(now, conn, event))
            .unwrap_or(true)
            .then_some(generation)
    }

    pub fn insert(&mut self, authority: ServerMatch<R, P, NU, NX>) -> bool {
        if self.matches.len() == self.matches.capacity()
            || self.get_mut(authority.generation()).is_some()
        {
            return false;
        }
        self.matches.push(authority);
        true
    }

    pub fn get_mut(&mut self, generation: u32) -> Option<&mut ServerMatch<R, P, NU, NX>> {
        self.matches
            .iter_mut()
            .find(|authority| authority.generation() == generation)
    }

    pub fn remove(&mut self, generation: u32) -> Option<ServerMatch<R, P, NU, NX>> {
        let index = self
            .matches
            .iter()
            .position(|authority| authority.generation() == generation)?;
        Some(self.matches.remove(index))
    }

    /// The earliest step due among started matches.
    pub fn next_deadline(&self) -> Option<Duration> {
        self.matches
            .iter()
            .filter(|authority| authority.started())
            .map(ServerMatch::next_deadline)
            .min()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut ServerMatch<R, P, NU, NX>> {
        self.matches.iter_mut()
    }

    /// The generation of the match the connection is attached to.
    pub fn route(&self, conn: ConnId) -> Option<u32> {
        self.matches
            .iter()
            .find(|authority| authority.role(conn).is_some())
            .map(ServerMatch::generation)
    }

    /// Hand one transport event to the match its connection is attached to,
    /// for a host that polls the transport itself. Returns that match's
    /// generation if it took the event.
    pub fn receive(&mut self, now: Duration, conn: ConnId, event: &ServerEvent<'_>) -> Option<u32> {
        self.hand(now, conn, event)
    }

    /// Step every due match, without polling. Matches that have not started
    /// are skipped, so a host gates a match by when it calls
    /// [`ServerMatch::start`]. `closed` hears each connection a match closed.
    pub fn advance(
        &mut self,
        transport: &mut impl ServerTransport,
        now: Duration,
        mut closed: impl FnMut(u32, Closed),
    ) -> u64 {
        let mut steps = 0;
        let mut index = 0;
        while index < self.matches.len() {
            let Some(advanced) = self.enter(index, |authority| authority.advance(transport, now))
            else {
                continue;
            };
            steps += u64::from(advanced);
            let authority = &mut self.matches[index];
            index += 1;
            let generation = authority.generation();
            for item in authority.drain_closed() {
                closed(generation, item);
            }
        }
        steps
    }

    /// Drain arrivals before stepping due matches. The host waits until next_deadline.
    /// Connections the matches close stay in each match's [`ServerMatch::drain_closed`].
    pub fn pump(
        &mut self,
        transport: &mut impl ServerTransport,
        now: Duration,
        mut control: impl FnMut(&mut Self, ConnId, ServerEvent<'_>),
    ) -> u64 {
        transport.poll(&mut |conn, event| {
            let handled = self.hand(now, conn, &event).is_some();
            if !handled || !matches!(event, ServerEvent::Datagram(_)) {
                control(self, conn, event);
            }
        });
        let mut steps = 0;
        let mut index = 0;
        while index < self.matches.len() {
            if let Some(advanced) = self.enter(index, |authority| authority.advance(transport, now))
            {
                steps += u64::from(advanced);
                index += 1;
            }
        }
        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::TransportKind;

    #[test]
    fn a_full_sent_list_counts_what_it_leaves_out_and_does_not_grow() {
        let mut sent = Vec::with_capacity(sent_capacity(1));
        let capacity = sent.capacity();
        let mut overflow = 0;
        for bytes in 0..capacity + 3 {
            let entry = Sent {
                conn: ConnId(1),
                role: Role::Seat(0),
                bytes,
                transport: TransportStats::new(TransportKind::Memory, 0),
            };
            list_sent(&mut sent, &mut overflow, entry);
        }
        // The earliest entries are the ones kept.
        let listed: Vec<_> = sent.iter().map(|sent| sent.bytes).collect();
        assert_eq!(listed, (0..capacity).collect::<Vec<_>>());
        assert_eq!(sent.capacity(), capacity);
        assert_eq!(overflow, 3);
    }
}
