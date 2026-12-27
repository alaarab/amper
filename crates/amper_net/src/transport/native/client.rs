use super::{
    fallback, nat64,
    queue::{GameLink, IoLink, pair},
    *,
};
use rustls::{
    CertificateError, DigitallySignedStruct, SignatureScheme,
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        verify_server_name,
    },
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::ParsedCertificate,
};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    str::FromStr,
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
};
use tokio::{
    net::TcpStream,
    time::{self, error::Elapsed, timeout},
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{Error as WsError, client::IntoClientRequest},
};
use web_transport_quinn::{
    Client, ClientError, RecvStream, SendStream, Session, proto::ConnectRequest,
};

type WebSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Choices = BTreeMap<String, (TransportKind, Instant)>;
static CHOICES: LazyLock<Mutex<Choices>> = LazyLock::new(Mutex::default);

/// A native match client. Use the convenience functions to select a protocol.
/// Its IO thread starts immediately and publishes readiness through `is_open`.
pub struct NativeClient(GameLink, Arc<OnceLock<ConnectReport>>);

pub fn connect(config: &ConnectConfig) -> Box<dyn Transport> {
    Box::new(start(config, None))
}

pub fn connect_webtransport(config: &ConnectConfig) -> NativeClient {
    start(config, Some(TransportKind::WebTransport))
}

pub fn connect_websocket(config: &ConnectConfig) -> NativeClient {
    start(config, Some(TransportKind::WebSocket))
}

fn start(config: &ConnectConfig, forced: Option<TransportKind>) -> NativeClient {
    let preferred = forced.unwrap_or_else(|| preferred(&config.authority));
    let (game, io) = pair(preferred, false);
    let config = config.clone();
    let report = Arc::new(OnceLock::new());
    let io_report = report.clone();
    // IoLink reports a terminal close if thread creation or runtime setup fails.
    let _ = thread::Builder::new()
        .name("z-net-client-io".into())
        .spawn(move || {
            if let Ok(rt) = runtime() {
                rt.block_on(run(config, preferred, forced.is_none(), io, &io_report));
            }
        });
    NativeClient(game, report)
}

pub(super) fn preferred(authority: &str) -> TransportKind {
    let now = Instant::now();
    let mut choices = CHOICES.lock().expect("transport cache poisoned");
    choices.retain(|_, (_, expires)| *expires > now);
    choices
        .get(authority)
        .map_or(TransportKind::WebTransport, |&(kind, _)| kind)
}

pub(super) fn remember(authority: &str, kind: TransportKind) {
    CHOICES
        .lock()
        .expect("transport cache poisoned")
        .insert(authority.to_owned(), (kind, Instant::now() + CHOICE_TTL));
}

async fn run(
    config: ConnectConfig,
    preferred: TransportKind,
    either: bool,
    io: IoLink,
    published: &OnceLock<ConnectReport>,
) {
    let mut report = ConnectReport {
        cached_websocket: either && preferred == TransportKind::WebSocket,
        ..ConnectReport::default()
    };
    if !valid_authority(&config.authority) || !amper_debug::agent::may_connect(&config.authority) {
        report.record(preferred, DialFailure::InvalidAuthority);
        let _ = published.set(report);
        io.finish(Close::CONNECTION_LOST);
        return;
    }
    let alternate = match preferred {
        TransportKind::WebTransport => TransportKind::WebSocket,
        _ => TransportKind::WebTransport,
    };
    for authority in fallback::authorities(&config.authority) {
        let dialled = ConnectConfig {
            authority,
            ..config.clone()
        };
        for kind in [preferred, alternate]
            .into_iter()
            .take(if either { 2 } else { 1 })
        {
            let failure = if kind == TransportKind::WebTransport {
                let result = tokio::select! {
                    close = io.shared.closing() => { io.finish(close.close); return; }
                    result = dial_wt_in_time(&dialled) => result,
                };
                match result {
                    Ok(Ok((_client, session, streams))) => {
                        report.selected = Some(kind);
                        let _ = published.set(report);
                        let opened = Instant::now();
                        io.shared.publish(kind, datagram_limit(&session));
                        fallback::answered(&config.authority, &dialled.authority);
                        if either {
                            remember(&config.authority, kind);
                        }
                        wt::run(session, streams, io, None, opened).await;
                        return;
                    }
                    Ok(Err(error)) => {
                        if let Some(error) =
                            error.downcast_ref::<web_transport_quinn::SessionError>()
                        {
                            let close = session_close(error.clone());
                            if close != Close::CONNECTION_LOST {
                                report.selected = Some(kind);
                                let _ = published.set(report);
                                io.finish(close);
                                return;
                            }
                        }
                        wt_failure(error.as_ref(), dialled.cert_hash.is_some())
                    }
                    Err(_) => DialFailure::TimedOut,
                }
            } else {
                let result = tokio::select! {
                    close = io.shared.closing() => { io.finish(close.close); return; }
                    result = timeout(HANDSHAKE_TIMEOUT, dial_ws(&dialled)) => result,
                };
                match result {
                    Ok(Ok(socket)) => {
                        report.selected = Some(kind);
                        let _ = published.set(report);
                        io.shared.publish(kind, MAX_DATAGRAM);
                        fallback::answered(&config.authority, &dialled.authority);
                        if either {
                            remember(&config.authority, kind);
                        }
                        ws::run(socket, io, None, time::Instant::now()).await;
                        return;
                    }
                    Ok(Err(failure)) => failure,
                    Err(_) => DialFailure::TimedOut,
                }
            };
            report.record(kind, failure);
        }
    }
    let _ = published.set(report);
    io.finish(Close::CONNECTION_LOST);
}

// Before the handshake completes QUIC masks the server's application close as 0x0c.
// A local timeout, in contrast, says nothing about the other addresses.
fn server_handshake_timeout(error: &ClientError) -> bool {
    match error {
        ClientError::Connection(quinn::ConnectionError::ConnectionClosed(close)) => {
            u64::from(close.error_code) == 0x0c
        }
        ClientError::Connection(quinn::ConnectionError::ApplicationClosed(close)) => {
            close.error_code == HANDSHAKE_TIMED_OUT
        }
        _ => false,
    }
}

pub(super) fn wt_failure(error: &(dyn std::error::Error + 'static), pinned: bool) -> DialFailure {
    match error.downcast_ref::<ClientError>() {
        Some(ClientError::InvalidDnsName(_)) => DialFailure::Dns,
        Some(ClientError::Connection(quinn::ConnectionError::ConnectionClosed(close)))
            if u64::from(close.error_code) == 0x02 =>
        {
            DialFailure::Refused
        }
        Some(error) if server_handshake_timeout(error) => DialFailure::TimedOut,
        Some(ClientError::Connection(quinn::ConnectionError::TimedOut)) => DialFailure::TimedOut,
        Some(ClientError::Connection(quinn::ConnectionError::TransportError(error))) => {
            use rustls::AlertDescription::*;
            // Only local transport errors can identify rejection of the server's certificate.
            match u64::from(error.code) {
                code @ 0x100..=0x1ff => {
                    match rustls::AlertDescription::from((code - 0x100) as u8) {
                        UnknownCA if pinned => DialFailure::CertificateHashMismatch,
                        UnknownCA => DialFailure::UntrustedCertificate,
                        CertificateExpired => DialFailure::CertificateValidity,
                        BadCertificate
                        | UnsupportedCertificate
                        | CertificateRevoked
                        | CertificateUnknown
                        | BadCertificateStatusResponse => DialFailure::CertificateRejected,
                        _ => DialFailure::Other,
                    }
                }
                _ => DialFailure::Other,
            }
        }
        _ => DialFailure::Other,
    }
}

fn ws_failure(error: WsError, pinned: bool) -> DialFailure {
    use tokio_tungstenite::tungstenite::error::TlsError;

    let tls = match &error {
        WsError::Tls(TlsError::Rustls(error)) => Some(error.as_ref()),
        WsError::Io(error) => error.get_ref().and_then(|error| error.downcast_ref()),
        _ => None,
    };
    if let Some(rustls::Error::InvalidCertificate(error)) = tls {
        return match error {
            CertificateError::UnknownIssuer if pinned => DialFailure::CertificateHashMismatch,
            CertificateError::UnknownIssuer => DialFailure::UntrustedCertificate,
            CertificateError::Expired
            | CertificateError::ExpiredContext { .. }
            | CertificateError::NotValidYet
            | CertificateError::NotValidYetContext { .. } => DialFailure::CertificateValidity,
            _ => DialFailure::CertificateRejected,
        };
    }
    match error {
        WsError::Io(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            DialFailure::Refused
        }
        WsError::Io(error) if error.kind() == io::ErrorKind::TimedOut => DialFailure::TimedOut,
        _ => DialFailure::Other,
    }
}

type Dialled = (Client, Session, (SendStream, RecvStream));

/// [dial_wt] with its limits. A server that stays silent has [CONNECT_TIMEOUT], so a network that
/// blocks UDP does not hold up the WebSocket. One that has answered gets [HANDSHAKE_TIMEOUT]: QUIC
/// takes a second to send a lost first packet again, and the round trips after it need their time.
async fn dial_wt_in_time(config: &ConnectConfig) -> Result<Result<Dialled, Error>, Elapsed> {
    let answered = Arc::new(AtomicBool::new(false));
    let dial = dial_wt(config, &answered);
    tokio::pin!(dial);
    match timeout(CONNECT_TIMEOUT, &mut dial).await {
        Err(_) if answered.load(Relaxed) => {
            timeout(HANDSHAKE_TIMEOUT - CONNECT_TIMEOUT, dial).await
        }
        result => result,
    }
}

async fn dial_wt(config: &ConnectConfig, answered: &Arc<AtomicBool>) -> Result<Dialled, Error> {
    let url = format!("https://{}{MATCH_PATH}", config.authority);
    let url = parse_url(&url, |request| request.url)?;
    let until = time::Instant::now() + CONNECT_TIMEOUT;
    let (client, session) = wt_connect(config.cert_hash, url, until, answered).await?;
    let streams = session.open_bi().await.map_err(|error| {
        // A peer can close a WebTransport session before the control stream opens.
        session.close_reason().unwrap_or(error)
    })?;
    Ok((client, session, streams))
}

/// The QUIC settings of a client that trusts only the certificate with this hash, or the system
/// roots when there is none. It never asks for 0-RTT.
pub(super) fn wt_config(cert_hash: Option<[u8; 32]>) -> Result<quinn::ClientConfig, Error> {
    super::install_ring_provider();
    let mut tls = if let Some(hash) = cert_hash {
        // Our own pin verifier, so a hash mismatch reports as UnknownIssuer like the WSS path.
        dev_pin_tls(hash, false)?
    } else {
        // Only this builder sets up the platform's verifier on Android.
        #[cfg(target_os = "android")]
        web_transport_quinn::ClientBuilder::new().with_system_roots()?;
        let provider = tls_provider();
        let verifier = rustls_platform_verifier::Verifier::new(provider.clone())?;
        rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth()
    };
    tls.alpn_protocols = vec![web_transport_quinn::ALPN.as_bytes().to_vec()];
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
    let mut transport = quic_config();
    // The controller of `CongestionControl::LowLatency`.
    transport.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
    let mut quic = quinn::ClientConfig::new(Arc::new(crypto));
    quic.transport_config(Arc::new(transport));
    Ok(quic)
}

/// Opens a session with a server that has the certificate with this hash, or one the system roots
/// trust when there is none. Every address of a name is tried, see [dial_first]. A server given as
/// an IPv4 literal is dialled through the gateway of an IPv6-only network. Without a pin the
/// certificate is checked against the name or literal; a pin already says which certificate it is.
/// The caller stops waiting at `until`. `answered` is set once a server takes up the handshake.
/// Keep the returned client while the session is in use.
pub(super) async fn wt_connect(
    cert_hash: Option<[u8; 32]>,
    request: impl Into<ConnectRequest>,
    until: time::Instant,
    answered: &Arc<AtomicBool>,
) -> Result<(Client, Session), ClientError> {
    let request = request.into();
    let host = request.url.host_str().unwrap_or_default().to_owned();
    let port = request.url.port().unwrap_or(443);
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addresses = nat64::lookup(bare, port).await.unwrap_or_default();
    if addresses.is_empty() {
        return Err(ClientError::InvalidDnsName(host));
    }
    // [Client] would dial the literal in the URL, or a name's first address alone, and does not
    // tell when the server answers, so the connection is made here.
    let failed = |error| ClientError::IoError(Arc::new(error));
    let config = wt_config(cert_hash).map_err(|error| failed(io::Error::other(error)))?;
    // One socket for each family, made when an address needs it: a device can lack either.
    let mut endpoints: [Option<quinn::Endpoint>; 2] = [None, None];
    let dial = |address| {
        let (slot, any) = match address {
            SocketAddr::V4(_) => (0, IpAddr::from(Ipv4Addr::UNSPECIFIED)),
            SocketAddr::V6(_) => (1, IpAddr::from(Ipv6Addr::UNSPECIFIED)),
        };
        let endpoint = match &mut endpoints[slot] {
            Some(endpoint) => endpoint,
            empty => empty.insert(quinn::Endpoint::client((any, 0).into()).map_err(failed)?),
        };
        let mut connecting = endpoint.connect_with(config.clone(), address, bare)?;
        let (request, answered) = (request.clone(), answered.clone());
        Ok(async move {
            connecting.handshake_data().await?;
            answered.store(true, Relaxed);
            let connection = connecting.await?;
            let session = Session::connect(connection.clone(), request).await;
            session.map_err(|error| match connection.close_reason() {
                Some(quinn::ConnectionError::ApplicationClosed(close))
                    if close.error_code == HANDSHAKE_TIMED_OUT =>
                {
                    quinn::ConnectionError::ApplicationClosed(close).into()
                }
                _ => error,
            })
        })
    };
    let session = dial_first(&addresses, until, dial, failed, |error| {
        let refused = matches!(
            error,
            ClientError::HttpError(web_transport_quinn::ConnectError::ErrorStatus(_))
        );
        let failure = wt_failure(error, cert_hash.is_some());
        refused
            || server_handshake_timeout(error)
            || matches!(
                failure,
                DialFailure::CertificateHashMismatch
                    | DialFailure::UntrustedCertificate
                    | DialFailure::CertificateValidity
                    | DialFailure::CertificateRejected
            )
    })
    .await?;
    let slot = usize::from(session.remote_address().is_ipv6());
    let endpoint = endpoints[slot].take().expect("it made the connection");
    Ok((Client::new(endpoint, config), session))
}

/// What `open` makes of a TCP connection to the first of `addresses` where it gets an answer,
/// see [dial_first]. Something that takes the connection and then stays silent has not answered.
pub(super) async fn dial_tcp<T, E, F>(
    addresses: &[SocketAddr],
    until: time::Instant,
    open: impl Fn(TcpStream) -> F + Clone + Send + 'static,
    failed: impl Fn(io::Error) -> E + Copy + Send + 'static,
    last: impl Fn(&E) -> bool,
) -> Result<T, E>
where
    T: Send + 'static,
    E: Send + 'static,
    F: Future<Output = Result<T, E>> + Send + 'static,
{
    let dial = |address| {
        let open = open.clone();
        Ok(async move {
            let socket = TcpStream::connect(address).await.map_err(failed)?;
            socket.set_nodelay(true).map_err(failed)?;
            open(socket).await
        })
    };
    dial_first(addresses, until, dial, failed, last).await
}

/// Whether TLS failed on the server's certificate.
pub(super) fn certificate_refused(error: &io::Error) -> bool {
    let tls = error.get_ref().and_then(|error| error.downcast_ref());
    matches!(tls, Some(rustls::Error::InvalidCertificate(_)))
}

/// How long one address may take before the next is dialled beside it. Less when many addresses
/// have to fit in the caller's time.
const NEXT_ADDRESS: Duration = Duration::from_millis(250);

/// The first connection that opens to one of `addresses`, which are all the same server. Each
/// is dialled when the one before failed or did not answer for [NEXT_ADDRESS], so an address
/// out of reach does not use up the caller's time, which ends at `until`. The last is dialled
/// with half of that time left. A failure that `last` picks ends the search. Otherwise it fails as
/// the first that failed, or with what `failed` makes of an error in here.
pub(super) async fn dial_first<T, E, F>(
    addresses: &[SocketAddr],
    until: time::Instant,
    mut dial: impl FnMut(SocketAddr) -> Result<F, E>,
    failed: impl Fn(io::Error) -> E,
    last: impl Fn(&E) -> bool,
) -> Result<T, E>
where
    T: Send + 'static,
    E: Send + 'static,
    F: Future<Output = Result<T, E>> + Send + 'static,
{
    let left = until.saturating_duration_since(time::Instant::now());
    let pauses = u32::try_from(addresses.len()).unwrap_or(u32::MAX).max(2) - 1;
    let pause = NEXT_ADDRESS.min(left / 2 / pauses);
    let mut addresses = addresses.iter();
    let mut dialling = tokio::task::JoinSet::new();
    let mut failure = None;
    loop {
        if let Some(&address) = addresses.next() {
            match dial(address) {
                Ok(connecting) => {
                    dialling.spawn(connecting);
                }
                Err(error) => {
                    failure.get_or_insert(error);
                    continue;
                }
            }
        }
        let next = async {
            if addresses.len() == 0 {
                std::future::pending::<()>().await;
            }
            // wall-clock: how long an address may stay silent
            time::sleep(pause).await;
        };
        tokio::select! {
            opened = dialling.join_next() => match opened {
                Some(Ok(Ok(connection))) => return Ok(connection),
                Some(Ok(Err(error))) if last(&error) => return Err(error),
                Some(Ok(Err(error))) => {
                    failure.get_or_insert(error);
                }
                Some(Err(error)) => {
                    failure.get_or_insert(failed(io::Error::other(error)));
                }
                None => {
                    return Err(failure.unwrap_or_else(|| failed(io::ErrorKind::NotFound.into())));
                }
            },
            () = next => {}
        }
    }
}

// The WebTransport crate exposes its URL type through the request field.
pub(super) fn parse_url<U: FromStr>(url: &str, _: fn(ConnectRequest) -> U) -> Result<U, U::Err> {
    url.parse()
}

fn tls_provider() -> Arc<CryptoProvider> {
    CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()))
}

pub(super) fn dev_pin_tls(
    hash: [u8; 32],
    check_hostname: bool,
) -> Result<rustls::ClientConfig, rustls::Error> {
    let provider = tls_provider();
    Ok(
        rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(DevCertificatePin {
                hash,
                provider,
                check_hostname,
            }))
            .with_no_client_auth(),
    )
}

async fn dial_ws(config: &ConnectConfig) -> Result<WebSocket, DialFailure> {
    let until = time::Instant::now() + HANDSHAKE_TIMEOUT;
    let pinned = config.websocket_tls.is_none() && config.cert_hash.is_some();
    let connector = if let Some(tls) = &config.websocket_tls {
        Some(Connector::Rustls(tls.clone()))
    } else if let Some(hash) = config.cert_hash {
        let tls = dev_pin_tls(hash, true).map_err(|_| DialFailure::Other)?;
        Some(Connector::Rustls(Arc::new(tls)))
    } else {
        None
    };
    if connector.is_none() {
        super::install_ring_provider();
    }
    let request = format!("wss://{}{WS_PATH}", config.authority)
        .into_client_request()
        .map_err(|_| DialFailure::InvalidAuthority)?;
    let host = request.uri().host().ok_or(DialFailure::InvalidAuthority)?;
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let port = request.uri().port_u16().unwrap_or(443);
    let addresses = nat64::lookup(host, port)
        .await
        .map_err(|_| DialFailure::Dns)?;
    if addresses.is_empty() {
        return Err(DialFailure::Dns);
    }
    let open = move |socket| {
        let (request, connector) = (request.clone(), connector.clone());
        async move {
            let config = Some(ws::config());
            client_async_tls_with_config(request, socket, config, connector)
                .await
                .map(|(socket, _)| socket)
        }
    };
    // A server that refuses the request has answered.
    let last = |error: &WsError| match error {
        WsError::Io(error) => certificate_refused(error),
        WsError::Http(_) => true,
        _ => false,
    };
    dial_tcp(&addresses, until, open, WsError::Io, last)
        .await
        .map_err(|error| ws_failure(error, pinned))
}

#[derive(Debug)]
struct DevCertificatePin {
    hash: [u8; 32],
    provider: Arc<CryptoProvider>,
    check_hostname: bool,
}

impl ServerCertVerifier for DevCertificatePin {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let hash = web_transport_quinn::crypto::sha256(&self.provider, leaf)?;
        if hash.as_ref() != self.hash {
            return Err(CertificateError::UnknownIssuer.into());
        }
        if self.check_hostname {
            let parsed = ParsedCertificate::try_from(leaf)?;
            verify_server_name(&parsed, name).or_else(|error| {
                // The same server under its other name: the pin already says which one it is.
                match fallback::certificate_name(&name.to_str()).map(ServerName::try_from) {
                    Some(Ok(other)) => verify_server_name(&parsed, &other),
                    _ => Err(error),
                }
            })?;
        }
        let (_, cert) =
            x509_parser::parse_x509_certificate(leaf).map_err(|_| CertificateError::BadEncoding)?;
        let validity = cert.validity();
        let now = i64::try_from(now.as_secs()).unwrap_or(i64::MAX);
        if now < validity.not_before.timestamp() {
            return Err(CertificateError::NotValidYet.into());
        }
        if now > validity.not_after.timestamp() {
            return Err(CertificateError::Expired.into());
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl Transport for NativeClient {
    fn kind(&self) -> TransportKind {
        self.0.kind()
    }
    fn connect_report(&self) -> Option<ConnectReport> {
        self.1.get().copied()
    }
    fn is_open(&self) -> bool {
        self.0.is_open()
    }
    fn max_datagram(&self) -> usize {
        self.0.max_datagram()
    }
    fn send_datagram(&mut self, payload: &[u8]) -> Result<(), SendError> {
        self.0.send_datagram(payload)
    }
    fn send_frame(&mut self, channel: Channel, payload: &[u8]) -> Result<(), SendError> {
        if channel == Channel::Keyframe {
            return Err(SendError::InvalidChannel);
        }
        self.0.send_frame(channel, payload)
    }
    fn poll(&mut self, sink: &mut dyn FnMut(Received<'_>)) {
        self.0.poll(sink);
    }
    fn poll_timed(&mut self, sink: &mut dyn FnMut(Received<'_>, Duration)) {
        self.0.poll_timed(sink);
    }
    fn stats(&self) -> TransportStats {
        self.0.stats()
    }
    fn close(&mut self, code: u16, reason: &str) {
        self.0.close(code, reason);
    }
    fn set_keepalive(&mut self, payload: &[u8]) {
        self.0.set_keepalive(payload);
    }
    fn set_keepalive_limit(&mut self, limit: Duration) {
        self.0.set_keepalive_limit(limit);
    }
    fn set_keepalive_interval(&mut self, interval: Duration) {
        self.0.set_keepalive_interval(interval);
    }
}
