//! Transport, delta replication and the match loop for multiplayer games.
//!
//! `amper_net` sits between a [`Rules`](amper_core::Rules) simulation and the network. A game
//! describes what one recipient should see through [`replicate::Replicate`]; the crate quantises
//! it, encodes snapshots as deltas against an acknowledged baseline, and runs either a server
//! match or a client session. It names no game concepts: maps, seats and interest rules all come
//! from the game's replicator.
//!
//! # Main types
//!
//! - [`replicate::Replicate`]: what the game replicates and how a step input is assembled.
//! - [`replicate::PredictReplication`]: the client-side half, mapping a view to a checkpoint.
//! - [`server::ServerMatch`]: one match with a fixed seat count, stepped on a schedule.
//! - [`server::ServerLoop`]: a set of matches sharing one clock and transport.
//! - [`client::ClientSession`]: clock sync, input lead, prediction and interpolation.
//! - [`transport::Transport`] and [`transport::ServerTransport`]: polled client and server ends.
//! - [`transport::MemServer`]: an in-process transport for practice and tests.
//! - [`header::Protocol`]: the match generation and framing version in every datagram.
//! - [`slots::NetId`]: the stable id a replicated entity carries on the wire.
//! - [`frame::Cue`]: a droppable presentation event carried in a snapshot.
//! - [`event_ring::EventWire`]: a reliable event, resent until acknowledged.
//!
//! # Features
//!
//! - `server`: the tokio, QUIC and WebSocket server transports and certificate helpers.
//! - `client-native`: native WebTransport and WebSocket clients.
//! - `client-web`: the browser WebTransport and WebSocket clients.
//! - `acme`: ACME certificate provisioning for the server transport.
//! - `heap-scopes`: allocation tags from `amper_client_core` for heap reports.
//!
//! The codec and the pure-logic match loop build without any feature; the IO transports are
//! gated. A browser build selects `client-web`, a native client `client-native`.
//!
//! # Example
//!
//! Writing into an in-process transport, as a practice session and its tests do:
//!
//! ```
//! use amper_net::transport::{MemServer, Transport};
//!
//! let mut server = MemServer::for_attached_sessions();
//! let (_conn, mut client) = server.connect();
//! let _ = client.send_datagram(b"snapshot");
//! server.advance_to(std::time::Duration::from_millis(1));
//! client.poll(&mut |_received| {});
//! ```

pub mod baseline;
pub mod client;
pub mod event_ring;
pub mod flow;
pub mod frame;
pub mod fuzz;
pub mod header;
pub mod lobby;
pub mod priority;
pub mod replicate;
pub mod server;
pub mod slots;
pub mod status;
pub mod transport;

#[cfg(test)]
mod tests;
