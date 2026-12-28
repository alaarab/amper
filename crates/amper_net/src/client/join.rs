//! The control handshake that gives a client its seat on a match.
//!
//! `amper_net` carries the match, not the lobby: the server picks the seat and
//! the client has to learn it before it can predict. The exchange runs on the
//! reliable control stream as a version byte and a kind byte
//! ([`JoinProtocol`]): `Join`, `Welcome { seat }`, then `Ready` once the
//! caller's session exists. This module drives every poll and hands the
//! connection on, so a client never hand-polls the transport for a seat.

use crate::status::Compat;
use crate::transport::{
    Channel, Close, Handshake, HandshakeEnd, JoinProtocol, Seen, SendError, Transport,
};
use amper_core::Seat;
use std::time::Duration;

/// Polls between checks while [`Join::wait`] is in flight: short enough to feel
/// instant, long enough not to spin a core.
#[cfg(not(target_arch = "wasm32"))]
const JOIN_POLL: Duration = Duration::from_millis(2);

/// Where a join stands after one poll.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JoinState {
    /// The transport has not opened yet, so `Join` is not sent.
    Connecting,
    /// `Join` is sent and the server has not answered.
    Waiting,
    /// The server assigned this seat: build the session, then call
    /// [`Join::ready`].
    Seat(Seat),
    /// The server closed the connection before handing out a seat.
    Closed(Close),
}

/// Why the join handshake did not produce a seat.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JoinError {
    /// The transport refused a control frame.
    Send(SendError),
    /// The server closed the connection before offering a seat.
    Closed(Close),
    /// A malformed `Welcome`, or the handshake buffer filled before a blocking wait got one.
    Protocol,
    /// [`Join::ready`] was called before the server offered a seat.
    NotWelcomed,
    /// No seat arrived before the deadline.
    Timeout,
}

impl std::fmt::Display for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Send(error) => write!(f, "could not send the join: {error}"),
            Self::Closed(close) => write!(
                f,
                "the server closed the join with code {} ({:?})",
                close.code, close.reason
            ),
            Self::Protocol => f.write_str("the server did not provide a valid welcome"),
            Self::NotWelcomed => f.write_str("the server has not offered a seat yet"),
            Self::Timeout => f.write_str("no seat arrived before the deadline"),
        }
    }
}

impl std::error::Error for JoinError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Send(error) => Some(error),
            _ => None,
        }
    }
}

/// One client's join handshake: send `Join`, wait for `Welcome`, then hand the
/// connection to a session with everything that arrived beside it.
///
/// A frame loop that cannot block drives [`Join::poll`] each frame; a host that
/// can block calls [`Join::wait`]. Once the state is [`JoinState::Seat`], build
/// the session, call [`Join::ready`] and give the returned transport to
/// [`ClientSession::frame`](crate::client::ClientSession::frame): messages the
/// handshake read in the meantime are delivered on its first poll.
///
/// [`Handshake`] does the holding: reliable frames are never dropped, datagrams
/// keep only the newest 64, and each arrives with the age it was read at.
pub struct Join {
    handshake: Handshake,
    protocol: JoinProtocol,
    body: Vec<u8>,
    timing: Option<super::JoinTiming>,
    checked: bool,
    asked: bool,
    pending_compat: Option<Compat>,
    ticket: Option<String>,
    seat: Option<Seat>,
    /// The whole `Welcome`, kept for a game whose welcome carries more than the
    /// seat byte.
    welcome: Option<Vec<u8>>,
}

impl Join {
    /// Send a short-lived play ticket after compatibility and before the Join frame.
    pub fn with_ticket(mut self, ticket: impl Into<String>) -> Self {
        self.ticket = Some(ticket.into());
        self
    }
    /// Start the handshake on a transport that is already dialling.
    ///
    /// `Join` goes out as soon as [`Transport::is_open`] says the connection is
    /// open; [`Join::ready`] answers a seat with `Ready`.
    #[allow(clippy::disallowed_methods)] // Arrival dating is presentation, not rules.
    pub fn new(transport: Box<dyn Transport>, protocol: JoinProtocol) -> Self {
        Self::with_handshake(Handshake::new(transport), protocol)
    }

    /// As [`Join::new`], dating held messages on `clock`, which must not run
    /// backwards. A test or a simulation passes the virtual clock its memory
    /// transport runs on.
    pub fn with_clock(
        transport: Box<dyn Transport>,
        protocol: JoinProtocol,
        clock: impl Fn() -> Duration + 'static,
    ) -> Self {
        Self::with_handshake(Handshake::with_clock(transport, clock), protocol)
    }

    fn with_handshake(handshake: Handshake, protocol: JoinProtocol) -> Self {
        Self {
            handshake,
            protocol,
            body: Vec::new(),
            timing: None,
            checked: false,
            asked: false,
            pending_compat: None,
            ticket: None,
            seat: None,
            welcome: None,
        }
    }

    /// Bytes after the version and kind bytes of `Join`: the game's join body,
    /// such as a room code, a defs digest or a display name.
    ///
    /// Empty by default. A host that only assigns a seat reads the frame's
    /// first two bytes and ignores the rest.
    pub fn with_body(mut self, body: &[u8]) -> Self {
        self.body.clear();
        self.body.extend_from_slice(body);
        self
    }

    /// Observe the handshake with a timer started before dialling.
    pub fn with_timing(mut self, timer: super::JoinTiming) -> Self {
        self.timing = Some(timer);
        self
    }

    /// Sends compatibility metadata before the join. Use with a server that requires it.
    pub fn with_compat(mut self, compat: Compat) -> Self {
        self.pending_compat = Some(compat);
        self
    }

    /// The connection itself, for reading its state, its report or setting its
    /// keepalive. Polling it here would bypass the handshake.
    pub fn transport(&mut self) -> &mut dyn Transport {
        self.handshake.transport()
    }

    /// Poll the connection once and move the handshake on.
    ///
    /// No message except `Welcome` is consumed: everything the server sends
    /// before [`Join::ready`] is kept, with its arrival age, for the session.
    pub fn poll(&mut self) -> Result<JoinState, JoinError> {
        if let Some(seat) = self.seat {
            return Ok(JoinState::Seat(seat));
        }
        if !self.asked && self.handshake.transport().is_open() {
            if let Some(t) = &self.timing {
                t.transport_opened();
            }
            if let Some(compat) = self.pending_compat {
                self.handshake
                    .transport()
                    .send_frame(Channel::Control, &compat.join_preface())
                    .map_err(JoinError::Send)?;
                self.pending_compat = None;
                self.checked = true;
            }
            if let Some(ticket) = &self.ticket {
                let frame = [crate::transport::TICKET_PREFIX, ticket.as_bytes()].concat();
                self.handshake
                    .transport()
                    .send_frame(Channel::Control, &frame)
                    .map_err(JoinError::Send)?;
                self.ticket = None;
            }
            let mut frame = vec![self.protocol.version, self.protocol.join];
            frame.extend_from_slice(&self.body);
            self.handshake
                .transport()
                .send_frame(Channel::Control, &frame)
                .map_err(JoinError::Send)?;
            self.asked = true;
            if let Some(t) = &self.timing {
                t.mark(|r| &mut r.handshake_sent);
            }
        }
        let protocol = self.protocol;
        let mut welcome = None;
        let mut frame_bytes = Vec::new();
        let mut malformed = false;
        let end = self.handshake.poll(&mut |frame| {
            if frame.first() == Some(&protocol.version) && frame.get(1) == Some(&protocol.welcome) {
                match frame.get(2) {
                    Some(&seat) => {
                        frame_bytes.clear();
                        frame_bytes.extend_from_slice(frame);
                        welcome = Some(seat);
                    }
                    None => malformed = true,
                }
                Seen::Take
            } else {
                Seen::Hold
            }
        });
        if let Some(HandshakeEnd::Closed(close)) = end {
            return Ok(JoinState::Closed(close));
        }
        if let Some(seat) = welcome {
            if let Some(t) = &self.timing {
                t.welcomed(self.checked);
            }
            self.seat = Some(seat);
            self.welcome = Some(frame_bytes);
            return Ok(JoinState::Seat(seat));
        }
        if malformed {
            return Err(JoinError::Protocol);
        }
        Ok(if self.asked {
            JoinState::Waiting
        } else {
            JoinState::Connecting
        })
    }

    /// Poll once instead of calling poll. A terminal close takes precedence
    /// over a Welcome in the same batch. Pass Duration::MAX for no deadline.
    pub fn poll_progress(&mut self, remaining: Duration) -> super::JoinProgress {
        use super::{Failure, JoinProgress::*, JoinTask};
        let result = self.poll();
        if let Some(HandshakeEnd::Closed(close)) = self.handshake.end() {
            if close == Close::CONNECTION_LOST
                && let Some(report) = self.transport().connect_report()
                && report.selected.is_none()
                && let Some((_, failure)) = report.failed.into_iter().flatten().next_back()
            {
                return Error(Failure::Dial(failure));
            }
            return Error(Failure::Closed(close));
        }
        match result {
            Err(error) => Error(error.into()),
            Ok(JoinState::Closed(close)) => Error(Failure::Closed(close)),
            Ok(JoinState::Seat(seat)) => Seat(seat),
            Ok(_) if self.handshake.end() == Some(HandshakeEnd::Full) => {
                Error(Failure::HandshakeFull)
            }
            Ok(JoinState::Connecting) => Connecting(JoinTask::Transport),
            Ok(JoinState::Waiting) if self.checked => Connecting(JoinTask::Compatibility),
            Ok(JoinState::Waiting) => Connecting(JoinTask::Welcome),
        }
        .deadline(remaining)
    }

    /// The seat the server assigned, once [`JoinState::Seat`] has been seen.
    pub fn seat(&self) -> Option<Seat> {
        self.seat
    }

    /// The whole `Welcome` frame the server answered with: the version, its
    /// kind, the seat, then whatever the game's welcome carries.
    pub fn welcome(&self) -> Option<&[u8]> {
        self.welcome.as_deref()
    }

    /// Say `Ready` and hand the connection to a session.
    ///
    /// Call this after building the session from [`Join::seat`]: the server
    /// attaches the seat when `Ready` arrives, and nothing it sends later is
    /// lost. Messages received before this call are replayed on the session's
    /// first poll, with the age they arrived.
    pub fn ready(mut self) -> Result<Box<dyn Transport>, JoinError> {
        if self.seat.is_none() {
            return Err(JoinError::NotWelcomed);
        }
        self.handshake
            .transport()
            .send_frame(
                Channel::Control,
                &[self.protocol.version, self.protocol.ready],
            )
            .map_err(JoinError::Send)?;
        if let Some(t) = &self.timing {
            t.mark(|r| &mut r.ready_sent);
        }
        Ok(self.handshake.finish())
    }
}

#[cfg(any(
    all(not(target_arch = "wasm32"), feature = "client-native"),
    all(target_arch = "wasm32", feature = "client-web")
))]
impl Join {
    /// Dial `config` and start the handshake.
    pub fn connect(config: &crate::transport::ConnectConfig, protocol: JoinProtocol) -> Self {
        Self::new(crate::transport::connect(config), protocol)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Join {
    /// Drive the handshake to a seat, polling until the server answers, the
    /// connection closes or `timeout` passes.
    ///
    /// A blocking host uses this; a frame loop that must not block drives
    /// [`Join::poll`] instead.
    #[allow(clippy::disallowed_methods)] // A host's blocking wait, not rules: the wall clock is fine here.
    pub fn wait(&mut self, timeout: Duration) -> Result<Seat, JoinError> {
        let start = std::time::Instant::now();
        loop {
            match self.poll()? {
                JoinState::Seat(seat) => return Ok(seat),
                JoinState::Closed(close) => return Err(JoinError::Closed(close)),
                JoinState::Connecting | JoinState::Waiting => {}
            }
            // Full is terminal. No later poll can read a Welcome.
            if self.handshake.end() == Some(HandshakeEnd::Full) {
                return Err(JoinError::Protocol);
            }
            if start.elapsed() >= timeout {
                return Err(JoinError::Timeout);
            }
            std::thread::sleep(JOIN_POLL);
        }
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;
    use crate::{
        client::{Failure, JoinProgress, JoinTask},
        transport::{MemServer, ServerTransport},
    };

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn blocking_join_accepts_an_unlimited_wait() {
        let mut server = MemServer::for_attached_sessions();
        let (conn, client) = server.connect();
        let mut join = Join::new(Box::new(client), JoinProtocol::new(1, 1, 2, 3));
        server
            .send_frame(conn, Channel::Control, &[1, 2, 7])
            .unwrap();
        server.advance_to(Duration::from_secs(1));
        assert_eq!(join.wait(Duration::MAX), Ok(7));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn blocking_join_preserves_a_close_batched_with_welcome() {
        let mut server = MemServer::for_attached_sessions();
        let (conn, client) = server.connect();
        let mut join = Join::new(Box::new(client), JoinProtocol::new(1, 1, 2, 3));
        assert_eq!(join.poll(), Ok(JoinState::Waiting));
        server
            .send_frame(conn, Channel::Control, &[1, 2, 7])
            .unwrap();
        let code = crate::transport::close_code::REPLACED;
        server.close(conn, code, "seat replaced");
        server.advance_to(Duration::from_secs(1));
        assert_eq!(
            join.wait(Duration::ZERO),
            Err(JoinError::Closed(Close::from_code(code)))
        );
        assert_eq!(join.seat(), None);
        assert_eq!(join.welcome(), None);
    }

    #[test]
    fn full_before_welcome_is_visible_without_changing_legacy_poll() {
        let mut server = MemServer::for_attached_sessions();
        let (conn, client) = server.connect();
        let mut join = Join::new(Box::new(client), JoinProtocol::new(1, 1, 2, 3));
        join.handshake = join.handshake.with_frame_budget(1);
        assert_eq!(
            join.poll_progress(Duration::MAX),
            JoinProgress::Connecting(JoinTask::Welcome)
        );
        server
            .send_frame(conn, Channel::Control, &[1, 9, 42])
            .unwrap();
        server.advance_to(Duration::from_secs(1));
        assert_eq!(
            join.poll_progress(Duration::MAX),
            JoinProgress::Error(Failure::HandshakeFull)
        );
        assert_eq!(join.poll().unwrap(), JoinState::Waiting);
        #[cfg(not(target_arch = "wasm32"))]
        assert_eq!(join.wait(Duration::ZERO), Err(JoinError::Protocol));
    }

    #[test]
    fn deadline_and_bad_welcome_are_distinct() {
        let mut server = MemServer::for_attached_sessions();
        let (conn, client) = server.connect();
        let mut join = Join::new(Box::new(client), JoinProtocol::new(1, 1, 2, 3));
        assert_eq!(
            join.poll_progress(Duration::ZERO),
            JoinProgress::Error(Failure::Timeout)
        );
        server.send_frame(conn, Channel::Control, &[1, 2]).unwrap();
        server.advance_to(Duration::from_secs(1));
        assert_eq!(
            join.poll_progress(Duration::MAX),
            JoinProgress::Error(Failure::Handshake(JoinError::Protocol))
        );
    }
}
