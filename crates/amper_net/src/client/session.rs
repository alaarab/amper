use super::{
    clock::Clock,
    confirm::{Confirmations, Mispredicted},
    input::{Commands, InputPacket, Sample, command_fits},
    interpolation::{Bounds, Interpolated, InterpolationCounters},
};
use crate::{
    baseline::{BASELINES, Baseline, Baselines},
    event_ring::{EVENT_OVERFLOW, EventReceiver, Timed, read_overflow},
    frame::{read_keyframe_into, read_snapshot_into},
    header::{
        Ack, InputHeader, KEYFRAME_REPLACE, SUBSTITUTION_TICKS, SnapshotFlags, SnapshotPrefix,
        SpectatorFeedback, newer,
    },
    replicate::{Decoded, PredictReplication, Replicate, SessionConfig, View},
    slots::QPos,
    transport::{Channel, Close, MAX_DATAGRAM, Received, Transport},
};
use amper_core::{
    Predicted, Seat, Tick, Vec2,
    predictor::{MAX_PENDING, Predictor, Reconciled},
    wire::{Bad, BitReader},
};
use arrayvec::ArrayVec;
use std::time::Duration;

const ECHO_INTERVAL: Duration = Duration::from_millis(250);
const QUIET_WINDOW: Duration = Duration::from_secs(10);
const PULSE: Duration = Duration::from_nanos(16_666_667);
const SPECTATOR_PULSE: Duration = Duration::from_millis(100);
const JOIN_RTT_TIMEOUT: Duration = Duration::from_millis(500);
const ECHO_HISTORY: usize = 16;
const RECENT_INPUTS: usize = 8;
// Leave room for earlier ticks in each packet's 4- or 6-input redundancy window.
const NEW_INPUTS_PER_PACKET: u32 = 2;

/// A match that should be advancing has stalled once no newer snapshot has
/// been accepted for this long. A seat's snapshots are at most four ticks
/// (67 ms) apart, so this is several consecutive losses.
pub const LINK_STALLED: Duration = Duration::from_millis(500);
/// The link is treated as lost once no newer snapshot has been accepted for
/// this long. It is past the window in which the server resends a keyframe and
/// then replaces it, so one slow keyframe does not read as a lost link.
pub const LINK_LOST: Duration = KEYFRAME_REPLACE.saturating_add(Duration::from_secs(1));

/// A coarse reading of [LinkHealth], in the order a failing link passes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkState {
    /// No snapshot has been accepted on this transport yet.
    Joining,
    /// A newer snapshot was accepted within [LINK_STALLED].
    Live,
    /// No newer snapshot within [LINK_STALLED], but the server was heard from
    /// in that time: its datagrams cannot be used until a keyframe arrives, or
    /// only control frames are getting through.
    Recovering,
    /// Nothing at all has arrived for [LINK_STALLED].
    Silent,
    /// No newer snapshot for [LINK_LOST]. A running match will not resume on
    /// this transport without a rejoin.
    Lost,
    /// The transport reported the connection closed.
    Closed,
}

/// What the session knows about its connection, as of the last
/// [ClientSession::frame]. Times are on the clock passed to `frame`, so a
/// paused presentation clock does not age the link.
///
/// `Recovering`, `Silent` and `Lost` assume the match is advancing. The server
/// sends nothing new for a finished match or a spectator whose delayed source
/// has stopped, and a spectator's snapshot interval can be set above
/// [LINK_STALLED]; the game decides whether those apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LinkHealth {
    pub state: LinkState,
    /// Since the newest snapshot tick last advanced, by snapshot or keyframe.
    pub since_snapshot: Option<Duration>,
    /// Since anything arrived on the transport.
    pub since_heard: Option<Duration>,
}

/// How an event reached [ClientSession::events] or [ClientSession::predicted_events].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventSource {
    /// Authoritative, presented when the render clock reaches its tick.
    Remote,
    /// Authoritative for the local seat, delivered on arrival: either
    /// [PredictReplication::is_receipt] or a keyed event
    /// ([PredictReplication::receipt_key]) that matched no pending prediction.
    Receipt,
    /// Stepped by the local prediction the first time its tick was predicted.
    Predicted,
    /// Authoritative and keyed, delivered on arrival, and matching an earlier
    /// [Predicted](EventSource::Predicted) event with the same key. Apply its
    /// numbers and skip the effects already presented.
    Confirmed,
}

pub struct Due<E> {
    pub tick: Tick,
    pub source: EventSource,
    pub event: E,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ClientCounters {
    pub snapshots: u64,
    pub keyframes: u64,
    pub missing_baseline: u64,
    pub duplicates: u64,
    pub malformed: u64,
    pub send_dropped: u64,
    pub command_full: u64,
    pub interpolation: InterpolationCounters,
    /// Keyed predictions confirmed by an authoritative event.
    pub predictions_confirmed: u64,
    /// Keyed predictions reported by [ClientSession::mispredicted].
    pub predictions_mispredicted: u64,
    /// Keyed predictions dropped unconfirmed because
    /// [PREDICTION_CAPACITY](super::PREDICTION_CAPACITY) were pending.
    pub predictions_evicted: u64,
}

pub type Remote<R, P, const NU: usize = 128, const NX: usize = 128> = Interpolated<
    <P as Replicate<R>>::Fixed,
    <P as Replicate<R>>::Unit,
    <P as Replicate<R>>::Effect,
    NU,
    NX,
>;

type GameCommands<R, P> = Commands<<P as Replicate<R>>::Press, <P as Replicate<R>>::Request>;

pub type GameSample<R, P> =
    Sample<<P as Replicate<R>>::Input, <P as Replicate<R>>::Press, <P as Replicate<R>>::Request>;

/// A default value on the heap. It is built in a stack frame of its own, which is gone when the next
/// one is built: the main thread of an iPhone app has 1 MB of stack.
#[inline(never)]
fn boxed<T: Default>() -> Box<T> {
    Box::default()
}

/// The same for the predictor and the world it takes.
#[inline(never)]
fn boxed_predictor<R: Predicted>(
    world: R,
    seat: Seat,
    seats: usize,
    position: fn(&R::Checkpoint) -> Vec2,
) -> Box<Predictor<R>> {
    Box::new(Predictor::new(world, seat, seats, position))
}

/// One client's replication session: clock estimate, input lead, prediction and the
/// interpolation buffer for remote entities. Drive it once per frame with
/// [`ClientSession::frame`], which polls the transport and returns the ticks to simulate.
pub struct ClientSession<
    R: Predicted,
    P: PredictReplication<R, NU, NX>,
    const NU: usize = 128,
    const NX: usize = 128,
> {
    config: SessionConfig,
    predictor: Option<Box<Predictor<R>>>,
    context: Option<R::Context>,
    clock: Clock,
    baselines: Baselines<View<R, P, NU, NX>>,
    latest_ack: Option<Ack>,
    /// The sequence and tick of the newest view that came as a keyframe. Sequences come round again.
    last_keyframe: Option<(u16, Tick)>,
    remote: Box<Remote<R, P, NU, NX>>,
    decode: Box<Decoded<R, P, NU, NX>>,
    bounds: Bounds,
    flags: SnapshotFlags,
    close: Option<Close>,
    reconciled: Option<Reconciled>,
    event_receiver: EventReceiver<P::Event>,
    future_events: Vec<Timed<P::Event>>,
    due: Vec<Due<P::Event>>,
    predicted: Vec<Due<R::Event>>,
    predict_events: Vec<R::Event>,
    confirmations: Box<Confirmations>,
    commands: Box<GameCommands<R, P>>,
    recent: [Option<(Tick, P::Input)>; RECENT_INPUTS],
    spectator_focus: Option<QPos>,
    timing: Option<super::JoinTiming>,
    joined_at: Option<Duration>,
    first_input: Option<Tick>,
    sent_echoes: [Option<Duration>; ECHO_HISTORY],
    echo_index: usize,
    last_echo: Option<Duration>,
    last_send: Option<Duration>,
    last_feedback_issue: Option<Duration>,
    last_frame: Option<Duration>,
    last_heard: Option<Duration>,
    last_snapshot: Option<Duration>,
    input_seq: u16,
    /// The acknowledgement in the transport's keepalive.
    keepalive: Option<Ack>,
    counters: ClientCounters,
}

impl<R: Predicted, P: PredictReplication<R, NU, NX>, const NU: usize, const NX: usize>
    ClientSession<R, P, NU, NX>
{
    /// A session that predicts one seat, with `seats` seats in the match.
    ///
    /// Prediction is per seat, so the server's seat is needed before the first
    /// snapshot: a client that is handed its seat at join reads it with
    /// [`Join`](crate::client::Join), builds this session from that seat, then
    /// gives [`Join::ready`](crate::client::Join::ready)'s transport to
    /// [`ClientSession::frame`]. `None` predicts nothing and still
    /// interpolates what the server sends.
    pub fn new(
        config: SessionConfig,
        prediction: Option<(R, Seat, usize)>,
        bounds: Bounds,
    ) -> Self {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        let mut clock = Clock::default();
        clock.set_delay_floor(config.delay_floor);
        Self {
            config,
            predictor: prediction
                .map(|(world, seat, seats)| boxed_predictor(world, seat, seats, P::position)),
            context: None,
            clock,
            baselines: Baselines::default(),
            latest_ack: None,
            last_keyframe: None,
            remote: boxed(),
            decode: boxed(),
            bounds,
            flags: SnapshotFlags::default(),
            close: None,
            reconciled: None,
            event_receiver: EventReceiver::default(),
            future_events: Vec::with_capacity(128),
            due: Vec::with_capacity(64),
            predicted: Vec::with_capacity(64),
            predict_events: Vec::with_capacity(256),
            confirmations: boxed(),
            commands: boxed(),
            recent: [None; RECENT_INPUTS],
            spectator_focus: None,
            timing: None,
            joined_at: None,
            first_input: None,
            sent_echoes: [None; ECHO_HISTORY],
            echo_index: 0,
            last_echo: None,
            last_send: None,
            last_feedback_issue: None,
            last_frame: None,
            last_heard: None,
            last_snapshot: None,
            input_seq: 0,
            keepalive: None,
            counters: ClientCounters::default(),
        }
    }

    /// A seatless session sends camera updates and snapshot acks at 10 Hz.
    pub fn new_spectator(config: SessionConfig, bounds: Bounds, focus: QPos) -> Self {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        let mut session = Self::new(config, None, bounds);
        session.spectator_focus = Some(focus);
        session
    }

    pub fn set_spectator_focus(&mut self, focus: QPos) {
        if let Some(camera) = &mut self.spectator_focus {
            *camera = focus;
        }
    }

    pub fn config(&self) -> SessionConfig {
        self.config
    }

    /// Observe the first accepted snapshot. Install before the first frame or after rejoin.
    pub fn track_join(&mut self, timing: super::JoinTiming) {
        self.timing = Some(timing);
    }

    /// Reset transport-local state before polling a replacement connection for
    /// the same match and seat. Its keyframe starts a fresh sequence space.
    pub fn rejoin(&mut self) {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        if let Some(predictor) = &mut self.predictor {
            predictor.reset();
        }
        self.context = None;
        self.clock.reset();
        self.baselines.clear();
        self.latest_ack = None;
        self.last_keyframe = None;
        self.remote.clear();
        self.flags = SnapshotFlags::default();
        self.close = None;
        self.reconciled = None;
        self.event_receiver.clear();
        self.future_events.clear();
        self.due.clear();
        self.predicted.clear();
        self.predict_events.clear();
        self.confirmations.clear();
        *self.commands = Commands::default();
        self.recent.fill(None);
        self.timing = None;
        self.joined_at = None;
        self.first_input = None;
        self.sent_echoes.fill(None);
        self.echo_index = 0;
        self.last_echo = None;
        self.last_send = None;
        self.last_feedback_issue = None;
        self.last_frame = None;
        self.last_heard = None;
        self.last_snapshot = None;
        self.input_seq = 0;
        self.keepalive = None;
    }
    pub fn predictor(&self) -> Option<&Predictor<R>> {
        self.predictor.as_deref()
    }
    pub fn clock(&self) -> &Clock {
        &self.clock
    }
    pub fn snapshots(&self) -> &Baselines<View<R, P, NU, NX>> {
        &self.baselines
    }
    /// Heap payload reserved by the baseline ring, decode scratch and remote view.
    /// Heap allocations internal to game-defined replication fields are game-owned.
    pub fn presentation_copy_bytes(&self) -> usize {
        self.baselines.reserved_bytes()
            + size_of_val(self.decode.as_ref())
            + size_of_val(self.remote.as_ref())
            + (self.remote.spawned.capacity() + self.remote.despawned.capacity())
                * size_of::<crate::slots::NetId>()
    }

    pub fn remote(&self) -> &Remote<R, P, NU, NX> {
        &self.remote
    }
    pub fn counters(&self) -> &ClientCounters {
        &self.counters
    }
    pub fn flags(&self) -> SnapshotFlags {
        self.flags
    }
    pub fn closed(&self) -> Option<Close> {
        self.close
    }

    /// Read after frame until the first match draw. Supply the host gate
    /// while no start signal has arrived and a caller-owned time budget.
    pub fn join_progress(
        &self,
        waiting_for_host: bool,
        assets: super::JoinAssets,
        drawn: bool,
        remaining: Duration,
    ) -> super::JoinProgress {
        super::JoinProgress::session(
            self.link().state,
            self.closed(),
            waiting_for_host || self.flags.waiting,
            assets,
            drawn,
        )
        .deadline(remaining)
    }

    /// Whether the connection is delivering snapshots, as of the last frame.
    pub fn link(&self) -> LinkHealth {
        let since = |at: Option<Duration>| {
            at.zip(self.last_frame)
                .map(|(at, now)| now.saturating_sub(at))
        };
        let since_snapshot = since(self.last_snapshot);
        let since_heard = since(self.last_heard);
        let state = match since_snapshot {
            _ if self.close.is_some() => LinkState::Closed,
            None => LinkState::Joining,
            Some(quiet) if quiet < LINK_STALLED => LinkState::Live,
            Some(quiet) if quiet >= LINK_LOST => LinkState::Lost,
            Some(_) if since_heard.is_some_and(|quiet| quiet < LINK_STALLED) => {
                LinkState::Recovering
            }
            Some(_) => LinkState::Silent,
        };
        LinkHealth {
            state,
            since_snapshot,
            since_heard,
        }
    }
    pub fn events(&self) -> &[Due<P::Event>] {
        &self.due
    }
    pub fn predicted_events(&self) -> &[Due<R::Event>] {
        &self.predicted
    }
    /// Keyed predictions ([PredictReplication::predicted_key]) that no
    /// authoritative event confirmed before the newest snapshot passed their
    /// tick by [SessionConfig::prediction_timeout](crate::replicate::SessionConfig::prediction_timeout)
    /// ticks, reported once, in the frame that found them. Retract what was
    /// presented for each. A copy that arrives later is a
    /// [Receipt](EventSource::Receipt). [ClientSession::rejoin] forgets
    /// pending predictions without reporting them.
    pub fn mispredicted(&self) -> &[Mispredicted] {
        self.confirmations.expired()
    }
    pub fn reconciled(&self) -> Option<Reconciled> {
        self.reconciled
    }

    pub fn frame(
        &mut self,
        transport: &mut (impl Transport + ?Sized),
        now: Duration,
        mut sample: impl FnMut(Tick) -> GameSample<R, P>,
        mut control: impl FnMut(&[u8]),
    ) -> u32 {
        #[cfg(feature = "heap-scopes")]
        let caller_scope = amper_client_core::heap::ScopeContext::capture();
        #[cfg(feature = "heap-scopes")]
        let mut sample = |tick| {
            let _scope = caller_scope.enter();
            sample(tick)
        };
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        self.due.clear();
        self.predicted.clear();
        self.confirmations.begin_frame();
        self.reconciled = None;
        let previous_poll = self.last_frame;
        let now = previous_poll.map_or(now, |last| now.max(last));
        let interval = previous_poll.map_or(Duration::ZERO, |last| now.saturating_sub(last));
        self.last_frame = Some(now);
        if let Some(predictor) = &mut self.predictor {
            predictor.advance_presentation(interval.as_secs_f32());
        }
        self.clock.observe_frame_interval(interval);
        let stats = transport.stats();
        self.clock.transport(stats.kind, stats.rtt);
        let mut accepted_keyframe = false;
        transport.poll_timed(&mut |message, age| {
            // Arrivals are dated on the session's presentation clock, which
            // pauses while hidden and caps a frame's elapsed time. After the
            // first poll a message cannot have arrived before the previous poll
            // on that clock, so clamp the transport's wall-clock age to this
            // poll's interval. After a stall that shrinks the age to what
            // presentation saw instead of dating the message before the input
            // it echoes.
            //
            // The first poll keeps the transport's age: a keyframe buffered
            // during admission anchors the clock at its real arrival. A hidden
            // tab during the handshake can still make that anchor early by the
            // paused time, which later samples correct.
            //
            // The transport measures from poll entry and we subtract from the
            // frame-start time. A steady offset between the two shifts an
            // echo's send stamp and its receive estimate alike, so the round
            // trip is unbiased. The residual error is the change in that offset
            // between the sending and receiving frames, typically 1-2 ms,
            // against the 0-16.7 ms frame quantisation this replaces.
            let (clipped, age) = if previous_poll.is_some() {
                (age > interval, age.min(interval))
            } else {
                (false, age)
            };
            let arrived = now.saturating_sub(age);
            // A clipped arrival is pinned to the previous poll, which can be
            // the frame that sent the echoed input. Its round trip would then
            // be zero, so a clipped echo is timed at this poll instead.
            let echoed = if clipped { now } else { arrived };
            if !matches!(message, Received::Closed(_)) {
                self.last_heard = self.last_heard.max(Some(arrived));
            }
            let result = match message {
                Received::Datagram(bytes) => self.receive_snapshot(arrived, echoed, bytes),
                Received::Frame(Channel::Keyframe, bytes) => self
                    .receive_keyframe(arrived, bytes)
                    .map(|accepted| accepted_keyframe |= accepted),
                Received::Frame(Channel::Control, bytes)
                    if bytes.get(1) == Some(&EVENT_OVERFLOW) =>
                {
                    read_overflow(bytes, self.config.protocol.version, &self.config.wire).map(
                        |event| {
                            self.receive_event(event);
                        },
                    )
                }
                Received::Frame(Channel::Control, bytes) => {
                    #[cfg(feature = "heap-scopes")]
                    let _scope = caller_scope.enter();
                    control(bytes);
                    Ok(())
                }
                Received::Closed(close) => {
                    self.close = Some(close);
                    Ok(())
                }
            };
            if result.is_err() {
                self.counters.malformed += 1;
            }
        });
        if self.last_snapshot.is_some()
            && let Some(t) = self.timing.take()
        {
            t.mark(|r| &mut r.first_snapshot);
        }
        let newest = self.baselines.newest().map(|entry| entry.tick);
        self.clock.advance(now, newest);
        let mut steps = 0;
        if self.close.is_none() {
            if let Some(focus) = self.spectator_focus {
                if self
                    .last_send
                    .is_none_or(|last| now.saturating_sub(last) >= SPECTATOR_PULSE)
                {
                    self.send_spectator_feedback(transport, now, focus);
                }
            } else if self.clock.started() {
                let ready = self.clock.rtt().is_some()
                    || self
                        .joined_at
                        .is_some_and(|joined| now.saturating_sub(joined) >= JOIN_RTT_TIMEOUT);
                let sent =
                    if ready && !self.flags.bot && !self.flags.finished && !self.flags.waiting {
                        let (predicted, sent) = self.predict(transport, now, &mut sample);
                        steps = predicted;
                        sent
                    } else {
                        false
                    };
                let pulse = self
                    .last_send
                    .is_none_or(|last| now.saturating_sub(last) >= PULSE);
                if !sent && (steps != 0 || accepted_keyframe || pulse) {
                    self.send_input(transport, now);
                }
            }
            self.refresh_keepalive(transport);
        }
        if let Some(newest) = self.baselines.newest() {
            self.counters.predictions_mispredicted +=
                self.confirmations
                    .expire(newest.tick, self.config.prediction_timeout) as u64;
        }
        self.counters.interpolation.holds +=
            self.remote
                .sample(&self.baselines, self.clock.render(), self.bounds);
        let render_tick = self.clock.render();
        let count = self
            .future_events
            .partition_point(|item| f64::from(item.tick) <= render_tick);
        self.due
            .extend(self.future_events.drain(..count).map(|item| Due {
                tick: item.tick,
                source: EventSource::Remote,
                event: item.event,
            }));
        steps
    }

    fn receive_snapshot(
        &mut self,
        arrived: Duration,
        echo_at: Duration,
        bytes: &[u8],
    ) -> Result<(), Bad> {
        if bytes.len() >= 3 && !self.config.protocol.matches(bytes) {
            return Ok(());
        }
        let prefix = SnapshotPrefix::read(&mut BitReader::new(bytes), self.config.protocol)?;
        if self.baselines.get(prefix.seq).is_some() {
            self.counters.duplicates += 1;
            // The final view can have come on the keyframe stream, which carries no flags.
            if prefix.flags.finished
                && !self.flags.finished
                && self
                    .baselines
                    .newest()
                    .is_some_and(|entry| entry.seq == prefix.seq)
            {
                self.flags = prefix.flags;
                self.forget_prediction();
                self.apply_checkpoint(false);
            }
            return Ok(());
        }
        let latest = self.baselines.newest().map(|entry| (entry.seq, entry.tick));
        let is_new = latest.is_none_or(|(seq, _)| newer(prefix.seq, seq));
        if !is_new
            && latest.is_some_and(|(seq, _)| seq.wrapping_sub(prefix.seq) >= BASELINES as u16)
        {
            return Ok(());
        }
        let Some(base) = self.baselines.get(prefix.base) else {
            self.counters.missing_baseline += 1;
            self.last_feedback_issue = Some(arrived);
            return Ok(());
        };
        let header = read_snapshot_into(
            bytes,
            self.config.protocol,
            base.tick,
            &base.view,
            &self.config.wire,
            &mut self.decode,
        )?;
        if self.baselines.iter().any(|entry| {
            if newer(header.seq, entry.seq) {
                header.tick <= entry.tick
            } else {
                header.tick >= entry.tick
            }
        }) {
            return Err(Bad);
        }
        self.counters.interpolation.stale_samples += (self
            .decode
            .view
            .units
            .stale
            .iter()
            .chain(&self.decode.view.effects.stale)
            .filter(|&&stale| stale)
            .count()) as u64;
        if !self.store(header.seq, header.tick) {
            return Ok(());
        }
        self.counters.snapshots += 1;
        if let Some(echo) = header.echo {
            let stamp = self
                .sent_echoes
                .iter_mut()
                .find(|entry| {
                    entry.is_some_and(|sent| {
                        sent.as_millis() as u16 == echo.stamp
                            && arrived.saturating_sub(sent) <= Duration::from_secs(3)
                    })
                })
                .and_then(Option::take);
            if let Some(sent) = stamp {
                self.clock
                    .observe_input_arrival(echo_at, sent, header.tick, echo.held_ms);
            }
        }
        if let Some((seq, _)) = latest
            && is_new
            && header.seq.wrapping_sub(seq) > 1
        {
            self.last_feedback_issue = Some(arrived);
        }
        if header.substituted != 0 {
            self.last_feedback_issue = Some(arrived);
        }
        if is_new {
            let finished = self.flags.finished;
            self.flags = header.flags;
            if finished {
                self.flags.finished = true;
            } else if self.flags.finished {
                self.forget_prediction();
            }
            self.last_snapshot = self.last_snapshot.max(Some(arrived));
            self.clock.observe(arrived, header.tick);
            let latest_tick = latest.map_or(0, |(_, tick)| tick);
            if let Some(first) = self.first_input
                && header.tick > first
                && !header.flags.bot
                && !header.flags.waiting
                && !header.flags.finished
            {
                let since = latest_tick.max(first);
                let mask = (1 << (header.tick - since).min(SUBSTITUTION_TICKS)) - 1;
                self.clock.feedback_at(
                    arrived,
                    header.tick,
                    header.margin,
                    header.substituted & mask,
                );
            }
            let since = (header.tick - latest_tick).min(SUBSTITUTION_TICKS);
            self.apply_checkpoint(header.substituted & ((1 << since) - 1) != 0);
        }
        let seat = self.predictor.as_deref().map(Predictor::seat);
        let mut scheduled = Scheduled {
            seat,
            due: &mut self.due,
            future: &mut self.future_events,
            confirmations: &mut self.confirmations,
            counters: &mut self.counters,
        };
        for event in self.decode.events.drain(..) {
            self.event_receiver
                .receive(event, |item| scheduled.schedule::<R, P, NU, NX>(item));
        }
        for item in self.decode.cues.drain(..) {
            scheduled.schedule::<R, P, NU, NX>(item);
        }
        Ok(())
    }

    fn receive_keyframe(&mut self, arrived: Duration, bytes: &[u8]) -> Result<bool, Bad> {
        let (seq, tick) = read_keyframe_into(
            bytes,
            self.config.protocol.version,
            &self.config.wire,
            &mut self.decode,
        )?;
        if let Some(latest) = self.baselines.newest() {
            // A match that ends right after a snapshot sends its view again under the same
            // sequence, with what the snapshot had to leave out. If that was a keyframe too, the
            // two can change places on the way.
            let completes = (seq, tick) == (latest.seq, latest.tick)
                && if self.last_keyframe == Some((seq, tick)) {
                    self.decode.view.entity_count() > latest.view.entity_count()
                } else {
                    !self.decode.view.same(&latest.view)
                };
            if !completes && !newer(seq, latest.seq) {
                self.counters.duplicates += 1;
                return Ok(false);
            }
            if !completes && tick <= latest.tick {
                return Err(Bad);
            }
        }
        self.baselines.clear();
        self.store(seq, tick);
        self.last_keyframe = Some((seq, tick));
        self.counters.keyframes += 1;
        self.last_feedback_issue = Some(arrived);
        self.last_snapshot = self.last_snapshot.max(Some(arrived));
        if !self.clock.started() {
            self.clock.start(arrived, tick);
            self.joined_at = Some(arrived);
        }
        self.apply_checkpoint(false);
        Ok(true)
    }

    fn apply_checkpoint(&mut self, substituted: bool) {
        if self.spectator_focus.is_some() {
            return;
        }
        let Some(entry) = self.baselines.newest() else {
            return;
        };
        self.commands.acknowledge(P::input_acks(&entry.view.fixed));
        let Some(predictor) = &mut self.predictor else {
            return;
        };
        if !self.flags.bot
            && let Some(checkpoint) = P::checkpoint(&entry.view.fixed)
        {
            let context = P::context(&entry.view);
            let mut hints = P::cause_hints(&entry.view, self.context.as_ref(), &context);
            hints.substituted |= substituted;
            self.reconciled = predictor.reconcile(entry.tick, checkpoint, &context, hints);
            self.context = Some(context);
        } else {
            self.forget_prediction();
        }
    }

    /// Drops the inputs the server has not applied, so that the next checkpoint is taken as it is.
    /// A finished match applies no more of them.
    fn forget_prediction(&mut self) {
        if let Some(predictor) = &mut self.predictor {
            predictor.reset();
        }
        self.context = None;
        self.first_input = None;
        self.recent.fill(None);
    }

    fn store(&mut self, seq: u16, tick: Tick) -> bool {
        if !self.baselines.insert(Baseline {
            seq,
            tick,
            view: self.decode.view.clone(),
            last_event: None,
            acknowledged: false,
        }) {
            return false;
        }
        if let Some(ack) = &mut self.latest_ack {
            ack.record(seq);
        } else {
            self.latest_ack = Some(Ack { seq, bits: 0 });
        }
        true
    }

    fn receive_event(&mut self, event: crate::event_ring::Sequenced<P::Event>) {
        let mut scheduled = Scheduled {
            seat: self.predictor.as_deref().map(Predictor::seat),
            due: &mut self.due,
            future: &mut self.future_events,
            confirmations: &mut self.confirmations,
            counters: &mut self.counters,
        };
        self.event_receiver
            .receive(event, |item| scheduled.schedule::<R, P, NU, NX>(item));
    }

    fn predict(
        &mut self,
        transport: &mut (impl Transport + ?Sized),
        now: Duration,
        sample: &mut impl FnMut(Tick) -> GameSample<R, P>,
    ) -> (u32, bool) {
        // The clock keeps its target past the newest snapshot. Whatever it
        // estimates, a predictor restored to that snapshot's tick still steps
        // it, so this frame's input is sampled and sent.
        let newest = self.baselines.newest().map_or(0, |entry| entry.tick);
        let target = self.clock.prediction_target().max(newest.saturating_add(1));
        let first_input_tick = self.clock.first_input_tick();
        let budget = if self.clock.slow_frames() {
            MAX_PENDING
        } else {
            2
        };
        let mut steps = 0;
        let mut sampled = 0u32;
        while steps < budget
            && let Some(predictor) = &mut self.predictor
        {
            let tick = predictor.world().tick();
            if tick >= target || !predictor.can_predict(tick) {
                break;
            }
            if self.first_input.is_none() && tick < first_input_tick {
                // Catch up from the checkpoint without sampling commands for ticks
                // that will elapse before an input packet can reach the server.
                let input = P::input(P::neutral(P::Input::default()), None, &[]);
                predictor.predict(tick, input, &mut self.predict_events);
                self.predict_events.clear();
                steps += 1;
                continue;
            }
            let mut sample = sample(tick);
            if sample.press.is_some_and(|value| {
                !command_fits(
                    &sample.held,
                    value,
                    4,
                    transport.max_datagram(),
                    self.config.protocol,
                    &self.config.wire,
                )
            }) {
                sample.press = None;
                self.counters.command_full += 1;
            }
            if sample.request.is_some_and(|value| {
                !command_fits(
                    &sample.held,
                    value,
                    3,
                    transport.max_datagram(),
                    self.config.protocol,
                    &self.config.wire,
                )
            }) {
                sample.request = None;
                self.counters.command_full += 1;
            }
            let press = sample
                .press
                .and_then(|input| match self.commands.press(tick, input) {
                    Ok(command) => Some(command),
                    Err(_) => {
                        self.counters.command_full += 1;
                        None
                    }
                });
            let request =
                sample
                    .request
                    .and_then(|input| match self.commands.request(tick, input) {
                        Ok(command) => Some(command),
                        Err(_) => {
                            self.counters.command_full += 1;
                            None
                        }
                    });
            let input = P::input(sample.held, press, request.as_slice());
            if predictor.predict(tick, input, &mut self.predict_events) {
                self.first_input.get_or_insert(tick);
                self.recent[tick as usize % RECENT_INPUTS] = Some((tick, sample.held));
                let seat = predictor.seat();
                for event in self.predict_events.drain(..) {
                    if let Some(key) = P::predicted_key(&event, seat)
                        && self.confirmations.predict(key, tick + 1)
                    {
                        self.counters.predictions_evicted += 1;
                    }
                    self.predicted.push(Due {
                        tick: tick + 1,
                        source: EventSource::Predicted,
                        event,
                    });
                }
                steps += 1;
                sampled += 1;
                if sampled.is_multiple_of(NEW_INPUTS_PER_PACKET) {
                    self.send_input(transport, now);
                }
            }
        }
        if !sampled.is_multiple_of(NEW_INPUTS_PER_PACKET) {
            self.send_input(transport, now);
        }
        (steps, sampled != 0)
    }

    /// Leaves the transport a neutral acknowledgement to send by itself if
    /// frames stop. It names the last packet's sequence and a tick the server
    /// has already stepped, is marked unsampled and has no presses or requests,
    /// so it moves no input, camera or echo state: the server only marks the
    /// seat as heard from and substitutes neutral input as for any gap.
    fn refresh_keepalive(&mut self, transport: &mut (impl Transport + ?Sized)) {
        let Some(ack) = self.latest_ack.filter(|&ack| self.keepalive != Some(ack)) else {
            return;
        };
        let seq = self.input_seq.wrapping_sub(1);
        let mut bytes = [0; MAX_DATAGRAM];
        let limit = transport.max_datagram().min(MAX_DATAGRAM);
        let written = if let Some(focus) = self.spectator_focus {
            let mut feedback = [0; SpectatorFeedback::BYTES];
            SpectatorFeedback {
                seq,
                ack: Some(ack),
                focus,
            }
            .write(&mut feedback, self.config.protocol)
            .inspect(|&len| bytes[..len].copy_from_slice(&feedback[..len]))
        } else {
            let Some(latest) = self.baselines.newest() else {
                return;
            };
            InputPacket::<P::Input, P::Press, P::Request> {
                header: InputHeader {
                    seq,
                    ack,
                    tick: latest.tick.saturating_sub(1),
                    count: 1,
                    stamp: None,
                    sampled: false,
                },
                held: [P::Input::default()].into_iter().collect(),
                presses: ArrayVec::new(),
                requests: ArrayVec::new(),
            }
            .write(&mut bytes[..limit], self.config.protocol, &self.config.wire)
        };
        if let Ok(len) = written {
            transport.set_keepalive(&bytes[..len]);
            self.keepalive = Some(ack);
        }
    }

    fn send_spectator_feedback(
        &mut self,
        transport: &mut (impl Transport + ?Sized),
        now: Duration,
        focus: QPos,
    ) {
        let packet = SpectatorFeedback {
            seq: self.input_seq,
            ack: self.latest_ack,
            focus,
        };
        let mut bytes = [0; SpectatorFeedback::BYTES];
        let len = packet
            .write(&mut bytes, self.config.protocol)
            .expect("fixed feedback size");
        self.last_send = Some(now);
        if transport.send_datagram(&bytes[..len]).is_ok() {
            self.input_seq = self.input_seq.wrapping_add(1);
        } else {
            self.counters.send_dropped += 1;
        }
    }

    fn send_input(&mut self, transport: &mut (impl Transport + ?Sized), now: Duration) {
        let Some(ack) = self.latest_ack else { return };
        let Some(latest) = self.baselines.newest() else {
            return;
        };
        let mut tick = self
            .predictor
            .as_ref()
            .filter(|_| self.first_input.is_some())
            .map_or(latest.tick, |predictor| predictor.world().tick())
            .saturating_sub(1);
        let count = if self
            .last_feedback_issue
            .is_some_and(|last| now.saturating_sub(last) >= QUIET_WINDOW)
        {
            4
        } else {
            6
        };
        let mut held = ArrayVec::new();
        for index in 0..count {
            let Some(tick) = tick.checked_sub(index) else {
                break;
            };
            if let Some((_, input)) =
                self.recent[tick as usize % RECENT_INPUTS].filter(|(stored, _)| *stored == tick)
            {
                held.push(input);
            } else {
                break;
            }
        }
        let sampled = !held.is_empty();
        if !sampled {
            // An ack pulse for a waiting or bot-driven seat labels a tick the server has already
            // stepped, and its header says the window is a placeholder.
            tick = latest.tick.saturating_sub(1);
            held.push(P::Input::default());
        }
        let stamp = self
            .last_echo
            .is_none_or(|last| now.saturating_sub(last) >= ECHO_INTERVAL)
            .then_some(now.as_millis() as u16);
        let mut packet = InputPacket {
            header: InputHeader {
                seq: self.input_seq,
                ack,
                tick,
                count: held.len() as u8,
                stamp,
                sampled,
            },
            held,
            presses: self.commands.presses.clone(),
            requests: self.commands.requests.clone(),
        };
        let mut bytes = [0; MAX_DATAGRAM];
        let limit = transport.max_datagram().min(MAX_DATAGRAM);
        self.last_send = Some(now);
        let result =
            packet.write_fitting(&mut bytes[..limit], self.config.protocol, &self.config.wire);
        if result.is_ok_and(|len| transport.send_datagram(&bytes[..len]).is_ok()) {
            self.input_seq = self.input_seq.wrapping_add(1);
            if packet.header.stamp.is_some() {
                self.last_echo = Some(now);
                self.sent_echoes[self.echo_index] = Some(now);
                self.echo_index = (self.echo_index + 1) % ECHO_HISTORY;
            }
        } else {
            self.counters.send_dropped += 1;
        }
    }
}

/// Where an arriving authoritative event goes: delivered now, or queued for
/// the render clock.
struct Scheduled<'a, E> {
    seat: Option<Seat>,
    due: &'a mut Vec<Due<E>>,
    future: &'a mut Vec<Timed<E>>,
    confirmations: &'a mut Confirmations,
    counters: &'a mut ClientCounters,
}

impl<E> Scheduled<'_, E> {
    fn schedule<R, P, const NU: usize, const NX: usize>(&mut self, item: Timed<E>)
    where
        R: Predicted,
        P: PredictReplication<R, NU, NX, Event = E>,
    {
        let source = match self.seat {
            Some(seat) => match P::receipt_key(&item.event, seat) {
                Some(key) if self.confirmations.confirm(key) => {
                    self.counters.predictions_confirmed += 1;
                    Some(EventSource::Confirmed)
                }
                Some(_) => Some(EventSource::Receipt),
                None => P::is_receipt(&item.event, seat).then_some(EventSource::Receipt),
            },
            None => None,
        };
        if let Some(source) = source {
            self.due.push(Due {
                tick: item.tick,
                source,
                event: item.event,
            });
        } else {
            let index = self.future.partition_point(|other| other.tick <= item.tick);
            self.future.insert(index, item);
        }
    }
}
