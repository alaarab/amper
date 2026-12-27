use super::*;
use crate::tests::allocation::assert_no_heap;
use std::{net::Ipv4Addr, pin::pin};

/// A guard against a hung handoff between the two threads, not a bound the test checks. A
/// loaded host can keep either thread off the CPU for seconds.
const WAIT: Duration = Duration::from_secs(60);

#[cfg(feature = "client-native")]
fn file_peers() -> (quinn::Endpoint, web_transport_quinn::Client, FileRoutes) {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let certs = Arc::new(Certificates::new(CertificateConfig::dev(), addr.ip()).unwrap());
    let tls =
        web_transport_quinn::crypto::QuicServerConfig::try_from(certs.tls(true).unwrap()).unwrap();
    let config = web_transport_quinn::crypto::server_config(Arc::new(tls)).unwrap();
    let endpoint = quinn::Endpoint::server(config, addr).unwrap();
    let mut config = client::wt_config(Some(certs.hash().unwrap())).unwrap();
    // Only HTTP/3's control stream fits. The file stream must wait for credit.
    let mut transport = quic_config();
    transport.max_concurrent_uni_streams(1u32.into());
    config.transport_config(Arc::new(transport));
    let client = web_transport_quinn::Client::from(config);
    let routes = FileRoutes::new(|_| {
        Some(FileReply::Bytes {
            body: vec![1],
            content_type: "application/octet-stream",
        })
    });
    (endpoint, client, routes)
}

#[cfg(feature = "client-native")]
#[tokio::test]
async fn a_range_rejection_returns_the_permit_before_acknowledgement() {
    let (endpoint, client, routes) = file_peers();
    let url = format!("https://{}/file?offset=2", endpoint.local_addr().unwrap());
    let url = client::parse_url(&url, |request| request.url).unwrap();
    let accept = async {
        let conn = endpoint.accept().await.unwrap().await.unwrap();
        web_transport_quinn::Request::accept(conn).await.unwrap()
    };
    let mut dial = pin!(client.connect(url));
    let request = tokio::select! {
        result = time::timeout(WAIT, accept) => result.unwrap(),
        _ = &mut dial => panic!("dial ended before the request was accepted"),
    };
    let downloads = Semaphore::new(1);
    // Poll once, before this runtime can deliver the response to the client.
    let mut response = pin!(serve_session(request, &routes, &downloads));
    assert!(futures_util::poll!(&mut response).is_pending());
    assert_eq!(downloads.available_permits(), 1);
}

#[cfg(feature = "client-native")]
#[tokio::test]
async fn stalled_file_stream_setup_releases_the_download_permit() {
    let (endpoint, client, routes) = file_peers();
    let url = format!("https://{}/file", endpoint.local_addr().unwrap());
    let url = client::parse_url(&url, |request| request.url).unwrap();
    let downloads = Semaphore::new(1);
    let serve = async {
        let conn = endpoint.accept().await.unwrap().await.unwrap();
        let request = web_transport_quinn::Request::accept(conn).await.unwrap();
        serve_session(request, &routes, &downloads).await
    };
    let mut serve = pin!(serve);
    let _session = time::timeout(WAIT, async {
        tokio::select! {
            result = &mut serve => panic!("file setup ended early: {result:?}"),
            session = client.connect(url) => session.unwrap(),
        }
    })
    .await
    .unwrap();
    assert_eq!(downloads.available_permits(), 0);
    time::pause();
    time::advance(DOWNLOAD_STALL + Duration::from_millis(1)).await;
    let error = time::timeout(Duration::from_secs(1), serve)
        .await
        .expect("file setup held the permit past the stall deadline")
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::TimedOut
    );
    assert_eq!(downloads.available_permits(), 1);
}

#[test]
fn batched_server_admission_sends_and_retirement_do_not_touch_the_heap() {
    // Queue more wakes than Tokio's LocalSet reserves for remote tasks.
    const CONNECTIONS: u64 = 96;
    let capacity = CONNECTIONS as usize;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 1_000));
    let queues = Arc::new(LinkQueues::new(capacity));
    let (shutdown, mut stop) = watch::channel(false);
    let (reload, _reloads) = tokio::sync::mpsc::channel(1);
    let mut server = QuicServer {
        addr,
        certificates: Arc::new(Certificates::new(CertificateConfig::dev(), addr.ip()).unwrap()),
        queues: queues.clone(),
        links: Vec::with_capacity(capacity),
        retired: Vec::with_capacity(capacity),
        shutdown,
        reload,
        admission: Arc::default(),
    };
    let (ready, running) = mpsc::sync_channel(1);
    let (release, resume) = mpsc::sync_channel(1);
    let (done, completed) = mpsc::sync_channel(1);
    let (readmit, readmission) = tokio::sync::oneshot::channel();
    let io = thread::spawn(move || {
        let runtime = runtime().unwrap();
        LocalSet::new().block_on(&runtime, async {
            let (waiting, mut waiters) = tokio::sync::mpsc::channel(capacity);
            let mut tasks = JoinSet::new();
            // TLS handshakes may complete in any order.
            for id in (1..=CONNECTIONS).rev().map(ConnId) {
                let kind = TransportKind::WebSocket;
                let (link, mut io) = pair(kind, true);
                assert!(queues.publish(id, addr, link, &io, kind, MAX_DATAGRAM));
                let waiting = waiting.clone();
                tasks.spawn_local(async move {
                    {
                        let mut exchange = pin!(async {
                            tokio::join!(
                                async {
                                    for (channel, body) in [
                                        (Some(Channel::Control), b"outbound".as_slice()),
                                        (Some(Channel::Keyframe), b"keyframe"),
                                        (None, b"datagram"),
                                    ] {
                                        let packet = io.output.next().await;
                                        assert_eq!((packet.channel, packet.body.as_ref()), (channel, body));
                                    }
                                },
                                async { assert_eq!(io.shared.malformed_reports().await, 1) },
                                async {
                                    let request = io.shared.closing().await;
                                    assert_eq!(request.close, Close::from_code(4));
                                    assert_eq!(request.reason.as_str(), "replacement");
                                },
                            );
                        });
                        assert!(futures_util::poll!(&mut exchange).is_pending());
                        waiting.try_send(()).unwrap();
                        exchange.await;
                    }
                    io.input.frame(Channel::Control, b"inbound").unwrap();
                    io.finish(Close::from_code(4));
                });
            }
            tokio::select! {
                biased;
                _ = queues.service() => unreachable!(),
                _ = async {
                    for _ in 0..CONNECTIONS {
                        waiters.recv().await.unwrap();
                    }
                    ready.send(()).unwrap();
                    // Hold the IO thread while the game signals every waiter.
                    resume.recv_timeout(WAIT).unwrap();
                    while let Some(task) = tasks.join_next().await {
                        task.unwrap();
                    }
                    done.send(()).unwrap();
                    readmission.await.unwrap();
                    // The game thread can retire every link and ask for the readmission before
                    // this thread is scheduled again after `done.send`, so that `readmission` is
                    // ready in the same poll, before `service` has reclaimed a slot. Yield once:
                    // the biased select polls `service` first, and its `Notify` holds the permit
                    // from the last retirement, so it reclaims all of them before the publish.
                    tokio::task::yield_now().await;
                    let kind = TransportKind::WebTransport;
                    let (link, io) = pair(kind, true);
                    assert!(queues.publish(ConnId(CONNECTIONS + 1), addr, link, &io, kind, MAX_DATAGRAM));
                    io.finish(Close::from_code(0));
                    drop(io);
                    done.send(()).unwrap();
                    let _ = stop.wait_for(|closing| *closing).await;
                } => {}
            }
            queues.reclaim();
        });
    });
    running.recv_timeout(WAIT).unwrap();
    assert_no_heap(|| {
        let mut opened = (1..=CONNECTIONS).rev().map(ConnId);
        server.poll(&mut |id, event| {
            assert_eq!(Some(id), opened.next());
            assert_eq!(event, ServerEvent::Opened { peer: addr });
        });
        assert!(opened.next().is_none());
        for id in (1..=CONNECTIONS).map(ConnId) {
            server
                .send_frame(id, Channel::Control, b"outbound")
                .unwrap();
            server
                .send_frame(id, Channel::Keyframe, b"keyframe")
                .unwrap();
            assert!(server.keyframe_pending(id));
            server.send_datagram(id, b"datagram").unwrap();
            server.report_malformed_datagram(id);
            server.close(id, 4, "replacement");
        }
    });
    release.send(()).unwrap();
    completed.recv_timeout(WAIT).unwrap();

    assert_no_heap(|| {
        let mut closed = 0;
        let mut awaiting_close = false;
        server.poll(&mut |id, event| {
            assert_eq!(id, ConnId(closed + 1));
            if awaiting_close {
                assert_eq!(event, ServerEvent::Closed(Close::from_code(4)));
                closed += 1;
            } else {
                assert_eq!(event, ServerEvent::Frame(Channel::Control, b"inbound"));
            }
            awaiting_close = !awaiting_close;
        });
        assert_eq!(closed, CONNECTIONS);
        for id in (1..=CONNECTIONS).map(ConnId) {
            let stats = server.stats(id);
            assert_eq!(stats.kind, TransportKind::WebSocket);
            assert_eq!(stats.bytes_sent, 24);
            assert_eq!(stats.datagrams_sent, 1);
            assert_eq!(stats.bytes_received, 7);
        }
        server.poll(&mut |_, event| panic!("unexpected event after close: {event:?}"));
        for id in (1..=CONNECTIONS).map(ConnId) {
            assert_eq!(
                server.stats(id),
                TransportStats::new(TransportKind::WebTransport, 0)
            );
        }
    });
    readmit.send(()).unwrap();
    completed.recv_timeout(WAIT).unwrap();
    assert_no_heap(|| {
        let mut expected = [
            ServerEvent::Opened { peer: addr },
            ServerEvent::Closed(Close::from_code(0)),
        ]
        .into_iter();
        server.poll(&mut |id, event| {
            assert_eq!(id, ConnId(CONNECTIONS + 1));
            assert_eq!(Some(event), expected.next());
        });
        assert!(expected.next().is_none());
    });
    drop(server);
    io.join().unwrap();
}

/// What a bind of port 0 or of a fixed port did over a UDP side that refuses its first
/// `refused` ports with `kind`: the result, the ports the UDP side was asked for, and the
/// refused listeners still held when it returned.
struct PortBind {
    result: io::Result<(u16, u16)>,
    asked: Vec<u16>,
    held: usize,
}

fn bind_port_refusing(port: u16, refused: usize, kind: io::ErrorKind) -> PortBind {
    use std::{cell::Cell, future::Future, rc::Rc, task};

    /// A listener that counts itself as open until dropped.
    struct Listener(u16, Rc<Cell<usize>>);
    impl Drop for Listener {
        fn drop(&mut self) {
            self.1.set(self.1.get() - 1);
        }
    }

    let open = Rc::new(Cell::new(0));
    let held = Cell::new(0);
    let mut next = 40_000;
    let mut asked = Vec::new();
    let bind = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let tcp = async |bind: SocketAddr| {
        // The system hands out a new port each time port 0 is asked for.
        next += 1;
        let port = if bind.port() == 0 { next } else { bind.port() };
        open.set(open.get() + 1);
        Ok((
            Listener(port, open.clone()),
            SocketAddr::new(bind.ip(), port),
        ))
    };
    let udp = |addr: SocketAddr| {
        asked.push(addr.port());
        if asked.len() > refused {
            // The listeners refused before this one are all still open.
            held.set(open.get() - 1);
            Ok(addr.port())
        } else {
            Err(io::Error::from(kind))
        }
    };
    // Neither side waits, so one poll finishes the bind.
    let mut cx = task::Context::from_waker(task::Waker::noop());
    let task::Poll::Ready(result) = pin!(bind_port(bind, tcp, udp)).poll(&mut cx) else {
        panic!("a bind over ready sockets waited");
    };
    PortBind {
        result: result.map(|(listener, udp)| (listener.0, udp)),
        held: held.get(),
        asked,
    }
}

#[test]
fn a_port_0_bind_moves_to_another_port_when_udp_holds_the_one_tcp_got() {
    for refused in [0, 1, 15] {
        let bound = bind_port_refusing(0, refused, io::ErrorKind::AddrInUse);
        let (tcp, udp) = bound.result.unwrap();
        assert_eq!(tcp, udp, "after {refused} refusals");
        assert_eq!(bound.asked.len(), refused + 1);
        assert!(!bound.asked[..refused].contains(&tcp));
        // The refused listeners stay open, so the system cannot offer their ports again.
        assert_eq!(bound.held, refused);
    }
}

#[test]
fn a_port_0_bind_gives_up_after_16_ports_udp_holds() {
    let bound = bind_port_refusing(0, 16, io::ErrorKind::AddrInUse);
    assert_eq!(bound.result.unwrap_err().kind(), io::ErrorKind::AddrInUse);
    assert_eq!(bound.asked.len(), 16);
}

#[test]
fn a_fixed_port_bind_fails_the_first_time_udp_holds_the_port() {
    let bound = bind_port_refusing(4433, 1, io::ErrorKind::AddrInUse);
    assert_eq!(bound.result.unwrap_err().kind(), io::ErrorKind::AddrInUse);
    assert_eq!(bound.asked, [4433]);
}

#[test]
fn a_port_0_bind_returns_any_other_udp_error_at_once() {
    let bound = bind_port_refusing(0, 1, io::ErrorKind::PermissionDenied);
    assert_eq!(
        bound.result.unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(bound.asked.len(), 1);
}
