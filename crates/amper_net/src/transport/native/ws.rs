use super::{
    limits::Ingress,
    queue::{Input, IoLink, KeepaliveTimer, Output, Shared},
    *,
};
use crate::transport::admission::Control;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
    time,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Error as WsError, Message,
        protocol::{CloseFrame, WebSocketConfig, frame::coding::CloseCode},
    },
};

const CLOSE_GRACE: Duration = Duration::from_millis(350);
/// A server pings each WebSocket this often, as QUIC's keep-alive does, so a
/// live client always has something to answer.
pub(super) const PING_INTERVAL: Duration = Duration::from_secs(2);
/// A server closes a WebSocket it has heard nothing from for this long: the
/// same idle timeout as QUIC. A browser or native client answers each ping
/// with a pong, so only a connection that is gone stays silent.
pub(super) const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(WS_MAX_MESSAGE))
        .max_frame_size(Some(WS_MAX_MESSAGE))
        .read_buffer_size(16 * 1024)
        .write_buffer_size(0)
        .max_write_buffer_size(FRAME_QUEUE_BYTES)
}

pub(super) async fn run<S>(
    socket: WebSocketStream<S>,
    mut io: IoLink,
    policy: Option<ControlPolicy>,
    opened: Instant,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let shared = &*io.shared;
    let server = policy.is_some();
    let ingress = Ingress::new(
        shared,
        policy,
        opened,
        #[cfg(feature = "server")]
        io.admission.take(),
    );
    let (mut writer, mut reader) = socket.split();
    let (replies, reply_rx) = mpsc::channel(8);
    let close = tokio::select! {
        biased;
        error = ingress.watch() => error.close(),
        error = ingress.count_reports() => error.close(),
        error = receive(&mut reader, &io.input, &ingress, replies, server) => error.close(),
        result = send(&mut writer, &mut io.output, reply_rx, shared, server) => result,
        request = close_deadline(shared) => request,
    };
    let request = shared.requested();
    let close = if close == Close::CONNECTION_LOST {
        request.map_or(close, |request| request.close)
    } else {
        close
    };
    let reason = request.filter(|request| request.close == close);
    let mut socket = writer
        .reunite(reader)
        .unwrap_or_else(|_| unreachable!("the halves share one socket"));
    close_socket(
        &mut socket,
        close,
        reason.map_or("match connection closed", |request| request.reason.as_str()),
    )
    .await;
    io.finish(close);
}

pub(super) async fn close_socket<S>(socket: &mut WebSocketStream<S>, close: Close, reason: &str)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let frame = CloseFrame {
        code: CloseCode::from(encode_ws_close(close)),
        reason: reason.into(),
    };
    let _ = time::timeout(CLOSE_GRACE, async {
        if socket.send(Message::Close(Some(frame))).await.is_ok() {
            // Consume in-flight messages while waiting for the close reply, so
            // dropping the socket with unread TCP data cannot reset the close.
            while let Some(Ok(message)) = socket.next().await {
                if message.is_close() {
                    break;
                }
                tokio::task::consume_budget().await;
            }
        }
        // Reading a peer close queues the reply in Tungstenite.
        let _ = socket.flush().await;
    })
    .await;
}

async fn close_deadline(shared: &Shared) -> Close {
    let request = shared.closing().await;
    time::sleep(CLOSE_GRACE).await;
    request.close
}

async fn receive(
    mut reader: impl Stream<Item = Result<Message, WsError>> + Unpin,
    input: &Input,
    ingress: &Ingress<'_>,
    replies: mpsc::Sender<Option<Bytes>>,
    server: bool,
) -> WireError {
    loop {
        // The idle timer covers only the wait for the next message. Time spent
        // holding a control frame back for its budget is the server's doing.
        let message = if server {
            match time::timeout(IDLE_TIMEOUT, reader.next()).await {
                Ok(message) => message,
                Err(_) => return WireError::Disconnected(Close::CONNECTION_LOST),
            }
        } else {
            reader.next().await
        };
        let Some(message) = message else { break };
        let result = match message {
            Ok(Message::Binary(bytes)) => {
                handle_binary(&bytes, input, ingress, &replies, server).await
            }
            Ok(Message::Ping(_)) => {
                // Tungstenite queued the automatic pong when it read the ping.
                // The writer can flush it even when there is no game traffic.
                let _ = replies.try_send(None);
                Ok(())
            }
            Ok(Message::Pong(_)) => Ok(()),
            Ok(Message::Close(frame)) => {
                let close = frame.map_or(Close::from_code(0), |frame| {
                    decode_ws_close(frame.code.into())
                });
                return WireError::Disconnected(close);
            }
            Ok(_) | Err(WsError::Capacity(_) | WsError::Protocol(_) | WsError::Utf8(_)) => {
                Err(WireError::Protocol)
            }
            Err(_) => Err(WireError::Disconnected(Close::CONNECTION_LOST)),
        };
        if let Err(error) = result {
            return error;
        }
        tokio::task::consume_budget().await;
    }
    WireError::Disconnected(Close::CONNECTION_LOST)
}

async fn handle_binary(
    bytes: &[u8],
    input: &Input,
    ingress: &Ingress<'_>,
    replies: &mpsc::Sender<Option<Bytes>>,
    server: bool,
) -> Result<(), WireError> {
    match decode_ws(bytes)? {
        (None, payload) => {
            if ingress.datagram(payload)? {
                input.datagram(payload);
            }
            Ok(())
        }
        (Some(Channel::Control), payload) => match ingress.control(payload).await? {
            Control::Deliver if server => input.frame(Channel::Control, payload),
            // A client reads no further while its game leaves the queue full.
            Control::Deliver => input.control_when_room(payload).await,
            Control::Consumed | Control::Drop => Ok(()),
            Control::Wait(_) => unreachable!("control waits for its budget"),
            Control::Reply(body) if body.len() <= MAX_CONTROL => replies
                .try_send(Some(body))
                .map_err(|_| WireError::Disconnected(Close::from_code(3))),
            Control::Reply(_) => Err(WireError::Protocol),
        },
        (Some(Channel::Keyframe), _) if server => Err(WireError::Protocol),
        (Some(Channel::Keyframe), payload) => input.frame(Channel::Keyframe, payload),
    }
}

async fn send(
    writer: &mut (impl Sink<Message, Error = WsError> + Unpin),
    output: &mut Output,
    mut replies: mpsc::Receiver<Option<Bytes>>,
    shared: &Shared,
    server: bool,
) -> Close {
    let mut keepalive = KeepaliveTimer::new(shared);
    let mut ping = time::interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
    ping.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        let frame = tokio::select! {
            biased;
            request = shared.closing() => {
                if request.close.reason != CloseReason::SendQueueOverflow {
                    let (_, mut control, _) = output.lanes();
                    while let Some(frame) = control.pop() {
                        if writer.send(Message::Binary(encode_ws(frame.channel, &frame.body))).await.is_err() {
                            break;
                        }
                    }
                }
                return request.close;
            }
            reply = replies.recv() => {
                let result = match reply {
                    Some(Some(body)) => {
                        let result = writer.send(Message::Binary(encode_ws(Some(Channel::Control), &body))).await;
                        if result.is_ok() {
                            shared.count_control_reply(body.len());
                        }
                        result
                    }
                    Some(None) => writer.flush().await,
                    None => Ok(()),
                };
                if result.is_err() {
                    return Close::CONNECTION_LOST;
                }
                continue;
            }
            frame = output.next() => frame,
            _ = ping.tick() => {
                // A client that has stopped reading for want of receive room
                // answers no ping, so it says it is alive unasked.
                let beat = if server {
                    Some(Message::Ping(Bytes::new()))
                } else {
                    shared.rx_stalled().then(|| Message::Pong(Bytes::new()))
                };
                if let Some(beat) = beat
                    && writer.send(beat).await.is_err()
                {
                    return Close::CONNECTION_LOST;
                }
                continue;
            }
            body = keepalive.due(shared), if !server => {
                if writer.send(Message::Binary(encode_ws(None, &body))).await.is_err() {
                    return Close::CONNECTION_LOST;
                }
                continue;
            }
        };
        if writer
            .send(Message::Binary(encode_ws(frame.channel, &frame.body)))
            .await
            .is_err()
        {
            return Close::CONNECTION_LOST;
        }
    }
}
