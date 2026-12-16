//! The stage between dialling a connection and building its session.
//!
//! A session needs the server's welcome before it can exist, but the welcome
//! shares a transport poll with the first keyframe, scoreboard and snapshots.
//! [Handshake] shows the caller each control frame and holds everything else,
//! dated at its arrival, until [Handshake::finish] hands the transport on.

use super::{Channel, Close, ConnectReport, Received, SendError, Transport, TransportKind};
use super::{DATAGRAM_QUEUE, TransportStats};
use std::{collections::VecDeque, time::Duration};

/// Reliable bytes a handshake holds before it stops reading: room for the
/// keyframes and control frames of a handshake that runs for several seconds.
pub const HANDSHAKE_FRAME_BYTES: usize = 256 * 1024;

/// What becomes of a control frame the caller has seen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Seen {
    /// The handshake keeps it and the session receives it after the handover.
    Hold,
    /// It belonged to the handshake (a welcome, a refusal) and is not replayed.
    Take,
}

/// Why a handshake can read no further.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HandshakeEnd {
    /// The connection closed.
    Closed(Close),
    /// The held reliable frames reached the handshake's budget. Nothing was
    /// dropped: the frames read so far are held and the rest stay in the
    /// transport, so [Handshake::finish] still hands every one of them on.
    /// The handshake reads no more until then.
    Full,
}

enum Held {
    Datagram(Box<[u8]>),
    Frame(Channel, Box<[u8]>),
}

struct Entry {
    /// The handshake clock when the message was polled, and how long the
    /// transport had already held it.
    polled: Duration,
    age: Duration,
    message: Held,
}

/// A connection whose session does not exist yet.
///
/// Reliable frames are never dropped here. Datagrams are unreliable on the
/// wire and only the newest are useful, so past [DATAGRAM_QUEUE](super) held
/// datagrams the oldest is discarded and counted in
/// [TransportStats::datagrams_dropped_inbound].
pub struct Handshake {
    inner: Box<dyn Transport>,
    clock: Box<dyn Fn() -> Duration>,
    held: VecDeque<Entry>,
    frame_bytes: usize,
    frame_budget: usize,
    datagrams: usize,
    dropped: u64,
    end: Option<HandshakeEnd>,
}

impl Handshake {
    /// Dates held messages on the system's monotonic clock.
    #[allow(clippy::disallowed_methods)] // Arrival dating is presentation, not rules.
    pub fn new(transport: Box<dyn Transport>) -> Self {
        let epoch = web_time::Instant::now();
        Self::with_clock(transport, move || epoch.elapsed())
    }

    /// Dates held messages on `clock`, which must not run backwards. A test or
    /// simulation passes the virtual clock its memory transport runs on.
    pub fn with_clock(
        transport: Box<dyn Transport>,
        clock: impl Fn() -> Duration + 'static,
    ) -> Self {
        Self {
            inner: transport,
            clock: Box::new(clock),
            held: VecDeque::new(),
            frame_bytes: 0,
            frame_budget: HANDSHAKE_FRAME_BYTES,
            datagrams: 0,
            dropped: 0,
            end: None,
        }
    }

    /// Replaces [HANDSHAKE_FRAME_BYTES] as the reliable bytes held before
    /// [HandshakeEnd::Full].
    pub fn with_frame_budget(mut self, bytes: usize) -> Self {
        self.frame_budget = bytes;
        self
    }

    pub(crate) fn end(&self) -> Option<HandshakeEnd> {
        self.end
    }

    /// The connection itself, for sending the join, reading its state and
    /// setting its keepalive. Polling it directly would bypass the handshake.
    pub fn transport(&mut self) -> &mut dyn Transport {
        &mut *self.inner
    }

    /// Reads what has arrived. Each control frame goes to `control`, which
    /// says whether the session should still receive it. Keyframes and
    /// datagrams are held unseen. Returns why no more can be read, if so; that
    /// answer is final and later calls repeat it without reading.
    pub fn poll(&mut self, control: &mut dyn FnMut(&[u8]) -> Seen) -> Option<HandshakeEnd> {
        if self.end.is_some() {
            return self.end;
        }
        let polled = (self.clock)();
        let Self {
            inner,
            held,
            frame_bytes,
            datagrams,
            dropped,
            end,
            ..
        } = self;
        inner.poll_timed(&mut |message, age| {
            let message = match message {
                Received::Frame(Channel::Control, bytes) if control(bytes) == Seen::Take => return,
                Received::Frame(channel, bytes) => {
                    *frame_bytes += bytes.len();
                    Held::Frame(channel, bytes.into())
                }
                Received::Datagram(bytes) => {
                    if *datagrams == DATAGRAM_QUEUE {
                        let oldest = held
                            .iter()
                            .position(|entry| matches!(entry.message, Held::Datagram(_)));
                        held.remove(oldest.expect("held datagram"));
                        *dropped += 1;
                    } else {
                        *datagrams += 1;
                    }
                    Held::Datagram(bytes.into())
                }
                Received::Closed(close) => {
                    *end = Some(HandshakeEnd::Closed(close));
                    return;
                }
            };
            held.push_back(Entry {
                polled,
                age,
                message,
            });
        });
        if self.end.is_none() && self.frame_bytes >= self.frame_budget {
            self.end = Some(HandshakeEnd::Full);
        }
        self.end
    }

    /// Hands the connection to the session. Its first poll delivers the held
    /// messages in arrival order, each aged by the transport's own figure plus
    /// the time it waited here, and then continues with the transport. The
    /// keepalive and every other call go straight to the transport.
    pub fn finish(self) -> Box<dyn Transport> {
        if self.held.is_empty() && self.dropped == 0 {
            return self.inner;
        }
        Box::new(Handed {
            inner: self.inner,
            clock: self.clock,
            held: self.held,
            dropped: self.dropped,
        })
    }
}

struct Handed {
    inner: Box<dyn Transport>,
    clock: Box<dyn Fn() -> Duration>,
    held: VecDeque<Entry>,
    dropped: u64,
}

impl Transport for Handed {
    fn kind(&self) -> TransportKind {
        self.inner.kind()
    }
    fn is_open(&self) -> bool {
        self.inner.is_open()
    }
    fn connect_report(&self) -> Option<ConnectReport> {
        self.inner.connect_report()
    }
    fn max_datagram(&self) -> usize {
        self.inner.max_datagram()
    }
    fn send_datagram(&mut self, payload: &[u8]) -> Result<(), SendError> {
        self.inner.send_datagram(payload)
    }
    fn send_frame(&mut self, channel: Channel, payload: &[u8]) -> Result<(), SendError> {
        self.inner.send_frame(channel, payload)
    }
    fn poll(&mut self, sink: &mut dyn FnMut(Received<'_>)) {
        self.poll_timed(&mut |message, _| sink(message));
    }
    fn poll_timed(&mut self, sink: &mut dyn FnMut(Received<'_>, Duration)) {
        if !self.held.is_empty() {
            let now = (self.clock)();
            for entry in self.held.drain(..) {
                let age = entry.age + now.saturating_sub(entry.polled);
                match &entry.message {
                    Held::Datagram(bytes) => sink(Received::Datagram(bytes), age),
                    Held::Frame(channel, bytes) => sink(Received::Frame(*channel, bytes), age),
                }
            }
            // The queue is used once, so return its memory to the session.
            self.held = VecDeque::new();
        }
        self.inner.poll_timed(sink);
    }
    fn stats(&self) -> TransportStats {
        let mut stats = self.inner.stats();
        stats.datagrams_dropped_inbound += self.dropped;
        stats
    }
    fn close(&mut self, code: u16, reason: &str) {
        self.inner.close(code, reason);
    }
    fn set_keepalive(&mut self, payload: &[u8]) {
        self.inner.set_keepalive(payload);
    }
    fn set_keepalive_limit(&mut self, limit: Duration) {
        self.inner.set_keepalive_limit(limit);
    }
    fn set_keepalive_interval(&mut self, interval: Duration) {
        self.inner.set_keepalive_interval(interval);
    }
    fn set_unpolled_frame_cap(&mut self, bytes: usize) {
        self.inner.set_unpolled_frame_cap(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{
        KEEPALIVE, MAX_KEYFRAME, MemServer, ServerEvent, ServerTransport, test_policy,
    };
    use std::{cell::Cell, rc::Rc};

    const WELCOME: &[u8] = &[1, 2, 0xAA];
    const MS: Duration = Duration::from_millis(1);

    /// A memory link and a handshake dated on the same virtual clock.
    struct Rig {
        server: MemServer,
        conn: super::super::ConnId,
        clock: Rc<Cell<Duration>>,
    }

    impl Rig {
        fn open() -> (Self, Handshake) {
            let mut server = MemServer::for_attached_sessions();
            let (conn, client) = server.connect();
            let clock = Rc::new(Cell::new(Duration::ZERO));
            let read = clock.clone();
            let handshake = Handshake::with_clock(Box::new(client), move || read.get());
            (
                Self {
                    server,
                    conn,
                    clock,
                },
                handshake,
            )
        }

        fn advance_to(&mut self, now: Duration) {
            self.server.advance_to(now);
            self.clock.set(now);
        }

        fn control(&mut self, body: &[u8]) {
            self.server
                .send_frame(self.conn, Channel::Control, body)
                .unwrap();
        }
    }

    fn take_welcome(bytes: &[u8]) -> Seen {
        if bytes == WELCOME {
            Seen::Take
        } else {
            Seen::Hold
        }
    }

    #[derive(Debug, Eq, PartialEq)]
    enum Got {
        Datagram(Vec<u8>),
        Frame(Channel, Vec<u8>),
    }

    fn drain(transport: &mut dyn Transport) -> Vec<(Got, Duration)> {
        let mut got = Vec::new();
        transport.poll_timed(&mut |message, age| match message {
            Received::Datagram(bytes) => got.push((Got::Datagram(bytes.to_vec()), age)),
            Received::Frame(channel, bytes) => got.push((Got::Frame(channel, bytes.to_vec()), age)),
            Received::Closed(close) => panic!("closed: {close:?}"),
        });
        got
    }

    /// The game's wrappers capped their buffer at 32 and 128 messages and
    /// dropped the rest. A handshake keeps every reliable frame, in order.
    #[test]
    fn every_reliable_frame_reaches_the_session_in_order_with_its_arrival_age() {
        let (mut rig, mut handshake) = Rig::open();
        // 5 ms before the first handshake poll: a keyframe, the welcome, and
        // more control frames than either old cap.
        rig.server
            .send_frame(rig.conn, Channel::Keyframe, &[7; 4_000])
            .unwrap();
        rig.control(WELCOME);
        for index in 0..300u16 {
            rig.control(&[1, 9, (index >> 8) as u8, index as u8]);
        }
        rig.advance_to(5 * MS);
        let mut seen = Vec::new();
        let end = handshake.poll(&mut |bytes| {
            seen.push(bytes.to_vec());
            take_welcome(bytes)
        });
        assert_eq!(end, None);
        assert_eq!(seen.len(), 301, "the caller sees every control frame");
        assert_eq!(seen[0], WELCOME);

        // One more frame arrives 2 ms before the second poll.
        rig.advance_to(10 * MS);
        rig.control(&[1, 10]);
        rig.advance_to(12 * MS);
        assert_eq!(handshake.poll(&mut take_welcome), None);

        // The session first polls at 30 ms, and a live frame is then 1 ms old.
        let mut transport = handshake.finish();
        rig.advance_to(29 * MS);
        rig.control(&[1, 11]);
        rig.advance_to(30 * MS);
        let got = drain(&mut *transport);
        let mut expected = vec![(Got::Frame(Channel::Keyframe, vec![7; 4_000]), 30 * MS)];
        expected.extend((0..300u16).map(|index| {
            let body = vec![1, 9, (index >> 8) as u8, index as u8];
            (Got::Frame(Channel::Control, body), 30 * MS)
        }));
        expected.push((Got::Frame(Channel::Control, vec![1, 10]), 20 * MS));
        expected.push((Got::Frame(Channel::Control, vec![1, 11]), MS));
        assert_eq!(got.len(), expected.len());
        assert_eq!(got, expected);
        // Held messages are delivered once.
        rig.advance_to(31 * MS);
        assert_eq!(drain(&mut *transport), []);
    }

    #[test]
    fn a_full_handshake_stops_reading_and_still_hands_over_every_frame() {
        let (mut rig, handshake) = Rig::open();
        let mut handshake = handshake.with_frame_budget(2 * MAX_KEYFRAME);
        for fill in 0..3u8 {
            rig.server
                .send_frame(rig.conn, Channel::Keyframe, &[fill; MAX_KEYFRAME])
                .unwrap();
            rig.advance_to(Duration::from_millis(u64::from(fill)));
            let end = handshake.poll(&mut take_welcome);
            // The budget is reached by the second keyframe.
            assert_eq!(end, (fill >= 1).then_some(HandshakeEnd::Full), "{fill}");
        }
        // The third keyframe was never read, so it is still in the transport.
        let mut transport = handshake.finish();
        let got = drain(&mut *transport);
        let fills: Vec<u8> = got
            .iter()
            .map(|(message, _)| match message {
                Got::Frame(Channel::Keyframe, body) if body.len() == MAX_KEYFRAME => body[0],
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(fills, [0, 1, 2]);
    }

    #[test]
    fn the_oldest_datagrams_make_room_and_are_counted() {
        let (mut rig, mut handshake) = Rig::open();
        rig.control(&[1, 9]);
        // Two polls' worth of datagrams: more than the handshake holds.
        for batch in 0..2u8 {
            for index in 0..DATAGRAM_QUEUE as u8 {
                rig.server.send_datagram(rig.conn, &[batch, index]).unwrap();
            }
            rig.advance_to(Duration::from_millis(u64::from(batch)));
            assert_eq!(handshake.poll(&mut take_welcome), None);
        }
        let mut transport = handshake.finish();
        assert_eq!(
            transport.stats().datagrams_dropped_inbound,
            DATAGRAM_QUEUE as u64
        );
        let got = drain(&mut *transport);
        // The reliable frame keeps its place; the newest datagrams follow.
        assert_eq!(got[0].0, Got::Frame(Channel::Control, vec![1, 9]));
        let datagrams: Vec<_> = got[1..].iter().map(|(message, _)| message).collect();
        let newest: Vec<_> = (0..DATAGRAM_QUEUE as u8)
            .map(|index| Got::Datagram(vec![1, index]))
            .collect();
        assert_eq!(datagrams, newest.iter().collect::<Vec<_>>());
    }

    #[test]
    fn a_close_ends_the_handshake_and_is_repeated() {
        let (mut rig, mut handshake) = Rig::open();
        rig.control(&[1, 9]);
        rig.server.close(rig.conn, 1, "refused");
        rig.advance_to(MS);
        let end = Some(HandshakeEnd::Closed(Close::from_code(1)));
        let mut seen = 0;
        assert_eq!(
            handshake.poll(&mut |_| {
                seen += 1;
                Seen::Take
            }),
            end
        );
        assert_eq!(seen, 1, "frames sent before the close are still shown");
        assert_eq!(handshake.poll(&mut |_| panic!("read after the end")), end);
    }

    /// The keepalive belongs to the transport: it runs during the handshake
    /// and after the handover, whether or not the handover wraps the transport.
    #[test]
    fn the_keepalive_set_before_and_after_the_handover_reaches_the_server() {
        for hold_a_frame in [false, true] {
            let mut server = MemServer::new(test_policy(&[]));
            let (conn, client) = server.connect();
            let mut handshake = Handshake::with_clock(Box::new(client), || Duration::ZERO);
            handshake
                .transport()
                .send_frame(Channel::Control, &[1, 1])
                .unwrap();
            handshake.transport().set_keepalive(b"during");
            if hold_a_frame {
                server.send_frame(conn, Channel::Control, &[1, 9]).unwrap();
            }
            let mut datagrams = Vec::new();
            let mut collect = |server: &mut MemServer, now: Duration| {
                server.advance_to(now);
                server.poll(&mut |_, event| {
                    if let ServerEvent::Datagram(bytes) = event {
                        datagrams.push(bytes.to_vec());
                    }
                });
            };
            collect(&mut server, Duration::ZERO);
            assert_eq!(handshake.poll(&mut |_| Seen::Hold), None);
            collect(&mut server, KEEPALIVE);

            let mut transport = handshake.finish();
            transport.set_keepalive(b"after");
            transport.poll(&mut |_| {});
            collect(&mut server, 2 * KEEPALIVE);
            assert_eq!(
                datagrams,
                [b"during".to_vec(), b"after".to_vec()],
                "held frame: {hold_a_frame}"
            );
        }
    }
}
