use super::{
    limits::Ingress,
    queue::{Datagram, Input, IoLink, KeepaliveTimer, OutgoingLane, Shared},
    *,
};
use crate::transport::admission::Control;
use std::future::pending;
use tokio::{sync::mpsc, task::JoinSet, time};
use web_transport_quinn::{RecvStream, SendStream, Session};

const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const CLOSE_GRACE: Duration = Duration::from_millis(350);
/// How long a client waits for the server's close after a stream fails. A
/// loaded server can take seconds to send it, through the capsule or its QUIC
/// fallback.
const CLIENT_CLOSE_WAIT: Duration = Duration::from_secs(10);

pub(super) async fn run(
    session: Session,
    streams: (SendStream, RecvStream),
    mut io: IoLink,
    policy: Option<ControlPolicy>,
    opened: Instant,
) {
    let server = policy.is_some();
    let shared = &*io.shared;
    let ingress = Ingress::new(
        shared,
        policy,
        opened,
        #[cfg(feature = "server")]
        io.admission.take(),
    );
    shared.set_rtt(Some(session.rtt()));
    let (datagrams, control, keyframes) = io.output.lanes();
    let (reply_tx, reply_rx) = mpsc::channel(8);
    let (mut send, mut recv) = streams;
    let close = tokio::select! {
        biased;
        result = send_control(&mut send, control, reply_rx, shared) => result,
        error = ingress.watch() => error.close(),
        error = ingress.count_reports() => error.close(),
        error = receive_control(&mut recv, &io.input, &ingress, reply_tx, server) => error.close(),
        error = session.closed() => session_close(error),
        error = receive_datagrams(&session, &io.input, &ingress) => error.close(),
        error = receive_streams(&session, &io.input, server) => error.close(),
        error = send_datagrams(&session, datagrams, shared) => error.close(),
        error = keep_alive(&session, shared), if !server => error.close(),
        error = send_keyframes(&session, keyframes), if server => error.close(),
        _ = update_stats(&session, shared) => unreachable!(),
        request = close_deadline(shared) => request,
    };
    let close = if close == Close::CONNECTION_LOST {
        // A stream failure can precede the CONNECT capsule or QUIC close.
        // Let QUIC determine when the peer is gone.
        if server {
            shared.requested().map_or_else(
                || session.close_reason().map_or(close, session_close),
                |request| request.close,
            )
        } else {
            tokio::select! {
                biased;
                error = session.closed() => session_close(error),
                request = shared.closing() => request.close,
                // Bounded, so a server that never closes cannot hold the client.
                _ = time::sleep(CLIENT_CLOSE_WAIT) => close,
            }
        }
    } else {
        close
    };
    let reason = shared.requested().filter(|request| request.close == close);
    io.finish(close);
    // Retain both halves through teardown. Dropping them can stop the peer's
    // write or end its read in the middle of a frame.
    close_session(
        &session,
        close,
        reason.map_or("match connection closed", |request| request.reason.as_str()),
    )
    .await;
    drop((send, recv));
}

pub(super) async fn close_session(session: &Session, close: Close, reason: &str) {
    session.close(u32::from(close.code), reason.as_bytes());
    // Session::close queues the CONNECT capsule on a separate task. Wait for
    // peer closure or the library's QUIC fallback while the driver is alive.
    if time::timeout(CLOSE_GRACE, session.closed()).await.is_err() {
        let code = web_transport_quinn::proto::error_to_http3(u32::from(close.code));
        let connection: &quinn::Connection = session;
        connection.close(
            quinn::VarInt::from_u64(code).expect("WebTransport code fits in QUIC"),
            reason.as_bytes(),
        );
    }
}

async fn close_deadline(shared: &Shared) -> Close {
    let request = shared.closing().await;
    time::sleep(WRITE_TIMEOUT).await;
    request.close
}

async fn update_stats(session: &Session, shared: &Shared) {
    let mut interval = time::interval(Duration::from_millis(100));
    loop {
        interval.tick().await;
        shared.set_rtt(Some(session.rtt()));
        shared.set_max_datagram(datagram_limit(session));
    }
}

async fn receive_datagrams(session: &Session, input: &Input, ingress: &Ingress<'_>) -> WireError {
    loop {
        match session.read_datagram().await {
            Ok(body) => match ingress.datagram(&body) {
                Ok(true) => input.datagram(&body),
                Ok(false) => {}
                Err(error) => return error,
            },
            Err(error) => return stream_error(error),
        }
        tokio::task::consume_budget().await;
    }
}

async fn send_datagrams(
    session: &Session,
    mut lane: OutgoingLane<'_, Datagram>,
    shared: &Shared,
) -> WireError {
    loop {
        let packet = lane.next().await;
        if session.datagram_send_buffer_space() < packet.body.len()
            || packet.body.len() > datagram_limit(session)
        {
            shared.drop_outbound();
        } else if let Err(error) = session.send_datagram(packet.body.clone()) {
            if let Some(error) = session.close_reason() {
                return stream_error(error);
            }
            match error {
                web_transport_quinn::SessionError::SendDatagramError(
                    quinn::SendDatagramError::TooLarge,
                ) => shared.drop_outbound(),
                _ => return stream_error(error),
            }
        }
        tokio::task::consume_budget().await;
    }
}

/// Sends the game's keepalive while the game thread sends no datagrams.
async fn keep_alive(session: &Session, shared: &Shared) -> WireError {
    let mut timer = KeepaliveTimer::new(shared);
    loop {
        let body = timer.due(shared).await;
        if session.datagram_send_buffer_space() < body.len() || body.len() > datagram_limit(session)
        {
            continue;
        }
        if session.send_datagram(body).is_err()
            && let Some(error) = session.close_reason()
        {
            return stream_error(error);
        }
    }
}

async fn receive_control(
    recv: &mut RecvStream,
    input: &Input,
    ingress: &Ingress<'_>,
    replies: mpsc::Sender<Bytes>,
    server: bool,
) -> WireError {
    loop {
        let frame = match read_frame(recv, Channel::Control).await {
            Ok(Some(frame)) => frame,
            Ok(None) => return pending().await,
            Err(error) => return error,
        };
        let handled = match ingress.control(&frame).await {
            Ok(Control::Deliver) if server => input.frame(Channel::Control, &frame),
            // A client reads no further while its game leaves the queue full.
            Ok(Control::Deliver) => input.control_when_room(&frame).await,
            Ok(Control::Consumed | Control::Drop) => Ok(()),
            Ok(Control::Wait(_)) => unreachable!("control waits for its budget"),
            Ok(Control::Reply(reply)) if reply.len() <= MAX_CONTROL => replies
                .try_send(reply)
                .map_err(|_| WireError::Disconnected(Close::from_code(3))),
            Ok(Control::Reply(_)) => Err(WireError::Protocol),
            Err(error) => Err(error),
        };
        if let Err(error) = handled {
            return error;
        }
        tokio::task::consume_budget().await;
    }
}

async fn send_control(
    send: &mut SendStream,
    mut lane: OutgoingLane<'_, u8>,
    mut replies: mpsc::Receiver<Bytes>,
    shared: &Shared,
) -> Close {
    loop {
        let frame = tokio::select! {
            biased;
            request = shared.closing() => {
                if request.close.reason != CloseReason::SendQueueOverflow {
                    while let Some(frame) = lane.pop() {
                        if write_frame(send, &frame.body).await.is_err() {
                            break;
                        }
                    }
                    let _ = send.finish();
                    let _ = time::timeout(CLOSE_GRACE, send.stopped()).await;
                }
                return request.close;
            }
            reply = replies.recv() => {
                if let Some(reply) = reply {
                    if let Err(error) = write_frame(send, &reply).await {
                        return error.close();
                    }
                    shared.count_control_reply(reply.len());
                }
                continue;
            }
            frame = lane.next() => frame,
        };
        if let Err(error) = write_frame(send, &frame.body).await {
            return error.close();
        }
    }
}

async fn send_keyframes(session: &Session, mut lane: OutgoingLane<'_, u8>) -> WireError {
    loop {
        let frame = lane.next().await;
        let sent = time::timeout(WRITE_TIMEOUT, async {
            let mut stream = session.open_uni().await.map_err(stream_error)?;
            write_frame(&mut stream, &frame.body).await?;
            stream
                .finish()
                .map_err(|_| WireError::Disconnected(Close::CONNECTION_LOST))
        })
        .await;
        match sent {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return error,
            Err(_) => return WireError::Disconnected(Close::from_code(3)),
        }
    }
}

async fn receive_streams(session: &Session, input: &Input, server: bool) -> WireError {
    let mut keyframes = JoinSet::new();
    loop {
        tokio::select! {
            stream = session.accept_bi() => {
                return match stream {
                    Ok(_) => WireError::Protocol,
                    Err(error) => stream_error(error),
                };
            }
            stream = session.accept_uni(), if keyframes.len() < KEYFRAME_STREAMS => {
                match stream {
                    Ok(mut stream) if !server => {
                        keyframes.spawn(async move { read_keyframe(&mut stream).await });
                    }
                    Ok(_) => return WireError::Protocol,
                    Err(error) => return stream_error(error),
                }
            }
            result = keyframes.join_next(), if !keyframes.is_empty() => {
                match result {
                    Some(Ok(Ok(frame))) => {
                        if let Err(error) = input.frame(Channel::Keyframe, &frame) {
                            return error;
                        }
                    }
                    Some(Ok(Err(error))) => return error,
                    _ => return WireError::Disconnected(Close::CONNECTION_LOST),
                }
            }
        }
    }
}
