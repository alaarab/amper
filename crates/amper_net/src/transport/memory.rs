use super::{
    admission::{Control, ControlIngress, PROTOCOL_ERROR},
    *,
};
use arrayvec::ArrayVec;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    net::{Ipv4Addr, SocketAddrV4},
    rc::Rc,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    ToServer,
    ToClient,
}

/// A synchronous hook input. A hook can keep its own seeded RNG or link state.
pub struct MemPacket<'a> {
    pub conn: ConnId,
    pub direction: Direction,
    pub now: Duration,
    pub sequence: u64,
    /// `None` is a datagram. Control remains ordered even with varying delays.
    pub channel: Option<Channel>,
    pub payload: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemAction {
    DeliverAfter(Duration),
    Drop,
    /// Send a second datagram, with both times relative to the send time.
    Duplicate {
        first: Duration,
        second: Duration,
    },
}

/// Stands in for a reliable stream's flow-control window: what a server can
/// still send once a client has stopped reading.
const STREAM_WINDOW: usize = 1024 * 1024;

type Impairment = Box<dyn FnMut(MemPacket<'_>) -> MemAction>;

enum Payload {
    Datagram(usize),
    Frame(Channel, usize),
}

struct Scheduled {
    order: (Duration, u64),
    payload: Payload,
    len: usize,
}

struct Inbox {
    // Descending delivery order lets the receiver pop from the end.
    pending: Vec<Scheduled>,
    datagrams: Vec<[u8; MAX_DATAGRAM]>,
    free: ArrayVec<usize, DATAGRAM_QUEUE>,
    frames: Vec<u8>,
    frame_bytes: usize,
    control_due: Duration,
    close: Option<(Duration, Close)>,
}

impl Default for Inbox {
    fn default() -> Self {
        Self {
            pending: Vec::with_capacity(DATAGRAM_QUEUE + FRAME_QUEUE_BYTES / 3),
            datagrams: vec![[0; MAX_DATAGRAM]; DATAGRAM_QUEUE],
            free: (0..DATAGRAM_QUEUE).rev().collect(),
            frames: Vec::with_capacity(FRAME_QUEUE_BYTES),
            frame_bytes: 0,
            control_due: Duration::ZERO,
            close: None,
        }
    }
}

impl Inbox {
    fn schedule(&mut self, order: (Duration, u64), channel: Option<Channel>, bytes: &[u8]) {
        let payload = if let Some(channel) = channel {
            let offset = self.frames.len();
            self.frames.extend_from_slice(bytes);
            self.frame_bytes += bytes.len() + 3;
            Payload::Frame(channel, offset)
        } else {
            let slot = self.free.pop().expect("datagram capacity checked");
            self.datagrams[slot][..bytes.len()].copy_from_slice(bytes);
            Payload::Datagram(slot)
        };
        let index = self.pending.partition_point(|packet| packet.order > order);
        self.pending.insert(
            index,
            Scheduled {
                order,
                payload,
                len: bytes.len(),
            },
        );
    }

    fn drain(
        &mut self,
        now: Duration,
        mut sink: impl FnMut((Duration, u64), Received<'_>) -> Result<Option<Duration>, Close>,
    ) -> Result<bool, Close> {
        while self
            .pending
            .last()
            .is_some_and(|packet| packet.order.0 <= now)
        {
            let packet = self.pending.pop().expect("due packet");
            match packet.payload {
                Payload::Datagram(slot) => {
                    self.free.push(slot);
                    sink(
                        packet.order,
                        Received::Datagram(&self.datagrams[slot][..packet.len]),
                    )?;
                }
                Payload::Frame(channel, offset) => {
                    let end = offset + packet.len;
                    let held = sink(
                        packet.order,
                        Received::Frame(channel, &self.frames[offset..end]),
                    )?;
                    if let Some(until) = held {
                        // The receiver has no room for this control frame yet.
                        // It and the control frames behind it stay queued, in
                        // order, as a stream the receiver stopped reading.
                        self.control_due = self.control_due.max(until);
                        for scheduled in &mut self.pending {
                            if matches!(scheduled.payload, Payload::Frame(Channel::Control, _)) {
                                scheduled.order.0 = scheduled.order.0.max(until);
                            }
                        }
                        self.pending.push(Scheduled {
                            order: (until, packet.order.1),
                            ..packet
                        });
                        self.pending
                            .sort_unstable_by_key(|packet| std::cmp::Reverse(packet.order));
                        continue;
                    }
                    self.frame_bytes -= packet.len + 3;
                    if packet.len != 0 {
                        self.frames.copy_within(end.., offset);
                        self.frames.truncate(self.frames.len() - packet.len);
                        for scheduled in &mut self.pending {
                            if let Payload::Frame(_, next) = &mut scheduled.payload
                                && *next >= end
                            {
                                *next -= packet.len;
                            }
                        }
                    }
                }
            }
        }
        if let Some((due, close)) = self.close
            && due <= now
            && self.pending.is_empty()
        {
            self.close = None;
            sink((due, u64::MAX), Received::Closed(close))?;
            return Ok(true);
        }
        Ok(false)
    }
}

struct Link {
    conn: ConnId,
    now: Rc<Cell<Duration>>,
    sequence: u64,
    opened: bool,
    open_time: Duration,
    control: ControlIngress,
    /// The sequence of the control frame last held back for its budget, so a
    /// held frame is counted once however often it is offered.
    delayed: Option<u64>,
    closed: bool,
    to_server: Inbox,
    to_client: Inbox,
    client: TransportStats,
    server: TransportStats,
    impair: Impairment,
    keepalive: ArrayVec<u8, MAX_DATAGRAM>,
    /// When the client last sent a datagram, on the virtual clock.
    client_sent: Duration,
    /// When the client last polled, on the virtual clock.
    client_polled: Duration,
    keepalive_limit: Duration,
    keepalive_interval: Duration,
    /// The instant of the server's latest reliable sends and their bytes.
    burst_at: Duration,
    burst_bytes: usize,
    /// Set once the link models a client that cannot stop reading.
    unpolled_frame_cap: Option<usize>,
}

impl Link {
    fn send(
        &mut self,
        direction: Direction,
        channel: Option<Channel>,
        payload: &[u8],
    ) -> Result<(), SendError> {
        if self.closed {
            return Err(SendError::Closed);
        }
        if direction == Direction::ToServer && channel == Some(Channel::Keyframe) {
            return Err(SendError::InvalidChannel);
        }
        let (inbox, stats) = match direction {
            Direction::ToServer => (&mut self.to_server, &mut self.client),
            Direction::ToClient => (&mut self.to_client, &mut self.server),
        };
        let limit = channel.map_or(stats.max_datagram.into(), Channel::max_frame);
        if payload.len() > limit {
            return Err(SendError::TooLarge);
        }
        let frame_cost = payload.len() + 3;
        if channel.is_none() && inbox.free.is_empty() {
            stats.datagrams_dropped_local += 1;
            return Err(SendError::Full);
        }
        if channel.is_some() {
            let overflow = match direction {
                // The server's receive queue.
                Direction::ToServer => (inbox.frame_bytes + frame_cost > FRAME_QUEUE_BYTES)
                    .then_some(Close::from_code(3)),
                Direction::ToClient => {
                    // The server's send queue empties as the clock moves on.
                    if self.burst_at != self.now.get() {
                        (self.burst_at, self.burst_bytes) = (self.now.get(), 0);
                    }
                    self.burst_bytes += frame_cost;
                    let held = inbox.frame_bytes + frame_cost;
                    if self.burst_bytes > FRAME_QUEUE_BYTES {
                        Some(Close::from_code(3))
                    } else if let Some(cap) = self.unpolled_frame_cap {
                        // A client that cannot stop reading closes at its cap.
                        (held > cap).then_some(Close::from_code(close_code::RECEIVE_QUEUE_OVERFLOW))
                    } else {
                        // A client that stops reading fills its queue, then the
                        // stream's window, then the server's send queue.
                        (held > 2 * FRAME_QUEUE_BYTES + STREAM_WINDOW)
                            .then_some(Close::from_code(3))
                    }
                }
            };
            if let Some(close) = overflow {
                self.close(close);
                return Err(SendError::Full);
            }
        }

        if direction == Direction::ToServer && channel.is_none() {
            self.client_sent = self.now.get();
        }
        let action = (self.impair)(MemPacket {
            conn: self.conn,
            direction,
            now: self.now.get(),
            sequence: self.sequence,
            channel,
            payload,
        });
        stats.sent(payload.len(), channel.is_none());
        let (delay, duplicate) = match action {
            MemAction::DeliverAfter(delay) => (delay, None),
            MemAction::Drop if channel.is_none() => {
                self.sequence += 1;
                return Ok(());
            }
            MemAction::Drop => (Duration::ZERO, None),
            MemAction::Duplicate { first, second } => (first, channel.is_none().then_some(second)),
        };

        let mut due = self.now.get().saturating_add(delay);
        if channel == Some(Channel::Control) {
            due = due.max(inbox.control_due);
            inbox.control_due = due;
        }
        inbox.schedule((due, self.sequence), channel, payload);
        self.sequence += 1;
        if let Some(delay) = duplicate.filter(|_| !inbox.free.is_empty()) {
            inbox.schedule(
                (self.now.get().saturating_add(delay), self.sequence),
                None,
                payload,
            );
            self.sequence += 1;
        }
        Ok(())
    }

    /// Stands in for a client IO thread, which keeps sending the keepalive
    /// while the game is silent.
    fn keep_alive(&mut self) {
        if !self.closed
            && !self.keepalive.is_empty()
            && self.now.get().saturating_sub(self.client_sent) >= self.keepalive_interval
            && self.now.get().saturating_sub(self.client_polled) <= self.keepalive_limit
        {
            let payload = self.keepalive.clone();
            let _ = self.send(Direction::ToServer, None, &payload);
        }
    }

    fn close(&mut self, close: Close) {
        if !self.closed {
            self.closed = true;
            for inbox in [&mut self.to_client, &mut self.to_server] {
                // Deliver all scheduled traffic before reporting closure.
                let due = inbox
                    .pending
                    .first()
                    .map_or(self.now.get(), |packet| packet.order.0);
                inbox.close = Some((due.max(self.now.get()), close));
            }
        }
    }

    fn poll_client(&mut self, sink: &mut dyn FnMut(Received<'_>, Duration)) {
        self.client_polled = self.now.get();
        let stats = &mut self.client;
        let now = self.now.get();
        let _ = self.to_client.drain(now, |(arrival, _), event| {
            match event {
                Received::Datagram(bytes) => stats.received(bytes.len(), true),
                Received::Frame(_, bytes) => stats.received(bytes.len(), false),
                Received::Closed(_) => (),
            }
            sink(event, now.saturating_sub(arrival));
            Ok(None)
        });
    }

    fn poll_server(&mut self, sink: &mut dyn FnMut(ConnId, ServerEvent<'_>)) -> bool {
        let conn = self.conn;
        let now = self.now.get();
        let mut replies = Vec::new();
        let drained = self.to_server.drain(now, |(arrival, sequence), event| {
            let elapsed = arrival - self.open_time;
            if !matches!(event, Received::Closed(_)) && self.control.expired(elapsed) {
                return Err(PROTOCOL_ERROR);
            }
            let event = match event {
                Received::Datagram(bytes) if self.control.joined() => {
                    self.server.received(bytes.len(), true);
                    ServerEvent::Datagram(bytes)
                }
                Received::Datagram(_) => {
                    self.server.datagrams_dropped_inbound += 1;
                    return Ok(None);
                }
                Received::Frame(Channel::Control, bytes) => {
                    match self.control.receive(elapsed, bytes, || Ok(()))? {
                        Control::Deliver => {
                            self.server.received(bytes.len(), false);
                            ServerEvent::Frame(Channel::Control, bytes)
                        }
                        Control::Consumed => return Ok(None),
                        Control::Wait(ready) => {
                            if self.delayed != Some(sequence) {
                                self.delayed = Some(sequence);
                                self.server.control_frames_delayed_inbound += 1;
                            }
                            // Even if the wait ended before this poll, every control
                            // frame behind this one must observe the same delay.
                            return Ok(Some(self.open_time + ready));
                        }
                        outcome => {
                            self.server.control_frames_dropped_inbound += 1;
                            if let Control::Reply(body) = outcome {
                                replies.push(body);
                            }
                            return Ok(None);
                        }
                    }
                }
                Received::Frame(Channel::Keyframe, _) => return Err(PROTOCOL_ERROR),
                Received::Closed(close) => ServerEvent::Closed(close),
            };
            sink(conn, event);
            Ok(None)
        });

        let closed = match drained {
            Ok(true) => return false,
            Ok(false) if self.control.expired(self.now.get() - self.open_time) => {
                Some(PROTOCOL_ERROR)
            }
            Ok(false) => replies.into_iter().find_map(|body| {
                match self.send(Direction::ToClient, Some(Channel::Control), &body) {
                    Ok(()) | Err(SendError::Closed) => None,
                    Err(SendError::Full) => Some(Close::from_code(3)),
                    Err(SendError::TooLarge | SendError::InvalidChannel) => Some(PROTOCOL_ERROR),
                }
            }),
            Err(close) => Some(close),
        };
        if let Some(close) = closed {
            self.close(close);
            sink(conn, ServerEvent::Closed(close));
            return false;
        }
        true
    }
}

/// One client on a virtual-time link. Move time forward with [MemServer::advance_to].
pub struct MemTransport(Rc<RefCell<Link>>);

impl MemTransport {
    pub fn pair(policy: ControlPolicy) -> (Self, MemServer) {
        let mut server = MemServer::new(policy);
        let (_, client) = server.connect();
        (client, server)
    }
}

impl Transport for MemTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Memory
    }

    fn is_open(&self) -> bool {
        !self.0.borrow().closed
    }

    fn max_datagram(&self) -> usize {
        self.stats().max_datagram.into()
    }

    fn send_datagram(&mut self, payload: &[u8]) -> Result<(), SendError> {
        self.0.borrow_mut().send(Direction::ToServer, None, payload)
    }

    fn send_frame(&mut self, channel: Channel, payload: &[u8]) -> Result<(), SendError> {
        self.0
            .borrow_mut()
            .send(Direction::ToServer, Some(channel), payload)
    }

    fn poll(&mut self, sink: &mut dyn FnMut(Received<'_>)) {
        self.poll_timed(&mut |message, _| sink(message));
    }

    fn poll_timed(&mut self, sink: &mut dyn FnMut(Received<'_>, Duration)) {
        self.0.borrow_mut().poll_client(sink);
    }

    fn stats(&self) -> TransportStats {
        self.0.borrow().client
    }

    fn close(&mut self, code: u16, _reason: &str) {
        self.0.borrow_mut().close(Close::from_code(code));
    }

    fn set_keepalive(&mut self, payload: &[u8]) {
        let mut link = self.0.borrow_mut();
        link.keepalive.clear();
        if link.keepalive.try_extend_from_slice(payload).is_err() {
            link.keepalive.clear();
        }
    }

    fn set_keepalive_limit(&mut self, limit: Duration) {
        self.0.borrow_mut().keepalive_limit = limit;
    }

    fn set_keepalive_interval(&mut self, interval: Duration) {
        self.0.borrow_mut().keepalive_interval = keepalive_interval(interval);
    }

    /// Makes the link model a browser WebSocket, which cannot stop reading:
    /// unpolled reliable bytes past the cap close it with code 7. Without a
    /// cap it models a transport that stops reading its control stream.
    fn set_unpolled_frame_cap(&mut self, bytes: usize) {
        self.0.borrow_mut().unpolled_frame_cap = Some(bytes.max(FRAME_QUEUE_BYTES));
    }
}

impl Drop for MemTransport {
    fn drop(&mut self) {
        self.0.borrow_mut().close(Close::CONNECTION_LOST);
    }
}

/// In-process server for deterministic tests and simulations. All links share
/// one virtual clock and are polled in connection ID order.
pub struct MemServer {
    policy: Option<ControlPolicy>,
    now: Rc<Cell<Duration>>,
    sequence: u64,
    links: BTreeMap<ConnId, Rc<RefCell<Link>>>,
    /// Final stats of the connections the last poll removed.
    retired: Vec<(ConnId, TransportStats)>,
}

impl MemServer {
    pub fn new(policy: ControlPolicy) -> Self {
        Self::with_policy(Some(policy))
    }

    /// A server for engine simulations whose sessions are attached directly
    /// to the match and have no application control protocol.
    pub fn for_attached_sessions() -> Self {
        Self::with_policy(None)
    }

    fn with_policy(policy: Option<ControlPolicy>) -> Self {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        Self {
            policy,
            now: Rc::default(),
            sequence: 0,
            links: BTreeMap::new(),
            retired: Vec::with_capacity(8),
        }
    }

    pub fn connect(&mut self) -> (ConnId, MemTransport) {
        self.connect_with(MAX_DATAGRAM, |_| MemAction::DeliverAfter(Duration::ZERO))
    }

    /// Connect a session the caller attaches directly to the match in-process.
    pub fn connect_attached(&mut self) -> (ConnId, MemTransport) {
        self.connect_attached_with(MAX_DATAGRAM, |_| MemAction::DeliverAfter(Duration::ZERO))
    }

    /// An impairment hook may delay any packet and drop or duplicate datagrams.
    /// To model reliable retransmission, return the total delivery delay.
    pub fn connect_with(
        &mut self,
        max_datagram: usize,
        impair: impl FnMut(MemPacket<'_>) -> MemAction + 'static,
    ) -> (ConnId, MemTransport) {
        self.open_link(max_datagram, impair, false)
    }

    /// Connect a directly attached session with the given impairment hook.
    pub fn connect_attached_with(
        &mut self,
        max_datagram: usize,
        impair: impl FnMut(MemPacket<'_>) -> MemAction + 'static,
    ) -> (ConnId, MemTransport) {
        self.open_link(max_datagram, impair, true)
    }

    fn open_link(
        &mut self,
        max_datagram: usize,
        impair: impl FnMut(MemPacket<'_>) -> MemAction + 'static,
        attached: bool,
    ) -> (ConnId, MemTransport) {
        #[cfg(feature = "heap-scopes")]
        amper_client_core::heap_scope!(Net);
        self.sequence += 1;
        let conn = ConnId(self.sequence);
        let stats =
            TransportStats::new(TransportKind::Memory, max_datagram.min(MAX_DATAGRAM) as u16);
        let link = Rc::new(RefCell::new(Link {
            conn,
            now: Rc::clone(&self.now),
            sequence: 0,
            opened: false,
            open_time: self.now.get(),
            control: ControlIngress::new(self.policy.clone(), attached),
            delayed: None,
            closed: false,
            to_server: Inbox::default(),
            to_client: Inbox::default(),
            client: stats,
            server: stats,
            impair: Box::new(impair),
            keepalive: ArrayVec::new(),
            client_sent: self.now.get(),
            client_polled: self.now.get(),
            keepalive_limit: KEEPALIVE_LIMIT,
            keepalive_interval: KEEPALIVE,
            burst_at: self.now.get(),
            burst_bytes: 0,
            unpolled_frame_cap: None,
        }));
        self.links.insert(conn, link.clone());
        (conn, MemTransport(link))
    }

    /// Advance all links to a monotonic time on the caller's virtual clock.
    /// A client that has sent no datagram for [KEEPALIVE] sends its keepalive
    /// here, as a native client's IO thread would while its game thread stalls.
    pub fn advance_to(&mut self, now: Duration) {
        assert!(
            now >= self.now.get(),
            "memory transport clock moved backwards"
        );
        // Retired links can still have delayed deliveries in their client inbox.
        self.now.set(now);
        for link in self.links.values() {
            link.borrow_mut().keep_alive();
        }
    }
}

impl MemTransport {
    /// Supply the latency estimate that a simulated transport learned during connection setup.
    pub fn set_rtt(&mut self, rtt: Duration) {
        let mut link = self.0.borrow_mut();
        link.client.rtt = Some(rtt);
        link.server.rtt = Some(rtt);
    }
}

impl ServerTransport for MemServer {
    fn player(&self, conn: ConnId) -> Option<amper_accounts::ticket::Player> {
        self.links.get(&conn)?.borrow().control.player.clone()
    }
    fn login(&self, conn: ConnId) -> Option<amper_accounts::ticket::LoginId> {
        self.links.get(&conn)?.borrow().control.login
    }
    fn keyframe_pending(&self, conn: ConnId) -> bool {
        self.links.get(&conn).is_some_and(|link| {
            link.borrow()
                .to_client
                .pending
                .iter()
                .any(|packet| matches!(packet.payload, Payload::Frame(Channel::Keyframe, _)))
        })
    }

    fn poll(&mut self, sink: &mut dyn FnMut(ConnId, ServerEvent<'_>)) {
        self.retired.clear();
        let retired = &mut self.retired;
        self.links.retain(|&conn, link| {
            let mut link = link.borrow_mut();
            if !link.opened {
                link.opened = true;
                let peer = SocketAddrV4::new(Ipv4Addr::LOCALHOST, conn.0 as u16).into();
                sink(conn, ServerEvent::Opened { peer });
            }
            let open = link.poll_server(sink);
            if !open {
                retired.push((conn, link.server));
            }
            open
        });
    }

    fn send_datagram(&mut self, conn: ConnId, payload: &[u8]) -> Result<(), SendError> {
        self.links
            .get(&conn)
            .ok_or(SendError::Closed)?
            .borrow_mut()
            .send(Direction::ToClient, None, payload)
    }

    fn send_frame(
        &mut self,
        conn: ConnId,
        channel: Channel,
        payload: &[u8],
    ) -> Result<(), SendError> {
        self.links
            .get(&conn)
            .ok_or(SendError::Closed)?
            .borrow_mut()
            .send(Direction::ToClient, Some(channel), payload)
    }

    fn close(&mut self, conn: ConnId, code: u16, _reason: &str) {
        if let Some(link) = self.links.get(&conn) {
            link.borrow_mut().close(Close::from_code(code));
        }
    }

    fn stats(&self, conn: ConnId) -> TransportStats {
        self.links
            .get(&conn)
            .map(|link| link.borrow().server)
            .or_else(|| {
                self.retired
                    .iter()
                    .find(|(retired, _)| *retired == conn)
                    .map(|&(_, stats)| stats)
            })
            .unwrap_or(TransportStats::new(TransportKind::Memory, 0))
    }
}

impl Drop for MemServer {
    fn drop(&mut self) {
        for link in self.links.values() {
            link.borrow_mut().close(Close::from_code(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retired_connection_delivers_its_last_delayed_frame_then_close() {
        let mut server = MemServer::for_attached_sessions();
        let delay = Duration::from_secs(1);
        let (id, mut client) =
            server.connect_with(MAX_DATAGRAM, move |_| MemAction::DeliverAfter(delay));
        server.send_frame(id, Channel::Control, b"bye").unwrap();
        server.close(id, close_code::NORMAL, "");
        server.poll(&mut |_, _| {});
        assert!(server.links.is_empty());
        client.poll(&mut |_| panic!("arrived early"));

        server.advance_to(delay + delay);
        let mut events = Vec::new();
        client.poll_timed(&mut |event, age| {
            assert_eq!(age, delay);
            events.push(match event {
                Received::Frame(Channel::Control, b"bye") => "bye",
                Received::Closed(close) if close.code == close_code::NORMAL => "close",
                _ => panic!("unexpected delivery"),
            });
        });
        assert_eq!(events, ["bye", "close"]);
        client.poll(&mut |_| panic!("delivered twice"));
    }

    #[test]
    fn a_closed_connection_keeps_its_stats_until_the_following_poll() {
        let mut server = MemServer::for_attached_sessions();
        let (conn, mut client) = server.connect();
        server.poll(&mut |_, _| {});
        client.send_datagram(&[1, 2, 3]).unwrap();
        client.close(0, "done");
        let mut closed = false;
        server.poll(&mut |_, event| closed |= matches!(event, ServerEvent::Closed(_)));
        assert!(closed);
        let last = server.stats(conn);
        assert_eq!((last.datagrams_received, last.bytes_received), (1, 3));
        assert_eq!(last.max_datagram, MAX_DATAGRAM as u16);

        server.poll(&mut |_, _| {});
        assert_eq!(
            server.stats(conn),
            TransportStats::new(TransportKind::Memory, 0)
        );
    }

    #[test]
    fn unlisted_first_control_kinds_close_with_protocol_error() {
        let mut server = MemServer::new(test_policy(&[]));
        for frame in [[1, 9], [1, 32]] {
            let (id, mut client) = server.connect();
            client.send_frame(Channel::Control, &frame).unwrap();
            let mut closed = None;
            server.poll(&mut |conn, event| {
                assert_eq!(conn, id);
                match event {
                    ServerEvent::Opened { .. } => (),
                    ServerEvent::Closed(close) => closed = Some(close),
                    other => panic!("unlisted first control reached the app: {other:?}"),
                }
            });
            assert_eq!(closed, Some(Close::from_code(2)));
            let mut closed = None;
            client.poll(&mut |event| match event {
                Received::Closed(close) => closed = Some(close),
                other => panic!("unexpected client event: {other:?}"),
            });
            assert_eq!(closed, Some(Close::from_code(2)));
        }
    }

    #[test]
    fn compatibility_preface_leaves_additional_first_kinds_in_charge_of_admission() {
        use crate::status::Compat;

        let compat = Compat {
            protocol: 4,
            fingerprint: [0x5a; 32],
        };
        let mut server = MemServer::new(test_policy(&[9]).with_compat(compat));
        let (id, mut client) = server.connect();

        // Spell out the wire contract independently of the Join encoder.
        let mut preface = b"AMPERC01\0\0\0\x04".to_vec();
        preface.extend_from_slice(&[0x5a; 32]);
        client.send_frame(Channel::Control, &preface).unwrap();
        client.send_datagram(b"before").unwrap();
        server.poll(&mut |_, event| {
            assert!(matches!(event, ServerEvent::Opened { .. }), "{event:?}");
        });

        client.send_frame(Channel::Control, &[4, 9, 5]).unwrap();
        client.send_datagram(b"after").unwrap();
        let mut events = Vec::new();
        server.poll(&mut |_, event| match event {
            ServerEvent::Frame(Channel::Control, frame) => events.push(frame.to_vec()),
            ServerEvent::Datagram(body) => events.push(body.to_vec()),
            _ => panic!("unexpected event after admission: {event:?}"),
        });
        assert_eq!(events, [vec![4, 9, 5], b"after".to_vec()]);
        // A preface the link consumed is not a drop, which a game may treat as a flood.
        assert_eq!(server.stats(id).control_frames_dropped_inbound, 0);
    }

    #[test]
    fn listed_first_control_kinds_reach_the_app_and_chat_gets_a_refusal() {
        let mut policy = test_policy(&[9, 32]);
        policy.chat_refused = Some(|chat| bytes::Bytes::copy_from_slice(&[1, 7, chat[2]]));
        let mut server = MemServer::new(policy);
        for first in [[1, 9], [1, 32]] {
            let (id, mut client) = server.connect();
            client.send_frame(Channel::Control, &first).unwrap();
            for sequence in 0..6 {
                client
                    .send_frame(Channel::Control, &[1, 6, sequence])
                    .unwrap();
            }
            let mut opened = false;
            let mut frames = Vec::new();
            server.poll(&mut |conn, event| {
                assert_eq!(conn, id);
                match event {
                    ServerEvent::Opened { .. } => opened = true,
                    ServerEvent::Frame(Channel::Control, body) => {
                        assert!(opened);
                        frames.push(body.to_vec());
                    }
                    other => panic!("unexpected server event: {other:?}"),
                }
            });
            assert_eq!(frames[0], first);
            assert_eq!(
                frames[1..],
                (0..5)
                    .map(|sequence| vec![1, 6, sequence])
                    .collect::<Vec<_>>()
            );
            assert_eq!(server.stats(id).control_frames_dropped_inbound, 1);

            let mut refused = false;
            client.poll(&mut |event| {
                assert_eq!(event, Received::Frame(Channel::Control, &[1, 7, 5]));
                assert!(!std::mem::replace(&mut refused, true));
            });
            assert!(refused);
            client.close(0, "");
            server.poll(&mut |_, _| {});
        }
    }

    /// Polls the server at `now` and returns the third byte of each control frame.
    fn control_at(server: &mut MemServer, now: Duration) -> Vec<u8> {
        server.advance_to(now);
        let mut bodies = Vec::new();
        server.poll(&mut |_, event| match event {
            ServerEvent::Opened { .. } => (),
            ServerEvent::Frame(Channel::Control, body) => bodies.push(body[2]),
            other => panic!("unexpected server event: {other:?}"),
        });
        bodies
    }

    #[test]
    fn a_control_burst_past_its_budget_arrives_late_and_in_order() {
        let mut server = MemServer::new(test_policy(&[]));
        let (id, mut client) = server.connect();
        client.send_frame(Channel::Control, &[1, 1, 0]).unwrap();
        // With the join that is 30 frames against a budget of 20 a second.
        for index in 1..30 {
            client
                .send_frame(Channel::Control, &[1, 12, index])
                .unwrap();
        }
        let ms = Duration::from_millis;
        assert_eq!(
            control_at(&mut server, Duration::ZERO),
            (0..20).collect::<Vec<_>>()
        );
        // The rest wait for the window to move on; none was dropped.
        assert_eq!(control_at(&mut server, ms(999)), [0u8; 0]);
        assert_eq!(
            control_at(&mut server, ms(1_000)),
            (20..30).collect::<Vec<_>>()
        );
        let stats = server.stats(id);
        assert_eq!(stats.control_frames_dropped_inbound, 0);
        // Only the frame at the head of the queue met a spent budget.
        assert_eq!(stats.control_frames_delayed_inbound, 1);
        client.poll(&mut |event| panic!("unexpected client event: {event:?}"));
    }

    #[test]
    fn a_late_poll_keeps_control_budgets_in_stream_order() {
        const DOWNLOAD: u8 = 40;
        static BUDGETS: [(u8, ControlBudget); 1] = [(DOWNLOAD, ControlBudget::per_second(1))];
        for poll_early in [true, false] {
            let policy = test_policy(&[])
                .with_budget(ControlBudget::per_second(1))
                .with_kind_budgets(&BUDGETS);
            let mut server = MemServer::new(policy);
            let (_, mut client) = server.connect();
            for (index, kind) in [1, 12, DOWNLOAD, DOWNLOAD].into_iter().enumerate() {
                client
                    .send_frame(Channel::Control, &[1, kind, index as u8])
                    .unwrap();
            }
            let mut seen = Vec::new();
            if poll_early {
                seen.extend(control_at(&mut server, Duration::ZERO));
            }
            // The action waits a second after Join. Only then can the first download start.
            seen.extend(control_at(&mut server, Duration::from_secs(1)));
            assert_eq!(seen, [0, 1, 2]);
            assert_eq!(control_at(&mut server, Duration::from_secs(2)), [3]);
        }
    }

    #[test]
    fn closing_waits_for_control_frames_delayed_by_the_budget() {
        let mut server = MemServer::new(test_policy(&[]).with_budget(ControlBudget::per_second(1)));
        let (_, mut client) = server.connect();
        client.send_frame(Channel::Control, &[1, 1, 0]).unwrap();
        client.send_frame(Channel::Control, &[1, 12, 1]).unwrap();
        client.close(0, "");
        assert_eq!(control_at(&mut server, Duration::ZERO), [0]);
        server.advance_to(Duration::from_secs(1));
        let mut events = Vec::new();
        server.poll(&mut |_, event| match event {
            ServerEvent::Frame(Channel::Control, body) => events.push(Some(body[2])),
            ServerEvent::Closed(_) => events.push(None),
            other => panic!("unexpected server event: {other:?}"),
        });
        assert_eq!(events, [Some(1), None]);
    }

    #[test]
    fn a_kind_with_its_own_budget_leaves_the_shared_budget_alone() {
        const DOWNLOAD: u8 = 40;
        static BUDGETS: [(u8, ControlBudget); 1] = [(DOWNLOAD, ControlBudget::per_second(4))];
        let policy = test_policy(&[])
            .with_budget(ControlBudget::per_second(3))
            .with_kind_budgets(&BUDGETS);
        let mut server = MemServer::new(policy);
        let (id, mut client) = server.connect();
        let mut send = |kind, index| client.send_frame(Channel::Control, &[1, kind, index]);
        // The join and two actions fill the shared budget. Four download
        // requests fit their own and do not draw on it.
        send(1, 0).unwrap();
        for index in 1..=4 {
            send(DOWNLOAD, index).unwrap();
        }
        send(12, 5).unwrap();
        send(12, 6).unwrap();
        assert_eq!(
            control_at(&mut server, Duration::ZERO),
            (0..=6).collect::<Vec<_>>()
        );
        assert_eq!(server.stats(id).control_frames_delayed_inbound, 0);

        // A fifth request waits for its budget, and the action sent after it
        // waits behind it: control frames stay in order.
        send(DOWNLOAD, 7).unwrap();
        send(12, 8).unwrap();
        let ms = Duration::from_millis;
        assert_eq!(control_at(&mut server, ms(999)), [0u8; 0]);
        assert_eq!(control_at(&mut server, ms(1_000)), [7, 8]);
        let stats = server.stats(id);
        assert_eq!(stats.control_frames_dropped_inbound, 0);
        assert_eq!(stats.control_frames_delayed_inbound, 1);
    }

    /// Counts the keepalives the server receives while the client only polls,
    /// with the clock advanced in 50 ms steps from `now` to `end`.
    fn keepalives_until(
        server: &mut MemServer,
        client: &mut MemTransport,
        now: &mut Duration,
        end: Duration,
    ) -> u32 {
        let mut count = 0;
        while *now < end {
            *now += Duration::from_millis(50);
            client.poll(&mut |_| {});
            server.advance_to(*now);
            server.poll(&mut |_, event| match event {
                ServerEvent::Opened { .. } => (),
                ServerEvent::Datagram(b"here") => count += 1,
                other => panic!("unexpected server event: {other:?}"),
            });
        }
        count
    }

    #[test]
    fn rejected_datagram_does_not_postpone_keepalive() {
        let mut server = MemServer::for_attached_sessions();
        let (_, mut client) = server.connect();
        client.set_keepalive(b"here");
        let mut now = Duration::from_millis(200);
        server.advance_to(now);
        assert_eq!(
            client.send_datagram(&[0; MAX_DATAGRAM + 1]),
            Err(SendError::TooLarge)
        );
        assert_eq!(
            keepalives_until(&mut server, &mut client, &mut now, KEEPALIVE),
            1
        );
    }

    #[test]
    fn keepalive_interval_rounds_up_even_when_polled_between_ticks() {
        let mut server = MemServer::for_attached_sessions();
        let (_, mut client) = server.connect();
        client.set_keepalive(b"here");
        client.set_keepalive_interval(KEEPALIVE + Duration::from_nanos(1));
        let mut now = Duration::ZERO;
        let early = Duration::from_millis(450);
        assert_eq!(
            keepalives_until(&mut server, &mut client, &mut now, early),
            0
        );
        assert_eq!(
            keepalives_until(&mut server, &mut client, &mut now, KEEPALIVE * 2),
            1
        );
    }

    #[test]
    fn the_keepalive_repeats_at_the_interval_the_game_sets() {
        let minute = Duration::from_secs(60);
        // The default: four a second.
        let mut server = MemServer::for_attached_sessions();
        let (_, mut client) = server.connect();
        client.set_keepalive(b"here");
        let mut now = Duration::ZERO;
        assert_eq!(
            keepalives_until(&mut server, &mut client, &mut now, minute),
            240
        );

        // A lobby's ten seconds: six a minute, the first after ten seconds.
        let mut server = MemServer::for_attached_sessions();
        let (_, mut client) = server.connect();
        client.set_keepalive(b"here");
        client.set_keepalive_interval(Duration::from_secs(10));
        let (mut now, ten) = (Duration::ZERO, Duration::from_secs(10));
        let early = keepalives_until(&mut server, &mut client, &mut now, ten - KEEPALIVE);
        assert_eq!(early, 0);
        assert_eq!(
            keepalives_until(&mut server, &mut client, &mut now, minute),
            6
        );
    }

    /// Sends 1 KiB control frames, 20 a second, until `end`, without the
    /// client polling. Returns how many the server queued.
    fn chatter(server: &mut MemServer, id: ConnId, now: &mut Duration, end: Duration) -> u32 {
        let mut sent = 0u32;
        while *now < end {
            *now += Duration::from_millis(50);
            server.advance_to(*now);
            let mut body = [0; 1024];
            body[..4].copy_from_slice(&sent.to_le_bytes());
            if server.send_frame(id, Channel::Control, &body).is_err() {
                break;
            }
            sent += 1;
        }
        sent
    }

    #[test]
    fn a_client_that_stops_polling_keeps_every_reliable_frame() {
        let mut server = MemServer::for_attached_sessions();
        let (id, mut client) = server.connect();
        let mut now = Duration::ZERO;
        // 60 s unpolled at 20 KiB/s, half of it: 600 KiB, far past the 64 KiB queue.
        let sent = chatter(&mut server, id, &mut now, Duration::from_secs(30));
        assert_eq!(sent, 600);
        now = Duration::from_secs(60);
        server.advance_to(now);
        assert!(client.is_open());
        let mut next = 0u32;
        client.poll(&mut |event| match event {
            Received::Frame(Channel::Control, body) => {
                assert_eq!(body[..4], next.to_le_bytes());
                next += 1;
            }
            other => panic!("unexpected client event: {other:?}"),
        });
        assert_eq!(next, sent, "every frame, in order");
    }

    #[test]
    fn a_stopped_reader_ends_with_the_servers_send_queue_overflowing() {
        let mut server = MemServer::for_attached_sessions();
        let (id, mut client) = server.connect();
        let mut now = Duration::ZERO;
        // The client's queue, the stream window and the server's queue.
        let room = (2 * FRAME_QUEUE_BYTES + STREAM_WINDOW) / (1024 + 3);
        let sent = chatter(&mut server, id, &mut now, Duration::from_secs(120));
        assert_eq!(sent as usize, room);
        let mut closed = None;
        client.poll(&mut |event| {
            if let Received::Closed(close) = event {
                closed = Some(close);
            }
        });
        assert_eq!(closed, Some(Close::from_code(3)));
    }

    #[test]
    fn a_client_that_cannot_stop_reading_closes_with_its_own_code_at_the_cap() {
        const CAP: usize = 256 * 1024;
        let mut server = MemServer::for_attached_sessions();
        let (id, mut client) = server.connect();
        client.set_unpolled_frame_cap(CAP);
        let mut now = Duration::ZERO;
        let sent = chatter(&mut server, id, &mut now, Duration::from_secs(60));
        assert_eq!(sent as usize, CAP / (1024 + 3), "frames held under the cap");
        let mut closes = Vec::new();
        client.poll(&mut |event| {
            if let Received::Closed(close) = event {
                closes.push(close);
            }
        });
        assert_eq!(closes, [Close::from_code(7)]);
        assert_eq!(closes[0].reason, CloseReason::ReceiveQueueOverflow);
        let mut seen = None;
        server.poll(&mut |_, event| {
            if let ServerEvent::Closed(close) = event {
                seen = Some(close);
            }
        });
        assert_eq!(seen, Some(Close::from_code(7)), "the server learns why");
    }

    #[test]
    fn delivers_at_virtual_deadlines_and_keeps_control_order() {
        let mut server = MemServer::for_attached_sessions();
        let ms = Duration::from_millis;
        let (id, mut client) = server.connect_with(64, move |packet| match packet.payload {
            b"lost" => MemAction::Drop,
            b"twice" => MemAction::Duplicate {
                first: ms(2),
                second: ms(4),
            },
            b"slow" => MemAction::DeliverAfter(ms(5)),
            _ => MemAction::DeliverAfter(ms(1)),
        });
        assert_eq!(client.send_datagram(&[0; 65]), Err(SendError::TooLarge));
        client.send_datagram(b"slow").unwrap();
        client.send_datagram(b"lost").unwrap();
        client.send_datagram(b"twice").unwrap();
        client.send_frame(Channel::Control, b"slow").unwrap();
        client.send_frame(Channel::Control, b"fast").unwrap();

        let mut arrivals = Vec::new();
        for time in 0..=6 {
            server.advance_to(ms(time));
            server.poll(&mut |conn, event| {
                assert_eq!(conn, id);
                match event {
                    ServerEvent::Opened { .. } => assert_eq!(time, 0),
                    ServerEvent::Datagram(bytes) => arrivals.push((time, None, bytes.to_vec())),
                    ServerEvent::Frame(channel, bytes) => {
                        arrivals.push((time, Some(channel), bytes.to_vec()))
                    }
                    ServerEvent::Closed(_) => panic!("closed unexpectedly"),
                }
            });
        }
        assert_eq!(
            arrivals,
            [
                (2, None, b"twice".to_vec()),
                (4, None, b"twice".to_vec()),
                (5, None, b"slow".to_vec()),
                (5, Some(Channel::Control), b"slow".to_vec()),
                (5, Some(Channel::Control), b"fast".to_vec()),
            ]
        );
        assert_eq!(server.stats(id).datagrams_received, 3);

        server.send_frame(id, Channel::Keyframe, b"ready").unwrap();
        server.close(id, 4, "replaced");
        server.advance_to(ms(7));
        let mut events = 0;
        client.poll(&mut |event| {
            assert_eq!(
                event,
                if events == 0 {
                    Received::Frame(Channel::Keyframe, b"ready")
                } else {
                    Received::Closed(Close::from_code(4))
                }
            );
            events += 1;
        });
        assert_eq!(events, 2);
    }
}
