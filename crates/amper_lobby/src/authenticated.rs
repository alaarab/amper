//! Ticket-only lobby over WebTransport or secure WebSocket.
mod shared;
use crate::{Server, Session};
use amper_accounts::ticket::{Keys, Verifier};
use amper_net::{
    flow::SERVER_FULL,
    lobby::{Action, LobbyService},
    transport::*,
};
use std::{collections::BTreeMap, net::SocketAddr};

pub const PROTOCOL: JoinProtocol = JoinProtocol::new(1, 2, 3, 4);

const MAX_DEFERRED: usize = 8;
/// How many players a lobby takes at a time unless [`Lobby::bind_with_limit`] says otherwise.
pub const PLAYERS: usize = 256;
/// Connections past the player limit, so that those players are told the lobby is full.
const TURNED_AWAY: usize = 64;

pub struct Lobby {
    transport: QuicServer,
    server: Server,
    sessions: BTreeMap<u64, Peer>,
    relay: Option<shared::Relay>,
}

/// The account service a lobby relays friends and parties to.
pub struct Social<'a> {
    /// Its HTTPS origin.
    pub origin: &'a str,
    /// The secret it shares with this lobby.
    pub relay_key: String,
    /// A private certificate authority to trust, in PEM.
    pub ca: Option<&'a [u8]>,
}

impl Lobby {
    pub fn bind(
        addr: SocketAddr,
        tls: CertificateConfig,
        keys: Keys,
        game: String,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Self::bind_with_limit(addr, tls, keys, game, None, PLAYERS)
    }

    /// Bind a ticket lobby to an HTTPS account origin, optionally trusting a private CA.
    pub fn bind_shared(
        addr: SocketAddr,
        tls: CertificateConfig,
        keys: Keys,
        game: String,
        origin: &str,
        relay_key: String,
        ca: Option<&[u8]>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let social = Social {
            origin,
            relay_key,
            ca,
        };
        Self::bind_with_limit(addr, tls, keys, game, Some(social), PLAYERS)
    }

    /// [`bind`](Self::bind), or [`bind_shared`](Self::bind_shared) with `social`, for at most `players`
    /// at a time. The next player's connection closes with
    /// [`close_code::FULL`](amper_net::transport::close_code::FULL), which reads as "The server is full."
    pub fn bind_with_limit(
        addr: SocketAddr,
        tls: CertificateConfig,
        keys: Keys,
        game: String,
        social: Option<Social<'_>>,
        players: usize,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let relay = social
            .map(|s| shared::Relay::new(game.clone(), s.origin, s.relay_key, s.ca))
            .transpose()?;
        Self::open(addr, tls, keys, game, relay, players)
    }

    fn open(
        addr: SocketAddr,
        tls: CertificateConfig,
        keys: Keys,
        game: String,
        relay: Option<shared::Relay>,
        players: usize,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        if keys.is_empty() || game.is_empty() || game.len() > 128 {
            return Err("provide public keys and a valid game ID".into());
        }
        let policy = ControlPolicy::without_chat(PROTOCOL.join)
            .with_accounts(Verifier::new(keys).for_game(game), Guests::Refuse);
        let policy = if relay.is_some() {
            policy.with_ticket_relay()
        } else {
            policy
        };
        let mut config = ServerConfig::new(addr, tls, policy);
        config.max_connections = players
            .checked_add(TURNED_AWAY)
            .filter(|_| players > 0)
            .ok_or("the player limit must be at least 1")?;
        Ok(Self {
            relay,
            transport: QuicServer::bind(config)?,
            server: Server::default().with_player_limit(players),
            sessions: BTreeMap::new(),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.transport.local_addr()
    }

    pub fn poll(&mut self) {
        if self.sessions.is_empty()
            && let Some(relay) = &mut self.relay
            && !relay.ready_to_admit()
        {
            return;
        }
        if let Some(relay) = &self.relay {
            if relay.supported {
                self.server.expire_lists(crate::retention_time());
            } else {
                amper_net::server::rooms::lock(&self.server.0)
                    .retained
                    .clear();
            }
        }
        let mut events = Vec::new();
        self.transport.poll(&mut |id, event| match event {
            ServerEvent::Frame(Channel::Control, bytes) => events.push((id, Some(bytes.to_vec()))),
            ServerEvent::Closed(_) => events.push((id, None)),
            _ => {}
        });
        for (id, frame) in events {
            let Some(bytes) = frame else {
                self.sessions.remove(&id.0);
                continue;
            };
            self.process(id, &bytes);
        }
        if let Some(relay) = self.relay.as_ref().filter(|relay| relay.supported) {
            shared::complete(&mut self.sessions, &relay.game);
            let mut completed = Vec::new();
            for (&id, peer) in &mut self.sessions {
                let reply = peer.take_held();
                peer.start_next(relay);
                if let Some(bytes) = reply {
                    completed.push((ConnId(id), bytes));
                }
            }
            for (id, bytes) in completed {
                self.send(id, &bytes);
            }
        }
    }

    fn send(&mut self, id: ConnId, bytes: &[u8]) {
        if self
            .transport
            .send_frame(id, Channel::Control, bytes)
            .is_err()
        {
            self.transport
                .close(id, close_code::SEND_QUEUE_OVERFLOW, "slow reader");
        }
    }
    fn process(&mut self, id: ConnId, bytes: &[u8]) {
        // Once MORE is in flight a second response cannot share the stream.
        // The local command may have been sent before the client saw MORE.
        if bytes != NEXT
            && self.relay.as_ref().is_some_and(|relay| relay.supported)
            && let Some(peer) = self.sessions.get_mut(&id.0)
            && !peer.pending.is_empty()
        {
            if !peer.defer(bytes) {
                self.transport.close(
                    id,
                    close_code::REFUSED,
                    "invalid or excessive deferred action",
                );
            }
            return;
        }
        if let Some(reply) = self.reply(id, bytes) {
            self.send(id, &reply);
            if bytes == NEXT {
                if let Some(bytes) = self.sessions.get_mut(&id.0).and_then(Peer::take_held) {
                    self.send(id, &bytes);
                }
                // Drain before processing later input from the same poll. A
                // deferred Browse may itself need more than one chunk.
                for _ in 0..MAX_DEFERRED {
                    let Some(peer) = self.sessions.get_mut(&id.0) else {
                        break;
                    };
                    if !peer.pending.is_empty() {
                        break;
                    }
                    let Some(action) = peer.deferred.pop_front() else {
                        break;
                    };
                    let Some(reply) = peer.independent(Some(action)) else {
                        break;
                    };
                    self.send(id, &reply);
                }
            }
        } else if self
            .sessions
            .get(&id.0)
            .is_some_and(|peer| peer.queue.len() > 8)
        {
            self.transport
                .close(id, close_code::REFUSED, "too many requests");
        } else if !self
            .sessions
            .get(&id.0)
            .is_some_and(|peer| peer.waiting.is_some())
        {
            self.transport.close(
                id,
                close_code::REFUSED,
                "invalid lobby request or already connected",
            );
        }
    }

    fn reply(&mut self, id: ConnId, bytes: &[u8]) -> Option<Vec<u8>> {
        if bytes == [PROTOCOL.version, PROTOCOL.join] && !self.sessions.contains_key(&id.0) {
            let player = self.transport.player(id)?;
            let session = match self.server.connect(&player.account.to_string()) {
                Ok(session) => session,
                Err(words) => {
                    if words == SERVER_FULL {
                        // The first close wins over the general one for a request without a reply.
                        self.transport.close(id, close_code::FULL, words);
                    }
                    return None;
                }
            };
            self.sessions.insert(
                id.0,
                Peer {
                    session,
                    deferred: Default::default(),
                    credential: self
                        .transport
                        .relay_ticket(id)
                        .unwrap_or_default()
                        .to_owned(),
                    waiting: None,
                    held: None,
                    outage: false,
                    queue: Default::default(),
                    ready: false,
                    pending: Default::default(),
                },
            );
            return Some(vec![PROTOCOL.version, PROTOCOL.welcome, 0]);
        }
        let relay = self.relay.as_ref().filter(|r| r.supported);
        let peer = self.sessions.get_mut(&id.0)?;
        if !peer.pending.is_empty() {
            return (bytes == NEXT).then(|| chunk(&mut peer.pending));
        }
        if !peer.ready {
            if bytes != [PROTOCOL.version, PROTOCOL.ready] {
                return None;
            }
            peer.ready = true;
            if relay.is_some() {
                return peer.independent(None);
            }
        } else if let Some(relay) = relay {
            return peer.dispatch(relay, bytes);
        } else {
            if serde_json::from_slice::<amper_net::lobby::SocialRequest>(bytes).is_ok() {
                return serde_json::to_vec(&amper_net::lobby::SocialReply::UnavailableV1(
                    "This lobby uses local friends.".into(),
                ))
                .ok();
            }
            let action: Action = serde_json::from_slice(bytes).ok()?;
            peer.session.send(action);
        }
        peer.pending = serde_json::to_vec(&peer.session.poll()).ok()?.into();
        Some(chunk(&mut peer.pending))
    }
}

struct Peer {
    session: Session,
    deferred: std::collections::VecDeque<Action>,
    credential: String,
    waiting: Option<shared::Waiting>,
    held: Option<Vec<u8>>,
    outage: bool,
    queue: std::collections::VecDeque<shared::AccountAction>,
    ready: bool,
    pending: std::collections::VecDeque<u8>,
}

impl Peer {
    fn defer(&mut self, bytes: &[u8]) -> bool {
        if self.deferred.len() == MAX_DEFERRED {
            return false;
        }
        let Some(action) = shared::local_action(bytes) else {
            return false;
        };
        self.deferred.push_back(action);
        true
    }

    fn take_held(&mut self) -> Option<Vec<u8>> {
        if !self.pending.is_empty() {
            return None;
        }
        self.pending = self.held.take()?.into();
        Some(chunk(&mut self.pending))
    }
}

/// Request the next part before sending another action.
pub const NEXT: [u8; 2] = [1, 5];
/// A non-final control frame starts with this marker. The final frame is raw JSON bytes.
pub const MORE: [u8; 2] = [1, 6];

fn chunk(bytes: &mut std::collections::VecDeque<u8>) -> Vec<u8> {
    if bytes.len() <= MAX_CONTROL {
        return std::mem::take(bytes).into();
    }
    let mut frame = Vec::with_capacity(MAX_CONTROL);
    frame.extend(MORE);
    frame.extend(bytes.drain(..MAX_CONTROL - MORE.len()));
    frame
}

#[test]
fn large_replies_preserve_every_byte() {
    let json = serde_json::to_vec(&vec!["river"; 3000]).unwrap();
    let mut pending = json.clone().into();
    let mut received = Vec::new();
    for _ in 0..10 {
        let frame = chunk(&mut pending);
        assert!(frame.len() <= MAX_CONTROL);
        if let Some(part) = frame.strip_prefix(&MORE) {
            received.extend_from_slice(part);
        } else {
            received.extend(frame);
            assert_eq!(received, json);
            return;
        }
    }
    panic!("too many chunks");
}
