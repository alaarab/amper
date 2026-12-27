use super::{framing::*, *};
use bytes::Bytes;
use std::io;
use tokio::time::Instant;

mod queue;
mod wt;

#[cfg(feature = "server")]
mod cert;
#[cfg(feature = "client-native")]
mod client;
#[cfg(feature = "client-native")]
mod fallback;
#[cfg(feature = "client-native")]
mod fetch;
#[cfg(feature = "client-native")]
mod nat64;
#[cfg(feature = "server")]
mod server;
mod ws;

#[cfg(feature = "server")]
pub use cert::{CertificateConfig, pem_cert_hash};
#[cfg(feature = "client-native")]
pub use client::{NativeClient, connect, connect_websocket, connect_webtransport};
#[cfg(feature = "client-native")]
pub use fallback::set_fallback_host;
#[cfg(feature = "client-native")]
pub use fetch::{FetchError, fetch, fetch_from, fetch_status, https_get, webtransport_get};
#[cfg(feature = "server")]
pub use server::{FileReply, FileRoutes, QuicServer, ServerConfig};

/// The query that asks a WebTransport file session to start partway.
const OFFSET_QUERY: &str = "offset=";

/// The value of a header in an HTTP/1.x head.
fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.split("\r\n")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

type Error = Box<dyn std::error::Error + Send + Sync>;

#[cfg(feature = "client-native")]
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// The QUIC close code of a server whose [ServerConfig::handshake_timeout] ran out: HTTP/3's
/// H3_REQUEST_INCOMPLETE.
const HANDSHAKE_TIMED_OUT: quinn::VarInt = quinn::VarInt::from_u32(0x10d);

fn install_ring_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

fn quic_config() -> quinn::TransportConfig {
    let mut config = quinn::TransportConfig::default();
    config
        // HTTP/3 needs its own streams in addition to the match streams.
        .max_concurrent_bidi_streams(8u32.into())
        .max_concurrent_uni_streams(16u32.into())
        .max_idle_timeout(Some(
            quinn::IdleTimeout::try_from(Duration::from_secs(10)).unwrap(),
        ))
        .keep_alive_interval(Some(Duration::from_secs(2)))
        .datagram_receive_buffer_size(Some(DATAGRAM_QUEUE * MAX_DATAGRAM))
        .datagram_send_buffer_size(DATAGRAM_QUEUE * MAX_DATAGRAM)
        .congestion_controller_factory(
            std::sync::Arc::new(quinn::congestion::BbrConfig::default()),
        );
    config
}

fn runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

mod limits;

#[cfg(all(test, feature = "server", feature = "client-native"))]
mod tests;
