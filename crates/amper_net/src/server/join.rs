//! Seat assignment for hosts: answer `Join` frames with a free seat and buffer
//! the replies until the transport poll has returned.

use crate::{
    replicate::Replicate,
    server::ServerMatch,
    transport::{Channel, ConnId, JoinProtocol, SendError, ServerTransport, close_code},
};
use amper_core::{Rules, Seat};

/// What a join needs answered, kept until the poll that produced it returns.
enum Reply {
    Welcome { conn: ConnId, seat: Seat },
    Refused { conn: ConnId },
    Replaced { conn: ConnId },
}

/// Assigns seats to the connections that join, and buffers the answers until
/// the transport poll has returned.
///
/// A host feeds every control frame to [`Self::is_join`] and [`Self::is_ready`],
/// calls [`Self::join`] or [`Self::ready`] for the ones that match, and calls
/// [`Self::flush`] once [`ServerMatch::poll`] has returned. It never writes a
/// `Welcome` frame or a refusal close by hand, and it closes the connection a
/// join replaced with code 4.
///
/// A seat is held from `Join` to `Ready` and is not attached, so the match
/// sends the connection no keyframe until the client's session is polling it.
/// [`Self::ready`] releases the hold for [`ServerMatch::attach`], and the seat
/// stays out of [`Self::free_seat`] from then until the connection closes.
///
/// The `Welcome` is three bytes: the version, its kind and the seat. A game
/// whose welcome carries more (defs, field widths, a resume token) answers
/// joins for its own layout and uses [`ServerMatch::free_seat`] and
/// [`Self::admit`] for the assignment.
pub struct SeatHost {
    protocol: JoinProtocol,
    seats: usize,
    /// Connections between `Join` and `Ready`: a seat is held for them.
    offered: Vec<(ConnId, Seat)>,
    /// Connections that readied, kept so their close can name the seat.
    seated: Vec<(ConnId, Seat)>,
    replies: Vec<Reply>,
}

impl SeatHost {
    /// Answer `Join` frames with one of `seats` seats.
    pub fn new(protocol: JoinProtocol, seats: usize) -> Self {
        Self {
            protocol,
            seats,
            offered: Vec::new(),
            seated: Vec::new(),
            replies: Vec::new(),
        }
    }

    /// The control kinds this host answers, for a client's
    /// [`Join`](crate::client::Join) and a game's own control frames.
    pub fn protocol(&self) -> JoinProtocol {
        self.protocol
    }

    /// Whether `frame` is this handshake's `Join`.
    pub fn is_join(&self, frame: &[u8]) -> bool {
        self.matches(frame, self.protocol.join)
    }

    /// Whether `frame` is this handshake's `Ready`.
    pub fn is_ready(&self, frame: &[u8]) -> bool {
        self.matches(frame, self.protocol.ready)
    }

    fn matches(&self, frame: &[u8], kind: u8) -> bool {
        frame.first() == Some(&self.protocol.version) && frame.get(1) == Some(&kind)
    }

    /// Whether a seat is held for, or was readied by, a connection.
    fn held(&self, seat: Seat) -> bool {
        self.offered
            .iter()
            .chain(&self.seated)
            .any(|&(_, held)| held == seat)
    }

    /// The lowest seat that is neither attached nor spoken for by a connection.
    ///
    /// A connection that sent `Join` has its seat held until it readies, so
    /// this skips those too: two joins never receive the same seat.
    pub fn free_seat<R: Rules, P: Replicate<R>, const NU: usize, const NX: usize>(
        &self,
        authority: &ServerMatch<R, P, NU, NX>,
    ) -> Option<Seat> {
        (0..self.seats)
            .map(|seat| seat as Seat)
            .find(|&seat| authority.seat_link(seat).is_none() && !self.held(seat))
    }

    /// Hold the lowest free seat for a connection that sent `Join` and queue
    /// its `Welcome`.
    ///
    /// Returns the seat, or `None` when every seat is attached or held; then a
    /// refusal close is queued for [`Self::flush`]. A repeated `Join` on the
    /// same connection is answered with the seat it already has, readied or not.
    pub fn join<R: Rules, P: Replicate<R>, const NU: usize, const NX: usize>(
        &mut self,
        authority: &ServerMatch<R, P, NU, NX>,
        conn: ConnId,
    ) -> Option<Seat> {
        if let Some(seat) = self.seat(conn) {
            self.replies.push(Reply::Welcome { conn, seat });
            return Some(seat);
        }
        match self.free_seat(authority) {
            Some(seat) => self.offer(conn, seat),
            None => {
                self.replies.push(Reply::Refused { conn });
                None
            }
        }
    }

    /// Hold `seat` for a connection that sent `Join`, for a host that picks
    /// the seat itself (a lobby, a party, a rejoin).
    ///
    /// Returns the seat, or `None` when it is attached, held or out of range;
    /// then a refusal close is queued for [`Self::flush`].
    pub fn admit<R: Rules, P: Replicate<R>, const NU: usize, const NX: usize>(
        &mut self,
        authority: &ServerMatch<R, P, NU, NX>,
        conn: ConnId,
        seat: Seat,
    ) -> Option<Seat> {
        if let Some(held) = self.seat(conn) {
            self.replies.push(Reply::Welcome { conn, seat: held });
            return Some(held);
        }
        let free = usize::from(seat) < self.seats
            && authority.seat_link(seat).is_none()
            && !self.held(seat);
        if !free {
            self.replies.push(Reply::Refused { conn });
            return None;
        }
        self.offer(conn, seat)
    }

    fn offer(&mut self, conn: ConnId, seat: Seat) -> Option<Seat> {
        self.offered.push((conn, seat));
        self.replies.push(Reply::Welcome { conn, seat });
        Some(seat)
    }

    /// The seat held for a connection that has joined but not readied.
    pub fn offered(&self, conn: ConnId) -> Option<Seat> {
        self.offered
            .iter()
            .find(|&&(id, _)| id == conn)
            .map(|&(_, seat)| seat)
    }

    /// The seat this connection took, readied or not.
    pub fn seat(&self, conn: ConnId) -> Option<Seat> {
        self.offered(conn).or_else(|| {
            self.seated
                .iter()
                .find(|&&(id, _)| id == conn)
                .map(|&(_, seat)| seat)
        })
    }

    /// The connection readied: release the seat it was offered and return it
    /// for [`ServerMatch::attach`].
    ///
    /// `None` for a connection that did not join. The seat stays out of
    /// [`Self::free_seat`] until the connection closes, so the host may attach
    /// now or after its next poll.
    pub fn ready(&mut self, conn: ConnId) -> Option<Seat> {
        let index = self.offered.iter().position(|&(id, _)| id == conn)?;
        let (conn, seat) = self.offered.remove(index);
        self.seated.push((conn, seat));
        Some(seat)
    }

    /// Queue a close with code 4 for the connections a join replaced.
    ///
    /// Pass what [`ServerMatch::attach`] returned: a seat is not replaced in
    /// the match alone, the old connection has to be closed too.
    pub fn replaced(&mut self, conns: impl IntoIterator<Item = ConnId>) {
        self.replies
            .extend(conns.into_iter().map(|conn| Reply::Replaced { conn }));
    }

    /// Forget a closed connection, returning the seat it held or took.
    ///
    /// Answers still queued for it are dropped: the transport would refuse
    /// them. Call this for every `Closed` event, whether the connection had
    /// joined or not.
    pub fn forget(&mut self, conn: ConnId) -> Option<Seat> {
        self.replies.retain(|reply| match reply {
            Reply::Welcome { conn: id, .. }
            | Reply::Refused { conn: id }
            | Reply::Replaced { conn: id } => *id != conn,
        });
        let seat = self.seat(conn)?;
        self.offered.retain(|&(id, _)| id != conn);
        self.seated.retain(|&(id, _)| id != conn);
        Some(seat)
    }

    /// Send the queued `Welcome` frames and close the refused and replaced
    /// connections.
    ///
    /// Returns the replies the transport refused, so the host can log them;
    /// that connection reports `Closed` on its next poll.
    pub fn flush(&mut self, transport: &mut impl ServerTransport) -> Vec<(ConnId, SendError)> {
        let mut failed = Vec::new();
        for reply in self.replies.drain(..) {
            match reply {
                Reply::Welcome { conn, seat } => {
                    let frame = [self.protocol.version, self.protocol.welcome, seat];
                    if let Err(error) = transport.send_frame(conn, Channel::Control, &frame) {
                        failed.push((conn, error));
                    }
                }
                Reply::Refused { conn } => {
                    transport.close(conn, close_code::REFUSED, "the match is full");
                }
                Reply::Replaced { conn } => {
                    transport.close(conn, close_code::REPLACED, "seat replaced");
                }
            }
        }
        failed
    }
}
