use super::{limits::PENDING_PER_SOURCE, *};
use crate::{tests::allocation::assert_no_heap, transport::admission::JOIN_TIMEOUT};
use futures_util::{SinkExt, StreamExt};
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, pem::PemObject},
};
use std::{
    collections::BTreeSet,
    fs,
    net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, UdpSocket},
    path::PathBuf,
    sync::Arc,
    thread,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpSocket, TcpStream},
    time::{self, sleep, timeout},
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config, tungstenite::Message,
};
use web_transport_quinn::ClientError;

#[cfg(target_os = "linux")]
use {super::limits::PENDING_LIMIT, std::collections::BTreeMap};

/// Stops a test whose peer never answers. It is not a bound any test checks:
/// a loaded host can keep the server thread off the CPU for seconds.
const WAIT: Duration = Duration::from_secs(60);
const JOIN: &[u8] = &[1, 1, 0xA1];

fn config(certificates: CertificateConfig) -> ServerConfig {
    let mut config = ServerConfig::new(
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into(),
        certificates,
        test_policy(&[]),
    );
    // A loaded CI host can starve a handshake past the default deadline. Tests
    // that check the deadline set their own.
    config.handshake_timeout = WAIT;
    config
}

async fn until<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    timeout(WAIT, async {
        loop {
            if let Some(output) = poll() {
                return output;
            }
            pause().await;
        }
    })
    .await
    .expect("loopback condition timed out")
}

/// The gap between two checks of a condition that another thread or the
/// loopback network brings about. No test's outcome depends on its length.
async fn pause() {
    // wall-clock: poll backoff
    sleep(Duration::from_millis(1)).await;
}

async fn open(client: &mut dyn Transport, expected: TransportKind) {
    until(|| {
        client.poll(&mut |event| {
            if let Received::Closed(close) = event {
                panic!("handshake closed: {close:?}");
            }
        });
        client.is_open().then_some(())
    })
    .await;
    assert_eq!(client.kind(), expected);
}

async fn join(server: &mut QuicServer, client: &mut dyn Transport) -> ConnId {
    client.send_frame(Channel::Control, JOIN).unwrap();
    server_join(server).await
}

async fn server_join(server: &mut QuicServer) -> ConnId {
    wait_for_join(|sink| server.poll(sink)).await
}

async fn wait_for_join(mut poll: impl FnMut(&mut dyn FnMut(ConnId, ServerEvent<'_>))) -> ConnId {
    let mut peer = None;
    until(|| {
        let mut joined = None;
        poll(&mut |conn, event| match event {
            ServerEvent::Opened { peer: addr } => {
                assert!(addr.ip().is_loopback());
                peer = Some(conn);
            }
            ServerEvent::Frame(Channel::Control, payload) if payload == JOIN => {
                assert_eq!(peer, Some(conn));
                joined = Some(conn);
            }
            ServerEvent::Closed(close) => panic!("server closed before Join: {close:?}"),
            _ => {}
        });
        joined
    })
    .await
}

async fn round_trip(server: &mut QuicServer, client: &mut dyn Transport, conn: ConnId) {
    let limit = client.max_datagram();
    assert!((1_000..=MAX_DATAGRAM).contains(&limit));
    assert_eq!(
        client.send_datagram(&vec![0; limit + 1]),
        Err(SendError::TooLarge)
    );
    assert_eq!(
        client.send_frame(Channel::Keyframe, b"client keyframe"),
        Err(SendError::InvalidChannel)
    );
    let datagram: Vec<_> = (0..limit).map(|index| index as u8).collect();
    let control = vec![0x19; MAX_CONTROL];
    let keyframe: Vec<_> = (0..MAX_KEYFRAME).map(|index| (index >> 5) as u8).collect();

    client.send_datagram(&datagram).unwrap();
    client.send_frame(Channel::Control, &control).unwrap();
    let mut saw_datagram = false;
    let mut saw_control = false;
    until(|| {
        server.poll(&mut |id, event| {
            assert_eq!(id, conn);
            match event {
                ServerEvent::Datagram(body) => {
                    assert_eq!(body, datagram);
                    saw_datagram = true;
                }
                ServerEvent::Frame(Channel::Control, body) => {
                    assert_eq!(body, control);
                    saw_control = true;
                }
                other => panic!("unexpected server event: {other:?}"),
            }
        });
        (saw_datagram && saw_control).then_some(())
    })
    .await;

    server.send_datagram(conn, &datagram).unwrap();
    server
        .send_frame(conn, Channel::Keyframe, &keyframe)
        .unwrap();
    server.send_frame(conn, Channel::Control, &control).unwrap();
    server
        .send_frame(conn, Channel::Keyframe, b"second keyframe")
        .unwrap();
    let mut received = [false; 4];
    until(|| {
        client.poll(&mut |event| {
            let index = match event {
                Received::Datagram(body) if body == datagram => 0,
                Received::Frame(Channel::Control, body) if body == control => 1,
                Received::Frame(Channel::Keyframe, body) if body == keyframe => 2,
                Received::Frame(Channel::Keyframe, b"second keyframe") => 3,
                other => panic!("unexpected client event: {other:?}"),
            };
            assert!(!std::mem::replace(&mut received[index], true));
        });
        received.into_iter().all(|seen| seen).then_some(())
    })
    .await;
    let stats = client.stats();
    assert_eq!(stats.datagrams_sent, 1);
    assert_eq!(stats.datagrams_received, 1);
    assert_eq!(
        stats.bytes_sent as usize,
        JOIN.len() + control.len() + datagram.len()
    );
    assert_eq!(
        stats.bytes_received as usize,
        datagram.len() + control.len() + keyframe.len() + b"second keyframe".len()
    );
    assert_eq!(server.stats(conn).kind, client.kind());
}

async fn closed(client: &mut dyn Transport, expected: Close) {
    let actual = until(|| {
        let mut end = None;
        client.poll(&mut |event| {
            if let Received::Closed(close) = event {
                end = Some(close);
            }
        });
        end
    })
    .await;
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn native_server_polling_does_not_allocate_or_free_on_loopback() {
    let mut settings = config(CertificateConfig::dev());
    settings.max_connections = 8;
    let mut server = QuicServer::bind(settings).unwrap();
    let mut dial = ConnectConfig::new(server.local_addr().to_string());
    dial.cert_hash = server.cert_hash();
    for _ in 0..16 {
        server.poll(&mut |_, event| panic!("expected an idle server, got {event:?}"));
    }

    let mut last_id = None;
    let reason = "replaced 🧪".repeat(20);
    // Four new clients per batch, alternating both native transports.
    let extra = std::env::var("AMPER_NET_EXTRA_BATCHES")
        .map(|count| {
            count
                .parse::<usize>()
                .expect("number of four-client batches")
        })
        .unwrap_or(0);
    for rounds in [10, 2].into_iter().chain(std::iter::repeat_n(1, extra)) {
        let mut peers = Vec::new();
        for kind in [
            TransportKind::WebTransport,
            TransportKind::WebSocket,
            TransportKind::WebTransport,
            TransportKind::WebSocket,
        ] {
            let mut client = match kind {
                TransportKind::WebTransport => connect_webtransport(&dial),
                TransportKind::WebSocket => connect_websocket(&dial),
                TransportKind::Memory => unreachable!(),
            };
            open(&mut client, kind).await;
            client.send_frame(Channel::Control, JOIN).unwrap();
            let id = wait_for_join(|sink| assert_no_heap(|| server.poll(sink))).await;
            assert!(last_id.is_none_or(|previous| previous < id));
            last_id = Some(id);
            peers.push((id, client));
        }
        measured_exchange(&mut server, &mut peers, rounds).await;

        for (index, (id, client)) in peers.iter_mut().enumerate() {
            if index < 2 {
                assert_no_heap(|| server.close(*id, 4, &reason));
            } else {
                client.close(4, "client leaving");
            }
        }
        let mut saw_close = [false; 4];
        until(|| {
            assert_no_heap(|| {
                let mut newly_closed = [false; 4];
                server.poll(&mut |id, event| {
                    if event == ServerEvent::Datagram(b"input") {
                        return;
                    }
                    assert!(matches!(event, ServerEvent::Closed(_)), "{event:?}");
                    let index = peers.iter().position(|&(conn, _)| conn == id).unwrap();
                    assert!(!std::mem::replace(&mut saw_close[index], true));
                    newly_closed[index] = true;
                });
                for (index, (id, client)) in peers.iter().enumerate() {
                    let stats = server.stats(*id);
                    if newly_closed[index] {
                        assert_eq!(stats.kind, client.kind());
                        assert!(stats.bytes_sent > 0);
                        assert!(stats.bytes_received > 0);
                        assert_eq!(server.send_datagram(*id, b""), Err(SendError::Closed));
                        assert_eq!(
                            server.send_frame(*id, Channel::Control, b""),
                            Err(SendError::Closed)
                        );
                        assert!(!server.keyframe_pending(*id));
                    } else if saw_close[index] {
                        assert_eq!(stats, TransportStats::new(TransportKind::WebTransport, 0));
                    }
                }
            });
            saw_close.iter().all(|&closed| closed).then_some(())
        })
        .await;
        assert_no_heap(|| {
            server.poll(&mut |_, event| panic!("unexpected event after close: {event:?}"));
            for (id, _) in &peers {
                assert_eq!(
                    server.stats(*id),
                    TransportStats::new(TransportKind::WebTransport, 0)
                );
            }
        });
        for (_, client) in &mut peers[..2] {
            closed(client, Close::from_code(4)).await;
        }
    }
}

async fn measured_exchange(
    server: &mut QuicServer,
    peers: &mut [(ConnId, NativeClient)],
    rounds: usize,
) {
    let mut received = [[0; 5]; 4];
    let mut poll = |server: &mut QuicServer, peers: &mut [(ConnId, NativeClient)]| {
        assert_no_heap(|| {
            let mut previous = None;
            server.poll(&mut |id, event| {
                assert!(previous.is_none_or(|previous| previous <= id));
                previous = Some(id);
                let index = peers.iter().position(|&(conn, _)| conn == id).unwrap();
                match event {
                    ServerEvent::Frame(Channel::Control, [1, 2]) => received[index][0] += 1,
                    ServerEvent::Datagram(b"input") => received[index][2] += 1,
                    _ => panic!("unexpected server event: {event:?}"),
                }
            });
        });
        for (index, (_, client)) in peers.iter_mut().enumerate() {
            client.poll(&mut |event| match event {
                Received::Frame(Channel::Control, b"control") => received[index][1] += 1,
                Received::Frame(Channel::Keyframe, b"keyframe") => received[index][3] += 1,
                Received::Datagram(b"snapshot") => received[index][4] += 1,
                _ => panic!("unexpected client event: {event:?}"),
            });
        }
        received
            .iter()
            .all(|&[input, control, datagrams, keyframes, snapshots]| {
                input == rounds
                    && control == rounds
                    && keyframes == rounds
                    && datagrams > 0
                    && snapshots > 0
            })
    };
    for tick in 0..rounds * 30 {
        if tick % 30 == 0 {
            for (id, client) in peers.iter_mut() {
                client.send_frame(Channel::Control, &[1, 2]).unwrap();
                client.send_datagram(b"input").unwrap();
                assert_no_heap(|| {
                    server
                        .send_frame(*id, Channel::Control, b"control")
                        .unwrap();
                    server
                        .send_frame(*id, Channel::Keyframe, b"keyframe")
                        .unwrap();
                    server.send_datagram(*id, b"snapshot").unwrap();
                    if tick == 0 {
                        server.report_malformed_datagram(*id);
                    }
                    let _ = server.keyframe_pending(*id);
                });
            }
        }
        poll(server, peers);
        pause().await;
    }
    until(|| poll(server, peers).then_some(())).await;
}

#[tokio::test]
async fn webtransport_datagrams_streams_dev_hash_and_close() {
    let mut server = QuicServer::bind(config(CertificateConfig::dev())).unwrap();
    let mut socket = TcpStream::connect(server.local_addr()).await.unwrap();
    socket
        .write_all(b"GET /cert-hash HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    timeout(WAIT, socket.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
    let hash = parse_cert_hash(body).unwrap();
    assert_eq!(Some(hash), server.cert_hash());

    let mut config = ConnectConfig::new(server.local_addr().to_string());
    config.cert_hash = Some(hash);
    let mut client = connect_webtransport(&config);
    open(&mut client, TransportKind::WebTransport).await;
    let conn = join(&mut server, &mut client).await;
    round_trip(&mut server, &mut client, conn).await;
    assert!(client.stats().rtt.is_some());

    server
        .send_frame(conn, Channel::Control, b"last control")
        .unwrap();
    server.close(conn, 4, "replacement");
    let mut last = false;
    until(|| {
        let mut replaced = false;
        client.poll(&mut |event| match event {
            Received::Frame(Channel::Control, b"last control") => last = true,
            Received::Closed(close) => {
                assert!(last);
                assert_eq!(close, Close::from_code(4));
                replaced = true;
            }
            other => panic!("unexpected client event: {other:?}"),
        });
        replaced.then_some(())
    })
    .await;
    assert!(!client.is_open());
}

/// Where a test binds on IPv6. A host without it skips the test and says so past the harness's
/// capture, so that a passing run tells whether IPv6 was tried.
fn ipv6_loopback() -> Option<SocketAddr> {
    let address = SocketAddr::from((Ipv6Addr::LOCALHOST, 0));
    let bound = UdpSocket::bind(address);
    let verdict = match &bound {
        Ok(_) => "uses the IPv6 loopback".into(),
        Err(error) => format!("skipped (no IPv6 loopback: {error})"),
    };
    let test = thread::current().name().unwrap_or("test").to_owned();
    let _ = io::Write::write_all(&mut io::stderr(), format!("{test} {verdict}\n").as_bytes());
    bound.ok().map(|_| address)
}

/// An IPv6-only network, as some phone carriers have, needs every socket to be IPv6. There is no
/// IPv4 address here for either side to fall back to.
#[tokio::test]
async fn clients_join_over_ipv6_alone_on_both_transports() {
    let Some(address) = ipv6_loopback() else {
        return;
    };
    for kind in [TransportKind::WebTransport, TransportKind::WebSocket] {
        let mut settings = config(CertificateConfig::dev());
        settings.bind = address;
        let mut server = QuicServer::bind(settings).unwrap();
        assert!(server.local_addr().is_ipv6());
        let mut config = ConnectConfig::new(server.local_addr().to_string());
        config.cert_hash = server.cert_hash();
        let mut client = if kind == TransportKind::WebTransport {
            connect_webtransport(&config)
        } else {
            connect_websocket(&config)
        };
        open(&mut client, kind).await;
        let conn = join(&mut server, &mut client).await;
        round_trip(&mut server, &mut client, conn).await;
    }
}

/// On such a network a server given as an IPv4 address is reached through the network's NAT64
/// gateway. The gateway here has the prefix `::/96`, so `::1` stands for the IPv4 address with
/// the value 1. The certificate names only that IPv4 address, and WSS checks it.
#[tokio::test]
async fn an_ipv4_address_is_reached_through_the_gateway_of_an_ipv6_network() {
    let Some(address) = ipv6_loopback() else {
        return;
    };
    let literal = Ipv4Addr::new(0, 0, 0, 1);
    let answer = Ipv4Addr::new(192, 0, 0, 170).to_ipv6_compatible();
    nat64::tests::behind_gateway(literal, vec![answer]);
    super::set_fallback_host("moved-behind-nat64.invalid", &literal.to_string());

    let pem = PemFixture::new("nat64");
    pem.replace_for(vec![literal.to_string()]);
    let mut settings = config(pem.config());
    settings.bind = address;
    settings.files = Some(FileRoutes::new(|_| {
        Some(FileReply::Bytes {
            body: b"hi".to_vec(),
            content_type: "text/plain",
        })
    }));
    let mut server = QuicServer::bind(settings).unwrap();
    let port = server.local_addr().port();
    let pin = pem.hash();

    let mut connected = Vec::new();
    for host in [literal.to_string(), "moved-behind-nat64.invalid".into()] {
        for kind in [TransportKind::WebTransport, TransportKind::WebSocket] {
            let mut dial = ConnectConfig::new(format!("{host}:{port}"));
            dial.cert_hash = Some(pin);
            let mut client = match kind {
                TransportKind::WebTransport => connect_webtransport(&dial),
                _ => connect_websocket(&dial),
            };
            open(&mut client, kind).await;
            let conn = join(&mut server, &mut client).await;
            round_trip(&mut server, &mut client, conn).await;
            connected.push(client);
        }
    }
    for get in [webtransport_get as Get, https_get] {
        let body = tokio::task::spawn_blocking(move || {
            let mut body = Vec::new();
            get(&format!("{literal}:{port}"), pin, "/hello", 16, &mut body).map(|_| body)
        });
        assert_eq!(body.await.unwrap().unwrap(), b"hi");
    }
}

/// A network can name several gateways. One that never answers, or answers with something else,
/// leaves the others their turn.
#[tokio::test]
async fn a_silent_address_does_not_keep_the_next_from_being_dialled() {
    let server = QuicServer::bind(config(CertificateConfig::dev())).unwrap();
    let address = server.local_addr();
    let settings = super::client::wt_config(server.cert_hash()).unwrap();
    let endpoint = quinn::Endpoint::client((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    // It takes the packets and says nothing.
    let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let silent = silent.local_addr().map(|at| (at, silent)).unwrap();
    // Port 0 is refused before a packet is sent.
    let invalid = (Ipv4Addr::LOCALHOST, 0).into();
    let dial = |addresses: Vec<std::net::SocketAddr>| {
        let (endpoint, settings) = (&endpoint, &settings);
        async move {
            let host = Ipv4Addr::LOCALHOST.to_string();
            let connect = |address| {
                let connecting = endpoint.connect_with(settings.clone(), address, &host)?;
                Ok(async move { connecting.await.map_err(ClientError::from) })
            };
            let failed = |error| ClientError::IoError(Arc::new(error));
            // wall-clock: epoch for the dialler's address schedule
            let until = time::Instant::now() + CONNECT_TIMEOUT;
            super::client::dial_first(&addresses, until, connect, failed, |_| false).await
        }
    };
    // Poll the dialler before the deadline, without waiting for either handshake.
    time::pause();
    let attempts = dial(vec![silent.0, invalid, address]);
    tokio::pin!(attempts);
    assert!(futures_util::poll!(&mut attempts).is_pending());
    assert_eq!(endpoint.open_connections(), 1);
    // wall-clock: paused clock, let the stagger timer fire before polling again
    time::sleep(CONNECT_TIMEOUT / 2).await;
    assert!(futures_util::poll!(&mut attempts).is_pending());
    assert_eq!(endpoint.open_connections(), 2);
    time::resume();
    let opened = timeout(WAIT, attempts)
        .await
        .expect("the server's address is dialled while the first is silent");
    assert_eq!(opened.unwrap().remote_address(), address);
    let failed = timeout(WAIT, dial(vec![invalid])).await.unwrap();
    assert!(matches!(failed, Err(ClientError::QuinnError(_))));
}

/// The first address of a name never answers, as on a network whose IPv6 leads nowhere. The
/// server has only the second.
#[tokio::test]
async fn a_name_is_dialled_at_every_address_it_has() {
    let mut settings = config(CertificateConfig::dev());
    settings.files = Some(FileRoutes::new(|_| {
        Some(FileReply::Bytes {
            body: b"hi".to_vec(),
            content_type: "text/plain",
        })
    }));
    let Some(address) = ipv6_loopback() else {
        return;
    };
    let mut server = QuicServer::bind(settings).unwrap();
    let silent = UdpSocket::bind(address).unwrap();
    let addresses = vec![silent.local_addr().unwrap(), server.local_addr()];
    let authority = nat64::tests::localhost_at(addresses);
    let pin = server.cert_hash().unwrap();
    let mut dial = ConnectConfig::new(&authority);
    dial.cert_hash = Some(pin);
    let mut client = connect_webtransport(&dial);
    open(&mut client, TransportKind::WebTransport).await;
    let conn = join(&mut server, &mut client).await;
    round_trip(&mut server, &mut client, conn).await;
    let body = tokio::task::spawn_blocking(move || {
        let mut body = Vec::new();
        webtransport_get(&authority, pin, "/hello", 16, &mut body).map(|_| body)
    });
    assert_eq!(body.await.unwrap().unwrap(), b"hi");
}

/// Ten silent addresses, one after the other, would take all the time a connection has.
#[tokio::test]
async fn the_last_of_many_addresses_is_dialled_in_time() {
    let server = QuicServer::bind(config(CertificateConfig::dev())).unwrap();
    let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut addresses = vec![silent.local_addr().unwrap(); 10];
    addresses.push(server.local_addr());
    let mut dial = ConnectConfig::new(nat64::tests::localhost_at(addresses));
    dial.cert_hash = server.cert_hash();
    let mut client = connect_webtransport(&dial);
    open(&mut client, TransportKind::WebTransport).await;
}

/// The refusal is the server's answer, so it is not lost while another address stays silent.
#[tokio::test]
async fn a_wrong_certificate_is_final_beside_a_silent_address() {
    let server = QuicServer::bind(config(CertificateConfig::dev())).unwrap();
    let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addresses = vec![silent.local_addr().unwrap(), server.local_addr()];
    let authority = nat64::tests::localhost_at(addresses);
    let refused = tokio::task::spawn_blocking(move || {
        webtransport_get(&authority, [7; 32], "/hello", 16, &mut Vec::new())
    });
    let refused = refused.await.unwrap();
    assert!(matches!(refused, Err(FetchError::Pin)), "{refused:?}");
}

/// The same for the TCP roads. Linux drops the handshake of a listener with a full queue, as a
/// network without a way to the address does.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_silent_tcp_address_does_not_keep_the_next_from_being_dialled() {
    let full = TcpSocket::new_v4().unwrap();
    full.bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let full = full.listen(1).unwrap();
    let silent = full.local_addr().unwrap();
    let mut waiting = Vec::new();
    while let Ok(socket) = timeout(Duration::from_millis(200), TcpStream::connect(silent)).await {
        waiting.push(socket.unwrap());
    }
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = server.local_addr().unwrap();
    let dial = |addresses: Vec<SocketAddr>| async move {
        // wall-clock: epoch for spacing address attempts within the handshake budget
        let until = time::Instant::now() + super::HANDSHAKE_TIMEOUT;
        let open = |socket| std::future::ready(Ok(socket));
        let same = std::convert::identity;
        super::client::dial_tcp(&addresses, until, open, same, |_| false).await
    };
    let opened = timeout(super::HANDSHAKE_TIMEOUT / 2, dial(vec![silent, address]))
        .await
        .expect("the server's address is dialled while the first is silent");
    assert_eq!(opened.unwrap().peer_addr().unwrap(), address);

    drop(server);
    let refused = dial(vec![address]).await.unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused);
}

/// A dead gateway can take the TCP connection and say nothing after it.
#[tokio::test]
async fn an_address_that_never_answers_tls_does_not_keep_the_next_from_being_dialled() {
    let mut settings = config(CertificateConfig::dev());
    settings.files = Some(FileRoutes::new(|_| {
        Some(FileReply::Bytes {
            body: b"hi".to_vec(),
            content_type: "text/plain",
        })
    }));
    let mut server = QuicServer::bind(settings).unwrap();
    let pin = server.cert_hash().unwrap();
    // The system takes the connections of a listener that nobody asks for them.
    let mute = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addresses = vec![mute.local_addr().unwrap(), server.local_addr()];
    let authority = nat64::tests::localhost_at(addresses);
    let mut dial = ConnectConfig::new(&authority);
    dial.cert_hash = Some(pin);
    let mut client = connect_websocket(&dial);
    open(&mut client, TransportKind::WebSocket).await;
    join(&mut server, &mut client).await;
    let get = |pin| {
        let authority = authority.clone();
        tokio::task::spawn_blocking(move || {
            let mut body = Vec::new();
            https_get(&authority, pin, "/hello", 16, &mut body).map(|_| body)
        })
    };
    assert_eq!(get(pin).await.unwrap().unwrap(), b"hi");
    let refused = get([7; 32]).await.unwrap();
    assert!(matches!(refused, Err(FetchError::Pin)), "{refused:?}");
}

/// The first address belongs to a server that fails after its certificate was accepted. It keeps
/// the QUIC connection without a word, and closes the TLS one.
#[tokio::test]
async fn an_address_that_fails_after_its_certificate_leaves_the_others_their_turn() {
    let pem = PemFixture::new("half-dead");
    pem.replace_for(vec!["localhost".into()]);
    let mut server = QuicServer::bind(config(pem.config())).unwrap();
    let certs =
        Arc::new(cert::Certificates::new(pem.config(), Ipv4Addr::LOCALHOST.into()).unwrap());

    let tls = certs.tls(true).unwrap();
    let tls = web_transport_quinn::crypto::QuicServerConfig::try_from(tls).unwrap();
    let mut quic = web_transport_quinn::crypto::server_config(Arc::new(tls)).unwrap();
    quic.transport_config(Arc::new(quic_config()));
    let mute =
        quinn::Endpoint::server(quic, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let addresses = vec![mute.local_addr().unwrap(), server.local_addr()];
    let mute = tokio::spawn(async move {
        let _open = mute.accept().await.unwrap().await.unwrap();
        std::future::pending::<()>().await;
    });
    let mut dial = ConnectConfig::new(nat64::tests::localhost_at(addresses));
    dial.cert_hash = Some(pem.hash());
    let mut client = connect_webtransport(&dial);
    open(&mut client, TransportKind::WebTransport).await;
    join(&mut server, &mut client).await;
    mute.abort();

    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(certs.tls(false).unwrap()));
    let closing = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addresses = vec![closing.local_addr().unwrap(), server.local_addr()];
    let closed = tokio::spawn(async move {
        let (socket, _) = closing.accept().await.unwrap();
        let mut socket = acceptor.accept(socket).await.unwrap();
        // Reads the request, so that the close is a clean one.
        let _ = socket.read(&mut [0; 4096]).await;
        socket.shutdown().await.unwrap();
        while socket.read(&mut [0; 4096]).await.is_ok_and(|read| read > 0) {}
    });
    let mut dial = ConnectConfig::new(nat64::tests::localhost_at(addresses));
    dial.cert_hash = Some(pem.hash());
    let mut client = connect_websocket(&dial);
    open(&mut client, TransportKind::WebSocket).await;
    join(&mut server, &mut client).await;
    closed.await.unwrap();
}

/// A caller inside a runtime blocks its thread, but it gets the file, and its writer's error.
#[tokio::test]
async fn a_file_can_be_fetched_from_inside_a_runtime() {
    let mut settings = config(CertificateConfig::dev());
    settings.files = Some(FileRoutes::new(|_| {
        Some(FileReply::Bytes {
            body: vec![7; 200_000],
            content_type: "application/octet-stream",
        })
    }));
    let server = QuicServer::bind(settings).unwrap();
    let authority = server.local_addr().to_string();
    let pin = server.cert_hash().unwrap();
    for get in [webtransport_get as Get, https_get] {
        let mut body = Vec::new();
        let length = get(&authority, pin, "/big", 1 << 20, &mut body).unwrap();
        assert_eq!((length, body), (200_000, vec![7; 200_000]));
        // Full after one byte.
        let refused = get(&authority, pin, "/big", 1 << 20, &mut &mut [0; 1][..]);
        let Err(FetchError::Io(error)) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    }
}

/// The request's thread waits for the writer's answer, which never comes from one that panics.
#[test]
fn a_writer_that_panics_ends_the_download() {
    struct Broken;
    impl io::Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("the writer is broken")
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut settings = config(CertificateConfig::dev());
    settings.files = Some(FileRoutes::new(|_| {
        Some(FileReply::Bytes {
            body: b"hi".to_vec(),
            content_type: "text/plain",
        })
    }));
    let server = QuicServer::bind(settings).unwrap();
    let authority = server.local_addr().to_string();
    let pin = server.cert_hash().unwrap();
    let (done, ended) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let get = || https_get(&authority, pin, "/hello", 16, &mut Broken);
        let _ = done.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(get)).is_err());
    });
    // wall-clock: hang guard
    let panicked = ended.recv_timeout(Duration::from_secs(20));
    assert_eq!(panicked, Ok(true), "the download hangs");
}

/// The IO thread sends the game's keepalive on both transports while the game
/// thread sends nothing and does not poll. When it is due is pinned on a
/// virtual clock by `the_keepalive_is_due_only_while_the_game_is_silent_and_polling`.
#[tokio::test]
async fn the_io_thread_sends_the_keepalive_while_the_game_is_silent() {
    for kind in [TransportKind::WebTransport, TransportKind::WebSocket] {
        let mut server = QuicServer::bind(config(CertificateConfig::dev())).unwrap();
        let mut config = ConnectConfig::new(server.local_addr().to_string());
        config.cert_hash = server.cert_hash();
        let mut client = if kind == TransportKind::WebTransport {
            connect_webtransport(&config)
        } else {
            connect_websocket(&config)
        };
        open(&mut client, kind).await;
        let conn = join(&mut server, &mut client).await;
        client.set_keepalive(b"still here");
        client.send_datagram(b"last input").unwrap();
        let mut events = Vec::new();
        until(|| {
            server.poll(&mut |id, event| match event {
                _ if id != conn => panic!("unexpected connection {id:?}"),
                ServerEvent::Datagram(body) => events.push(body.to_vec()),
                other => panic!("unexpected server event: {other:?}"),
            });
            (events.len() >= 4).then_some(())
        })
        .await;
        // Only the game's datagram, then keepalives for as long as it is silent.
        assert_eq!(events[0], b"last input", "{kind:?}");
        assert!(
            events[1..].iter().all(|body| body == b"still here"),
            "{kind:?}"
        );
    }
}

/// The name does not resolve, and the certificate names the fallback alone.
#[tokio::test]
async fn a_host_without_an_answer_gives_way_to_its_fallback() {
    super::set_fallback_host("fallback-host.invalid", "127.0.0.1");
    let mut server = QuicServer::bind(config(CertificateConfig::dev())).unwrap();
    let authority = format!("fallback-host.invalid:{}", server.local_addr().port());
    let pin = server.cert_hash().unwrap();
    let mut dial = ConnectConfig::new(&authority);
    dial.cert_hash = Some(pin);
    // Both stay connected: the end of the first must not reach the server during the second.
    let mut connected = Vec::new();
    for kind in [TransportKind::WebTransport, TransportKind::WebSocket] {
        let mut client = match kind {
            TransportKind::WebTransport => connect_webtransport(&dial),
            _ => connect_websocket(&dial),
        };
        open(&mut client, kind).await;
        let conn = join(&mut server, &mut client).await;
        round_trip(&mut server, &mut client, conn).await;
        connected.push(client);
    }
}

#[tokio::test]
async fn websocket_dev_requires_the_matching_leaf_hash() {
    let mut server = QuicServer::bind(config(CertificateConfig::dev())).unwrap();
    let mut config = ConnectConfig::new(server.local_addr().to_string());

    let mut unpinned = connect_websocket(&config);
    closed(&mut unpinned, Close::CONNECTION_LOST).await;

    let hash = server.cert_hash().unwrap();
    let mut wrong_hash = hash;
    wrong_hash[0] ^= 1;
    config.cert_hash = Some(wrong_hash);
    let mut wrong_pin = connect_websocket(&config);
    closed(&mut wrong_pin, Close::CONNECTION_LOST).await;

    config.cert_hash = Some(hash);
    let mut pinned = connect_websocket(&config);
    open(&mut pinned, TransportKind::WebSocket).await;
    join(&mut server, &mut pinned).await;
}

#[tokio::test]
async fn https_files_share_the_websocket_port() {
    let file = std::env::temp_dir().join(format!("amper-net-files-{}", std::process::id()));
    let contents: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(&file, &contents).unwrap();
    let mut listener = config(CertificateConfig::dev());
    let served = file.clone();
    listener.files = Some(FileRoutes::new(move |path| match path {
        "/hello" => Some(FileReply::Bytes {
            body: b"hi".to_vec(),
            content_type: "text/plain",
        }),
        "/big" => Some(FileReply::File {
            path: served.clone(),
            size: 300_000,
        }),
        "/missing" => Some(FileReply::File {
            path: served.with_extension("gone"),
            size: 1,
        }),
        _ => None,
    }));
    let mut server = QuicServer::bind(listener).unwrap();
    let authority = server.local_addr().to_string();
    let pin = server.cert_hash().unwrap();
    // https_get blocks: run it off the test's runtime.
    let get = |path: &'static str, pin: [u8; 32], limit: u64| {
        let authority = authority.clone();
        tokio::task::spawn_blocking(move || {
            let mut body = Vec::new();
            https_get(&authority, pin, path, limit, &mut body).map(|_| body)
        })
    };
    assert_eq!(get("/hello", pin, 1 << 20).await.unwrap().unwrap(), b"hi");
    assert_eq!(get("/big", pin, 1 << 20).await.unwrap().unwrap(), contents);
    for path in ["/missing", "/elsewhere", "/match/ws?x=1"] {
        assert!(
            matches!(
                get(path, pin, 1 << 20).await.unwrap(),
                Err(FetchError::Status(404))
            ),
            "{path}"
        );
    }
    assert!(get("/big", pin, 1000).await.unwrap().is_err());
    let mut wrong = pin;
    wrong[0] ^= 1;
    assert!(matches!(
        get("/hello", wrong, 1 << 20).await.unwrap(),
        Err(FetchError::Pin)
    ));

    // The match's WebSocket upgrade still works on the same port.
    let mut dial = ConnectConfig::new(authority.clone());
    dial.cert_hash = Some(pin);
    let mut client = connect_websocket(&dial);
    open(&mut client, TransportKind::WebSocket).await;
    join(&mut server, &mut client).await;
    let _ = fs::remove_file(file);
}

/// [fetch], or one of the two roads it takes.
type Get = fn(&str, [u8; 32], &str, u64, &mut dyn io::Write) -> Result<u64, FetchError>;

#[tokio::test]
async fn files_share_the_match_udp_port_and_fetch_takes_either_road() {
    let file = std::env::temp_dir().join(format!("amper-net-udp-files-{}", std::process::id()));
    let contents: Vec<u8> = (0..700_000u32).map(|i| (i % 249) as u8).collect();
    fs::write(&file, &contents).unwrap();
    let mut listener = config(CertificateConfig::dev());
    let served = file.clone();
    listener.files = Some(FileRoutes::new(move |path| match path {
        "/hello" => Some(FileReply::Bytes {
            body: b"hi".to_vec(),
            content_type: "text/plain",
        }),
        "/big" => Some(FileReply::File {
            path: served.clone(),
            size: 700_000,
        }),
        // The file is shorter than the route says.
        "/short" => Some(FileReply::File {
            path: served.clone(),
            size: 700_001,
        }),
        "/missing" => Some(FileReply::File {
            path: served.with_extension("gone"),
            size: 1,
        }),
        _ => None,
    }));
    let mut server = QuicServer::bind(listener).unwrap();
    let authority = server.local_addr().to_string();
    let pin = server.cert_hash().unwrap();
    // The fetches block: run them off the test's runtime.
    let get = |get: Get, path: &'static str, pin: [u8; 32], limit: u64| {
        let authority = authority.clone();
        tokio::task::spawn_blocking(move || {
            let mut body = Vec::new();
            get(&authority, pin, path, limit, &mut body).map(|_| body)
        })
    };
    let udp: Get = webtransport_get;
    assert_eq!(get(udp, "/hello", pin, 16).await.unwrap().unwrap(), b"hi");
    // Several downloads in a row: each gives its place back when it ends.
    for _ in 0..6 {
        let body = get(udp, "/big", pin, 1 << 20).await.unwrap().unwrap();
        assert!(body == contents);
    }
    for path in ["/missing", "/elsewhere", "/hello?x=1"] {
        assert!(
            matches!(
                get(udp, path, pin, 1 << 20).await.unwrap(),
                Err(FetchError::Status(404))
            ),
            "{path}"
        );
    }
    assert!(matches!(
        get(udp, "/big", pin, 1000).await.unwrap(),
        Err(FetchError::Io(_))
    ));
    assert!(matches!(
        get(udp, "/short", pin, 1 << 20).await.unwrap(),
        Err(FetchError::Io(_))
    ));
    let mut wrong = pin;
    wrong[0] ^= 1;
    assert!(matches!(
        get(udp, "/hello", wrong, 16).await.unwrap(),
        Err(FetchError::Pin)
    ));

    // fetch takes UDP first, and TCP first once a connection to this server fell back to it.
    let either: Get = fetch;
    assert!(get(either, "/big", pin, 1 << 20).await.unwrap().unwrap() == contents);
    super::client::remember(&authority, TransportKind::WebSocket);
    assert!(get(either, "/big", pin, 1 << 20).await.unwrap().unwrap() == contents);
    assert!(matches!(
        get(either, "/elsewhere", pin, 16).await.unwrap(),
        Err(FetchError::Status(404))
    ));
    assert!(matches!(
        get(either, "/hello", wrong, 16).await.unwrap(),
        Err(FetchError::Pin)
    ));

    // The match still opens on the same UDP port.
    let mut dial = ConnectConfig::new(authority.clone());
    dial.cert_hash = Some(pin);
    let mut client = connect_webtransport(&dial);
    open(&mut client, TransportKind::WebTransport).await;
    join(&mut server, &mut client).await;
    let _ = fs::remove_file(file);
}

#[tokio::test]
async fn a_file_continues_from_an_offset_on_both_roads() {
    let file = std::env::temp_dir().join(format!("amper-net-offset-{}", std::process::id()));
    let contents: Vec<u8> = (0..700_000u32).map(|i| (i % 249) as u8).collect();
    fs::write(&file, &contents).unwrap();
    let mut listener = config(CertificateConfig::dev());
    let served = file.clone();
    listener.files = Some(FileRoutes::new(move |path| match path {
        "/hello" => Some(FileReply::Bytes {
            body: b"hello".to_vec(),
            content_type: "text/plain",
        }),
        "/big" => Some(FileReply::File {
            path: served.clone(),
            size: 700_000,
        }),
        _ => None,
    }));
    let server = QuicServer::bind(listener).unwrap();
    let authority = server.local_addr().to_string();
    let pin = server.cert_hash().unwrap();
    let get = |path: &'static str, offset: u64, limit: u64| {
        let authority = authority.clone();
        tokio::task::spawn_blocking(move || {
            let mut body = Vec::new();
            let sent = fetch_from(&authority, pin, path, offset, limit, &mut body)?;
            assert_eq!(sent, body.len() as u64);
            Ok::<_, FetchError>(body)
        })
    };
    for road in [TransportKind::WebTransport, TransportKind::WebSocket] {
        super::client::remember(&authority, road);
        for offset in [0, 1, 65_536, 699_999] {
            let body = get("/big", offset, 700_000).await.unwrap().unwrap();
            assert!(body == contents[offset as usize..], "{road:?} {offset}");
        }
        // Over TCP this body comes whole, as from a server that knows no ranges.
        assert_eq!(get("/hello", 2, 5).await.unwrap().unwrap(), b"llo");
        for past in [700_000, 900_000] {
            assert!(
                matches!(
                    get("/big", past, 1 << 20).await.unwrap(),
                    Err(FetchError::Status(416))
                ),
                "{road:?} {past}"
            );
        }
        // The limit is on the whole file.
        assert!(get("/big", 1, 699_999).await.unwrap().is_err(), "{road:?}");
        assert!(matches!(
            get("/elsewhere", 5, 16).await.unwrap(),
            Err(FetchError::Status(404))
        ));
    }
    let _ = fs::remove_file(file);
}

/// A released server refuses a WebTransport path with a query and sends whole files only.
#[tokio::test]
async fn a_file_continues_from_a_server_too_old_for_offsets() {
    let certs = Arc::new(
        super::cert::Certificates::new(CertificateConfig::dev(), Ipv4Addr::LOCALHOST.into())
            .unwrap(),
    );
    let tls = certs.tls(true).unwrap();
    let tls = web_transport_quinn::crypto::QuicServerConfig::try_from(tls).unwrap();
    let mut quic = web_transport_quinn::crypto::server_config(Arc::new(tls)).unwrap();
    quic.transport_config(Arc::new(quic_config()));
    let endpoint =
        quinn::Endpoint::server(quic, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let authority = endpoint.local_addr().unwrap().to_string();
    let old = tokio::spawn(async move {
        let mut asked = Vec::new();
        while asked.len() < 2 {
            let conn = endpoint.accept().await.unwrap().await.unwrap();
            let request = web_transport_quinn::Request::accept(conn).await.unwrap();
            asked.push(request.url.query().map(str::to_owned));
            if request.url.query().is_some() {
                let not_found = web_transport_quinn::http::StatusCode::NOT_FOUND;
                // Waits for the client to acknowledge it, which a client that hangs up may not.
                tokio::spawn(request.reject(not_found));
                continue;
            }
            let session = request.ok().await.unwrap();
            let mut stream = session.open_uni().await.unwrap();
            stream.write_all(&10u64.to_be_bytes()).await.unwrap();
            stream.write_all(b"0123456789").await.unwrap();
            stream.finish().unwrap();
            stream.stopped().await.unwrap();
        }
        asked
    });
    let pin = certs.hash().unwrap();
    let body = tokio::task::spawn_blocking(move || {
        let mut body = Vec::new();
        fetch_from(&authority, pin, "/file", 7, 10, &mut body).map(|_| body)
    });
    assert_eq!(body.await.unwrap().unwrap(), b"789");
    assert_eq!(old.await.unwrap(), [Some("offset=7".to_owned()), None]);
}

/// The endpoint acknowledges a short file by itself, so on a loaded computer the server can close
/// the session before the client asks for the stream.
#[tokio::test]
async fn a_file_is_read_whole_after_the_server_closed_its_session() {
    let mut listener = config(CertificateConfig::dev());
    listener.files = Some(FileRoutes::new(|_| {
        Some(FileReply::Bytes {
            body: b"0123456789".to_vec(),
            content_type: "text/plain",
        })
    }));
    let server = QuicServer::bind(listener).unwrap();
    let client =
        web_transport_quinn::Client::from(super::client::wt_config(server.cert_hash()).unwrap());
    let url = format!("https://{}/file", server.local_addr());
    let url = super::client::parse_url(&url, |request| request.url).unwrap();
    let session = client.connect(url).await.unwrap();
    timeout(WAIT, session.closed()).await.unwrap();
    let mut body = Vec::new();
    let read = super::fetch::read_session(&session, 10, &mut body).await;
    assert_eq!(read.unwrap(), 10);
    assert_eq!(body, b"0123456789");
}

/// HTTP/3 lets a server open other streams beside the file, and nothing orders their first bytes.
#[tokio::test]
async fn a_file_is_found_among_the_other_streams_of_its_connection() {
    let certs = Arc::new(
        super::cert::Certificates::new(CertificateConfig::dev(), Ipv4Addr::LOCALHOST.into())
            .unwrap(),
    );
    let tls = certs.tls(true).unwrap();
    let tls = web_transport_quinn::crypto::QuicServerConfig::try_from(tls).unwrap();
    let mut quic = web_transport_quinn::crypto::server_config(Arc::new(tls)).unwrap();
    quic.transport_config(Arc::new(quic_config()));
    let endpoint =
        quinn::Endpoint::server(quic, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let authority = endpoint.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move {
        let conn = endpoint.accept().await.unwrap().await.unwrap();
        let request = web_transport_quinn::Request::accept(conn.clone()).await;
        let session = request.unwrap().ok().await.unwrap();
        let mut open = Vec::new();
        // QPACK's two streams, half of a header, a header without an end, and another session's stream.
        for head in [&[2][..], &[3], &[0x40], &[], &[0x40, 0x54, 4, 0, 0, 0]] {
            let mut stream = conn.open_uni().await.unwrap();
            stream.write_all(head).await.unwrap();
            open.push(stream);
        }
        open[3].reset(1u32.into()).unwrap();
        // Wait for the client to reject the other session's stream. This puts the
        // incomplete headers ahead of the file even on a busy host.
        assert!(
            timeout(WAIT, open[4].stopped())
                .await
                .unwrap()
                .unwrap()
                .is_some()
        );
        let mut file = session.open_uni().await.unwrap();
        file.write_all(&2u64.to_be_bytes()).await.unwrap();
        file.write_all(b"hi").await.unwrap();
        file.finish().unwrap();
        // The end of the connection ends QPACK's streams, not the client.
        for critical in &open[..2] {
            let stopped = critical.stopped().await;
            assert!(stopped.is_err(), "the client stopped it: {stopped:?}");
        }
    });
    let pin = certs.hash().unwrap();
    let body = tokio::task::spawn_blocking(move || {
        let mut body = Vec::new();
        webtransport_get(&authority, pin, "/file", 1 << 20, &mut body).map(|_| body)
    });
    let body = timeout(WAIT, body)
        .await
        .expect("the file waits for others");
    assert_eq!(body.unwrap().unwrap(), b"hi");
    timeout(WAIT, server).await.unwrap().unwrap();
}

/// More players update at once than the server sends files to: the rest wait their turn.
#[tokio::test]
async fn a_fetch_waits_out_a_server_busy_with_other_downloads() {
    let file = std::env::temp_dir().join(format!("amper-net-busy-{}", std::process::id()));
    // More than a stream's receive window, so a client that does not read holds its download.
    let contents = vec![7u8; 8 << 20];
    fs::write(&file, &contents).unwrap();
    let mut listener = config(CertificateConfig::dev());
    let served = file.clone();
    listener.files = Some(FileRoutes::new(move |_| {
        Some(FileReply::File {
            path: served.clone(),
            size: 8 << 20,
        })
    }));
    let server = QuicServer::bind(listener).unwrap();
    let authority = server.local_addr().to_string();
    let pin = server.cert_hash().unwrap();
    let url = format!("https://{authority}/file");
    let mut held = Vec::new();
    for _ in 0..4 {
        let client =
            web_transport_quinn::Client::from(super::client::wt_config(Some(pin)).unwrap());
        let url = super::client::parse_url(&url, |request| request.url).unwrap();
        let session = client.connect(url).await.unwrap();
        held.push((session.accept_uni().await.unwrap(), session, client));
    }
    let get = |get: Get| {
        let authority = authority.clone();
        tokio::task::spawn_blocking(move || {
            let mut body = Vec::new();
            get(&authority, pin, "/file", 8 << 20, &mut body).map(|_| body.len())
        })
    };
    assert!(matches!(
        get(webtransport_get).await.unwrap(),
        Err(FetchError::Status(503))
    ));
    let waiting = get(fetch);
    // wall-clock: the fetch is refused at least once before a download ends.
    sleep(Duration::from_millis(500)).await;
    assert!(!waiting.is_finished());
    drop(held);
    assert_eq!(waiting.await.unwrap().unwrap(), 8 << 20);
    let _ = fs::remove_file(file);
}

#[tokio::test]
async fn listener_enforces_control_admission() {
    let frames = [[255, 9], [255, 32]];
    let refusal = &[0, 1, 1, 255, 1, 0];
    for (kind, connect) in [
        (
            TransportKind::WebSocket,
            connect_websocket as fn(&ConnectConfig) -> NativeClient,
        ),
        (TransportKind::WebTransport, connect_webtransport),
    ] {
        let mut listener = config(CertificateConfig::dev());
        listener.control.chat_refused = Some(|chat| Bytes::copy_from_slice(&[1, 7, chat[2]]));
        for allowed in [false, true] {
            listener.control.additional_first_kinds = if allowed { &[9, 32] } else { &[] };
            let mut server = QuicServer::bind(listener.clone()).unwrap();
            let mut config = ConnectConfig::new(server.local_addr().to_string());
            config.cert_hash = server.cert_hash();
            for first in frames {
                let mut client = connect(&config);
                open(&mut client, kind).await;
                client.send_frame(Channel::Control, &first).unwrap();
                if !allowed {
                    closed(&mut client, Close::from_code(2)).await;
                    until(|| {
                        let mut closed = false;
                        server.poll(&mut |_, event| match event {
                            ServerEvent::Opened { .. } => (),
                            ServerEvent::Closed(close) => {
                                assert_eq!(close, Close::from_code(2));
                                closed = true;
                            }
                            other => panic!("unlisted first control reached the app: {other:?}"),
                        });
                        closed.then_some(())
                    })
                    .await;
                    continue;
                }
                for sequence in 0..6 {
                    client
                        .send_frame(Channel::Control, &[1, 6, sequence])
                        .unwrap();
                }
                let mut opened = None;
                let mut frames = Vec::new();
                let mut refused = false;
                let conn = until(|| {
                    server.poll(&mut |conn, event| match event {
                        ServerEvent::Opened { .. } => assert!(opened.replace(conn).is_none()),
                        ServerEvent::Frame(Channel::Control, body) => {
                            assert_eq!(opened, Some(conn));
                            frames.push(body.to_vec());
                        }
                        other => panic!("unexpected server event on {kind:?}: {other:?}"),
                    });
                    client.poll(&mut |event| {
                        assert_eq!(event, Received::Frame(Channel::Control, &[1, 7, 5]));
                        assert!(!std::mem::replace(&mut refused, true));
                    });
                    (refused && frames.len() >= 6).then(|| opened.unwrap())
                })
                .await;
                assert_eq!(frames[0], first);
                assert_eq!(
                    frames[1..],
                    (0..5)
                        .map(|sequence| vec![1, 6, sequence])
                        .collect::<Vec<_>>()
                );
                assert_eq!(server.stats(conn).control_frames_dropped_inbound, 1);

                server.send_frame(conn, Channel::Control, refusal).unwrap();
                server.close(conn, 1, "version mismatch");
                let mut received_refusal = false;
                until(|| {
                    let mut closed = false;
                    client.poll(&mut |event| match event {
                        Received::Frame(Channel::Control, body) => {
                            assert_eq!(body, refusal);
                            received_refusal = true;
                        }
                        Received::Closed(close) => {
                            assert!(received_refusal);
                            assert_eq!(close, Close::from_code(1));
                            closed = true;
                        }
                        other => panic!("unexpected client event on {kind:?}: {other:?}"),
                    });
                    closed.then_some(())
                })
                .await;
                until(|| {
                    let mut closed = false;
                    server.poll(&mut |id, event| {
                        assert_eq!(id, conn);
                        assert_eq!(event, ServerEvent::Closed(Close::from_code(1)));
                        closed = true;
                    });
                    closed.then_some(())
                })
                .await;
            }
            if allowed {
                let mut joining = connect(&config);
                open(&mut joining, kind).await;
                join(&mut server, &mut joining).await;
            }
        }
    }
}

struct PemFixture(PathBuf);

impl PemFixture {
    fn new(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.scratch")
            .join(format!("transport-{name}-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        Self(directory)
    }

    fn config(&self) -> CertificateConfig {
        CertificateConfig::pem(self.0.join("cert.pem"), self.0.join("key.pem"))
    }

    fn replace(&self) -> Arc<rustls::ClientConfig> {
        self.replace_for(vec![Ipv4Addr::LOCALHOST.to_string()])
    }

    fn replace_for(&self, names: Vec<String>) -> Arc<rustls::ClientConfig> {
        let cert = rcgen::generate_simple_self_signed(names).unwrap();
        fs::write(self.0.join("cert.pem"), cert.cert.pem()).unwrap();
        fs::write(self.0.join("key.pem"), cert.signing_key.serialize_pem()).unwrap();
        trust(cert.cert.der().clone())
    }

    /// Leaf hash that lets the WebTransport client pin the current PEM.
    fn hash(&self) -> [u8; 32] {
        pem_cert_hash(&self.0.join("cert.pem")).unwrap()
    }
}

fn trust(cert: rustls::pki_types::CertificateDer<'static>) -> Arc<rustls::ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(cert).unwrap();
    Arc::new(
        rustls::ClientConfig::builder_with_provider(
            web_transport_quinn::crypto::default_provider().unwrap(),
        )
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth(),
    )
}

impl Drop for PemFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn local_dev_ca_authenticates_rotating_websocket_tls_leaves() {
    let pem = PemFixture::new("dev-ca");
    let (root, key) = CertificateConfig::generate_dev_ca().unwrap();
    let cert_path = pem.0.join("cert.pem");
    let key_path = pem.0.join("key.pem");
    fs::write(&cert_path, &root).unwrap();
    fs::write(&key_path, key).unwrap();
    let root = CertificateDer::pem_slice_iter(root.as_bytes())
        .next()
        .unwrap()
        .unwrap();
    let client_tls = trust(root);
    let certs = Arc::new(
        cert::Certificates::new(
            CertificateConfig::dev_ca(cert_path, key_path),
            Ipv4Addr::LOCALHOST.into(),
        )
        .unwrap(),
    );
    let server_tls = Arc::new(certs.tls(false).unwrap());

    let mut previous_hash = None;
    for rotate in [false, true] {
        if rotate {
            certs.reload().unwrap();
        }
        let mut client = rustls::ClientConnection::new(
            client_tls.clone(),
            rustls::pki_types::ServerName::try_from("127.0.0.1").unwrap(),
        )
        .unwrap();
        let mut server = rustls::ServerConnection::new(server_tls.clone()).unwrap();
        while client.is_handshaking() || server.is_handshaking() {
            let mut bytes = Vec::new();
            let sent = client.write_tls(&mut bytes).unwrap();
            server.read_tls(&mut bytes.as_slice()).unwrap();
            server.process_new_packets().unwrap();
            bytes.clear();
            let received = server.write_tls(&mut bytes).unwrap();
            client.read_tls(&mut bytes.as_slice()).unwrap();
            client.process_new_packets().unwrap();
            assert!(sent + received > 0, "TLS handshake stalled");
        }
        let leaf = &client.peer_certificates().unwrap()[0];
        let provider = web_transport_quinn::crypto::default_provider().unwrap();
        let hash = web_transport_quinn::crypto::sha256(&provider, leaf).unwrap();
        assert_eq!(hash.as_ref(), &certs.hash().unwrap());
        assert_ne!(certs.hash(), previous_hash);
        previous_hash = certs.hash();
    }
}

#[tokio::test]
async fn websocket_fallback_and_pem_reload_preserve_open_connection() {
    let pem = PemFixture::new("reload");
    let tls = pem.replace();
    let mut server = QuicServer::bind(config(pem.config())).unwrap();
    assert_eq!(server.cert_hash(), None);

    let mut config = ConnectConfig::new(server.local_addr().to_string());
    let mut system_roots = connect_websocket(&config);
    closed(&mut system_roots, Close::CONNECTION_LOST).await;

    config.cert_hash = Some([0; 32]);
    config.websocket_tls = Some(tls);
    let mut client = connect(&config);
    open(&mut *client, TransportKind::WebSocket).await;
    let conn = join(&mut server, &mut *client).await;
    round_trip(&mut server, &mut *client, conn).await;

    config.websocket_tls = Some(pem.replace());
    server.reload_pem().unwrap();
    let mut second = connect_websocket(&config);
    open(&mut second, TransportKind::WebSocket).await;
    let second_conn = join(&mut server, &mut second).await;
    assert_ne!(conn, second_conn);

    fs::write(pem.0.join("key.pem"), "invalid private key").unwrap();
    assert!(server.reload_pem().is_err());
    let mut third = connect_websocket(&config);
    open(&mut third, TransportKind::WebSocket).await;

    server
        .send_frame(conn, Channel::Control, b"survived reload")
        .unwrap();
    until(|| {
        let mut seen = false;
        client.poll(&mut |event| {
            assert_eq!(event, Received::Frame(Channel::Control, b"survived reload"));
            seen = true;
        });
        seen.then_some(())
    })
    .await;
    server.close(conn, 4, "replacement");
    closed(&mut *client, Close::from_code(4)).await;
}

/// A renewal only replaces the files (certbot, or a deploy hook that copies them). New
/// handshakes on both listeners get the new leaf with no call from the game, and the session
/// opened under the old one stays up.
#[tokio::test]
async fn renewed_pem_files_are_served_to_new_connections_without_a_reload_call() {
    let pem = PemFixture::new("renewed");
    let old_tls = pem.replace();
    let mut server = QuicServer::bind(config(pem.config())).unwrap();
    let mut config = ConnectConfig::new(server.local_addr().to_string());
    config.cert_hash = Some(pem.hash());
    config.websocket_tls = Some(old_tls.clone());
    let mut client = connect_websocket(&config);
    open(&mut client, TransportKind::WebSocket).await;
    let conn = join(&mut server, &mut client).await;

    config.websocket_tls = Some(pem.replace());
    config.cert_hash = Some(pem.hash());
    // This client trusts only the new leaf, so it opens once the server presents it.
    let mut second = timeout(WAIT, async {
        loop {
            let mut attempt = connect_websocket(&config);
            let opened = until(|| {
                let mut closed = false;
                attempt.poll(&mut |event| closed |= matches!(event, Received::Closed(_)));
                (closed || attempt.is_open()).then_some(!closed)
            })
            .await;
            if opened {
                break attempt;
            }
            pause().await;
        }
    })
    .await
    .expect("the server still presents the old certificate");
    let second_conn = join(&mut server, &mut second).await;
    assert_ne!(conn, second_conn);
    // The QUIC listener shares the identity: the pinned hash is the new leaf's.
    let mut third = connect_webtransport(&config);
    open(&mut third, TransportKind::WebTransport).await;
    // The old leaf is no longer presented.
    config.websocket_tls = Some(old_tls);
    let mut stale = connect_websocket(&config);
    closed(&mut stale, Close::CONNECTION_LOST).await;

    server
        .send_frame(conn, Channel::Control, b"survived renewal")
        .unwrap();
    until(|| {
        let mut seen = false;
        client.poll(&mut |event| {
            assert_eq!(
                event,
                Received::Frame(Channel::Control, b"survived renewal")
            );
            seen = true;
        });
        seen.then_some(())
    })
    .await;
}

#[tokio::test]
async fn dropping_a_pem_server_closes_joined_sessions_with_the_shutdown_code() {
    let pem = PemFixture::new("shutdown");
    let tls = pem.replace();
    // Exercise shutdown with real PEM handshakes, using the test deadline and
    // checking the reason on the wire as well as the application code.
    timeout(WAIT, async {
        let mut listener = config(pem.config());
        listener.handshake_timeout = WAIT;
        let mut server = QuicServer::bind(listener).unwrap();
        let address = server.local_addr();
        let client =
            web_transport_quinn::Client::from(client::wt_config(Some(pem.hash())).unwrap());
        let url = client::parse_url(&format!("https://{address}{MATCH_PATH}"), |request| {
            request.url
        })
        .unwrap();
        let webtransport = client.connect(url).await.unwrap();
        let (mut send, _recv) = webtransport.open_bi().await.unwrap();
        write_frame(&mut send, JOIN).await.unwrap();
        server_join(&mut server).await;

        let mut websocket = raw_ws(address, tls).await;
        websocket
            .send(Message::Binary(encode_ws(Some(Channel::Control), JOIN)))
            .await
            .unwrap();
        server_join(&mut server).await;

        drop(server);
        let (wt_close, ws_close) = tokio::join!(webtransport.closed(), async {
            loop {
                match websocket.next().await.unwrap().unwrap() {
                    Message::Close(Some(frame)) => {
                        websocket.flush().await.unwrap();
                        break frame;
                    }
                    Message::Ping(_) => websocket.flush().await.unwrap(),
                    other => panic!("unexpected shutdown message: {other:?}"),
                }
            }
        });
        assert_eq!(
            web_transport_trait::Error::session_error(&wt_close),
            Some((
                u32::from(close_code::SHUTDOWN),
                "server shutting down".into()
            ))
        );
        assert_eq!(
            decode_ws_close(ws_close.code.into()),
            Close::from_code(close_code::SHUTDOWN)
        );
        assert_eq!(ws_close.reason.as_str(), "server shutting down");
    })
    .await
    .expect("PEM shutdown timed out");
}

#[tokio::test]
async fn server_limits_control_chat_datagrams_and_decoder_reports() {
    let pem = PemFixture::new("limits");
    let tls = pem.replace();
    let mut config = config(pem.config());
    config.control.chat_refused = Some(|_| Bytes::from_static(b"chat refused"));
    let mut server = QuicServer::bind(config).unwrap();
    let mut config = ConnectConfig::new(server.local_addr().to_string());
    config.websocket_tls = Some(tls);
    let mut client = connect_websocket(&config);
    open(&mut client, TransportKind::WebSocket).await;
    let conn = join(&mut server, &mut client).await;

    for body in [[1, 6]; 6].into_iter().chain([[1, 12]; 14]) {
        client.send_frame(Channel::Control, &body).unwrap();
    }
    let mut chats = 0;
    let mut controls = 0;
    let mut refused = false;
    until(|| {
        server.poll(&mut |id, event| {
            assert_eq!(id, conn);
            match event {
                ServerEvent::Frame(Channel::Control, &[1, 6]) => chats += 1,
                ServerEvent::Frame(Channel::Control, &[1, 12]) => controls += 1,
                other => panic!("unexpected event {other:?}"),
            }
        });
        client.poll(&mut |event| {
            assert_eq!(event, Received::Frame(Channel::Control, b"chat refused"));
            assert!(!std::mem::replace(&mut refused, true));
        });
        (refused && chats + controls == 19).then_some(())
    })
    .await;
    // The sixth chat is refused. The 21st control frame of the second waits
    // for its budget and is then delivered.
    assert_eq!((chats, controls), (5, 14));
    let stats = server.stats(conn);
    assert_eq!(stats.control_frames_dropped_inbound, 1);
    assert_eq!(stats.control_frames_delayed_inbound, 1);

    // Use the actual WebSocket boundary to exercise ingress rate rather than
    // the sender's 64-slot game-side datagram queue.
    let mut raw = raw_ws(server.local_addr(), config.websocket_tls.clone().unwrap()).await;
    raw.send(Message::Binary(encode_ws(Some(Channel::Control), JOIN)))
        .await
        .unwrap();
    let raw_conn = server_join(&mut server).await;
    for _ in 0..201 {
        raw.send(Message::Binary(Bytes::from_static(&[0, 42])))
            .await
            .unwrap();
    }
    let mut received = 0;
    until(|| {
        server.poll(&mut |_, event| {
            if let ServerEvent::Datagram(body) = event {
                assert_eq!(body, [42]);
                received += 1;
            }
        });
        (server.stats(raw_conn).datagrams_dropped_inbound == 1 && received == 200).then_some(())
    })
    .await;
    assert_eq!(received, 200);
    for _ in 0..51 {
        server.report_malformed_datagram(raw_conn);
    }
    let close = timeout(WAIT, raw.next()).await.unwrap().unwrap().unwrap();
    assert!(
        matches!(close, Message::Close(Some(frame)) if decode_ws_close(frame.code.into()) == Close::from_code(2))
    );
    assert_eq!(server.stats(raw_conn).datagrams_malformed, 51);
}

#[tokio::test]
async fn websocket_rejects_oversized_stream_prefix_and_enforces_join_deadline() {
    let pem = PemFixture::new("framing");
    let tls = pem.replace();
    let mut server = QuicServer::bind(config(pem.config())).unwrap();
    let mut raw = raw_ws(server.local_addr(), tls.clone()).await;
    let mut silent = raw_ws(server.local_addr(), tls).await;
    // 4097 encoded as LEB128, with no body. Reject from the prefix alone.
    raw.send(Message::Binary(Bytes::from_static(&[1, 0x81, 0x20])))
        .await
        .unwrap();
    let close = timeout(WAIT, raw.next()).await.unwrap().unwrap().unwrap();
    assert!(
        matches!(close, Message::Close(Some(frame)) if decode_ws_close(frame.code.into()) == Close::from_code(2))
    );

    // The server pings every WebSocket, joined or not, until the deadline.
    let close = timeout(JOIN_TIMEOUT + WAIT, async {
        loop {
            match silent.next().await.unwrap().unwrap() {
                Message::Ping(_) => (),
                other => break other,
            }
        }
    })
    .await
    .unwrap();
    assert!(
        matches!(close, Message::Close(Some(frame)) if decode_ws_close(frame.code.into()) == Close::from_code(2))
    );
    let mut ends = 0;
    until(|| {
        server.poll(&mut |_, event| {
            if let ServerEvent::Closed(close) = event {
                assert_eq!(close, Close::from_code(2));
                ends += 1;
            }
        });
        (ends == 2).then_some(())
    })
    .await;
}

/// Spoofed-source Initials in the flood: four times the 256 default join
/// permits, which 52 Initials per second held when the server reserved one per
/// Initial and kept it through the 5 s handshake timeout.
const FLOOD_INITIALS: usize = 1_024;
/// Spoofed-source Initials per second in the latency soak.
const FLOOD_RATE: u32 = 1_500;
const FLOOD: Duration = Duration::from_millis(2_500);
/// Stops a test whose server never answers. A loaded host can keep the server
/// thread off the CPU for seconds, so this is not a bound the tests check.
const REPLY_GUARD: Duration = Duration::from_secs(60);
/// Loopback joins take milliseconds. Half the server's 2 s handshake deadline
/// leaves room for a slow debug build and stays far below the 5 s lockout that
/// one spoofed Initial or one idle socket caused before.
const JOIN_BOUND: Duration = Duration::from_secs(1);

/// The server answers every spoofed Initial with a stateless Retry, so the
/// flood holds no pending slot and no join permit: with half of it answered
/// and the rest arriving, clients that fill every permit all join.
///
/// Nothing here depends on the host's speed. The flood sends its next Initial
/// when the server has answered the last one, and the joins start on the
/// flood's signal, so this passes or fails the same on a loaded host. The
/// rate and latency the server holds under a flood are checked by
/// `initial_flood_at_rate_keeps_joins_fast`.
#[tokio::test]
async fn initial_flood_from_spoofed_sources_leaves_joins_open() {
    let pem = PemFixture::new("flood");
    let tls = pem.replace();
    let mut settings = config(pem.config());
    // The real clients below fill every join permit.
    settings.max_connections = 2 * PENDING_PER_SOURCE;
    let mut server = QuicServer::bind(settings).unwrap();
    let initials = client_initials(&tls, FLOOD_INITIALS).await;
    let (halfway, half_answered) = tokio::sync::oneshot::channel();
    let flood = answered_flood(server.local_addr(), initials, halfway);
    // Before R1c the flood's first eight Initials took every join permit.
    half_answered
        .await
        .expect("the flood stopped before the joins");

    join_every_permit(&mut server, &pem, tls).await;
    assert_eq!(flood.join().unwrap(), FLOOD_INITIALS);
    assert_eq!(server.admission_stats(), AdmissionStats::default());
}

/// The same joins while Initials arrive at `FLOOD_RATE` whether or not the
/// server keeps up, with wall-clock bounds on the joins and on the rate. Those
/// bounds measure the host as much as the server: on a host that is building
/// something else the joins take more than `JOIN_BOUND` in about one run in
/// four. Run it on an idle host (docs/ci-quarantine.md).
#[tokio::test]
#[ignore = "wall-clock bounds; needs an idle host (docs/ci-quarantine.md)"]
async fn initial_flood_at_rate_keeps_joins_fast() {
    let pem = PemFixture::new("flood-rate");
    let tls = pem.replace();
    let mut settings = config(pem.config());
    settings.max_connections = 2 * PENDING_PER_SOURCE;
    let mut server = QuicServer::bind(settings).unwrap();
    let count = (FLOOD * FLOOD_RATE).as_secs() as usize;
    let flood = flood(server.local_addr(), client_initials(&tls, count).await);
    // wall-clock: real time, the flood's rate and the join latency are the subject
    sleep(Duration::from_millis(250)).await;

    // wall-clock: real time
    let started = Instant::now();
    join_every_permit(&mut server, &pem, tls).await;
    let latency = started.elapsed();
    assert!(!flood.is_finished(), "the joins outlasted the flood");
    assert!(
        latency <= JOIN_BOUND,
        "joins took {latency:?} under the flood"
    );
    let (sent, duration) = flood.join().unwrap();
    assert!(
        sent as f64 / duration.as_secs_f64() >= 1_000.0,
        "flood sent only {sent} Initials in {duration:?}"
    );
}

/// Opens and joins as many clients as the server has join permits, half on
/// each listener, from the IP the flood uses.
async fn join_every_permit(
    server: &mut QuicServer,
    pem: &PemFixture,
    tls: Arc<rustls::ClientConfig>,
) {
    let mut config = ConnectConfig::new(server.local_addr().to_string());
    config.cert_hash = Some(pem.hash());
    config.websocket_tls = Some(tls);
    let mut clients: Vec<(TransportKind, Box<dyn Transport>)> = (0..PENDING_PER_SOURCE)
        .flat_map(|_| {
            [
                (
                    TransportKind::WebTransport,
                    Box::new(connect_webtransport(&config)) as Box<dyn Transport>,
                ),
                (
                    TransportKind::WebSocket,
                    Box::new(connect_websocket(&config)),
                ),
            ]
        })
        .collect();
    // Each open client holds a pending slot until its Join: together, the
    // whole per-IP allowance of both listeners, from the IP the flood uses.
    let mut ends = vec![None; clients.len()];
    until(|| {
        for ((_, client), end) in clients.iter_mut().zip(&mut ends) {
            client.poll(&mut |event| {
                if let Received::Closed(close) = event {
                    *end = Some(Err(close));
                }
            });
            if end.is_none() && client.is_open() {
                *end = Some(Ok(()));
            }
        }
        ends.iter().all(Option::is_some).then_some(())
    })
    .await;
    let refused: Vec<_> = clients
        .iter()
        .zip(&ends)
        .filter_map(|((kind, _), end)| end.unwrap().err().map(|close| (*kind, close)))
        .collect();
    assert!(
        refused.is_empty(),
        "{} of {} handshakes failed under the flood: {refused:?}",
        refused.len(),
        clients.len()
    );

    for (kind, client) in &mut clients {
        assert_eq!(client.kind(), *kind);
        client.send_frame(Channel::Control, JOIN).unwrap();
    }
    let mut joined = BTreeSet::new();
    until(|| {
        server.poll(&mut |conn, event| match event {
            ServerEvent::Frame(Channel::Control, payload) if payload == JOIN => {
                joined.insert(conn);
            }
            ServerEvent::Closed(close) => panic!("{conn:?} closed under the flood: {close:?}"),
            _ => {}
        });
        (joined.len() == clients.len()).then_some(())
    })
    .await;
}

/// First datagrams of real WebTransport client handshakes, captured by a
/// socket that never answers. Each capture opens a new handshake with its own
/// random destination connection ID. Do not simplify this to one datagram
/// replayed many times: quinn routes Initials by that ID, so every copy reaches
/// the same connection. Against the pre-R1c server such a replay cost one
/// join, where these distinct Initials refused all eight.
async fn client_initials(tls: &rustls::ClientConfig, count: usize) -> Vec<Vec<u8>> {
    let sink = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let target = sink.local_addr().unwrap();
    let endpoint = quinn::Endpoint::new(
        web_transport_quinn::crypto::endpoint_config().unwrap(),
        None,
        UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
        Arc::new(quinn::TokioRuntime),
    )
    .unwrap();
    let client = quic_client(tls);
    let mut seen = BTreeSet::new();
    let mut initials = Vec::with_capacity(count);
    let mut buffer = [0; 2_048];
    while initials.len() < count {
        // A batch's Initials plus the previous batch's closes fit in the
        // sink's receive buffer, so none waits for a retransmission.
        let goal = count.min(initials.len() + 16);
        let _handshakes: Vec<_> = (initials.len()..goal)
            .map(|_| {
                endpoint
                    .connect_with(client.clone(), target, "127.0.0.1")
                    .unwrap()
            })
            .collect();
        while initials.len() < goal {
            let len = timeout(WAIT, sink.recv(&mut buffer))
                .await
                .unwrap()
                .unwrap();
            let datagram = &buffer[..len];
            // Long header, fixed bit, Initial; version; DCID length; DCID.
            assert_eq!(datagram[0] & 0xF0, 0xC0);
            let dcid = &datagram[6..6 + usize::from(datagram[5])];
            if seen.insert(dcid.to_vec()) {
                initials.push(datagram.to_vec());
            }
        }
    }
    initials
}

/// A socket no bind call has slowed down (some kernels make it slow):
/// connecting assigns 127.0.0.1 and an ephemeral port.
fn spoofed_source(target: SocketAddr) -> UdpSocket {
    use socket2::{Domain, Socket, Type};
    let source = Socket::new(Domain::IPV4, Type::DGRAM, None).unwrap();
    source.connect(&target.into()).unwrap();
    source.into()
}

/// Sends each Initial once, from its own ephemeral socket, and the next one
/// when the server has answered: every Initial counted has been through the
/// server's accept path. Like a spoofed source, nothing answers the reply,
/// which must be a Retry. Signals `halfway` with half of them answered and
/// returns how many were.
fn answered_flood(
    target: SocketAddr,
    initials: Vec<Vec<u8>>,
    halfway: tokio::sync::oneshot::Sender<()>,
) -> thread::JoinHandle<usize> {
    thread::spawn(move || {
        let mut halfway = Some(halfway);
        let mut reply = [0; 2_048];
        for (index, initial) in initials.iter().enumerate() {
            if index == initials.len() / 2 {
                let _ = halfway.take().unwrap().send(());
            }
            let source = spoofed_source(target);
            source.set_read_timeout(Some(REPLY_GUARD)).unwrap();
            source.send(initial).unwrap();
            let len = source.recv(&mut reply).unwrap();
            // Long header, fixed bit, Retry: the server kept no state for it.
            assert!(
                len > 0 && reply[0] & 0xF0 == 0xF0,
                "Initial {index} was not answered by a Retry"
            );
        }
        initials.len()
    })
}

/// Sends each Initial once, from its own ephemeral socket, at `FLOOD_RATE`.
/// Like a spoofed source, nothing answers the server's reply.
fn flood(target: SocketAddr, initials: Vec<Vec<u8>>) -> thread::JoinHandle<(usize, Duration)> {
    thread::spawn(move || {
        // wall-clock: real time, paces the flood of the ignored latency soak
        let started = Instant::now();
        for (index, initial) in initials.iter().enumerate() {
            let due = started + Duration::from_secs(1) * index as u32 / FLOOD_RATE;
            // wall-clock: real time
            thread::sleep(due.saturating_duration_since(Instant::now()));
            spoofed_source(target).send(initial).unwrap();
        }
        (initials.len(), started.elapsed())
    })
}

/// A handshake deadline no test can reach, so that a pending slot is only ever
/// freed by the server's admission rules and never by the clock.
const NO_DEADLINE: Duration = Duration::from_secs(24 * 3600);

/// Idle sockets the server has not closed.
fn held(idle: &[TcpStream]) -> usize {
    idle.iter()
        .filter(|socket| {
            matches!(socket.try_read(&mut [0]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        })
        .count()
}

/// One IP's idle sockets hold only its per-IP allowance of pending slots and
/// no join permit, so another IP joins while they are all still open. The
/// handshake deadline cannot fire here: the join owes nothing to it.
#[tokio::test]
async fn idle_tcp_from_one_ip_leaves_wss_joins_open() {
    let pem = PemFixture::new("slow-tcp");
    let tls = pem.replace();
    let mut settings = config(pem.config());
    // Idle sockets must not take join permits: one join fills them.
    settings.max_connections = 1;
    settings.handshake_timeout = NO_DEADLINE;
    let server = QuicServer::bind(settings).unwrap();
    #[cfg(target_os = "linux")]
    let mut server = server;
    let mut idle = Vec::new();
    for _ in 0..64 {
        idle.push(TcpStream::connect(server.local_addr()).await.unwrap());
    }
    // The server closes every socket beyond the allowance as it accepts it.
    until(|| (held(&idle) == PENDING_PER_SOURCE).then_some(())).await;
    assert_eq!(
        server.admission_stats().websocket,
        crate::transport::AdmissionCounts {
            refused: 64 - PENDING_PER_SOURCE as u64,
            handshake_timeouts: 0,
        }
    );

    // Linux routes all of 127.0.0.0/8 to loopback, so 127.0.0.2 is a second
    // source address that never leaves the machine.
    #[cfg(target_os = "linux")]
    {
        let _other = join_ws(&mut server, Ipv4Addr::new(127, 0, 0, 2), &tls).await;
        assert_eq!(held(&idle), PENDING_PER_SOURCE);
    }
    // The idle sockets' own IP has no slot left, so its handshake is refused.
    let refused = ws_from(Ipv4Addr::LOCALHOST, server.local_addr(), tls).await;
    assert!(refused.is_err(), "a fifth pending handshake from one IP");
    assert_eq!(server.admission_stats().websocket.handshake_timeouts, 0);
}

/// The handshake deadline drops an idle socket and gives its IP the slot back.
/// The test waits for the server to close the sockets, however long that takes.
#[tokio::test]
async fn the_handshake_deadline_returns_an_idle_sockets_slot_to_its_ip() {
    let pem = PemFixture::new("slow-tcp-deadline");
    let tls = pem.replace();
    let mut settings = config(pem.config());
    settings.handshake_timeout = Duration::from_millis(100);
    let server = QuicServer::bind(settings).unwrap();
    let mut idle = Vec::new();
    for _ in 0..PENDING_PER_SOURCE {
        idle.push(TcpStream::connect(server.local_addr()).await.unwrap());
    }
    for socket in &mut idle {
        assert_eq!(
            timeout(WAIT, socket.read(&mut [0])).await.unwrap().unwrap(),
            0
        );
    }
    // A client sees its socket close before the server has counted the timeout,
    // so wait for the count instead of reading it once.
    let counted = crate::transport::AdmissionCounts {
        refused: 0,
        handshake_timeouts: PENDING_PER_SOURCE as u64,
    };
    until(|| (server.admission_stats().websocket == counted).then_some(())).await;
    // A real handshake can miss a 100 ms deadline on a busy host, so this
    // client retries, as a player would.
    let _same = timeout(WAIT, async {
        loop {
            if let Ok(socket) = ws_from(Ipv4Addr::LOCALHOST, server.local_addr(), tls.clone()).await
            {
                break socket;
            }
            pause().await;
        }
    })
    .await
    .expect("the idle sockets' IP never got a slot back");
}

/// A Join past the connection limit closes with code 1 (refused) on both listeners. Code 3 would
/// blame the client's reliable queue for a full server.
#[tokio::test]
async fn a_join_past_the_connection_limit_is_refused() {
    let pem = PemFixture::new("full");
    let tls = pem.replace();
    let mut settings = config(pem.config());
    settings.max_connections = 1;
    let mut server = QuicServer::bind(settings).unwrap();
    let mut config = ConnectConfig::new(server.local_addr().to_string());
    config.cert_hash = Some(pem.hash());
    config.websocket_tls = Some(tls);
    let mut seated = connect_webtransport(&config);
    open(&mut seated, TransportKind::WebTransport).await;
    let conn = join(&mut server, &mut seated).await;

    for kind in [TransportKind::WebTransport, TransportKind::WebSocket] {
        let mut late = if kind == TransportKind::WebTransport {
            connect_webtransport(&config)
        } else {
            connect_websocket(&config)
        };
        // A full server may refuse before or after the client's handshake ends.
        let mut sent = false;
        let close = until(|| {
            let mut end = None;
            late.poll(&mut |event| {
                if let Received::Closed(close) = event {
                    end = Some(close);
                }
            });
            if end.is_none() && !sent && late.is_open() {
                sent = late.send_frame(Channel::Control, JOIN).is_ok();
            }
            end
        })
        .await;
        assert_eq!(close, Close::from_code(1), "{kind:?}");
    }
    // The game sees the same code for both, and the seated client is untouched.
    let mut refused = 0;
    until(|| {
        server.poll(&mut |id, event| match event {
            ServerEvent::Opened { .. } => {}
            ServerEvent::Closed(close) => {
                assert_ne!(id, conn);
                assert_eq!(close, Close::from_code(1));
                refused += 1;
            }
            other => panic!("unexpected server event: {other:?}"),
        });
        (refused == 2).then_some(())
    })
    .await;
    assert!(seated.is_open());
}

/// The eight source addresses whose pending handshakes fill a pool: 127.0.0.2
/// to 127.0.0.9, each with its per-source allowance. Linux routes all of
/// 127.0.0.0/8 to loopback.
#[cfg(target_os = "linux")]
fn pool_sources() -> impl Iterator<Item = Ipv4Addr> {
    const SOURCES: u8 = 8;
    assert_eq!(usize::from(SOURCES) * PENDING_PER_SOURCE, PENDING_LIMIT);
    (2..2 + SOURCES)
        .flat_map(|host| std::iter::repeat_n(Ipv4Addr::new(127, 0, 0, host), PENDING_PER_SOURCE))
}

/// A full pending pool reclaims a slot for a source that holds none: a new IP
/// joins on its first attempt and one idle socket loses its slot. The pool is
/// known to be full because the server accepts sockets in order and has
/// already refused one past the last source's allowance, and the handshake
/// deadline cannot free a slot here.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn idle_tcp_from_eight_ips_leaves_room_for_a_new_ip() {
    let pem = PemFixture::new("tcp-pool");
    let tls = pem.replace();
    let mut settings = config(pem.config());
    settings.handshake_timeout = NO_DEADLINE;
    let mut server = QuicServer::bind(settings).unwrap();
    let address = server.local_addr();
    let from = async |source: Ipv4Addr| {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind((source, 0).into()).unwrap();
        socket.connect(address).await.unwrap()
    };
    let mut idle = Vec::new();
    for source in pool_sources() {
        idle.push(from(source).await);
    }
    let mut past_allowance = from(Ipv4Addr::new(127, 0, 0, 9)).await;
    let refused = timeout(WAIT, past_allowance.read(&mut [0])).await.unwrap();
    assert!(matches!(refused, Ok(0) | Err(_)), "{refused:?}");
    assert_eq!(held(&idle), PENDING_LIMIT);

    let _newcomer = join_ws(&mut server, Ipv4Addr::LOCALHOST, &tls).await;
    until(|| (held(&idle) == PENDING_LIMIT - 1).then_some(())).await;
    assert_eq!(
        server.admission_stats().websocket,
        crate::transport::AdmissionCounts {
            refused: 1,
            handshake_timeouts: 0,
        }
    );
}

/// The same for QUIC connections that finish the handshake and never send the
/// WebTransport request. A finished handshake means the server admitted it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn stalled_quic_handshakes_from_eight_ips_leave_room_for_a_new_ip() {
    let pem = PemFixture::new("quic-pool");
    let tls = pem.replace();
    let mut settings = config(pem.config());
    settings.handshake_timeout = NO_DEADLINE;
    let mut server = QuicServer::bind(settings).unwrap();
    let address = server.local_addr();
    let client = quic_client(&tls);
    let mut endpoints = BTreeMap::new();
    let mut stalled = Vec::new();
    for source in pool_sources() {
        let endpoint = endpoints.entry(source).or_insert_with(|| {
            quinn::Endpoint::new(
                web_transport_quinn::crypto::endpoint_config().unwrap(),
                None,
                UdpSocket::bind((source, 0)).unwrap(),
                Arc::new(quinn::TokioRuntime),
            )
            .unwrap()
        });
        // Quinn answers the Retry, so the server sees a validated source. It
        // then waits for an HTTP/3 request that never comes.
        let connecting = endpoint.connect_with(client.clone(), address, "127.0.0.1");
        stalled.push(timeout(WAIT, connecting.unwrap()).await.unwrap().unwrap());
    }
    let still_open = |stalled: &[quinn::Connection]| {
        stalled
            .iter()
            .filter(|connection| connection.close_reason().is_none())
            .count()
    };
    assert_eq!(still_open(&stalled), PENDING_LIMIT);

    let mut config = ConnectConfig::new(address.to_string());
    config.cert_hash = Some(pem.hash());
    let mut newcomer = connect_webtransport(&config);
    open(&mut newcomer, TransportKind::WebTransport).await;
    join(&mut server, &mut newcomer).await;
    until(|| (still_open(&stalled) == PENDING_LIMIT - 1).then_some(())).await;
    assert_eq!(server.admission_stats(), AdmissionStats::default());
}

/// Joins over WSS from `local` on the first handshake.
#[cfg(target_os = "linux")]
async fn join_ws(
    server: &mut QuicServer,
    local: Ipv4Addr,
    tls: &Arc<rustls::ClientConfig>,
) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
    let mut socket = timeout(WAIT, ws_from(local, server.local_addr(), tls.clone()))
        .await
        .expect("the WSS handshake never finished")
        .expect("the server refused the WSS handshake");
    socket
        .send(Message::Binary(encode_ws(Some(Channel::Control), JOIN)))
        .await
        .unwrap();
    server_join(server).await;
    socket
}

async fn ws_from(
    local: Ipv4Addr,
    address: SocketAddr,
    tls: Arc<rustls::ClientConfig>,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, Error> {
    let socket = TcpSocket::new_v4()?;
    socket.bind((local, 0).into())?;
    let stream = socket.connect(address).await?;
    stream.set_nodelay(true)?;
    let url = format!("wss://{address}{WS_PATH}");
    let (socket, _) =
        client_async_tls_with_config(url, stream, None, Some(Connector::Rustls(tls))).await?;
    Ok(socket)
}

async fn raw_ws(
    address: SocketAddr,
    tls: Arc<rustls::ClientConfig>,
) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
    ws_from(Ipv4Addr::LOCALHOST, address, tls).await.unwrap()
}

#[tokio::test]
async fn websocket_driver_over_tls_byte_pipe() {
    let pem = PemFixture::new("byte-pipe");
    let client_tls = pem.replace();
    let certs =
        Arc::new(cert::Certificates::new(pem.config(), Ipv4Addr::LOCALHOST.into()).unwrap());
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(certs.tls(false).unwrap()));
    let connector = tokio_rustls::TlsConnector::from(client_tls);
    let (server_socket, client_socket) = tokio::io::duplex(16 * 1024);
    let (server_socket, client_socket) = tokio::join!(
        acceptor.accept(server_socket),
        connector.connect("127.0.0.1".try_into().unwrap(), client_socket),
    );
    let (server_socket, client_socket) = tokio::join!(
        tokio_tungstenite::accept_hdr_async_with_config(
            server_socket.unwrap(),
            server::check_upgrade,
            Some(ws::config()),
        ),
        tokio_tungstenite::client_async_with_config(
            "wss://127.0.0.1/match/ws",
            client_socket.unwrap(),
            Some(ws::config()),
        ),
    );

    let (mut server, server_io) = queue::pair(TransportKind::WebSocket, true);
    let (mut client, client_io) = queue::pair(TransportKind::WebSocket, false);
    server_io
        .shared
        .publish(TransportKind::WebSocket, MAX_DATAGRAM);
    client_io
        .shared
        .publish(TransportKind::WebSocket, MAX_DATAGRAM);
    // wall-clock: epoch, when the join deadline starts for both ends
    let now = Instant::now();
    let ((), (), ()) = tokio::join!(
        ws::run(
            server_socket.unwrap(),
            server_io,
            Some(test_policy(&[])),
            now
        ),
        ws::run(client_socket.unwrap().0, client_io, None, now),
        driver_round_trip(&mut server, &mut client),
    );
}

/// A WebSocket pair over an in-memory byte pipe, on tokio's virtual clock.
async fn ws_pipe() -> (
    tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
    tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
) {
    let (server_socket, client_socket) = tokio::io::duplex(64 * 1024);
    let (server_socket, client_socket) = tokio::join!(
        tokio_tungstenite::accept_async_with_config(server_socket, Some(ws::config())),
        tokio_tungstenite::client_async_with_config(
            "ws://127.0.0.1/match/ws",
            client_socket,
            Some(ws::config()),
        ),
    );
    (server_socket.unwrap(), client_socket.unwrap().0)
}

/// A half-open connection: the peer's socket exists but nothing reads it or
/// answers, as after a client vanished without a TCP reset.
#[tokio::test(start_paused = true)]
async fn the_server_closes_a_websocket_that_stops_answering_pings() {
    let (server_socket, mut client_socket) = ws_pipe().await;
    let (mut server, server_io) = queue::pair(TransportKind::WebSocket, true);
    server_io
        .shared
        .publish(TransportKind::WebSocket, MAX_DATAGRAM);
    client_socket
        .send(Message::Binary(encode_ws(Some(Channel::Control), JOIN)))
        .await
        .unwrap();
    // wall-clock: paused clock
    let opened = Instant::now();
    // The client reads nothing from here on, so it sends no pong.
    timeout(
        WAIT,
        ws::run(server_socket, server_io, Some(test_policy(&[])), opened),
    )
    .await
    .expect("an unanswered WebSocket stays open");
    assert!(opened.elapsed() >= ws::IDLE_TIMEOUT);
    let mut events = Vec::new();
    server.poll(&mut |event| {
        events.push(match event {
            Received::Frame(Channel::Control, JOIN) => None,
            Received::Closed(close) => Some(close),
            other => panic!("unexpected event {other:?}"),
        })
    });
    assert_eq!(events, [None, Some(Close::CONNECTION_LOST)]);
}

/// A live client sends nothing by itself here: no input and no keepalive. Its
/// pongs alone keep the connection past the idle timeout.
#[tokio::test(start_paused = true)]
async fn a_quiet_websocket_client_stays_connected_by_answering_pings() {
    let (server_socket, client_socket) = ws_pipe().await;
    let (mut server, server_io) = queue::pair(TransportKind::WebSocket, true);
    let (mut client, client_io) = queue::pair(TransportKind::WebSocket, false);
    for io in [&server_io, &client_io] {
        io.shared.publish(TransportKind::WebSocket, MAX_DATAGRAM);
    }
    // wall-clock: paused clock
    let opened = Instant::now();
    let quiet = async {
        client.send_frame(Channel::Control, JOIN).unwrap();
        let mut events = Vec::new();
        until(|| {
            server.poll(&mut |event| events.push(format!("{event:?}")));
            (!events.is_empty()).then_some(())
        })
        .await;
        // wall-clock: paused clock
        sleep(3 * ws::IDLE_TIMEOUT).await;
        server.poll(&mut |event| events.push(format!("{event:?}")));
        client.poll(&mut |event| events.push(format!("{event:?}")));
        assert_eq!(events.len(), 1, "only the join arrived: {events:?}");
        assert!(server.is_open() && client.is_open());
        // The connection still carries traffic, then closes in order.
        client.send_datagram(b"input").unwrap();
        until(|| {
            let mut received = false;
            server.poll(&mut |event| {
                assert_eq!(event, Received::Datagram(b"input"));
                received = true;
            });
            received.then_some(())
        })
        .await;
        server.close(0, "done");
        until(|| {
            let mut closed = false;
            client.poll(&mut |event| {
                assert_eq!(event, Received::Closed(Close::from_code(0)));
                closed = true;
            });
            closed.then_some(())
        })
        .await;
    };
    let ((), (), ()) = tokio::join!(
        ws::run(server_socket, server_io, Some(test_policy(&[])), opened),
        ws::run(client_socket, client_io, None, opened),
        quiet,
    );
}

/// A lobby client: it polls every frame and sends nothing, and its keepalive
/// interval is the game's ten seconds, not the default 250 ms. The server
/// counts what crosses the link in a minute.
#[tokio::test(start_paused = true)]
async fn a_native_client_sends_its_keepalive_at_the_interval_the_game_sets() {
    const INTERVAL: Duration = Duration::from_secs(10);
    let (server_socket, client_socket) = ws_pipe().await;
    let (mut server, server_io) = queue::pair(TransportKind::WebSocket, true);
    let (mut client, client_io) = queue::pair(TransportKind::WebSocket, false);
    for io in [&server_io, &client_io] {
        io.shared.publish(TransportKind::WebSocket, MAX_DATAGRAM);
    }
    // wall-clock: paused clock
    let opened = Instant::now();
    let lobby = async {
        client.send_frame(Channel::Control, JOIN).unwrap();
        until(|| {
            let mut joined = false;
            server.poll(&mut |event| joined |= event == Received::Frame(Channel::Control, JOIN));
            joined.then_some(())
        })
        .await;
        client.set_keepalive(b"here");
        client.set_keepalive_interval(INTERVAL);
        let mut arrived = Vec::new();
        // Six intervals and half of one more.
        while opened.elapsed() < 13 * INTERVAL / 2 {
            // wall-clock: paused clock
            sleep(Duration::from_millis(50)).await;
            client.poll(&mut |event| panic!("unexpected event {event:?}"));
            server.poll(&mut |event| {
                assert_eq!(event, Received::Datagram(b"here"));
                arrived.push(opened.elapsed());
            });
        }
        assert_eq!(arrived.len(), 6, "keepalives arrived at {arrived:?}");
        // Seen on a 50 ms poll, each is one interval after the one before.
        let poll = Duration::from_millis(50);
        assert!(arrived[0] >= INTERVAL && arrived[0] <= INTERVAL + KEEPALIVE + poll);
        for pair in arrived.windows(2) {
            assert!(
                (pair[1] - pair[0]).abs_diff(INTERVAL) <= poll,
                "{arrived:?}"
            );
        }
        server.close(0, "done");
        until(|| {
            let mut closed = false;
            client.poll(&mut |event| closed |= event == Received::Closed(Close::from_code(0)));
            closed.then_some(())
        })
        .await;
    };
    let ((), (), ()) = tokio::join!(
        ws::run(server_socket, server_io, Some(test_policy(&[])), opened),
        ws::run(client_socket, client_io, None, opened),
        lobby,
    );
}

/// A client whose game has stopped polling: the frame loop of a window stuck
/// in a modal loop. Its queue fills and its IO side stops reading, so the
/// server's frames wait in the pipe and in the server's own queue.
#[tokio::test(start_paused = true)]
async fn a_native_client_that_stops_polling_keeps_every_control_frame() {
    // The pipe stands in for the TCP window: with both 64 KiB queues it holds
    // the 160 KiB sent here.
    const FRAMES: u32 = 40;
    let (server_socket, client_socket) = ws_pipe().await;
    let (mut server, server_io) = queue::pair(TransportKind::WebSocket, true);
    let (mut client, client_io) = queue::pair(TransportKind::WebSocket, false);
    for io in [&server_io, &client_io] {
        io.shared.publish(TransportKind::WebSocket, MAX_DATAGRAM);
    }
    // wall-clock: paused clock
    let opened = Instant::now();
    let stalled = async {
        client.send_frame(Channel::Control, JOIN).unwrap();
        until(|| {
            let mut joined = false;
            server.poll(&mut |event| joined |= event == Received::Frame(Channel::Control, JOIN));
            joined.then_some(())
        })
        .await;
        // The lobby's settings: a keepalive every ten seconds, as long as the
        // idle timeout, so only the client's unasked pongs keep it connected.
        client.set_keepalive(b"here");
        client.set_keepalive_interval(Duration::from_secs(10));
        client.poll(&mut |_| {});
        for index in 0..FRAMES {
            let mut body = [0; 4_000];
            body[..4].copy_from_slice(&index.to_le_bytes());
            server.send_frame(Channel::Control, &body).unwrap();
            // Lets the IO side move the frame on, as a server tick would.
            pause().await;
        }
        // wall-clock: paused clock
        sleep(Duration::from_secs(60)).await;
        let mut closed = None;
        server.poll(&mut |event| {
            if let Received::Closed(close) = event {
                closed = Some(close);
            }
        });
        assert_eq!(closed, None, "the server kept the unpolled client");
        assert!(server.is_open() && client.is_open());
        // Polling again drains the queue and lets the rest through, in order.
        let mut next = 0u32;
        until(|| {
            client.poll(&mut |event| match event {
                Received::Frame(Channel::Control, body) => {
                    assert_eq!(body[..4], next.to_le_bytes());
                    next += 1;
                }
                other => panic!("unexpected event {other:?}"),
            });
            (next == FRAMES).then_some(())
        })
        .await;
        server.close(0, "done");
        until(|| {
            let mut closed = false;
            client.poll(&mut |event| closed |= event == Received::Closed(Close::from_code(0)));
            closed.then_some(())
        })
        .await;
    };
    let ((), (), ()) = tokio::join!(
        ws::run(server_socket, server_io, Some(test_policy(&[])), opened),
        ws::run(client_socket, client_io, None, opened),
        stalled,
    );
}

// Run the exact native session drivers without binding sockets. This covers the
// TLS/QUIC and HTTP/3 stack as well as the game-thread queue boundary.
async fn webtransport_pipe(
    name: &str,
) -> (
    web_transport_quinn::Session,
    web_transport_quinn::Session,
    quinn::Endpoint,
    web_transport_quinn::Client,
) {
    let pem = PemFixture::new(name);
    let client_tls = pem.replace();
    let server_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4433).into();
    let client_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 49152).into();
    let certs =
        Arc::new(cert::Certificates::new(pem.config(), Ipv4Addr::LOCALHOST.into()).unwrap());
    let crypto =
        web_transport_quinn::crypto::QuicServerConfig::try_from(certs.tls(true).unwrap()).unwrap();
    let mut server_config = web_transport_quinn::crypto::server_config(Arc::new(crypto)).unwrap();
    server_config.transport_config(Arc::new(quic_config()));
    let client_config = quic_client(&client_tls);

    let (server_socket, client_socket) = datagram_pipe::pair(server_addr, client_addr);
    let endpoint = |socket, config| {
        quinn::Endpoint::new_with_abstract_socket(
            web_transport_quinn::crypto::endpoint_config().unwrap(),
            config,
            socket,
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap()
    };
    let server_endpoint = endpoint(server_socket, Some(server_config));
    let client_endpoint = endpoint(client_socket, None);
    let client = web_transport_quinn::Client::new(client_endpoint, client_config);
    let url = client::parse_url("https://127.0.0.1:4433/match", |request| request.url).unwrap();
    let (server_session, client_session) = timeout(WAIT, async {
        tokio::join!(
            async {
                let first = server_endpoint.accept().await.unwrap();
                assert!(server::validate_quic_address(first).is_none());
                let second = server_endpoint.accept().await.unwrap();
                let connection = server::validate_quic_address(second)
                    .expect("address validated by Retry")
                    .await
                    .unwrap();
                web_transport_quinn::Request::accept(connection)
                    .await
                    .unwrap()
                    .ok()
                    .await
                    .unwrap()
            },
            client.connect(url),
        )
    })
    .await
    .unwrap();
    (
        server_session,
        client_session.unwrap(),
        server_endpoint,
        client,
    )
}

#[tokio::test]
async fn webtransport_driver_over_datagram_pipe() {
    let (server_session, client_session, _endpoint, _client) =
        webtransport_pipe("datagram-pipe").await;
    let client_streams = client_session.open_bi().await.unwrap();
    let (mut server, server_io) = queue::pair(TransportKind::WebTransport, true);
    let (mut client, client_io) = queue::pair(TransportKind::WebTransport, false);
    server_io
        .shared
        .publish(TransportKind::WebTransport, datagram_limit(&server_session));
    client_io
        .shared
        .publish(TransportKind::WebTransport, datagram_limit(&client_session));

    // wall-clock: epoch, when the join deadline starts for both ends
    let now = Instant::now();
    let ((), (), ()) = tokio::join!(
        async {
            let streams = timeout(WAIT, server_session.accept_bi())
                .await
                .unwrap()
                .unwrap();
            wt::run(
                server_session,
                streams,
                server_io,
                Some(test_policy(&[])),
                now,
            )
            .await;
        },
        wt::run(client_session, client_streams, client_io, None, now),
        driver_round_trip(&mut server, &mut client),
    );
}

#[tokio::test]
async fn webtransport_control_stop_before_session_close_preserves_the_close_code() {
    webtransport_close_after_control_stop(false).await;
}

#[tokio::test]
async fn webtransport_late_quic_close_after_control_stop_preserves_the_close_code() {
    webtransport_close_after_control_stop(true).await;
}

async fn webtransport_close_after_control_stop(quic_fallback: bool) {
    let fixture = if quic_fallback {
        "quic-close-after-stop"
    } else {
        "capsule-close-after-stop"
    };
    let (server_session, client_session, _endpoint, _client) = webtransport_pipe(fixture).await;
    let streams = client_session.open_bi().await.unwrap();
    let (_send, mut recv) = server_session.accept_bi().await.unwrap();
    recv.stop(0).unwrap();
    // Wait for the STOP_SENDING to reach the client before allowing its control write.
    assert_eq!(streams.0.stopped().await.unwrap(), Some(0));

    let (mut client, io) = queue::pair(TransportKind::WebTransport, false);
    io.shared
        .publish(TransportKind::WebTransport, datagram_limit(&client_session));
    client.send_frame(Channel::Control, JOIN).unwrap();
    // wall-clock: epoch for the driver's join deadline
    let driver = wt::run(client_session, streams, io, None, Instant::now());
    tokio::pin!(driver);
    time::pause();
    assert!(futures_util::poll!(&mut driver).is_pending());

    let reason = b"incompatible join";
    let code = u32::from(close_code::INCOMPATIBLE);
    let driver_finished = if quic_fallback {
        // Hold the close beyond the client's former stream-failure deadline.
        time::advance(Duration::from_secs(3)).await;
        let finished = futures_util::poll!(&mut driver).is_ready();
        // Send only the mapped QUIC close, as when the CONNECT capsule is missing.
        let connection: &quinn::Connection = &server_session;
        let mapped = web_transport_quinn::proto::error_to_http3(code);
        connection.close(quinn::VarInt::from_u64(mapped).unwrap(), reason);
        finished
    } else {
        server_session.close(code, reason);
        false
    };
    if !driver_finished {
        driver.await;
    }
    let mut observed = None;
    client.poll(&mut |event| {
        if let Received::Closed(close) = event {
            observed = Some(close);
        }
    });
    assert_eq!(observed, Some(Close::from_code(close_code::INCOMPATIBLE)));
}

/// The WebTransport client's QUIC settings with test-supplied TLS trust.
fn quic_client(tls: &rustls::ClientConfig) -> quinn::ClientConfig {
    let mut tls = tls.clone();
    tls.alpn_protocols = vec![web_transport_quinn::ALPN.as_bytes().to_vec()];
    let crypto = web_transport_quinn::crypto::QuicClientConfig::try_from(tls).unwrap();
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(Arc::new(quic_config()));
    config
}

async fn driver_round_trip(server: &mut impl Transport, client: &mut impl Transport) {
    client.send_frame(Channel::Control, JOIN).unwrap();
    until(|| {
        let mut joined = false;
        server.poll(&mut |event| {
            assert_eq!(event, Received::Frame(Channel::Control, JOIN));
            joined = true;
        });
        joined.then_some(())
    })
    .await;

    client.send_datagram(b"client input").unwrap();
    until(|| {
        let mut received = false;
        server.poll(&mut |event| {
            assert_eq!(event, Received::Datagram(b"client input"));
            received = true;
        });
        received.then_some(())
    })
    .await;

    let keyframe = [0xB3; MAX_KEYFRAME];
    server.send_frame(Channel::Keyframe, &keyframe).unwrap();
    server.send_frame(Channel::Control, b"welcome").unwrap();
    let mut got = [false; 2];
    until(|| {
        client.poll(&mut |event| match event {
            Received::Frame(Channel::Control, b"welcome") => got[0] = true,
            Received::Frame(Channel::Keyframe, body) if body == keyframe => got[1] = true,
            other => panic!("unexpected response: {other:?}"),
        });
        got.into_iter().all(|received| received).then_some(())
    })
    .await;
    server
        .send_frame(Channel::Control, b"last control")
        .unwrap();
    server.close(4, "replaced");
    let mut last = false;
    until(|| {
        let mut closed = false;
        client.poll(&mut |event| match event {
            Received::Frame(Channel::Control, b"last control") => last = true,
            Received::Closed(close) => {
                assert!(last);
                assert_eq!(close, Close::from_code(4));
                closed = true;
            }
            other => panic!("unexpected response: {other:?}"),
        });
        closed.then_some(())
    })
    .await;
}

mod datagram_pipe {
    use super::*;
    use quinn::{
        AsyncUdpSocket, UdpPoller,
        udp::{RecvMeta, Transmit},
    };
    use std::{
        io::IoSliceMut,
        pin::Pin,
        sync::Mutex,
        task::{Context, Poll},
    };
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

    #[derive(Debug)]
    struct Datagram {
        body: Vec<u8>,
        meta: RecvMeta,
    }

    #[derive(Debug)]
    struct Port {
        addr: SocketAddr,
        peer: SocketAddr,
        rx: Mutex<UnboundedReceiver<Datagram>>,
        tx: UnboundedSender<Datagram>,
    }

    #[derive(Debug)]
    struct Writable;

    impl UdpPoller for Writable {
        fn poll_writable(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncUdpSocket for Port {
        fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
            Box::pin(Writable)
        }

        fn try_send(&self, packet: &Transmit<'_>) -> io::Result<()> {
            assert_eq!(packet.destination, self.peer);
            assert!(packet.segment_size.is_none());
            let _ = self.tx.send(Datagram {
                body: packet.contents.to_vec(),
                meta: RecvMeta {
                    addr: self.addr,
                    len: packet.contents.len(),
                    stride: packet.contents.len(),
                    ecn: packet.ecn,
                    dst_ip: Some(self.peer.ip()),
                },
            });
            Ok(())
        }

        fn poll_recv(
            &self,
            cx: &mut Context<'_>,
            bufs: &mut [IoSliceMut<'_>],
            meta: &mut [RecvMeta],
        ) -> Poll<io::Result<usize>> {
            match self.rx.lock().unwrap().poll_recv(cx) {
                Poll::Ready(Some(packet)) => {
                    bufs[0][..packet.body.len()].copy_from_slice(&packet.body);
                    meta[0] = packet.meta;
                    Poll::Ready(Ok(1))
                }
                Poll::Ready(None) => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
                Poll::Pending => Poll::Pending,
            }
        }

        fn local_addr(&self) -> io::Result<SocketAddr> {
            Ok(self.addr)
        }
    }

    pub fn pair(
        server: SocketAddr,
        client: SocketAddr,
    ) -> (Arc<dyn AsyncUdpSocket>, Arc<dyn AsyncUdpSocket>) {
        let (to_server, server_rx) = unbounded_channel();
        let (to_client, client_rx) = unbounded_channel();
        (
            Arc::new(Port {
                addr: server,
                peer: client,
                rx: Mutex::new(server_rx),
                tx: to_client,
            }),
            Arc::new(Port {
                addr: client,
                peer: server,
                rx: Mutex::new(client_rx),
                tx: to_server,
            }),
        )
    }
}

#[tokio::test]
async fn driver_queues_drop_newest_datagrams_and_close_on_reliable_overflow() {
    let (mut server, mut io) = queue::pair(TransportKind::WebTransport, true);
    io.shared.publish(TransportKind::WebTransport, MAX_DATAGRAM);
    for index in 0..DATAGRAM_QUEUE {
        server.send_datagram(&[index as u8]).unwrap();
    }
    assert_eq!(server.send_datagram(&[0xFF]), Err(SendError::Full));
    assert_eq!(server.stats().datagrams_dropped_local, 1);
    for index in 0..DATAGRAM_QUEUE {
        let packet = timeout(WAIT, io.output.next()).await.unwrap();
        assert_eq!(packet.body.as_ref(), [index as u8]);
    }

    let control = [0xFE; MAX_CONTROL];
    for _ in 0..15 {
        server.send_frame(Channel::Control, &control).unwrap();
    }
    assert_eq!(
        server.send_frame(Channel::Control, &control),
        Err(SendError::Full)
    );
    assert_eq!(
        io.shared.requested().map(|request| request.close),
        Some(Close::from_code(3))
    );
    assert!(!server.is_open());

    for (is_server, threshold) in [(false, 4 * 1024), (true, 8 * 1024)] {
        let (mut link, io) = queue::pair(TransportKind::WebSocket, is_server);
        io.shared.publish(TransportKind::WebSocket, MAX_DATAGRAM);
        let data = [0xA5; MAX_DATAGRAM];
        for _ in 0..(threshold / (MAX_DATAGRAM + 1) + 1) {
            link.send_datagram(&data).unwrap();
        }
        assert_eq!(link.send_datagram(&data), Err(SendError::Full));
        assert_eq!(link.stats().datagrams_dropped_local, 1);
        assert!(link.is_open());
    }
}

/// Waits for a dial to give up and returns the report it published.
async fn dial_report(client: &mut dyn Transport) -> crate::transport::ConnectReport {
    timeout(WAIT, async {
        loop {
            let mut ended = false;
            client.poll(&mut |event| ended |= matches!(event, Received::Closed(_)));
            if ended {
                return client
                    .connect_report()
                    .expect("a failed dial publishes its report");
            }
            pause().await;
        }
    })
    .await
    .expect("dial never failed")
}

#[tokio::test]
async fn failed_dials_report_why_they_failed() {
    use crate::transport::DialFailure::*;
    use TransportKind::{WebSocket, WebTransport};

    // A UDP port that discards QUIC while TCP refuses connects on the same port number. The
    // TCP socket is bound and never listens: it refuses, and it keeps the port from a listener
    // or an outgoing connection of another test, which would answer the dial instead.
    let (_refusing_tcp, silent_udp) = loop {
        let tcp = TcpSocket::new_v4().unwrap();
        tcp.bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        if let Ok(udp) = UdpSocket::bind(tcp.local_addr().unwrap()) {
            break (tcp, udp);
        }
    };
    let silent = ConnectConfig::new(silent_udp.local_addr().unwrap().to_string());
    // wall-clock: a silent destination gets only the initial dial budget.
    let begun = Instant::now();
    let report = dial_report(&mut connect_webtransport(&silent)).await;
    let elapsed = begun.elapsed();
    assert!(
        elapsed >= CONNECT_TIMEOUT && elapsed < Duration::from_secs(5),
        "{elapsed:?}"
    );
    assert_eq!(report.failed, [Some((WebTransport, TimedOut)), None]);
    // Darwin silently drops SYNs for a bound, non-listening socket.
    // Release it just before the dial to exercise a real TCP refusal.
    #[cfg(target_vendor = "apple")]
    drop(_refusing_tcp);
    let report = dial_report(&mut connect_websocket(&silent)).await;
    assert_eq!(report.failed, [Some((WebSocket, Refused)), None]);
    assert_eq!(report.selected, None);

    let server = QuicServer::bind(config(CertificateConfig::dev())).unwrap();
    let mut endpoint = ConnectConfig::new(server.local_addr().to_string());
    let report = dial_report(&mut connect_webtransport(&endpoint)).await;
    // Apple platform trust rejects the self-signed leaf without an UnknownCA alert.
    let rejection = if cfg!(target_os = "macos") {
        CertificateRejected
    } else {
        UntrustedCertificate
    };
    assert_eq!(report.failed[0], Some((WebTransport, rejection)));
    let report = dial_report(&mut connect_websocket(&endpoint)).await;
    assert_eq!(report.failed[0], Some((WebSocket, UntrustedCertificate)));

    let mut wrong = server.cert_hash().unwrap();
    wrong[0] ^= 1;
    endpoint.cert_hash = Some(wrong);
    let report = dial_report(&mut connect_webtransport(&endpoint)).await;
    assert_eq!(
        report.failed[0],
        Some((WebTransport, CertificateHashMismatch))
    );
    let report = dial_report(&mut connect_websocket(&endpoint)).await;
    assert_eq!(report.failed[0], Some((WebSocket, CertificateHashMismatch)));

    endpoint.cert_hash = server.cert_hash();
    let mut pinned = connect_webtransport(&endpoint);
    open(&mut pinned, WebTransport).await;
    let report = pinned.connect_report().unwrap();
    assert_eq!(
        (report.selected, report.failed),
        (Some(WebTransport), [None, None])
    );
}

#[tokio::test]
async fn a_silent_tcp_connection_counts_as_a_websocket_handshake_timeout() {
    let mut listener = config(CertificateConfig::dev());
    listener.handshake_timeout = Duration::from_millis(200);
    let server = QuicServer::bind(listener).unwrap();
    let _silent = TcpStream::connect(server.local_addr()).await.unwrap();
    let stats = timeout(WAIT, async {
        loop {
            let stats = server.admission_stats();
            if stats.websocket.handshake_timeouts > 0 {
                return stats;
            }
            pause().await;
        }
    })
    .await
    .expect("the server never timed out the silent handshake");
    assert_eq!(
        stats,
        crate::transport::AdmissionStats {
            websocket: crate::transport::AdmissionCounts {
                refused: 0,
                handshake_timeouts: 1,
            },
            ..Default::default()
        }
    );
}

#[tokio::test]
async fn status_uses_both_file_roads_with_the_match_full() {
    use crate::status::{Compat, ServerStatus};

    let compat = Compat {
        protocol: 2,
        fingerprint: [3; 32],
    };
    let expected = ServerStatus::new("loopback", compat);
    let mut listener = config(CertificateConfig::dev());
    listener.max_connections = 1;
    let status = expected.clone();
    let mut server = QuicServer::bind(listener.with_status(move || status.clone())).unwrap();
    let authority = server.local_addr().to_string();
    let pin = server.cert_hash().unwrap();
    let mut dial = ConnectConfig::new(&authority);
    dial.cert_hash = Some(pin);
    let mut client = connect_webtransport(&dial);
    open(&mut client, TransportKind::WebTransport).await;
    join(&mut server, &mut client).await;

    let replies = tokio::task::spawn_blocking(move || {
        let mut replies = Vec::new();
        for get in [webtransport_get as Get, https_get] {
            let mut body = Vec::new();
            get(&authority, pin, "/status", 4096, &mut body).unwrap();
            replies.push(serde_json::from_slice::<ServerStatus>(&body).unwrap());
        }
        replies.push(fetch_status(&authority, pin).unwrap());
        replies
    })
    .await
    .unwrap();
    assert_eq!(replies, [expected.clone(), expected.clone(), expected]);
}

#[tokio::test]
async fn compatibility_refuses_before_match_admission() {
    use crate::{
        client::{Join, JoinState},
        status::Compat,
    };

    let compat = Compat {
        protocol: 2,
        fingerprint: [3; 32],
    };
    let different = Compat {
        fingerprint: [4; 32],
        ..compat
    };
    let mut listener = config(CertificateConfig::dev());
    listener.handshake_timeout = WAIT;
    listener.control = listener.control.with_compat(compat);
    let mut server = QuicServer::bind(listener).unwrap();
    let mut dial = ConnectConfig::new(server.local_addr().to_string());
    dial.cert_hash = server.cert_hash();
    let protocol = JoinProtocol::new(JOIN[0], JOIN[1], 2, 3);

    let connect = |kind| -> Box<dyn Transport> {
        match kind {
            TransportKind::WebTransport => Box::new(connect_webtransport(&dial)),
            TransportKind::WebSocket => Box::new(connect_websocket(&dial)),
            TransportKind::Memory => unreachable!(),
        }
    };
    for kind in [TransportKind::WebTransport, TransportKind::WebSocket] {
        for offered in [Some(different), None] {
            let mut client = Join::new(connect(kind), protocol);
            if let Some(offered) = offered {
                client = client.with_compat(offered);
            }
            let close = until(|| {
                server.poll(&mut |_, event| match event {
                    ServerEvent::Opened { .. } => {}
                    ServerEvent::Closed(close) => assert!(close.is_incompatible()),
                    _ => panic!("incompatible client delivered a match payload: {event:?}"),
                });
                match client.poll().unwrap() {
                    JoinState::Closed(close) => Some(close),
                    JoinState::Connecting | JoinState::Waiting => None,
                    JoinState::Seat(_) => panic!("incompatible client got a seat"),
                }
            })
            .await;
            assert_eq!(
                close.code,
                close_code::INCOMPATIBLE,
                "{kind:?}, offered {offered:?}"
            );
            assert!(close.is_incompatible());
        }
    }

    let mut client = Join::new(connect(TransportKind::WebTransport), protocol)
        .with_compat(compat)
        .with_body(&JOIN[2..]);
    let conn = until(|| {
        client.poll().unwrap();
        let mut joined = None;
        server.poll(&mut |conn, event| {
            if let ServerEvent::Frame(Channel::Control, payload) = event {
                assert_eq!(payload, JOIN);
                joined = Some(conn);
            }
        });
        joined
    })
    .await;
    // A preface the link consumed is not a drop, which a game may treat as a flood.
    assert_eq!(server.stats(conn).control_frames_dropped_inbound, 0);
}

#[tokio::test]
async fn named_certificate_routes_tls_and_reloads_independently() {
    async fn handshake(server: &QuicServer, name: &str, trust: &Arc<rustls::ClientConfig>) {
        timeout(WAIT, async {
            let tcp = TcpStream::connect(server.local_addr()).await.unwrap();
            tokio_rustls::TlsConnector::from(trust.clone())
                .connect(
                    rustls::pki_types::ServerName::try_from(name.to_owned()).unwrap(),
                    tcp,
                )
                .await
                .unwrap();
        })
        .await
        .unwrap();
    }

    let default = PemFixture::new("sni-default");
    let named = PemFixture::new("sni-browser");
    let ip = Ipv4Addr::LOCALHOST.to_string();
    let default_tls = default.replace_for(vec![ip.clone(), "other.example.com".into()]);
    let browser = || named.replace_for(vec!["web.example.com".into()]);
    let first = browser();
    let server = QuicServer::bind_with_named_certificates(
        config(default.config()),
        vec![("Web.Example.com".into(), named.config())],
    )
    .unwrap();
    handshake(&server, "WEB.example.com", &first).await;
    handshake(&server, "other.example.com", &default_tls).await;
    handshake(&server, &ip, &default_tls).await;

    let second = browser();
    server.reload_pem().unwrap();
    handshake(&server, "web.example.com", &second).await;
    handshake(&server, &ip, &default_tls).await;

    fs::write(named.0.join("key.pem"), "broken").unwrap();
    let renewed = default.replace();
    assert!(server.reload_pem().is_err());
    handshake(&server, "web.example.com", &second).await;
    handshake(&server, &ip, &renewed).await;

    fs::write(default.0.join("cert.pem"), "broken").unwrap();
    let third = browser();
    assert!(server.reload_pem().is_err());
    handshake(&server, "web.example.com", &third).await;
    handshake(&server, &ip, &renewed).await;
}

#[test]
fn named_certificate_validation_and_dev_pin() {
    let pem = PemFixture::new("sni-validation");
    pem.replace();
    let make =
        || cert::Certificates::new(CertificateConfig::dev(), Ipv4Addr::LOCALHOST.into()).unwrap();
    for name in ["", "192.0.2.1", "::1", "*.example.com"] {
        assert!(
            make()
                .with_named(vec![(name.into(), pem.config())])
                .is_err()
        );
    }
    let entry = || ("web.example.com".into(), pem.config());
    assert!(
        make()
            .with_named(vec![entry(), ("WEB.example.com".into(), pem.config())])
            .is_err()
    );
    assert!(
        make()
            .with_named(vec![entry(), ("web.example.com.".into(), pem.config())])
            .is_err(),
        "a trailing root dot names the same host"
    );
    assert!(
        make()
            .with_named(vec![("web.example.com..".into(), pem.config())])
            .is_err()
    );
    for dev in [
        CertificateConfig::dev(),
        CertificateConfig::dev_ca("cert", "key"),
    ] {
        assert!(
            make()
                .with_named(vec![("web.example.com".into(), dev)])
                .is_err()
        );
    }
    let certs = make();
    let pin = certs.hash().unwrap();
    let certs = certs.with_named(vec![entry()]).unwrap();
    fs::write(pem.0.join("key.pem"), "broken").unwrap();
    assert!(certs.reload_pem(false).is_err());
    assert!(certs.reload_pem(false).is_err());
    pem.replace();
    certs.reload_pem(false).unwrap();
    assert_eq!(certs.hash(), Some(pin));
}

/// A slow line between one client and a server: `delay` each way, the same for every datagram, so
/// a handshake always takes the same steps. `lost` picks the datagrams that never arrive, by their
/// number from 1 with both directions counted together.
struct SlowLine {
    address: SocketAddr,
    relay: tokio::task::JoinHandle<()>,
}

/// As slow as a line with 100 ms and up to 60 ms of jitter gets.
const SLOW: Duration = Duration::from_millis(160);

impl SlowLine {
    async fn new(
        server: SocketAddr,
        delay: Duration,
        mut lost: impl FnMut(u64) -> bool + Send + 'static,
    ) -> Self {
        Self::with_delays(server, move |n| (!lost(n)).then_some(delay)).await
    }

    async fn with_delays<D: IntoIterator<Item = Duration>>(
        server: SocketAddr,
        mut next: impl FnMut(u64) -> D + Send + 'static,
    ) -> Self {
        let any = (Ipv4Addr::LOCALHOST, 0);
        let near = Arc::new(tokio::net::UdpSocket::bind(any).await.unwrap());
        let far = Arc::new(tokio::net::UdpSocket::bind(any).await.unwrap());
        far.connect(server).await.unwrap();
        let address = near.local_addr().unwrap();
        let relay = tokio::spawn(async move {
            let (mut up, mut down) = ([0; 2048], [0; 2048]);
            let mut client = None;
            for number in 1.. {
                let (to_server, body) = tokio::select! {
                    Ok((len, from)) = near.recv_from(&mut up) => {
                        client = Some(from);
                        (true, up[..len].to_vec())
                    }
                    Ok(len) = far.recv(&mut down) => (false, down[..len].to_vec()),
                };
                for delay in next(number) {
                    let body = body.clone();
                    let (near, far) = (near.clone(), far.clone());
                    tokio::spawn(async move {
                        // wall-clock: the line's delay
                        sleep(delay).await;
                        let _ = if to_server {
                            far.send(&body).await
                        } else {
                            near.send_to(&body, client.expect("the client spoke first"))
                                .await
                        };
                    });
                }
            }
        });
        Self { address, relay }
    }
}

impl Drop for SlowLine {
    fn drop(&mut self) {
        self.relay.abort();
    }
}

/// Replay the first 64 datagrams of the seed 3 line in #171. Microseconds, zero for loss.
// Python: r = random.Random(3)
// [0 if r.random() < .02 else round(r.uniform(100, 160) * 1000) for _ in range(64)]
#[tokio::test]
async fn seed_three_joins_with_100ms_delay_60ms_jitter_and_two_percent_loss() {
    const TRACE: [u64; 64] = [
        132654, 136235, 103932, 0, 115561, 159739, 150188, 138344, 138092, 131391, 140285, 145494,
        118076, 151932, 143129, 142848, 123698, 126677, 152732, 108158, 157929, 137599, 130435,
        121055, 135055, 140919, 151384, 140276, 151638, 154282, 142829, 149896, 117097, 151237,
        105311, 124628, 117633, 152366, 136872, 143106, 152854, 130325, 118580, 135986, 111843,
        136628, 102546, 118830, 153800, 127625, 138633, 133556, 156437, 125871, 114258, 158668,
        132906, 0, 134798, 136948, 103605, 127975, 121155, 144282,
    ];
    assert_eq!(TRACE.iter().position(|&us| us == 0), Some(3));
    let settings = ServerConfig::new(
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into(),
        CertificateConfig::dev(),
        test_policy(&[]),
    );
    let mut server = QuicServer::bind(settings).unwrap();
    let line = SlowLine::with_delays(server.local_addr(), |n| {
        let us = TRACE[(n as usize - 1) % TRACE.len()];
        (us != 0).then(|| Duration::from_micros(us))
    })
    .await;
    let mut endpoint = ConnectConfig::new(line.address.to_string());
    endpoint.cert_hash = server.cert_hash();
    // wall-clock: measure the dial against the client's five-second budget.
    let begun = Instant::now();
    let mut client = connect_webtransport(&endpoint);
    let failed = until(|| {
        let mut closed = false;
        client.poll(&mut |event| closed |= matches!(event, Received::Closed(_)));
        (closed || client.is_open()).then_some(closed)
    })
    .await;
    assert!(
        !failed,
        "{:?} {:?}",
        client.connect_report(),
        server.admission_stats()
    );
    assert!(begun.elapsed() < Duration::from_secs(5));
    join(&mut server, &mut client).await;
    assert_eq!(server.admission_stats(), AdmissionStats::default());
}

#[tokio::test]
async fn native_join_reaches_ready_through_loss_duplication_and_reordering() {
    use crate::client::{Join, JoinState};

    let mut server = QuicServer::bind(ServerConfig::new(
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into(),
        CertificateConfig::dev(),
        test_policy(&[]),
    ))
    .unwrap();
    // Drop the fourth packet. A late copy of the initial packet trails the
    // next flight, and every third packet after that gets a second delivery.
    let fast = Duration::from_millis(100);
    let line = SlowLine::with_delays(server.local_addr(), move |n| match n {
        1 => vec![fast, Duration::from_millis(600)],
        4 => vec![],
        n if n % 3 == 0 => vec![fast, SLOW],
        _ => vec![SLOW],
    })
    .await;
    let mut endpoint = ConnectConfig::new(line.address.to_string());
    endpoint.cert_hash = server.cert_hash();
    let mut client = connect_webtransport(&endpoint);
    open(&mut client, TransportKind::WebTransport).await;

    let mut join = Join::new(Box::new(client), JoinProtocol::new(1, 1, 2, 3)).with_body(&JOIN[2..]);
    assert_eq!(join.poll(), Ok(JoinState::Waiting));
    let id = server_join(&mut server).await;
    server.send_frame(id, Channel::Control, &[1, 2, 7]).unwrap();
    let state = until(|| match join.poll().unwrap() {
        JoinState::Waiting => None,
        state => Some(state),
    })
    .await;
    assert_eq!(state, JoinState::Seat(7));
    let _client = join.ready().unwrap();
    until(|| {
        let mut ready = false;
        server.poll(&mut |conn, event| {
            assert_eq!(conn, id);
            assert_eq!(event, ServerEvent::Frame(Channel::Control, &[1, 3]));
            assert!(!ready);
            ready = true;
        });
        ready.then_some(())
    })
    .await;
    assert_eq!(server.admission_stats(), AdmissionStats::default());
}

/// QUIC knows nothing of the line yet when one of the first datagrams is lost, and takes a second
/// to send it again. The join still fits, with the limits a game gets unless it changes them.
#[tokio::test]
async fn a_lost_early_datagram_does_not_end_the_join_on_a_slow_line() {
    // The last one is too slow for a server that allows 2 s.
    let slower = (Duration::from_millis(200), 4);
    let lines = (1..=6).map(|lost| (SLOW, lost)).chain([slower]);
    let joins = lines.map(async |(delay, lost)| {
        let mut settings = config(CertificateConfig::dev());
        settings.handshake_timeout =
            ServerConfig::new(settings.bind, CertificateConfig::dev(), test_policy(&[]))
                .handshake_timeout;
        let mut server = QuicServer::bind(settings).unwrap();
        let line = SlowLine::new(server.local_addr(), delay, move |number| number == lost).await;
        let mut endpoint = ConnectConfig::new(line.address.to_string());
        endpoint.cert_hash = server.cert_hash();
        let mut client = connect_webtransport(&endpoint);
        let failed = until(|| {
            let mut closed = false;
            client.poll(&mut |event| closed |= matches!(event, Received::Closed(_)));
            (closed || client.is_open()).then_some(closed)
        })
        .await;
        let report = client.connect_report();
        assert!(!failed, "datagram {lost} was lost at {delay:?}: {report:?}");
        join(&mut server, &mut client).await;
        assert_eq!(server.admission_stats(), AdmissionStats::default());
    });
    futures_util::future::join_all(joins).await;
}

#[tokio::test]
async fn a_server_handshake_timeout_wins_over_failed_and_silent_addresses() {
    let mut settings = config(CertificateConfig::dev());
    settings.handshake_timeout = Duration::from_millis(500);
    let server = QuicServer::bind(settings).unwrap();
    let line = SlowLine::new(server.local_addr(), SLOW, |_| false).await;
    let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let invalid = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let addresses = vec![invalid, silent.local_addr().unwrap(), line.address];
    let mut endpoint = ConnectConfig::new(nat64::tests::localhost_at(addresses));
    endpoint.cert_hash = server.cert_hash();
    let mut client = connect_webtransport(&endpoint);
    let report = timeout(CONNECT_TIMEOUT, dial_report(&mut client))
        .await
        .expect("the server's timeout should end the dial while another address is silent");
    assert_eq!(
        report.failed[0],
        Some((
            TransportKind::WebTransport,
            crate::transport::DialFailure::TimedOut
        ))
    );
    assert_eq!(server.admission_stats().webtransport.handshake_timeouts, 1);
}

/// The server gives up while the QUIC handshake is unfinished (its answer was lost), and after it,
/// before the match request. The client hears of both and does not wait for its own limit.
#[tokio::test]
async fn a_client_learns_that_the_server_gave_up_on_its_handshake() {
    for lost in [Some(4), None] {
        let mut settings = config(CertificateConfig::dev());
        settings.handshake_timeout = Duration::from_millis(500);
        let server = QuicServer::bind(settings).unwrap();
        let line = SlowLine::new(server.local_addr(), SLOW, move |number| {
            Some(number) == lost
        })
        .await;
        let mut endpoint = ConnectConfig::new(line.address.to_string());
        endpoint.cert_hash = server.cert_hash();
        // wall-clock: the client's own limit is what must not end this
        let begun = Instant::now();
        let report = dial_report(&mut connect_webtransport(&endpoint)).await;
        let took = begun.elapsed();
        assert_eq!(
            report.failed[0],
            Some((
                TransportKind::WebTransport,
                crate::transport::DialFailure::TimedOut
            )),
            "lost {lost:?}"
        );
        assert!(took < CONNECT_TIMEOUT, "lost {lost:?}: took {took:?}");
        assert_eq!(server.admission_stats().webtransport.handshake_timeouts, 1);
    }
}

/// Clients that finish the QUIC handshake and never ask for a match lose their slots at the
/// deadline, and are told so. Their IP can join again.
#[tokio::test]
async fn the_handshake_deadline_returns_a_stalled_quic_slot_to_its_ip() {
    let pem = PemFixture::new("slow-quic-deadline");
    let tls = pem.replace();
    let mut settings = config(pem.config());
    settings.handshake_timeout = Duration::from_secs(1);
    let mut server = QuicServer::bind(settings).unwrap();
    let address = server.local_addr();
    let endpoint = quinn::Endpoint::client((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut stalled = Vec::new();
    for _ in 0..PENDING_PER_SOURCE {
        let connecting = endpoint.connect_with(quic_client(&tls), address, "127.0.0.1");
        stalled.push(connecting.unwrap().await.unwrap());
    }
    for connection in stalled {
        let closed = timeout(WAIT, connection.closed()).await.unwrap();
        assert!(
            matches!(&closed, quinn::ConnectionError::ApplicationClosed(close)
                if close.error_code == HANDSHAKE_TIMED_OUT),
            "{closed:?}"
        );
    }
    let stats = server.admission_stats().webtransport;
    assert_eq!(stats.handshake_timeouts, PENDING_PER_SOURCE as u64);
    let mut dial = ConnectConfig::new(address.to_string());
    dial.cert_hash = Some(pem.hash());
    let mut newcomer = connect_webtransport(&dial);
    open(&mut newcomer, TransportKind::WebTransport).await;
    join(&mut server, &mut newcomer).await;
}
