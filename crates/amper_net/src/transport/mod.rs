//! Polled match connections. Datagram and frame payloads are the unframed wire
//! bodies. An accepted send consumes the payload before returning, and a
//! received payload is borrowed only for the duration of its callback.

mod admission;
pub use amper_accounts::ticket::{LoginId, Player};
pub(crate) const TICKET_PREFIX: &[u8] = b"\xff\x00apt1\0";
mod handshake;
mod memory;

pub use admission::{ControlBudget, ControlPolicy, Guests};
pub use handshake::{HANDSHAKE_FRAME_BYTES, Handshake, HandshakeEnd, Seen};

pub use memory::{Direction, MemAction, MemPacket, MemServer, MemTransport};

use std::{fmt, net::SocketAddr, time::Duration};

#[cfg(all(not(target_arch = "wasm32"), feature = "client-native"))]
use std::net::ToSocketAddrs;

pub const MAX_DATAGRAM: usize = 1_100;
pub const MAX_CONTROL: usize = 4 * 1024;
pub const MAX_KEYFRAME: usize = 16 * 1024;
const DATAGRAM_QUEUE: usize = 64;
const FRAME_QUEUE_BYTES: usize = 64 * 1024;
/// Inbound keyframes may fill at most this much of the reliable receive budget.
/// A keyframe beyond it is dropped, which leaves room for control frames while
/// the game is not polling. The server resends its keyframe until one is
/// acknowledged, so a dropped one only delays the next baseline.
#[cfg(any(
    all(
        not(target_arch = "wasm32"),
        any(feature = "server", feature = "client-native")
    ),
    all(target_arch = "wasm32", feature = "client-web")
))]
const KEYFRAME_RECEIVE_BYTES: usize = FRAME_QUEUE_BYTES / 2;
/// Keyframe streams a client reads at once. Each keyframe comes on its own
/// stream, and the server resends it every 250 ms or so until one is
/// acknowledged, so a client that stops acknowledging (a hidden tab, a stalled
/// path) gets several a second, and they can arrive together. With this many
/// still being read the client accepts no further stream until one finishes,
/// and the rest wait in the QUIC stack. Reaching it is never a reason to close.
#[cfg(any(
    all(
        not(target_arch = "wasm32"),
        any(feature = "server", feature = "client-native")
    ),
    all(target_arch = "wasm32", feature = "client-web")
))]
const KEYFRAME_STREAMS: usize = 16;

/// Reliable bytes a client transport that cannot stop reading holds for a game
/// that is not polling, unless [Transport::set_unpolled_frame_cap] changes it.
/// Control frames are at most 4 KiB and a busy room or match sends a few KiB
/// of them a second, so 4 MiB is a quarter of an hour of that and under a
/// minute at the most a server may send; it is small beside a browser tab.
pub const UNPOLLED_FRAME_CAP: usize = 4 * 1024 * 1024;

/// A client transport sends its keepalive once the game has sent no datagram
/// for about this long, and again at this interval while the game stays silent.
/// The server releases a silent seat's input after 3 s and closes it after 5 s.
pub const KEEPALIVE: Duration = Duration::from_millis(250);
/// How long a client transport keeps sending its keepalive after the game last
/// polled it, unless [Transport::set_keepalive_limit] changes that. Past it the
/// client is silent and the server's 3 s release and 5 s close apply.
pub const KEEPALIVE_LIMIT: Duration = Duration::from_secs(120);

fn keepalive_interval(interval: Duration) -> Duration {
    let interval = interval.max(KEEPALIVE);
    let remainder = interval.as_nanos() % KEEPALIVE.as_nanos();
    if remainder == 0 {
        interval
    } else {
        interval.saturating_add(KEEPALIVE - Duration::from_nanos(remainder as u64))
    }
}

/// Whether accepting `cost` more bytes would overflow the Rust reliable queue.
/// Bytes the browser has accepted but not written are handled by send-loop
/// backpressure instead, so they never close a connection whose own queue fits.
#[cfg(any(test, all(target_arch = "wasm32", feature = "client-web")))]
fn reliable_send_full(queued: usize, cost: usize) -> bool {
    queued.saturating_add(cost) > FRAME_QUEUE_BYTES
}

/// Whether the send loop should move the next reliable frame from the Rust
/// queue to the browser. A stalled socket keeps frames queued here (where
/// [reliable_send_full] refuses new ones) until the browser has written enough
/// of `bufferedAmount` to accept another frame.
#[cfg(any(test, all(target_arch = "wasm32", feature = "client-web")))]
fn drain_reliable(queued: usize, buffered: usize, next: usize) -> bool {
    queued > 0 && buffered.saturating_add(next) <= FRAME_QUEUE_BYTES
}

/// Which send loop branch produced a result. The draining branch gives queued
/// control frames priority, so a close it returns means there was nothing to
/// flush. The waiting branch sends datagrams only, so an orderly close may
/// leave control frames queued.
#[cfg(any(test, all(target_arch = "wasm32", feature = "client-web")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SendBranch {
    Draining,
    Waiting,
}

/// What the browser send loop does with a `next_outgoing` result.
#[cfg(any(test, all(target_arch = "wasm32", feature = "client-web")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SendStep {
    /// Send the result and keep looping.
    Send,
    /// Re-enter the loop top, which flushes queued control frames.
    Flush,
    /// Leave the send loop with this close.
    Return,
}

/// Decides whether a non-draining wait can still flush queued control frames.
/// An orderly close must flush them first; an overflow close drops them.
#[cfg(any(test, all(target_arch = "wasm32", feature = "client-web")))]
fn send_step(close: Option<CloseReason>, control_queued: bool, branch: SendBranch) -> SendStep {
    match close {
        None => SendStep::Send,
        Some(CloseReason::SendQueueOverflow) => SendStep::Return,
        Some(_) if branch == SendBranch::Waiting && control_queued => SendStep::Flush,
        Some(_) => SendStep::Return,
    }
}

/// `WebSocket.readyState` while the socket is open.
#[cfg(any(test, all(target_arch = "wasm32", feature = "client-web")))]
const WS_OPEN: u16 = 1;

/// A browser WebSocket as its transport sees it. The peer's close frame, or a network error,
/// makes the socket CLOSING or CLOSED at once, but the close event that carries the code comes
/// only once the browser has finished closing the connection. Chrome logs "WebSocket is already
/// in CLOSING or CLOSED state" for every send in between, so from the first moment the socket
/// is not open the transport sends nothing more and refuses the game's sends, and it ends with
/// the close event's code, as a native client ends with the code in the peer's close frame.
#[cfg(any(test, all(target_arch = "wasm32", feature = "client-web")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SocketPhase {
    /// Messages go to the socket.
    Open,
    /// The browser is closing the socket and has not yet said why: nothing goes to it.
    Closing,
    /// The close event came, with this close.
    Closed(Close),
}

#[cfg(any(test, all(target_arch = "wasm32", feature = "client-web")))]
impl SocketPhase {
    /// From the socket's `readyState` and the close event's close, once one has come.
    fn of(ready_state: u16, close_event: Option<Close>) -> Self {
        match close_event {
            Some(close) => Self::Closed(close),
            None if ready_state == WS_OPEN => Self::Open,
            None => Self::Closing,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportKind {
    WebTransport,
    WebSocket,
    Memory,
}

/// The reason one transport failed before it could carry application frames.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DialFailure {
    Dns,
    Refused,
    TimedOut,
    UntrustedCertificate,
    CertificateValidity,
    CertificateHashMismatch,
    CertificateRejected,
    Unavailable,
    /// The browser hides detailed network and TLS errors from page scripts.
    BrowserHandshake,
    InvalidAuthority,
    Other,
}

impl fmt::Display for DialFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Dns => "DNS lookup failed",
            Self::Refused => "connection refused",
            Self::TimedOut => "connection timed out",
            Self::UntrustedCertificate => "untrusted TLS certificate",
            Self::CertificateValidity => "TLS certificate expired or not yet valid",
            Self::CertificateHashMismatch => "TLS certificate SHA-256 mismatch",
            Self::CertificateRejected => "TLS certificate rejected",
            Self::Unavailable => "transport unavailable",
            Self::BrowserHandshake => "browser handshake failed (network or TLS)",
            Self::InvalidAuthority => "invalid server address",
            Self::Other => "transport handshake failed",
        })
    }
}

/// Final outcome of transport selection. Failed attempts are in dial order.
/// A successful cached WSS preference skips the initial WT attempt. With a fallback host
/// (`set_fallback_host`) these are the first two failures of up to four.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ConnectReport {
    pub selected: Option<TransportKind>,
    pub cached_websocket: bool,
    pub failed: [Option<(TransportKind, DialFailure)>; 2],
}

impl ConnectReport {
    #[cfg(any(
        all(not(target_arch = "wasm32"), feature = "client-native"),
        all(target_arch = "wasm32", feature = "client-web")
    ))]
    fn record(&mut self, kind: TransportKind, failure: DialFailure) {
        if let Some(slot) = self.failed.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some((kind, failure));
        }
    }
}

/// Server handshakes on one transport that never opened, since the server started.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AdmissionCounts {
    /// Connections turned away because the transport's pending-admission pool was full.
    pub refused: u64,
    /// Admitted connections that did not finish the TLS and protocol handshake in time.
    pub handshake_timeouts: u64,
}

/// Per-transport admission outcomes, so a client close can be told apart from a full pool.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AdmissionStats {
    pub webtransport: AdmissionCounts,
    pub websocket: AdmissionCounts,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
    Control,
    Keyframe,
}

impl Channel {
    pub const fn max_frame(self) -> usize {
        match self {
            Self::Control => MAX_CONTROL,
            Self::Keyframe => MAX_KEYFRAME,
        }
    }
}

/// The control kinds a game's join handshake uses: a version byte and a kind
/// byte in front of every control frame.
///
/// [`ControlPolicy`] admits a connection on its first frame when the kind is
/// [`JoinProtocol::join`]. [`client::Join`](crate::client::Join) and
/// [`server::SeatHost`](crate::server::SeatHost) name the other two kinds and
/// the version byte, so both ends agree on the exchange without the game
/// spelling out frames by hand.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct JoinProtocol {
    pub version: u8,
    pub join: u8,
    pub welcome: u8,
    pub ready: u8,
}

impl JoinProtocol {
    pub const fn new(version: u8, join: u8, welcome: u8, ready: u8) -> Self {
        Self {
            version,
            join,
            welcome,
            ready,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Hash)]
pub struct ConnId(pub u64);

/// The close codes the engine sends and understands. A game adds its own
/// meanings by sending these numbers, not by redefining them.
pub mod close_code {
    pub const NORMAL: u16 = 0;
    pub const REFUSED: u16 = 1;
    pub const PROTOCOL_ERROR: u16 = 2;
    pub const SEND_QUEUE_OVERFLOW: u16 = 3;
    pub const REPLACED: u16 = 4;
    pub const SHUTDOWN: u16 = 5;
    pub const IDLE: u16 = 6;
    /// A client that cannot stop reading closed itself at its unpolled cap.
    pub const RECEIVE_QUEUE_OVERFLOW: u16 = 7;
    pub const INCOMPATIBLE: u16 = 8;
    pub const UNAUTHORIZED: u16 = 9;
    /// A fault closed this connection's room. The server and its other rooms keep running.
    pub const ROOM_FAILED: u16 = 10;
    /// Everyone the server takes is there. Trying again later can work.
    pub const FULL: u16 = 11;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseReason {
    Normal,
    Refused,
    ProtocolError,
    SendQueueOverflow,
    Replaced,
    ServerShutdown,
    Idle,
    /// A client that could not stop reading held more unpolled reliable bytes
    /// than its [cap](Transport::set_unpolled_frame_cap) and closed itself.
    ReceiveQueueOverflow,
    ConnectionLost,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Close {
    pub code: u16,
    pub reason: CloseReason,
}

impl Close {
    pub const fn from_code(code: u16) -> Self {
        let reason = match code {
            // A client must not dial back into a room that is gone.
            close_code::NORMAL | close_code::ROOM_FAILED => CloseReason::Normal,
            close_code::REFUSED
            | close_code::INCOMPATIBLE
            | close_code::UNAUTHORIZED
            | close_code::FULL => CloseReason::Refused,
            close_code::PROTOCOL_ERROR => CloseReason::ProtocolError,
            close_code::SEND_QUEUE_OVERFLOW => CloseReason::SendQueueOverflow,
            close_code::REPLACED => CloseReason::Replaced,
            close_code::SHUTDOWN => CloseReason::ServerShutdown,
            close_code::IDLE => CloseReason::Idle,
            close_code::RECEIVE_QUEUE_OVERFLOW => CloseReason::ReceiveQueueOverflow,
            _ => CloseReason::ConnectionLost,
        };
        Self { code, reason }
    }

    /// Whether the server refused the join because compatibility metadata was missing or different.
    pub const fn is_incompatible(self) -> bool {
        self.code == close_code::INCOMPATIBLE
    }

    /// Whether a fault on the server closed the match. Show the player
    /// [`ROOM_FAILED`](crate::server::rooms::ROOM_FAILED) or words of your own.
    pub const fn is_room_failed(self) -> bool {
        self.code == close_code::ROOM_FAILED
    }

    /// Whether the server had no place left. Show the player
    /// [`SERVER_FULL`](crate::flow::SERVER_FULL) or words of your own.
    pub const fn is_full(self) -> bool {
        self.code == close_code::FULL
    }

    pub const CONNECTION_LOST: Self = Self::from_code(u16::MAX);
}

#[derive(Debug, Eq, PartialEq)]
pub enum Received<'a> {
    Datagram(&'a [u8]),
    Frame(Channel, &'a [u8]),
    Closed(Close),
}

#[derive(Debug, Eq, PartialEq)]
pub enum ServerEvent<'a> {
    Opened { peer: SocketAddr },
    Datagram(&'a [u8]),
    Frame(Channel, &'a [u8]),
    Closed(Close),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SendError {
    Closed,
    Full,
    TooLarge,
    InvalidChannel,
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Closed => "connection is closed or still connecting",
            Self::Full => "send queue is full",
            Self::TooLarge => "payload exceeds the channel limit",
            Self::InvalidChannel => "only the server can open a keyframe stream",
        })
    }
}

impl std::error::Error for SendError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransportStats {
    pub kind: TransportKind,
    pub rtt: Option<Duration>,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub datagrams_sent: u64,
    pub datagrams_received: u64,
    pub datagrams_dropped_local: u64,
    pub max_datagram: u16,
    /// Datagrams discarded by local ingress limits.
    pub datagrams_dropped_inbound: u64,
    /// Inbound datagrams rejected by framing or by the match decoder.
    pub datagrams_malformed: u64,
    /// Inbound chat frames refused by the chat limit.
    pub control_frames_dropped_inbound: u64,
    /// Inbound control frames that met a spent [ControlBudget] and were held
    /// back until it had room. Frames queued behind one are not counted, and
    /// none is dropped.
    pub control_frames_delayed_inbound: u64,
}

impl TransportStats {
    pub const fn new(kind: TransportKind, max_datagram: u16) -> Self {
        Self {
            kind,
            rtt: None,
            bytes_sent: 0,
            bytes_received: 0,
            datagrams_sent: 0,
            datagrams_received: 0,
            datagrams_dropped_local: 0,
            max_datagram,
            datagrams_dropped_inbound: 0,
            datagrams_malformed: 0,
            control_frames_dropped_inbound: 0,
            control_frames_delayed_inbound: 0,
        }
    }

    pub(super) fn sent(&mut self, len: usize, datagram: bool) {
        self.bytes_sent += len as u64;
        self.datagrams_sent += u64::from(datagram);
    }

    pub(super) fn received(&mut self, len: usize, datagram: bool) {
        self.bytes_received += len as u64;
        self.datagrams_received += u64::from(datagram);
    }
}

/// Client end of one match connection.
pub trait Transport {
    fn kind(&self) -> TransportKind;
    fn is_open(&self) -> bool;
    /// Available after the dial succeeds or the last attempt fails.
    fn connect_report(&self) -> Option<ConnectReport> {
        None
    }
    fn max_datagram(&self) -> usize;
    fn send_datagram(&mut self, payload: &[u8]) -> Result<(), SendError>;
    fn send_frame(&mut self, channel: Channel, payload: &[u8]) -> Result<(), SendError>;
    /// Delivers each message as it is polled.
    ///
    /// Poll from the moment the connection opens until it closes, and hand
    /// every message on. The transport reads nothing while it is not polled,
    /// and the server does not wait for the game: a new connection's keyframe,
    /// scoreboard and first snapshots arrive before the game may have built
    /// the session that wants them.
    ///
    /// So a caller that must build something first (a seat, from the server's
    /// `Welcome`) does not poll and throw the rest away: [Handshake] holds
    /// each reliable frame and the newest datagrams until the session polls,
    /// and [Join](crate::client::Join) runs the `Join`/`Welcome` exchange on
    /// top of it. What is dropped without one is gone: a reliable frame is
    /// never resent, a keyframe waits only for the server's next one, and a
    /// snapshot is superseded by the next one anyway.
    fn poll(&mut self, sink: &mut dyn FnMut(Received<'_>));

    /// Delivers each message with the time between its arrival at the transport
    /// and this poll. The age is relative, so transports need no shared clock
    /// base with the game loop.
    ///
    /// The default reports [Duration::ZERO] for every message: zero age is the
    /// poll-time behaviour of a transport that cannot tell when a message
    /// arrived. A transport that buffers messages before forwarding them should
    /// forward `poll_timed` to its inner transport and add the time a message
    /// spent in its own buffer, so arrival timing survives the wrapper.
    ///
    /// A session that dates arrivals on its own presentation clock should take
    /// its reference at this boundary and clamp ages to the interval between
    /// its polls. A steady offset between the session's reference and the real
    /// poll shifts an echo's send stamp and its receive estimate alike, so the
    /// round trip is unbiased; the residual error is the change in that offset
    /// between the sending and receiving frames.
    fn poll_timed(&mut self, sink: &mut dyn FnMut(Received<'_>, Duration)) {
        self.poll(&mut |message| sink(message, Duration::ZERO));
    }
    fn stats(&self) -> TransportStats;
    fn close(&mut self, code: u16, reason: &str);

    /// Stores a datagram the transport sends by itself while the game sends
    /// none: once no game datagram has gone out for about [KEEPALIVE], then
    /// every [KEEPALIVE] until the game sends again. A later call replaces it;
    /// an empty payload clears it, as a test that models a vanished client needs.
    ///
    /// [ClientSession::frame](crate::client::ClientSession::frame) keeps a
    /// neutral acknowledgement here, so a frame loop that stops (a hidden
    /// browser tab, a native window stuck in a modal loop) keeps its seat. The
    /// server sees no new input and releases the held input as for any gap.
    /// The native client sends from its IO thread. The browser client sends
    /// on the ticks of a worker, which a hidden tab does not throttle, on the
    /// page's timer, which it does, and whenever traffic arrives.
    ///
    /// The default ignores the payload. A transport that wraps another must
    /// forward it, or the server closes the connection after 5 s whenever
    /// frames stall.
    fn set_keepalive(&mut self, _payload: &[u8]) {}

    /// Limits how long the keepalive covers for a game that has stopped
    /// polling: [KEEPALIVE_LIMIT] by default. The transport measures the time
    /// since the last [poll](Self::poll) on its own clock (the IO thread, a
    /// browser worker or timer), since the game's frame loop is what has stalled. Once
    /// the limit passes it sends no more keepalives, so the server releases the
    /// seat's input 3 s later and closes it with code 6 after 5 s. The next
    /// poll starts the keepalive again if the connection is still open.
    ///
    /// The default ignores the limit, as for [set_keepalive](Self::set_keepalive).
    fn set_keepalive_limit(&mut self, _limit: Duration) {}

    /// Replaces [KEEPALIVE] as the silence after which the transport sends the
    /// keepalive and the interval at which it repeats it. A connection that
    /// holds no seat (a lobby) can use seconds and stop sending four datagrams
    /// a second; a match link keeps the default, since the server releases a
    /// seat's input after 3 s of silence and closes it after 5 s. Intervals
    /// are rounded up to a multiple of [KEEPALIVE], which is also the least.
    /// The [limit](Self::set_keepalive_limit) is unaffected.
    ///
    /// The default ignores the interval. A transport that wraps another must
    /// forward it, as for [set_keepalive](Self::set_keepalive).
    fn set_keepalive_interval(&mut self, _interval: Duration) {}

    /// Bounds the reliable frames held for a game that is not polling, on a
    /// transport that cannot stop reading: [UNPOLLED_FRAME_CAP] by default,
    /// and never less than 64 KiB. It is a byte bound of its own; the
    /// keepalive limit does not enter into it.
    ///
    /// A game that stops polling (a hidden tab, a modal loop) leaves reliable
    /// frames unread. No transport drops them:
    /// - WebTransport and the native clients queue 64 KiB and then stop
    ///   reading the control stream, so memory stays at that and the server
    ///   is held back by flow control. They ignore this cap. The server can
    ///   send about a flow-control window more (1.25 MiB to a native QUIC
    ///   client; the browser's or the TCP stack's own otherwise) and queue
    ///   64 KiB itself; past that its send queue overflows and it closes the
    ///   connection with code 3.
    /// - A browser WebSocket delivers every message as it arrives, so its
    ///   client holds them up to this cap and past it closes with code 7
    ///   ([CloseReason::ReceiveQueueOverflow]).
    ///
    /// Keyframes are different: one that finds no room is dropped, because
    /// the server resends its keyframe until one is acknowledged.
    ///
    /// The default ignores the cap. A transport that wraps another must
    /// forward it, as for [set_keepalive](Self::set_keepalive).
    fn set_unpolled_frame_cap(&mut self, _bytes: usize) {}
}

/// Server end of every match connection on the process.
pub trait ServerTransport {
    /// Identity verified during admission. Anonymous guests have none.
    fn player(&self, _conn: ConnId) -> Option<Player> {
        None
    }
    /// The sign-in the connection's ticket named, checked during admission.
    fn login(&self, _conn: ConnId) -> Option<LoginId> {
        None
    }
    /// Whether both connections proved to be the same signed-in player in the same sign-in. Then
    /// the newer one may take the older one's place at once: the player dropped and came back. The
    /// same account signed in elsewhere is not the same sign-in.
    fn same_login(&self, a: ConnId, b: ConnId) -> bool {
        let who = |conn| Some((self.player(conn)?.account, self.login(conn)?));
        a != b && who(a).is_some_and(|a| Some(a) == who(b))
    }
    fn poll(&mut self, sink: &mut dyn FnMut(ConnId, ServerEvent<'_>));
    fn send_datagram(&mut self, conn: ConnId, payload: &[u8]) -> Result<(), SendError>;
    fn send_frame(
        &mut self,
        conn: ConnId,
        channel: Channel,
        payload: &[u8],
    ) -> Result<(), SendError>;
    fn close(&mut self, conn: ConnId, code: u16, reason: &str);
    /// The connection's counters. For a connection that has closed they stay
    /// at their final values until the poll after the one that reported the
    /// close, so a host can record them when it handles the close. After that,
    /// and for an unknown connection, they are zero.
    fn stats(&self, conn: ConnId) -> TransportStats;
    /// Whether a keyframe is still queued or being written by the local IO driver.
    fn keyframe_pending(&self, _conn: ConnId) -> bool {
        false
    }
    /// Report a datagram whose payload failed the match decoder. Call after
    /// polling, once per malformed datagram. Rate limits belong to the IO end.
    fn report_malformed_datagram(&mut self, _conn: ConnId) {}
    /// Handshakes refused or timed out before a connection opened, per transport.
    fn admission_stats(&self) -> AdmissionStats {
        AdmissionStats::default()
    }
}

#[cfg(any(
    all(
        not(target_arch = "wasm32"),
        any(feature = "server", feature = "client-native")
    ),
    all(target_arch = "wasm32", feature = "client-web")
))]
mod framing;
#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "server", feature = "client-native")
))]
mod native;
#[cfg(all(target_arch = "wasm32", feature = "client-web"))]
mod web;

#[cfg(all(not(target_arch = "wasm32"), feature = "server"))]
pub use native::{
    CertificateConfig, FileReply, FileRoutes, QuicServer, ServerConfig, pem_cert_hash,
};
#[cfg(all(not(target_arch = "wasm32"), feature = "client-native"))]
pub use native::{
    FetchError, NativeClient, connect, connect_websocket, connect_webtransport, fetch, fetch_from,
    fetch_status, https_get, set_fallback_host, webtransport_get,
};
#[cfg(all(target_arch = "wasm32", feature = "client-web"))]
pub use web::{WebClient, connect, connect_websocket, connect_webtransport, fetch_status};

/// Native and browser clients dial HTTPS WebTransport and WSS at this authority
/// (host and optional port). For IPv6 literals use brackets.
///
/// A development server mints a self-signed leaf (`CertificateConfig::dev()`)
/// and publishes its SHA-256 at `/cert-hash` over plain HTTP on the same
/// authority. A native client pins that hash with
/// `with_dev_certificate` (native client builds) instead of assembling
/// [`cert_hash`](Self::cert_hash) by hand; a browser reads the same hash from
/// the page's `certHash` parameter with [`parse_cert_hash`]. A production
/// deployment leaves `cert_hash` unset and relies on the CA store.
#[derive(Clone, Debug)]
pub struct ConnectConfig {
    pub authority: String,
    /// Opt in to dev TLS with the SHA-256 of the server's leaf certificate.
    /// WebTransport and native WSS use this pin. Browser WSS uses the browser's CA store.
    /// Parse a trusted `certHash` page parameter or dev `/cert-hash` response
    /// with [parse_cert_hash]. Leave unset for production CA verification.
    pub cert_hash: Option<[u8; 32]>,
    /// Explicit native WSS trust configuration, e.g. a private CA. Takes precedence over the pin.
    #[cfg(all(not(target_arch = "wasm32"), feature = "client-native"))]
    pub websocket_tls: Option<std::sync::Arc<rustls::ClientConfig>>,
}

impl ConnectConfig {
    pub fn new(authority: impl Into<String>) -> Self {
        Self {
            authority: authority.into(),
            cert_hash: None,
            #[cfg(all(not(target_arch = "wasm32"), feature = "client-native"))]
            websocket_tls: None,
        }
    }
}

/// A native client trusts a development server by pinning its certificate.
#[cfg(all(not(target_arch = "wasm32"), feature = "client-native"))]
impl ConnectConfig {
    /// Pins the certificate a development server publishes.
    ///
    /// `CertificateConfig::dev()` mints a self-signed leaf and serves its
    /// SHA-256 at `/cert-hash` on the same authority over plain HTTP. This
    /// reads that route and sets [`ConnectConfig::cert_hash`], which is the
    /// whole trust story for a localhost development server. A production
    /// client leaves the pin unset and relies on the CA store.
    ///
    /// `timeout` bounds the TCP connect and the request's reads and writes.
    /// A route that does not answer with a SHA-256 is
    /// [`std::io::ErrorKind::InvalidData`].
    pub fn with_dev_certificate(mut self, timeout: Duration) -> std::io::Result<Self> {
        self.cert_hash = Some(fetch_cert_hash(&self.authority, timeout)?);
        Ok(self)
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "client-native"))]
fn fetch_cert_hash(authority: &str, timeout: Duration) -> std::io::Result<[u8; 32]> {
    use std::io::{Read as _, Write as _};
    let mut stream = std::net::TcpStream::connect_timeout(
        &authority
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no address"))?,
        timeout,
    )?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "GET /cert-hash HTTP/1.0\r\nHost: {authority}\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    let body = response
        .split_once("\r\n\r\n")
        .map_or("", |(_, body)| body.trim());
    parse_cert_hash(body).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{authority} did not publish a dev certificate hash at /cert-hash"),
        )
    })
}

/// Parses the hex SHA-256 digest from `/cert-hash` or the browser's `certHash` parameter.
pub fn parse_cert_hash(hex: &str) -> Option<[u8; 32]> {
    let hex = hex.trim().as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let mut hash = [0; 32];
    let (pairs, _) = hex.as_chunks::<2>();
    for (byte, pair) in hash.iter_mut().zip(pairs) {
        let high = char::from(pair[0]).to_digit(16)? as u8;
        let low = char::from(pair[1]).to_digit(16)? as u8;
        *byte = (high << 4) | low;
    }
    Some(hash)
}

#[cfg(any(
    all(not(target_arch = "wasm32"), feature = "client-native"),
    all(target_arch = "wasm32", feature = "client-web")
))]
const CONNECT_TIMEOUT: Duration = Duration::from_millis(2500);
#[cfg(any(
    all(not(target_arch = "wasm32"), feature = "client-native"),
    all(target_arch = "wasm32", feature = "client-web")
))]
const CHOICE_TTL: Duration = Duration::from_secs(600);

/// ACME provisioning tools for production identities.
#[cfg(all(not(target_arch = "wasm32"), feature = "acme"))]
pub use rustls_acme;

#[cfg(test)]
fn test_policy(additional_first_kinds: &'static [u8]) -> ControlPolicy {
    ControlPolicy {
        additional_first_kinds,
        ..ControlPolicy::new(1, 6)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reliable_send_full_measures_only_the_rust_queue() {
        // The queue cap admits a frame that fits exactly.
        assert!(!reliable_send_full(FRAME_QUEUE_BYTES - 100, 100));
        assert!(reliable_send_full(FRAME_QUEUE_BYTES - 100, 101));
        assert!(reliable_send_full(FRAME_QUEUE_BYTES, 1));
        // Stale or hostile counters saturate rather than wrap.
        assert!(reliable_send_full(usize::MAX, 1));
    }

    #[test]
    fn reliable_drain_waits_while_the_browser_buffer_is_full() {
        // Nothing queued in Rust, so there is nothing to drain.
        assert!(!drain_reliable(0, 0, 100));
        // The browser backlog plus the next frame fits under the cap.
        assert!(drain_reliable(500, FRAME_QUEUE_BYTES - 100, 100));
        // Draining would push the browser backlog past the cap.
        assert!(!drain_reliable(500, FRAME_QUEUE_BYTES - 99, 100));
        // A full browser buffer waits even for a small frame.
        assert!(!drain_reliable(500, FRAME_QUEUE_BYTES, 1));
        // Saturates rather than wrapping.
        assert!(!drain_reliable(1, usize::MAX, 1));
    }

    #[test]
    fn an_orderly_close_flushes_queued_control_frames_before_returning() {
        let waiting = SendBranch::Waiting;
        // The game queued Leave, then asked for an orderly close while reliable
        // bytes were still in flight: re-enter the loop to flush it.
        assert_eq!(
            send_step(Some(CloseReason::Normal), true, waiting),
            SendStep::Flush
        );
        assert_eq!(
            send_step(Some(CloseReason::ServerShutdown), true, waiting),
            SendStep::Flush
        );
        // An overflow close drops the queue and returns immediately.
        assert_eq!(
            send_step(Some(CloseReason::SendQueueOverflow), true, waiting),
            SendStep::Return
        );
        // Nothing queued means there is nothing to flush.
        assert_eq!(
            send_step(Some(CloseReason::Normal), false, waiting),
            SendStep::Return
        );
        // The draining branch already gave control frames priority.
        assert_eq!(
            send_step(Some(CloseReason::Normal), true, SendBranch::Draining),
            SendStep::Return
        );
        // Without a close the loop sends the result.
        assert_eq!(send_step(None, true, waiting), SendStep::Send);
        assert_eq!(send_step(None, false, SendBranch::Draining), SendStep::Send);
    }

    #[test]
    fn a_websocket_the_browser_is_closing_takes_no_send_and_ends_with_the_peers_code() {
        // `readyState`: CONNECTING, OPEN, CLOSING, CLOSED.
        let (connecting, closing, closed) = (0, 2, 3);
        let idle = Close::from_code(close_code::IDLE);
        // An open socket takes messages.
        assert_eq!(SocketPhase::of(WS_OPEN, None), SocketPhase::Open);
        // The match's close frame has reached the browser, which has not dispatched the close
        // event: the socket takes nothing more, and the transport does not end with a code it
        // has not been told.
        assert_eq!(SocketPhase::of(closing, None), SocketPhase::Closing);
        // CLOSED with the event still to come (a paused page holds it) is the same wait.
        assert_eq!(SocketPhase::of(closed, None), SocketPhase::Closing);
        // A socket never goes back to CONNECTING, and one that did would take no message either.
        assert_eq!(SocketPhase::of(connecting, None), SocketPhase::Closing);
        // The close event ends the transport with the peer's code, as on native.
        assert_eq!(
            SocketPhase::of(closed, Some(idle)),
            SocketPhase::Closed(idle)
        );
    }
}
