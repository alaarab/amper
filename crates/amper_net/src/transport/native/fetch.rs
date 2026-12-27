//! Reads a file from a game server by the roads its match takes, trusting the same certificate
//! pin: a WebTransport session on the UDP port, or a plain HTTPS GET on the TCP port. The
//! updater uses it to read a release from the server it plays on.

use super::{
    OFFSET_QUERY, TransportKind,
    client::{
        certificate_refused, dev_pin_tls, dial_tcp, parse_url, preferred, remember, wt_client,
        wt_connect, wt_failure,
    },
    fallback, header, nat64,
};
use crate::{
    status::{STATUS_LIMIT, STATUS_PATH, ServerStatus},
    transport::DialFailure,
};
use futures_util::stream::{FuturesUnordered, StreamExt};
use rustls::{CertificateError, pki_types::ServerName};
use std::{
    fmt, io,
    pin::Pin,
    sync::{Arc, mpsc},
    thread,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{Duration, Instant, timeout},
};
use tokio_rustls::TlsConnector;
use web_transport_quinn::{ClientError, ConnectError, Session};

const CONNECT: Duration = Duration::from_secs(5);
/// The longest a response may go without a byte arriving.
const STALL: Duration = Duration::from_secs(20);
const MAX_HEAD: usize = 16 * 1024;
/// How often and how many times [fetch] asks a server that answers 503 again.
const BUSY_WAIT: Duration = Duration::from_secs(2);
const BUSY_TRIES: u32 = 300;
/// How long a finished download waits for the server to close its session.
const CLOSE_GRACE: Duration = Duration::from_millis(350);

/// Why [https_get] failed.
#[derive(Debug)]
pub enum FetchError {
    /// The server's certificate is not the pinned one, or it has expired.
    Pin,
    /// The server answered with this status instead of 200.
    Status(u16),
    Io(io::Error),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pin => f.write_str("the server's certificate does not match its pin"),
            Self::Status(404) => f.write_str("the server offers no such file"),
            Self::Status(code) => write!(f, "the server answered HTTP {code}"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FetchError {}

impl From<io::Error> for FetchError {
    fn from(error: io::Error) -> Self {
        let pin = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<rustls::Error>())
            .is_some_and(|tls| {
                matches!(
                    tls,
                    rustls::Error::InvalidCertificate(
                        CertificateError::UnknownIssuer
                            | CertificateError::Expired
                            | CertificateError::NotValidYet
                    )
                )
            });
        if pin { Self::Pin } else { Self::Io(error) }
    }
}

/// `GET path` from `authority` (`host:port`) by whichever road a match there takes: UDP
/// first ([webtransport_get]), then TCP ([https_get]) when the first gave no answer. The road
/// that worked is tried first for the next few minutes, as it is for a match connection. A
/// status or a certificate mismatch is the server's answer and is final, and so is a failure
/// after part of the body reached `sink`. A fallback host ([super::set_fallback_host]) is asked
/// when neither road to `authority` answered. The one status that is not final is 503, a server
/// already sending as many files as it allows: that is asked again every two seconds, for up
/// to ten minutes.
pub fn fetch(
    authority: &str,
    pin: [u8; 32],
    path: &str,
    limit: u64,
    sink: &mut dyn io::Write,
) -> Result<u64, FetchError> {
    fetch_from(authority, pin, path, 0, limit, sink)
}

/// [fetch] from byte `offset` on: `sink` receives only what follows, and the result counts only
/// that. `limit` still bounds the whole file. A server too old to start partway sends the file
/// from its beginning, and the bytes before `offset` are dropped here. Only for a file whose
/// contents cannot have changed since the first part, such as one named by its hash. An offset
/// past the end is `Status(416)`.
pub fn fetch_from(
    authority: &str,
    pin: [u8; 32],
    path: &str,
    offset: u64,
    limit: u64,
    sink: &mut dyn io::Write,
) -> Result<u64, FetchError> {
    let first = preferred(authority);
    let second = match first {
        TransportKind::WebTransport => TransportKind::WebSocket,
        _ => TransportKind::WebTransport,
    };
    let mut sink = Counted { sink, written: 0 };
    let mut unanswered = None;
    let mut busy = 0;
    let mut roads: Vec<_> = fallback::authorities(authority)
        .into_iter()
        .flat_map(|host| [(host.clone(), first), (host, second)])
        .collect();
    while let Some((host, kind)) = roads.first() {
        let kind = *kind;
        let result = match kind {
            TransportKind::WebTransport => {
                webtransport_get_from(host, pin, path, offset, limit, &mut sink)
            }
            _ => https_get_from(host, pin, path, offset, limit, &mut sink),
        };
        match result {
            Ok(length) => {
                fallback::answered(authority, host);
                remember(authority, kind);
                return Ok(length);
            }
            Err(FetchError::Status(503)) if sink.written == 0 && busy < BUSY_TRIES => {
                busy += 1;
                std::thread::sleep(BUSY_WAIT);
            }
            Err(FetchError::Io(error)) if sink.written == 0 => {
                unanswered = Some(error);
                roads.remove(0);
            }
            Err(error) => return Err(error),
        }
    }
    Err(FetchError::Io(unanswered.expect("every road was tried")))
}

/// Fetches and decodes `/status` using the pinned file transport.
pub fn fetch_status(authority: &str, pin: [u8; 32]) -> Result<ServerStatus, FetchError> {
    let mut body = Vec::new();
    fetch(authority, pin, STATUS_PATH, STATUS_LIMIT as u64, &mut body)?;
    serde_json::from_slice(&body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error).into())
}

/// Runs `request` to its end while the calling thread waits and writes the body to `sink`. The
/// request has a thread of its own, because the caller's can already be running a runtime, and
/// that would not start another.
fn wait(
    sink: &mut dyn io::Write,
    request: impl AsyncFnOnce(&mut dyn io::Write) -> Result<u64, FetchError> + Send,
) -> Result<u64, FetchError> {
    let (parts, body) = mpsc::sync_channel(0);
    let (replies, written) = mpsc::channel();
    // The scope owns both ends here: a `sink` that panics drops them, and the request ends.
    thread::scope(move |scope| {
        let worker = thread::Builder::new()
            .name("amper-net-fetch".into())
            .spawn_scoped(scope, move || {
                super::runtime()?.block_on(request(&mut Relay { parts, written }))
            })?;
        for part in body {
            let part: Vec<u8> = part;
            if replies.send(sink.write_all(&part)).is_err() {
                break;
            }
        }
        worker
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the request's thread panicked").into()))
    })
}

/// Hands each part of a body to the thread in [wait] and waits until it is written.
struct Relay {
    parts: mpsc::SyncSender<Vec<u8>>,
    written: mpsc::Receiver<io::Result<()>>,
}

impl io::Write for Relay {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let gone = || io::Error::from(io::ErrorKind::BrokenPipe);
        self.parts.send(buf.to_vec()).map_err(|_| gone())?;
        self.written.recv().map_err(|_| gone())??;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Drops the first `skip` bytes: the part of a whole answer the caller already has.
struct Rest<'a> {
    sink: &'a mut dyn io::Write,
    skip: u64,
}

impl io::Write for Rest<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.skip > 0 {
            let count = buf
                .len()
                .min(usize::try_from(self.skip).unwrap_or(usize::MAX));
            self.skip -= count as u64;
            return Ok(count);
        }
        self.sink.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}

struct Counted<'a> {
    sink: &'a mut dyn io::Write,
    written: u64,
}

impl io::Write for Counted<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let count = self.sink.write(buf)?;
        self.written += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}

/// A game run by `amper agent` reaches this PC's own servers only.
fn check_agent(authority: &str) -> Result<(), FetchError> {
    if amper_debug::agent::may_connect(authority) {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "an agent's game may only reach this PC",
    )
    .into())
}

/// `GET path` from `authority` (`host:port`) on the match's UDP port: a WebTransport session
/// to `path`, trusting only the certificate whose SHA-256 is `pin`. The server answers with the
/// body's length and the body on one stream, or refuses the session with a status. Blocks the
/// calling thread and writes the body to `sink`; the limits are [https_get]'s.
pub fn webtransport_get(
    authority: &str,
    pin: [u8; 32],
    path: &str,
    limit: u64,
    sink: &mut dyn io::Write,
) -> Result<u64, FetchError> {
    webtransport_get_from(authority, pin, path, 0, limit, sink)
}

fn webtransport_get_from(
    authority: &str,
    pin: [u8; 32],
    path: &str,
    offset: u64,
    limit: u64,
    sink: &mut dyn io::Write,
) -> Result<u64, FetchError> {
    if offset == 0 {
        return session_get(authority, pin, path, limit, sink);
    }
    let partway = format!("{path}?{OFFSET_QUERY}{offset}");
    match session_get(authority, pin, &partway, limit.saturating_sub(offset), sink) {
        // A server too old for the offset knows no path with a query. A file that is gone
        // answers the same again.
        Err(FetchError::Status(404)) => {
            let mut rest = Rest { sink, skip: offset };
            let length = session_get(authority, pin, path, limit, &mut rest)?;
            length.checked_sub(offset).ok_or(FetchError::Status(416))
        }
        result => result,
    }
}

fn session_get(
    authority: &str,
    pin: [u8; 32],
    path: &str,
    limit: u64,
    sink: &mut dyn io::Write,
) -> Result<u64, FetchError> {
    check_path(path)?;
    check_agent(authority)?;
    wait(sink, async |sink| {
        let client = wt_client(Some(pin)).map_err(|error| io::Error::other(error.to_string()))?;
        let url = parse_url(&format!("https://{authority}{path}"), |request| request.url)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad server address"))?;
        let until = Instant::now() + CONNECT;
        let (_client, session) = timeout(CONNECT, wt_connect(client, Some(pin), url, until))
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
            .map_err(session_refused)?;
        read_session(&session, limit, sink).await
    })
}

/// Reads the one file of `session` and closes it.
pub(super) async fn read_session(
    session: &Session,
    limit: u64,
    sink: &mut dyn io::Write,
) -> Result<u64, FetchError> {
    let mut open = Streams::default();
    let result = read_stream(session, &mut open, limit, sink).await;
    if result.is_ok() {
        // The last bytes are acknowledged while this waits; the server then closes.
        let _ = timeout(CLOSE_GRACE, session.closed()).await;
    }
    session.close(u32::from(result.is_err()), b"");
    result
}

/// The server's stream. [Session::accept_uni] reports a close before a stream that came first, so
/// it loses a short file whose session is already closed. The connection still has the stream.
/// `open` keeps what must stay open beside the file.
async fn accept_stream(session: &Session, open: &mut Streams) -> io::Result<quinn::RecvStream> {
    let connection: &quinn::Connection = session;
    let mut closed = None;
    loop {
        tokio::select! {
            stream = connection.accept_uni(), if closed.is_none() => match stream {
                Ok(stream) => open.heads.push(Box::pin(head(stream))),
                Err(error) => closed = Some(error),
            },
            Some(head) = open.heads.next() => match head {
                Ok((WEBTRANSPORT, stream)) => return Ok(stream),
                Ok((QPACK_ENCODER | QPACK_DECODER, stream)) => open.critical.push(stream),
                // Another type, another session, or a stream without a whole header.
                _ => {}
            },
            else => return Err(io::Error::other(closed.expect("the connection still opens streams"))),
        }
    }
}

/// The type of a WebTransport stream. The session's number follows it.
const WEBTRANSPORT: u64 = 0x54;
const QPACK_ENCODER: u64 = 2;
const QPACK_DECODER: u64 = 3;

type Head = io::Result<(u64, quinn::RecvStream)>;

/// The server's other streams on a connection, 16 at most ([super::quic_config]). Dropping one stops it, and
/// HTTP/3 ends a connection whose QPACK streams stop.
#[derive(Default)]
struct Streams {
    /// Those whose first bytes have not come yet.
    heads: FuturesUnordered<Pin<Box<dyn Future<Output = Head> + Send>>>,
    critical: Vec<quinn::RecvStream>,
}

/// Reads the type of a stream, and of a WebTransport stream the session's number.
async fn head(mut stream: quinn::RecvStream) -> Head {
    let kind = varint(&mut stream).await?;
    // The number is that of the stream which opened the session: the connection's first.
    if kind == WEBTRANSPORT && varint(&mut stream).await? != 0 {
        return Err(bad("a stream of another session"));
    }
    Ok((kind, stream))
}

/// QUIC's integer, whose first two bits give its length.
async fn varint(stream: &mut quinn::RecvStream) -> io::Result<u64> {
    let mut bytes = [0; 8];
    let read = stream.read_exact(&mut bytes[..1]).await;
    read.map_err(io::Error::other)?;
    let length = 1 << (bytes[0] >> 6);
    bytes[0] &= 0x3f;
    let read = stream.read_exact(&mut bytes[1..length]).await;
    read.map_err(io::Error::other)?;
    Ok(bytes[..length]
        .iter()
        .fold(0, |value, &byte| value << 8 | u64::from(byte)))
}

async fn read_stream(
    session: &Session,
    open: &mut Streams,
    limit: u64,
    sink: &mut dyn io::Write,
) -> Result<u64, FetchError> {
    let mut stream = stalled(accept_stream(session, open)).await?;
    let mut length = [0; 8];
    stalled(async {
        stream
            .read_exact(&mut length)
            .await
            .map_err(io::Error::other)
    })
    .await?;
    let length = u64::from_be_bytes(length);
    if length > limit {
        return Err(bad("response larger than allowed").into());
    }
    let mut chunk = vec![0; 64 * 1024];
    let mut left = length;
    while left > 0 {
        let want = chunk.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let read = stalled(async {
            stream
                .read(&mut chunk[..want])
                .await
                .map_err(io::Error::other)
        });
        let Some(count) = read.await? else {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        };
        sink.write_all(&chunk[..count])?;
        left -= count as u64;
    }
    Ok(length)
}

/// Why a WebTransport session did not open: the server's status, its certificate, or no answer.
fn session_refused(error: ClientError) -> FetchError {
    if let ClientError::HttpError(ConnectError::ErrorStatus(response)) = &error {
        return FetchError::Status(response.status.as_u16());
    }
    match wt_failure(&error, true) {
        DialFailure::CertificateHashMismatch | DialFailure::CertificateValidity => FetchError::Pin,
        DialFailure::TimedOut => FetchError::Io(io::ErrorKind::TimedOut.into()),
        _ => FetchError::Io(io::Error::other(error.to_string())),
    }
}

fn check_path(path: &str) -> io::Result<()> {
    if !path.starts_with('/')
        || path
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bad request path",
        ));
    }
    Ok(())
}

/// `GET path` from `authority` (`host:port`) over TLS 1.3, trusting only the certificate whose
/// SHA-256 is `pin`, and writes the body to `sink`. Blocks the calling thread. The response
/// must carry a `Content-Length` of at most `limit`; returns that length once every byte has
/// arrived. A connection takes at most 5 s and the response may stall at most 20 s at a time.
pub fn https_get(
    authority: &str,
    pin: [u8; 32],
    path: &str,
    limit: u64,
    sink: &mut dyn io::Write,
) -> Result<u64, FetchError> {
    https_get_from(authority, pin, path, 0, limit, sink)
}

fn https_get_from(
    authority: &str,
    pin: [u8; 32],
    path: &str,
    offset: u64,
    limit: u64,
    sink: &mut dyn io::Write,
) -> Result<u64, FetchError> {
    check_path(path)?;
    check_agent(authority)?;
    wait(sink, async |sink| {
        get(authority, pin, path, offset, limit, sink).await
    })
}

async fn get(
    authority: &str,
    pin: [u8; 32],
    path: &str,
    offset: u64,
    limit: u64,
    sink: &mut dyn io::Write,
) -> Result<u64, FetchError> {
    super::install_ring_provider();
    let tls = dev_pin_tls(pin, false).map_err(io::Error::other)?;
    let bad_address = || io::Error::new(io::ErrorKind::InvalidInput, "bad server address");
    let (host, port) = authority.rsplit_once(':').ok_or_else(bad_address)?;
    let port = port.parse().map_err(|_| bad_address())?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let name = ServerName::try_from(host.to_owned()).map_err(|_| bad_address())?;
    let until = Instant::now() + CONNECT;
    let connect = async {
        let addresses = nat64::lookup(host, port).await?;
        let connector = TlsConnector::from(Arc::new(tls));
        let open = move |tcp| connector.connect(name.clone(), tcp);
        let same = std::convert::identity;
        dial_tcp(&addresses, until, open, same, certificate_refused).await
    };
    let mut stream = timeout(CONNECT, connect)
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let range = if offset > 0 {
        format!("Range: bytes={offset}-\r\n")
    } else {
        String::new()
    };
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\n{range}Connection: close\r\nUser-Agent: amper\r\n\r\n"
    );
    stalled(stream.write_all(request.as_bytes())).await?;

    let mut head = Vec::with_capacity(1024);
    let mut chunk = vec![0; 64 * 1024];
    let end = loop {
        let count = stalled(stream.read(&mut chunk)).await?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        head.extend_from_slice(&chunk[..count]);
        if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
        if head.len() > MAX_HEAD {
            return Err(bad("response head too large").into());
        }
    };
    let (status, length) = parse_head(&head[..end])?;
    let from = match status {
        // The whole file: from a server that knows no ranges, when one was asked for.
        200 => 0,
        206 if offset > 0 && range_start(&head[..end]) == Some(offset) => offset,
        206 => return Err(bad("response starts at another byte than asked").into()),
        status => return Err(FetchError::Status(status)),
    };
    let length = length.ok_or_else(|| bad("response without Content-Length"))?;
    if length > limit.saturating_sub(from) {
        return Err(bad("response larger than allowed").into());
    }
    let skip = offset - from;
    let rest = length.checked_sub(skip).ok_or(FetchError::Status(416))?;
    let sink: &mut dyn io::Write = &mut Rest { sink, skip };
    let mut left = length;
    let early = &head[end..];
    let take = early.len().min(usize::try_from(left).unwrap_or(usize::MAX));
    sink.write_all(&early[..take])?;
    left -= take as u64;
    while left > 0 {
        let want = chunk.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let count = stalled(stream.read(&mut chunk[..want])).await?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        sink.write_all(&chunk[..count])?;
        left -= count as u64;
    }
    Ok(rest)
}

async fn stalled<T>(io: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    timeout(STALL, io)
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

/// The status and `Content-Length` of an HTTP/1.x response head.
fn parse_head(head: &[u8]) -> io::Result<(u16, Option<u64>)> {
    let text = std::str::from_utf8(head).map_err(|_| bad("response head is not text"))?;
    let status = text
        .split("\r\n")
        .next()
        .and_then(|line| line.strip_prefix("HTTP/1."))
        .and_then(|rest| rest.get(2..5))
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| bad("bad response status line"))?;
    let length = header(text, "content-length")
        .map(|value| value.parse().map_err(|_| bad("bad Content-Length")))
        .transpose()?;
    Ok((status, length))
}

/// The first byte the `Content-Range` of a response head names.
fn range_start(head: &[u8]) -> Option<u64> {
    let range = header(std::str::from_utf8(head).ok()?, "content-range")?;
    let (start, _) = range.strip_prefix("bytes ")?.split_once('-')?;
    start.parse().ok()
}

fn bad(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::parse_head;

    #[test]
    fn response_heads_parse_status_and_length() {
        let head = b"HTTP/1.1 200 OK\r\ncontent-length: 12\r\nX: y\r\n\r\n";
        assert_eq!(parse_head(head).unwrap(), (200, Some(12)));
        assert_eq!(
            parse_head(b"HTTP/1.0 404 Not Found\r\n\r\n").unwrap(),
            (404, None)
        );
        assert!(parse_head(b"HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n").is_err());
        assert!(parse_head(b"SSH-2.0\r\n\r\n").is_err());
    }
}
