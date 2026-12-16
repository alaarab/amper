//! Buffer authority output until the timed simulation work has finished.

use super::report::PeerTrace;
use amper_core::{Tick, wire::BitReader};
use amper_net::{
    header::{InputHeader, Protocol},
    transport::{
        Channel, ConnId, MAX_DATAGRAM, MemServer, SendError, ServerEvent, ServerTransport,
        TransportStats,
    },
};
use std::{cell::RefCell, collections::BTreeMap, ops::Range, rc::Rc};

enum Pending {
    Send {
        conn: ConnId,
        channel: Option<Channel>,
        bytes: Range<usize>,
    },
    Close {
        conn: ConnId,
        code: u16,
    },
}

/// Models the sim-side send boundary. MemTransport scheduling and copies run when
/// the staging buffer drains, outside the authority's timed and counted work.
pub(crate) struct Staging {
    pub server: MemServer,
    bytes: Vec<u8>,
    pending: Vec<Pending>,
    inputs: BTreeMap<ConnId, (Protocol, Rc<RefCell<PeerTrace>>)>,
    pub tick: Tick,
}

impl Staging {
    /// Preallocate send storage proportional to the number of simulated seats.
    pub fn new(server: MemServer, seats: usize) -> Self {
        Self {
            server,
            bytes: Vec::with_capacity(seats * (64 * 1024 + 64 * MAX_DATAGRAM)),
            pending: Vec::with_capacity(seats * (64 + 1024)),
            inputs: BTreeMap::new(),
            tick: 0,
        }
    }

    /// Associate a connection's input decoder and delivery history with its protocol.
    pub fn trace_input(&mut self, conn: ConnId, protocol: Protocol, trace: Rc<RefCell<PeerTrace>>) {
        self.inputs.insert(conn, (protocol, trace));
    }

    fn send(
        &mut self,
        conn: ConnId,
        channel: Option<Channel>,
        bytes: &[u8],
    ) -> Result<(), SendError> {
        if bytes.len()
            > channel.map_or_else(
                || usize::from(self.stats(conn).max_datagram),
                Channel::max_frame,
            )
        {
            return Err(SendError::TooLarge);
        }
        if self.pending.len() == self.pending.capacity()
            || bytes.len() > self.bytes.capacity() - self.bytes.len()
        {
            return Err(SendError::Full);
        }
        let start = self.bytes.len();
        self.bytes.extend_from_slice(bytes);
        self.pending.push(Pending::Send {
            conn,
            channel,
            bytes: start..self.bytes.len(),
        });
        Ok(())
    }

    /// Drain sends and closes in order. Failed reliable sends close the connection and failed
    /// datagrams are discarded.
    pub fn flush(&mut self) {
        for item in self.pending.drain(..) {
            match item {
                Pending::Send {
                    conn,
                    channel,
                    bytes,
                } => {
                    let bytes = &self.bytes[bytes];
                    if let Some(channel) = channel {
                        if self.server.send_frame(conn, channel, bytes).is_err() {
                            self.server.close(conn, 3, "reliable send queue full");
                        }
                    } else {
                        let _ = self.server.send_datagram(conn, bytes);
                    }
                }
                Pending::Close { conn, code } => self.server.close(conn, code, ""),
            }
        }
        self.bytes.clear();
    }
}

impl ServerTransport for Staging {
    fn poll(&mut self, sink: &mut dyn FnMut(ConnId, ServerEvent<'_>)) {
        self.server.poll(&mut |conn, event| {
            if let ServerEvent::Datagram(bytes) = event
                && let Some((protocol, trace)) = self.inputs.get(&conn)
                && let Ok(header) = InputHeader::read(&mut BitReader::new(bytes), *protocol)
            {
                trace.borrow_mut().record_delivery(self.tick, header);
            }
            sink(conn, event);
        });
    }

    fn send_datagram(&mut self, conn: ConnId, payload: &[u8]) -> Result<(), SendError> {
        self.send(conn, None, payload)
    }

    fn send_frame(
        &mut self,
        conn: ConnId,
        channel: Channel,
        payload: &[u8],
    ) -> Result<(), SendError> {
        self.send(conn, Some(channel), payload)
    }

    fn close(&mut self, conn: ConnId, code: u16, _: &str) {
        if self.pending.len() < self.pending.capacity() {
            self.pending.push(Pending::Close { conn, code });
        } else {
            self.server.close(conn, code, "");
        }
    }

    fn stats(&self, conn: ConnId) -> TransportStats {
        self.server.stats(conn)
    }
}
