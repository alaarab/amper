use super::input::InputBuffer;
use super::spectator::Audience;
use crate::{
    baseline::SentViews,
    client::input::InputPacket,
    event_ring::{EVENT_BUDGET, EventRing, Sequenced, write_overflow},
    frame::{Cue, Entity, boxed, read_keyframe_into, read_snapshot_into, write_keyframe},
    header::{Echo, KEYFRAME_REPLACE, SnapshotFlags, SnapshotHeader, SpectatorFeedback, newer},
    priority::{MAX_PENDING_CUES, Priority, SnapshotFull, SnapshotWork},
    replicate::{Decoded, Replicate, ReplicatedEvent, SessionConfig, Source, View},
    slots::{Assignment, QPos, normalize},
    transport::{
        Channel, ConnId, MAX_CONTROL, MAX_DATAGRAM, MAX_KEYFRAME, ServerTransport, close_code,
    },
};
use amper_core::{
    Rules, Tick,
    wire::{Bad, BitWriter, Full},
};
use std::{io::Write, time::Duration};

const ACK_TIMEOUT: Duration = Duration::from_secs(1);
/// How often a client that has the final view is told that the match finished. Nothing it sends
/// back shows that it knows, so this is a fixed number, against lost datagrams. They are at least
/// the interval apart; a spectator's come on its snapshot ticks.
const FINISHED_NOTICES: u8 = 8;
const FINISHED_NOTICE_INTERVAL: Duration = Duration::from_millis(100);
/// How often a final keyframe goes out at least if it completes a view sent under the same
/// sequence. An acknowledgement can be for either, and a client that is not polling can drop a
/// keyframe.
const COMPLETING_SENDS: u8 = 4;

/// Why the match closed a connection it was serving.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Dropped {
    /// A seat sent nothing for [`Timeouts::close`].
    InputTimeout,
    /// A spectator sent no feedback for [`Timeouts::spectator`].
    FeedbackTimeout,
    EventQueueFull,
    KeyframeSendFailed,
    KeyframeTooLarge,
}

impl Dropped {
    /// The code the connection was closed with.
    pub const fn code(self) -> u16 {
        match self {
            Self::InputTimeout | Self::FeedbackTimeout => close_code::IDLE,
            Self::EventQueueFull | Self::KeyframeSendFailed => close_code::SEND_QUEUE_OVERFLOW,
            Self::KeyframeTooLarge => close_code::PROTOCOL_ERROR,
        }
    }

    /// The reason text the connection was closed with.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::InputTimeout => "input timeout",
            Self::FeedbackTimeout => "spectator feedback timeout",
            Self::EventQueueFull => "reliable event queue full",
            Self::KeyframeSendFailed => "keyframe send failed",
            Self::KeyframeTooLarge => "keyframe exceeds wire limit",
        }
    }
}

/// Why a seat lost its connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detach {
    /// The host called [`super::ServerMatch::detach`].
    Host,
    /// The transport reported the connection closed.
    Transport,
    /// The match closed it.
    Engine(Dropped),
}

/// How long a connection may stay silent. `Duration::MAX` turns a limit off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Timeouts {
    /// A silent seat's held input is released to neutral.
    pub release: Duration,
    /// A silent seat is closed with [`Dropped::InputTimeout`].
    pub close: Duration,
    /// A spectator without feedback is closed with [`Dropped::FeedbackTimeout`].
    pub spectator: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            release: Duration::from_secs(3),
            close: Duration::from_secs(5),
            spectator: Duration::from_secs(5),
        }
    }
}

impl Timeouts {
    pub fn with_release(mut self, release: Duration) -> Self {
        self.release = release;
        self
    }
    pub fn with_close(mut self, close: Duration) -> Self {
        self.close = close;
        self
    }
    pub fn with_spectator(mut self, spectator: Duration) -> Self {
        self.spectator = spectator;
        self
    }
}

/// What the match knows about an attached seat's input stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeatLink {
    pub conn: ConnId,
    /// Arrival of the newest valid input datagram, or the attach or match
    /// start if none has arrived since.
    pub last_received: Duration,
    /// Arrival of the newest input that carried a press, a request or a held
    /// sample the game does not call neutral. Starts as `last_received` does.
    pub last_active: Duration,
    /// Sequence of the newest input datagram.
    pub input_sequence: Option<u16>,
}

impl SeatLink {
    /// Look up the verified identity for this live seat.
    pub fn player(
        &self,
        server: &dyn crate::transport::ServerTransport,
    ) -> Option<crate::transport::Player> {
        server.player(self.conn)
    }
    pub fn silence(&self, now: Duration) -> Duration {
        now.saturating_sub(self.last_received)
    }
    pub fn inactivity(&self, now: Duration) -> Duration {
        now.saturating_sub(self.last_active)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ConnectionCounters {
    pub snapshots: u64,
    pub snapshot_bytes: u64,
    pub section_bits: [u64; 6],
    pub last_snapshot_bytes: usize,
    pub keyframes: u64,
    pub keyframe_bytes: u64,
    pub deferred: u64,
    pub duplicate_view_ids: u64,
    pub cues_dropped: u64,
    pub checkpoint_overflow: u64,
    pub body_overflow: u64,
    pub event_overflow: u64,
    pub substituted: u64,
    pub unflagged_fallbacks: u64,
    pub input_margin: Option<i8>,
    /// Input datagrams whose header said the client sampled no input.
    pub unsampled_inputs: u64,
    pub malformed: u64,
    pub send_dropped: u64,
    /// Input datagrams the sequence numbers say the client sent.
    pub inputs_expected: u64,
    /// Distinct input datagrams that arrived, of the newest 64 sequences.
    pub inputs_received: u64,
}

#[derive(Clone, Copy)]
struct Keyframe {
    seq: u16,
    first: Duration,
    last: Duration,
    len: usize,
    acknowledged: bool,
    /// Sends still to come before an acknowledgement counts.
    sends: u8,
}

impl Keyframe {
    fn delivered(&self) -> bool {
        self.acknowledged && self.sends == 0
    }
}

pub(super) struct Peer {
    pub conn: ConnId,
    pub config: SessionConfig,
    pub last_received: Duration,
    pub last_active: Duration,
    pub input_seq: Option<u16>,
    input_seen: u64,
    pub released: bool,
    pub terminal: bool,
    /// The final view went out, or waits in `keyframe`.
    final_view: bool,
    finished_notices: u8,
    last_finished_notice: Option<Duration>,
    pub camera: Option<QPos>,
    camera_seq: Option<u16>,
    last_ack_progress: Option<Duration>,
    next: u16,
    keyframe: Option<Keyframe>,
    echo: Option<(u16, u16, Duration)>,
    last_echo: Option<u16>,
}

fn send_event<E: amper_core::wire::Wire>(
    transport: &mut impl ServerTransport,
    peer: &Peer,
    event: &Sequenced<E>,
) -> Result<(), Full> {
    let mut bytes = [0; MAX_CONTROL];
    let mut w = BitWriter::new(&mut bytes);
    write_overflow(
        event,
        peer.config.protocol.version,
        &mut w,
        &peer.config.wire,
    )?;
    transport
        .send_frame(peer.conn, Channel::Control, w.finish())
        .map_err(|_| Full)
}

type BufferedInput<R, P> = InputBuffer<
    <P as Replicate<R>>::Input,
    <P as Replicate<R>>::Press,
    <P as Replicate<R>>::Request,
>;

/// The views a snapshot is made from. One is tens of kilobytes, so the match keeps these for all its
/// connections, and none is on the stack: practice runs the match on the main thread of a phone.
pub(super) struct Views<R: Rules, P: Replicate<R>, const NU: usize, const NX: usize> {
    /// The view the client has.
    base: Box<View<R, P, NU, NX>>,
    /// The whole view of this tick.
    current: Box<View<R, P, NU, NX>>,
    /// The view the client has after this snapshot.
    partial: Box<View<R, P, NU, NX>>,
}

impl<R: Rules, P: Replicate<R>, const NU: usize, const NX: usize> Default for Views<R, P, NU, NX> {
    fn default() -> Self {
        Self {
            base: boxed(),
            current: boxed(),
            partial: boxed(),
        }
    }
}

pub(super) struct Connection<R: Rules, P: Replicate<R>, const NU: usize, const NX: usize> {
    pub peer: Option<Peer>,
    pub inputs: BufferedInput<R, P>,
    pub counters: ConnectionCounters,
    pub malformed: usize,
    /// Set when this connection closes its own peer, for the match to report.
    pub dropped: Option<(ConnId, Dropped)>,
    baselines: SentViews<P::Fixed, P::Unit, P::Effect, NU, NX>,
    units: Assignment<NU>,
    effects: Assignment<NX>,
    priority: Priority<NU, NX>,
    events: EventRing<P::Event>,
    cues: Vec<Cue<P::Event>>,
    keyframe: Vec<u8>,
}

impl<R: Rules, P: Replicate<R>, const NU: usize, const NX: usize> Default
    for Connection<R, P, NU, NX>
{
    fn default() -> Self {
        Self {
            peer: None,
            inputs: InputBuffer::default(),
            counters: ConnectionCounters::default(),
            malformed: 0,
            dropped: None,
            baselines: SentViews::default(),
            units: Assignment::default(),
            effects: Assignment::default(),
            priority: Priority::default(),
            events: EventRing::default(),
            cues: Vec::with_capacity(MAX_PENDING_CUES),
            keyframe: vec![0; MAX_KEYFRAME],
        }
    }
}

impl<R: Rules, P: Replicate<R>, const NU: usize, const NX: usize> Connection<R, P, NU, NX> {
    pub(super) fn attach(
        &mut self,
        conn: ConnId,
        config: SessionConfig,
        now: Duration,
        camera: Option<QPos>,
    ) -> Option<ConnId> {
        // Each transport starts with a keyframe and fresh input and event sequence spaces.
        // A client reusing its session clears the old transport state before polling it.
        let old = self.detach();
        self.peer = Some(Peer {
            conn,
            config,
            last_received: now,
            last_active: now,
            input_seq: None,
            input_seen: 0,
            released: false,
            terminal: false,
            final_view: false,
            finished_notices: 0,
            last_finished_notice: None,
            camera,
            camera_seq: None,
            last_ack_progress: None,
            next: 0,
            keyframe: None,
            echo: None,
            last_echo: None,
        });
        self.inputs = InputBuffer::default();
        self.counters = ConnectionCounters::default();
        self.malformed = 0;
        self.dropped = None;
        self.units = Assignment::default();
        self.effects = Assignment::default();
        self.priority.clear();
        old
    }

    /// Release game-owned payloads as soon as the peer leaves. Keep the
    /// reserved buffers and final counters available while the slot is vacant.
    pub(super) fn detach(&mut self) -> Option<ConnId> {
        let peer = self.peer.take()?;
        self.baselines.clear();
        self.events.clear();
        self.cues.clear();
        Some(peer.conn)
    }

    fn receive(&mut self, tick: Tick, now: Duration, bytes: &[u8]) -> Result<(), Bad> {
        let peer = self
            .peer
            .as_mut()
            .expect("datagram dispatched to attached peer");
        // A delayed datagram from another match generation is simply discarded.
        if bytes.len() >= 3 && !peer.config.protocol.matches(bytes) {
            return Ok(());
        }
        let ack = if let Some(camera) = &mut peer.camera {
            let feedback = SpectatorFeedback::read(bytes, peer.config.protocol)?;
            if peer.camera_seq.is_none_or(|seq| newer(feedback.seq, seq)) {
                peer.camera_seq = Some(feedback.seq);
                *camera = feedback.focus;
            }
            feedback.ack
        } else {
            let packet = InputPacket::<P::Input, P::Press, P::Request>::read(
                bytes,
                peer.config.protocol,
                &peer.config.wire,
            )?;
            let header = packet.header;
            let distance = peer
                .input_seq
                .map(|latest| header.seq.wrapping_sub(latest) as i16);
            if distance.is_none_or(|distance| distance > 0) {
                let distance = distance.unwrap_or(1) as u32;
                peer.input_seq = Some(header.seq);
                peer.input_seen = peer.input_seen.checked_shl(distance).unwrap_or(0) | 1;
                self.counters.inputs_expected += u64::from(distance);
                self.counters.inputs_received += 1;
                if !packet.presses.is_empty()
                    || !packet.requests.is_empty()
                    || (header.sampled
                        && packet
                            .held
                            .first()
                            .is_some_and(|&held| !P::is_neutral(held)))
                {
                    peer.last_active = now;
                }
            } else if let Some(age) = distance.map(|distance| u32::from(distance.unsigned_abs()))
                && u64::from(age) < self.counters.inputs_expected
                && let Some(mask) = 1u64.checked_shl(age)
                && peer.input_seen & mask == 0
            {
                peer.input_seen |= mask;
                self.counters.inputs_received += 1;
            }
            // An unsampled window is a placeholder, never a released control.
            let held = if header.sampled {
                packet.held.as_slice()
            } else {
                self.counters.unsampled_inputs += 1;
                &[]
            };
            self.inputs
                .receive(tick, header.tick, held, &packet.presses, &packet.requests);
            if let Some(stamp) = header.stamp
                && peer.last_echo.is_none_or(|seq| newer(header.seq, seq))
            {
                peer.last_echo = Some(header.seq);
                peer.echo = Some((header.seq, stamp, now));
            }
            Some(header.ack)
        };
        peer.last_received = now;
        peer.released = false;
        let Some(ack) = ack else { return Ok(()) };
        self.baselines.acknowledge(ack, |baseline, units, effects| {
            self.units.acknowledge(baseline.seq, units);
            self.effects.acknowledge(baseline.seq, effects);
            if let Some(last) = baseline.last_event {
                self.events.acknowledge(last);
            }
            peer.last_ack_progress = Some(now);
            if let Some(pending) = &mut peer.keyframe
                && pending.seq == baseline.seq
            {
                pending.acknowledged = true;
            }
            peer.keyframe = peer.keyframe.filter(|pending| !pending.delivered());
        });
        Ok(())
    }

    pub fn datagram(&mut self, tick: Tick, now: Duration, bytes: &[u8]) {
        if self.receive(tick, now, bytes).is_err() {
            self.malformed += 1;
            self.counters.malformed += 1;
        }
    }

    pub fn collect(
        &mut self,
        transport: &mut impl ServerTransport,
        tick: Tick,
        outgoing: ReplicatedEvent<P::Event>,
    ) {
        let Some(peer) = &self.peer else { return };
        match outgoing {
            ReplicatedEvent::Cue(cue) => {
                if self.cues.len() < MAX_PENDING_CUES {
                    self.cues.push(cue);
                } else {
                    self.counters.cues_dropped += 1;
                }
            }
            ReplicatedEvent::Reliable(item) => {
                let mut trial = [0; EVENT_BUDGET];
                let mut trial = BitWriter::new(&mut trial);
                // Custom age fields may be narrower than the absolute snapshot tick.
                let oversized = item.write(tick, &mut trial, &peer.config.wire).is_err()
                    || trial.bits() + 23 > EVENT_BUDGET * 8;
                let mut send = |event: &Sequenced<P::Event>| {
                    send_event(transport, peer, event)?;
                    if self.counters.event_overflow == 0 {
                        let _ = writeln!(
                            std::io::stderr().lock(),
                            "warning: connection {} sent reliable event {} via overflow at tick {tick}",
                            peer.conn.0,
                            event.seq,
                        );
                    }
                    self.counters.event_overflow += 1;
                    Ok(())
                };
                let result = if oversized {
                    self.events.push_overflow(item, send)
                } else {
                    self.events.push(item, &mut send)
                };
                if result.is_err() {
                    self.drop_peer(transport, Dropped::EventQueueFull);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn snapshot(
        &mut self,
        transport: &mut impl ServerTransport,
        world: &R,
        mut audience: Audience<'_, R, P>,
        source: &mut Source<R, P>,
        views: &mut Views<R, P, NU, NX>,
        now: Duration,
        mut shadow: Option<&mut Decoded<R, P, NU, NX>>,
        terminal: bool,
    ) {
        let Some(peer) = &mut self.peer else { return };
        let ending = terminal && !peer.terminal;
        if ending {
            // No later snapshot can carry an unacknowledged event. Supersede
            // any earlier join keyframe, even if its ack is still in flight.
            if self
                .events
                .flush(|event| send_event(transport, peer, event))
                .is_err()
            {
                // The peer stays for the host's result; the next step tries again.
                return;
            }
            peer.terminal = true;
            if self.baselines.newest_tick() == Some(world.tick()) {
                // An explicit finish followed a send for this very tick.
                // A second sequence for the same tick would be malformed.
                if peer.keyframe.is_some() && !self.units.waits() && !self.effects.waits() {
                    // The keyframe under way already is the final view.
                    peer.final_view = true;
                    return;
                }
                peer.next = peer.next.wrapping_sub(1);
                peer.last_ack_progress = None;
            }
            peer.keyframe = None;
        } else if terminal && peer.keyframe.is_none() {
            self.finished_notice(transport, now, audience.flags(world));
            return;
        }
        let stats = transport.stats(peer.conn);
        let (margin, substituted) = if peer.camera.is_some() {
            (0, 0)
        } else {
            self.inputs.take_feedback()
        };
        let tick = world.tick();
        let stationary = !ending
            && (peer.camera.is_some() || terminal && peer.keyframe.is_some())
            && self
                .baselines
                .newest_tick()
                .is_some_and(|newest| tick <= newest);
        if let Some(keyframe) = peer.keyframe {
            if transport.keyframe_pending(peer.conn) {
                // The resend delay runs from when the transport lets go of it.
                peer.keyframe = Some(Keyframe {
                    last: now,
                    ..keyframe
                });
                self.drop_cues();
                return;
            }
            let resend = stats
                .rtt
                .map_or(Duration::ZERO, |rtt| rtt.saturating_mul(2))
                .max(Duration::from_millis(250));
            if stationary || now.saturating_sub(keyframe.first) < KEYFRAME_REPLACE {
                if now.saturating_sub(keyframe.last) >= resend {
                    let sent = transport
                        .send_frame(peer.conn, Channel::Keyframe, &self.keyframe[..keyframe.len])
                        .is_ok();
                    if sent || terminal {
                        peer.keyframe = Some(Keyframe {
                            last: now,
                            sends: keyframe.sends.saturating_sub(sent.into()),
                            ..keyframe
                        })
                        .filter(|pending| !pending.delivered());
                    }
                    if sent {
                        self.counters.keyframes += 1;
                        self.counters.keyframe_bytes += keyframe.len as u64;
                    } else if !terminal {
                        self.drop_peer(transport, Dropped::KeyframeSendFailed);
                    }
                }
                self.drop_cues();
                return;
            }
            peer.keyframe = None;
        }
        if stationary {
            self.drop_cues();
            return;
        }
        let seq = peer.next;
        source.clear();
        let flags = audience.fill(world, self.inputs.input_acks(), source);
        self.counters.duplicate_view_ids += (normalize(&mut source.units, Entity::net_id)
            + normalize(&mut source.effects, Entity::net_id))
            as u64;
        let (units, effects) = (&source.units, &source.effects);
        let Views {
            base,
            current,
            partial,
        } = views;
        current.fixed.clone_from(&source.fixed);
        if terminal {
            self.units
                .sync_last(seq, units, Entity::net_id, &mut current.units);
            self.effects
                .sync_last(seq, effects, Entity::net_id, &mut current.effects);
        } else {
            self.units
                .sync(seq, units, Entity::net_id, &mut current.units);
            self.effects
                .sync(seq, effects, Entity::net_id, &mut current.effects);
        }
        let answers = peer
            .last_ack_progress
            .is_some_and(|last| now.saturating_sub(last) < ACK_TIMEOUT);
        if answers && let Some((base_seq, base_tick)) = self.baselines.for_snapshot(seq, base) {
            for (slot, entity) in base.units.entities.iter().enumerate() {
                if current.units.entities[slot].is_none()
                    && let Some(entity) = entity
                {
                    current.units.despawned[slot] =
                        Some(audience.despawn(world, false, entity.net_id()));
                }
            }
            for (slot, entity) in base.effects.entities.iter().enumerate() {
                if current.effects.entities[slot].is_none()
                    && let Some(entity) = entity
                {
                    current.effects.despawned[slot] =
                        Some(audience.despawn(world, true, entity.net_id()));
                }
            }
            let echo = peer.echo.take().and_then(|(_, stamp, arrived)| {
                u8::try_from(now.saturating_sub(arrived).as_millis())
                    .ok()
                    .map(|held_ms| Echo { stamp, held_ms })
            });
            let header = SnapshotHeader {
                seq,
                base: base_seq,
                flags,
                tick,
                margin,
                substituted,
                echo,
            };
            let mut bytes = [0; MAX_DATAGRAM];
            let limit = bytes.len().min(usize::from(stats.max_datagram));
            let saved = self.priority.weights();
            match self.priority.encode(
                &mut bytes[..limit],
                peer.config.protocol,
                header,
                base_tick,
                base,
                current,
                source.focus,
                &self.events,
                &self.cues,
                &peer.config.wire,
                partial,
            ) {
                Ok(work) if terminal && work.deferred != 0 => {}
                Ok(work) => {
                    // An event's age can grow past the budget after admission.
                    // If even the first one missed, free that sequence on the
                    // reliable stream so later events can travel next time.
                    if work.last_event.is_none() {
                        let head =
                            self.events.iter().next().map(|event| {
                                send_event(transport, peer, event).map(|()| event.seq)
                            });
                        match head {
                            Some(Ok(seq)) => {
                                self.events.acknowledge(seq);
                                self.counters.event_overflow += 1;
                            }
                            Some(Err(_)) => {
                                self.drop_peer(transport, Dropped::EventQueueFull);
                                return;
                            }
                            None => {}
                        }
                    }
                    let payload = &bytes[..work.length];
                    if let Some(decoded) = shadow.as_deref_mut() {
                        let decoded_header = read_snapshot_into(
                            payload,
                            peer.config.protocol,
                            base_tick,
                            base,
                            &peer.config.wire,
                            decoded,
                        )
                        .expect("server snapshot must decode");
                        assert_eq!(decoded_header, header);
                        assert!(
                            partial.same(&decoded.view),
                            "server baseline must equal decoded snapshot"
                        );
                    }
                    if transport.send_datagram(peer.conn, payload).is_ok() {
                        if terminal {
                            // Keep the usual flags and cues when a complete delta
                            // fits. Its reliable copy uses the same sequence.
                            self.record_snapshot(work);
                            self.send_keyframe(transport, now, tick, views, shadow);
                            return;
                        }
                        peer.next = seq.wrapping_add(1);
                        self.baselines.insert(seq, tick, partial, work.last_event);
                        self.record_snapshot(work);
                    } else {
                        self.priority.restore_weights(saved);
                        self.counters.send_dropped += 1;
                        self.drop_cues();
                        if terminal {
                            self.send_keyframe(transport, now, tick, views, shadow);
                        }
                    }
                    return;
                }
                Err(SnapshotFull::Checkpoint) => self.counters.checkpoint_overflow += 1,
                Err(SnapshotFull::Body) => self.counters.body_overflow += 1,
            }
        }

        self.drop_cues();
        self.send_keyframe(transport, now, tick, views, shadow);
    }

    /// The final keyframe has no room for flags, and the datagram that has them can be lost or
    /// not sent at all. The client holds the final view by now, so it reads no more than the flags
    /// of a datagram with that view's sequence.
    fn finished_notice(
        &mut self,
        transport: &mut impl ServerTransport,
        now: Duration,
        flags: SnapshotFlags,
    ) {
        let Some(peer) = &mut self.peer else { return };
        if !flags.finished
            || !peer.final_view
            || peer.finished_notices == FINISHED_NOTICES
            || peer
                .last_finished_notice
                .is_some_and(|last| now.saturating_sub(last) < FINISHED_NOTICE_INTERVAL)
        {
            return;
        }
        let seq = peer.next.wrapping_sub(1);
        let header = SnapshotHeader {
            seq,
            base: seq.wrapping_sub(1),
            flags,
            // Not read, and the match can end at tick zero, which no snapshot can name.
            tick: 1,
            margin: 0,
            substituted: 0,
            echo: None,
        };
        let mut bytes = [0; 16];
        let mut w = BitWriter::new(&mut bytes);
        if header.write(&mut w, peer.config.protocol, 0).is_ok() {
            peer.last_finished_notice = Some(now);
            if transport.send_datagram(peer.conn, w.finish()).is_ok() {
                peer.finished_notices += 1;
            } else {
                self.counters.send_dropped += 1;
            }
        }
    }

    fn send_keyframe(
        &mut self,
        transport: &mut impl ServerTransport,
        now: Duration,
        tick: Tick,
        views: &mut Views<R, P, NU, NX>,
        shadow: Option<&mut Decoded<R, P, NU, NX>>,
    ) {
        let peer = self.peer.as_mut().expect("keyframe peer");
        let seq = peer.next;
        let view = &mut *views.current;
        view.units.despawned.fill(None);
        view.effects.despawned.fill(None);
        let Ok(len) = write_keyframe(
            &mut self.keyframe,
            peer.config.protocol.version,
            seq,
            tick,
            view,
            &peer.config.wire,
        ) else {
            // After the end the peer stays attached for the host's result.
            if !peer.terminal {
                self.drop_peer(transport, Dropped::KeyframeTooLarge);
            }
            return;
        };
        let bytes = &self.keyframe[..len];
        if let Some(decoded) = shadow {
            let (decoded_seq, decoded_tick) = read_keyframe_into(
                bytes,
                peer.config.protocol.version,
                &peer.config.wire,
                decoded,
            )
            .expect("server keyframe must decode");
            assert_eq!((decoded_seq, decoded_tick), (seq, tick));
            assert!(
                view.same(&decoded.view),
                "keyframe baseline must equal decoded view"
            );
        }
        let sent = transport
            .send_frame(peer.conn, Channel::Keyframe, bytes)
            .is_ok();
        if !sent && !peer.terminal {
            self.drop_peer(transport, Dropped::KeyframeSendFailed);
            return;
        }
        let sent_view = &mut *views.base;
        let completes = self.baselines.get(seq, sent_view) && !sent_view.same(view);
        // A final keyframe that failed to go out waits for the next resend.
        self.baselines.clear();
        self.baselines.insert(seq, tick, view, None);
        self.priority.clear();
        peer.next = seq.wrapping_add(1);
        peer.final_view = peer.terminal;
        peer.keyframe = Some(Keyframe {
            seq,
            first: now,
            last: now,
            len,
            acknowledged: false,
            sends: if completes {
                COMPLETING_SENDS - u8::from(sent)
            } else {
                0
            },
        });
        if sent {
            self.counters.keyframes += 1;
            self.counters.keyframe_bytes += len as u64;
        }
    }

    /// Close this connection's peer and leave the cause for the match to report.
    pub(super) fn drop_peer(&mut self, transport: &mut impl ServerTransport, cause: Dropped) {
        if let Some(conn) = self.detach() {
            transport.close(conn, cause.code(), cause.reason());
            self.dropped = Some((conn, cause));
        }
    }

    pub(super) fn link(&self) -> Option<SeatLink> {
        self.peer.as_ref().map(|peer| SeatLink {
            conn: peer.conn,
            last_received: peer.last_received,
            last_active: peer.last_active,
            input_sequence: peer.input_seq,
        })
    }

    /// Restart the silence timers, as when the match starts.
    pub(super) fn touch(&mut self, now: Duration) {
        if let Some(peer) = &mut self.peer {
            peer.last_received = now;
            peer.last_active = now;
            peer.released = false;
        }
    }

    fn drop_cues(&mut self) {
        self.counters.cues_dropped += self.cues.len() as u64;
        self.cues.clear();
    }

    fn record_snapshot(&mut self, work: SnapshotWork) {
        self.counters.snapshots += 1;
        self.counters.snapshot_bytes += work.length as u64;
        self.counters.last_snapshot_bytes = work.length;
        for (total, bits) in self
            .counters
            .section_bits
            .iter_mut()
            .zip(work.sections.bits())
        {
            *total += bits as u64;
        }
        self.counters.deferred += work.deferred as u64;
        self.counters.cues_dropped += work.cues_dropped as u64;
        self.cues.clear();
    }
}

#[test]
fn a_vacant_seat_keeps_counters_but_no_snapshot_or_pending_events() {
    use crate::{
        tests::{CONFIG, authority},
        transport::MemServer,
    };

    let remaining = [false, true].map(|timeout| {
        let mut game = authority(1, false, false);
        let mut server = MemServer::for_attached_sessions();
        let (conn, _client) = server.connect();
        game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
        game.advance(&mut server, Duration::ZERO);
        let seat = &mut game.seats[0];
        seat.collect(
            &mut server,
            1,
            ReplicatedEvent::Cue(Cue {
                item: crate::event_ring::Timed { tick: 1, event: 42 },
                priority: 1.0,
            }),
        );
        assert_eq!(seat.cues.len(), 1);
        assert_eq!(seat.baselines.newest_tick(), Some(1));
        assert!(seat.events.iter().next().is_some());

        if timeout {
            game.seats[0].drop_peer(&mut server, Dropped::InputTimeout);
        } else {
            assert!(game.detach(conn));
        }
        let seat = &game.seats[0];
        assert!(seat.peer.is_none());
        assert_eq!(seat.counters.keyframes, 1);
        (
            seat.baselines.newest_tick(),
            seat.events.iter().count(),
            seat.cues.len(),
        )
    });
    assert_eq!(remaining, [(None, 0, 0); 2]);
}
