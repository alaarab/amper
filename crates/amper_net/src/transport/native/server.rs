use super::{
    cert::Certificates,
    limits::{PENDING_LIMIT, PendingPool},
    queue::{GameLink, IoLink, IoWake, Shared, pair},
    *,
};
use crate::{
    status::{STATUS_LIMIT, STATUS_PATH, ServerStatus},
    transport::admission::{JOIN_TIMEOUT, REFUSED},
};
use crossbeam_queue::ArrayQueue;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    thread,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, watch},
    task::{JoinSet, LocalSet},
    time,
};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::{
    accept_hdr_async_with_config,
    tungstenite::handshake::server::{ErrorResponse, Request, Response},
};
use web_transport_quinn::http::StatusCode;

const DEV_ROTATION: Duration = Duration::from_secs(12 * 86_400);
/// How often the IO thread compares the PEM files with the loaded identity: two `stat` calls.
/// A renewed certificate is served within this of the files changing.
const PEM_POLL: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 30_000 });
// Allow the WebTransport control writer's two-second drain and the close exchange.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
/// The default [ServerConfig::handshake_timeout].
///
/// QUIC sends a lost first packet again after a second, and on a line with a 300 ms round trip the
/// rest of the handshake takes more than another one. It stays below the client's own 5 s, so that
/// the client hears of it.
const SERVER_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    pub certificates: CertificateConfig,
    pub max_connections: usize,
    pub control: ControlPolicy,
    /// How long a connection may take from its first packet to an open match
    /// session: TLS and the WebSocket upgrade, or QUIC and the WebTransport
    /// request. Past it the server closes the connection, which the client
    /// reports as [DialFailure::TimedOut], and frees its pending slot. 4 s unless changed.
    pub handshake_timeout: Duration,
    /// Read-only files beside the match, on both of its roads: a plain HTTPS GET on the TCP
    /// port, and on the UDP port a WebTransport session to the file's path, which gets the
    /// body down one stream (`webtransport_get`). Any path other than the match's is
    /// answered from these routes, or 404. `None` (the default) keeps the port to the match
    /// alone.
    pub files: Option<FileRoutes>,
}

/// Answers an HTTPS GET for a path with a reply, or `None` for 404. Called on the server's IO
/// thread, so it must return quickly: name a file rather than read a large one.
#[derive(Clone)]
pub struct FileRoutes {
    route: Arc<Route>,
    status: Option<Arc<StatusSource>>,
}

type StatusSource = dyn Fn() -> ServerStatus + Send + Sync;

type Route = dyn Fn(&str) -> Option<FileReply> + Send + Sync;

impl FileRoutes {
    pub fn new(route: impl Fn(&str) -> Option<FileReply> + Send + Sync + 'static) -> Self {
        Self {
            route: Arc::new(route),
            status: None,
        }
    }

    fn resolve(&self, path: &str, available: bool) -> Result<Option<FileReply>, StatusCode> {
        if path == STATUS_PATH
            && let Some(status) = &self.status
        {
            if !available {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let body =
                serde_json::to_vec(&status()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            if body.len() > STATUS_LIMIT {
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
            return Ok(Some(FileReply::Bytes {
                body,
                content_type: "application/json",
            }));
        }
        Ok((self.route)(path))
    }
}

impl std::fmt::Debug for FileRoutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FileRoutes")
    }
}

/// The body of a 200 response.
#[derive(Debug)]
pub enum FileReply {
    Bytes {
        body: Vec<u8>,
        content_type: &'static str,
    },
    /// The first `size` bytes of a file, sent as `application/octet-stream`. A file shorter
    /// than `size` ends the response early, which the client sees as a short read.
    File { path: std::path::PathBuf, size: u64 },
}

/// File downloads served at once. A download is bulk data beside live matches: more wait for
/// a 503 and retry.
const DOWNLOADS: usize = 4;
/// The longest one file response may take, and the longest it may stall between writes.
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(30 * 60);
const DOWNLOAD_STALL: Duration = Duration::from_secs(30);
const MAX_REQUEST_HEAD: usize = 8 * 1024;

impl ServerConfig {
    pub fn new(bind: SocketAddr, certificates: CertificateConfig, control: ControlPolicy) -> Self {
        Self {
            bind,
            certificates,
            max_connections: 256,
            control,
            handshake_timeout: SERVER_HANDSHAKE_TIMEOUT,
            files: None,
        }
    }

    /// Adds `/status` to the file routes already configured. The source runs on the IO
    /// thread under the file download limit and should return a small snapshot promptly.
    pub fn with_status(
        mut self,
        source: impl Fn() -> ServerStatus + Send + Sync + 'static,
    ) -> Self {
        let routes = self.files.get_or_insert_with(|| FileRoutes::new(|_| None));
        routes.status = Some(Arc::new(source));
        self
    }
}

struct Opened {
    id: ConnId,
    peer: SocketAddr,
    link: GameLink,
}

struct LinkQueues {
    opened: ArrayQueue<Opened>,
    finished: ArrayQueue<GameLink>,
    wake: Arc<IoWake>,
}

impl LinkQueues {
    fn new(capacity: usize) -> Self {
        Self {
            opened: ArrayQueue::new(capacity),
            finished: ArrayQueue::new(capacity),
            wake: Arc::new(IoWake::new(capacity)),
        }
    }

    fn publish(
        &self,
        id: ConnId,
        peer: SocketAddr,
        mut link: GameLink,
        io: &IoLink,
        kind: TransportKind,
        max_datagram: usize,
    ) -> bool {
        // A slot covers the whole trip through the ingress queue, the game,
        // and the return queue. The separate Join limit still applies on IO.
        if !link.relay_wakes(&self.wake) {
            return false;
        }
        io.shared.publish(kind, max_datagram);
        assert!(self.opened.push(Opened { id, peer, link }).is_ok());
        true
    }

    fn finish(&self, link: GameLink) {
        assert!(self.finished.push(link).is_ok());
        self.wake.ready.notify_one();
    }

    fn reclaim(&self) {
        while self.finished.pop().is_some() {}
        self.wake.drain();
    }

    async fn service(&self) {
        // Poll on the IO runtime's root future. Waking a LocalSet task from
        // the simulation thread can grow Tokio's remote task queue there.
        loop {
            self.wake.ready.notified().await;
            self.reclaim();
            tokio::task::consume_budget().await;
        }
    }
}

type Reload = mpsc::SyncSender<Result<(), Error>>;

/// Admission outcomes the IO thread records for `QuicServer::admission_stats`.
#[derive(Default)]
struct AdmissionCounters {
    /// Indexed by `slot`: WebTransport, then WebSocket.
    refused: [AtomicU64; 2],
    handshake_timeouts: [AtomicU64; 2],
}

impl AdmissionCounters {
    fn slot(kind: TransportKind) -> usize {
        usize::from(kind != TransportKind::WebTransport)
    }

    fn refused(&self, kind: TransportKind) {
        self.refused[Self::slot(kind)].fetch_add(1, Relaxed);
    }

    fn timed_out(&self, kind: TransportKind) {
        self.handshake_timeouts[Self::slot(kind)].fetch_add(1, Relaxed);
    }

    fn stats(&self) -> AdmissionStats {
        let counts = |slot: usize| AdmissionCounts {
            refused: self.refused[slot].load(Relaxed),
            handshake_timeouts: self.handshake_timeouts[slot].load(Relaxed),
        };
        AdmissionStats {
            webtransport: counts(0),
            websocket: counts(1),
        }
    }
}

/// UDP WebTransport and TCP WSS on one port, serviced by a dedicated IO thread.
pub struct QuicServer {
    addr: SocketAddr,
    certificates: Arc<Certificates>,
    queues: Arc<LinkQueues>,
    links: Vec<(ConnId, GameLink)>,
    retired: Vec<(ConnId, TransportStats)>,
    shutdown: watch::Sender<bool>,
    reload: tokio::sync::mpsc::Sender<Reload>,
    admission: Arc<AdmissionCounters>,
}

impl QuicServer {
    /// Starts both listeners. Port 0 chooses one ephemeral port for both.
    pub fn bind(config: ServerConfig) -> Result<Self, Error> {
        Self::bind_with_named_certificates(config, Vec::new())
    }

    /// Starts both listeners with extra PEM identities for exact DNS names.
    /// Names must be unique ignoring ASCII case. IP literals and development
    /// identities are rejected. Missing or unmatched SNI uses the default
    /// [ServerConfig::certificates], which also supplies the published pin.
    pub fn bind_with_named_certificates(
        config: ServerConfig,
        named: Vec<(String, CertificateConfig)>,
    ) -> Result<Self, Error> {
        if config.max_connections == 0
            || config.max_connections > Semaphore::MAX_PERMITS - 2 * PENDING_LIMIT
        {
            return Err(
                io::Error::new(io::ErrorKind::InvalidInput, "invalid connection limit").into(),
            );
        }
        let capacity = config.max_connections + 2 * PENDING_LIMIT;
        let queues = Arc::new(LinkQueues::new(capacity));
        let (startup, bound) = mpsc::sync_channel(1);
        let (shutdown, mut stop) = watch::channel(false);
        let (reload, mut reloads) = tokio::sync::mpsc::channel::<Reload>(1);
        let io = queues.clone();
        let admission = Arc::new(AdmissionCounters::default());
        let counters = admission.clone();
        thread::Builder::new()
            .name("z-net-server-io".into())
            .spawn(move || {
                let rt = match runtime() {
                    Ok(rt) => rt,
                    Err(error) => {
                        let _ = startup.send(Err(error.into()));
                        return;
                    }
                };
                LocalSet::new().block_on(&rt, async move {
                    let (listener, endpoint, tls, certs) = match listen(&config, named).await {
                        Ok(listeners) => listeners,
                        Err(error) => {
                            let _ = startup.send(Err(error));
                            return;
                        }
                    };
                    if startup
                        .send(Ok((
                            listener.local_addr().expect("bound TCP listener"),
                            certs.clone(),
                        )))
                        .is_err()
                    {
                        return;
                    }
                    // Wake connection tasks from this thread during shutdown, too.
                    let (shutdown_links, stop_links) = watch::channel(false);
                    let mut server = Listeners {
                        listener,
                        endpoint,
                        tls,
                        certs,
                        permits: Arc::new(Semaphore::new(config.max_connections)),
                        pending_quic: PendingPool::default(),
                        pending_tcp: PendingPool::default(),
                        queues: io.clone(),
                        policy: config.control,
                        handshake_timeout: config.handshake_timeout,
                        files: config.files.clone(),
                        downloads: Arc::new(Semaphore::new(DOWNLOADS)),
                        stop: stop_links,
                        tasks: JoinSet::new(),
                        sequence: 0,
                        counters,
                    };
                    let certs = server.certs.clone();
                    tokio::select! {
                        _ = io.service() => unreachable!(),
                        _ = async {
                            tokio::select! {
                                _ = stop.changed() => {},
                                _ = server.accept() => {},
                                _ = maintain_certificates(&certs, &mut reloads) => {},
                            }
                            let _ = shutdown_links.send(true);
                            let _ = time::timeout(SHUTDOWN_GRACE, async {
                                while server.tasks.join_next().await.is_some() {}
                                server.endpoint.wait_idle().await;
                            })
                            .await;
                            server.tasks.shutdown().await;
                            // Keep reclaiming until the game has relinquished its links.
                            let _ = stop.wait_for(|closing| *closing).await;
                        } => {}
                    }
                    while io.opened.pop().is_some() {}
                    io.reclaim();
                });
            })?;
        let (addr, certificates) = bound.recv()??;
        Ok(Self {
            addr,
            certificates,
            queues,
            links: Vec::with_capacity(capacity),
            retired: Vec::with_capacity(capacity),
            shutdown,
            reload,
            admission,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Current dev WebTransport leaf hash. PEM deployments return `None`.
    pub fn cert_hash(&self) -> Option<[u8; 32]> {
        self.certificates.hash()
    }

    /// Reloads PEM files for new handshakes on both listeners now, and returns
    /// why they did not load. The server also reloads changed files by itself
    /// within 30 s ([CertificateConfig]). Call from a supervisor because this
    /// waits for the IO thread. Each pair updates independently, even if
    /// another fails. Returns the first error.
    pub fn reload_pem(&self) -> Result<(), Error> {
        if !self.certificates.has_pem() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "server uses dev certificates",
            )
            .into());
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.reload
            .try_send(tx)
            .map_err(|_| io::Error::other("reload is busy or IO is closed"))?;
        rx.recv()?
    }

    fn link(&self, conn: ConnId) -> Result<usize, usize> {
        self.links.binary_search_by_key(&conn, |(id, _)| *id)
    }
}

impl Drop for QuicServer {
    fn drop(&mut self) {
        for (_, mut link) in self.links.drain(..) {
            link.close(5, "server shutting down");
            self.queues.finish(link);
        }
        let _ = self.shutdown.send(true);
    }
}

impl QuicServer {
    /// Verified bearer credential when ticket relay is enabled. Never log this value.
    pub fn relay_ticket(&self, conn: ConnId) -> Option<&str> {
        self.links[self.link(conn).ok()?]
            .1
            .shared
            .relay
            .get()
            .map(String::as_str)
    }
}
impl ServerTransport for QuicServer {
    fn player(&self, conn: ConnId) -> Option<amper_accounts::ticket::Player> {
        self.links[self.link(conn).ok()?]
            .1
            .shared
            .player
            .get()
            .cloned()
    }
    fn login(&self, conn: ConnId) -> Option<amper_accounts::ticket::LoginId> {
        let shared = &self.links[self.link(conn).ok()?].1.shared;
        shared.login.get().copied()
    }
    fn poll(&mut self, sink: &mut dyn FnMut(ConnId, ServerEvent<'_>)) {
        self.retired.clear();
        while let Some(Opened { id, peer, link }) = self.queues.opened.pop() {
            // IDs are assigned at admission, before handshakes can finish out of order.
            let index = self.link(id).expect_err("duplicate connection ID");
            self.links.insert(index, (id, link));
            sink(id, ServerEvent::Opened { peer });
        }
        for (id, link) in self.links.extract_if(.., |(id, link)| {
            link.poll(&mut |event| {
                sink(
                    *id,
                    match event {
                        Received::Datagram(body) => ServerEvent::Datagram(body),
                        Received::Frame(channel, body) => ServerEvent::Frame(channel, body),
                        Received::Closed(close) => ServerEvent::Closed(close),
                    },
                );
            });
            link.closed()
        }) {
            self.retired.push((id, link.stats()));
            self.queues.finish(link);
        }
    }

    fn send_datagram(&mut self, conn: ConnId, payload: &[u8]) -> Result<(), SendError> {
        let index = self.link(conn).map_err(|_| SendError::Closed)?;
        self.links[index].1.send_datagram(payload)
    }

    fn send_frame(
        &mut self,
        conn: ConnId,
        channel: Channel,
        payload: &[u8],
    ) -> Result<(), SendError> {
        let index = self.link(conn).map_err(|_| SendError::Closed)?;
        self.links[index].1.send_frame(channel, payload)
    }

    fn close(&mut self, conn: ConnId, code: u16, reason: &str) {
        if let Ok(index) = self.link(conn) {
            self.links[index].1.close(code, reason);
        }
    }

    fn stats(&self, conn: ConnId) -> TransportStats {
        self.link(conn)
            .ok()
            .map(|index| self.links[index].1.stats())
            .or_else(|| {
                self.retired
                    .binary_search_by_key(&conn, |(id, _)| *id)
                    .ok()
                    .map(|index| self.retired[index].1)
            })
            .unwrap_or_else(|| TransportStats::new(TransportKind::WebTransport, 0))
    }

    fn keyframe_pending(&self, conn: ConnId) -> bool {
        self.link(conn)
            .is_ok_and(|index| self.links[index].1.keyframe_pending())
    }

    fn report_malformed_datagram(&mut self, conn: ConnId) {
        if let Ok(index) = self.link(conn) {
            self.links[index].1.report_malformed();
        }
    }

    fn admission_stats(&self) -> AdmissionStats {
        self.admission.stats()
    }
}

async fn listen(
    config: &ServerConfig,
    named: Vec<(String, CertificateConfig)>,
) -> Result<(TcpListener, quinn::Endpoint, TlsAcceptor, Arc<Certificates>), Error> {
    let (listener, udp) = bind_both(config.bind).await?;
    let addr = listener.local_addr()?;
    let certs =
        Arc::new(Certificates::new(config.certificates.clone(), addr.ip())?.with_named(named)?);
    let quic_tls = web_transport_quinn::crypto::QuicServerConfig::try_from(certs.tls(true)?)?;
    let mut quic = web_transport_quinn::crypto::server_config(Arc::new(quic_tls))?;
    quic.transport_config(Arc::new(quic_config()));
    let endpoint = quinn::Endpoint::new(
        web_transport_quinn::crypto::endpoint_config()?,
        Some(quic),
        udp,
        Arc::new(quinn::TokioRuntime),
    )?;
    let tls = TlsAcceptor::from(Arc::new(certs.tls(false)?));
    Ok((listener, endpoint, tls, certs))
}

/// TCP and UDP sockets on one port. For port 0 the system picks a port that is free for TCP,
/// and another socket may hold it for UDP: ask for another port then. A fixed port that is
/// taken is an error.
async fn bind_both(bind: SocketAddr) -> io::Result<(TcpListener, std::net::UdpSocket)> {
    let tcp = async |bind| {
        let listener = TcpListener::bind(bind).await?;
        let addr = listener.local_addr()?;
        Ok((listener, addr))
    };
    bind_port(bind, tcp, std::net::UdpSocket::bind).await
}

/// How many ports [bind_both] asks the system for before it gives up on port 0.
const PORT_ATTEMPTS: u32 = 16;

/// [bind_both] over the two binds: `tcp` returns its socket and the address it got, `udp`
/// binds that address.
async fn bind_port<T, U>(
    bind: SocketAddr,
    mut tcp: impl AsyncFnMut(SocketAddr) -> io::Result<(T, SocketAddr)>,
    mut udp: impl FnMut(SocketAddr) -> io::Result<U>,
) -> io::Result<(T, U)> {
    let mut attempts = if bind.port() == 0 { PORT_ATTEMPTS } else { 1 };
    // Keep the listeners that did not work out until one does, so the system picks a new port.
    let mut taken = Vec::new();
    loop {
        let (listener, addr) = tcp(bind).await?;
        match udp(addr) {
            Ok(udp) => return Ok((listener, udp)),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse && attempts > 1 => {
                attempts -= 1;
                taken.push(listener);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Returns when the `QuicServer` handle is dropped, which also starts shutdown.
async fn maintain_certificates(
    certs: &Certificates,
    reloads: &mut tokio::sync::mpsc::Receiver<Reload>,
) {
    let mut rotate_at = Instant::now() + DEV_ROTATION;
    let mut pem_poll = time::interval_at(Instant::now() + PEM_POLL, PEM_POLL);
    pem_poll.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            // A pair that does not load keeps the old identity and is tried again next time.
            _ = pem_poll.tick(), if certs.has_pem() => {
                let _ = certs.reload_pem(false);
            }
            _ = time::sleep_until(rotate_at), if certs.is_dev() => {
                let delay = if certs.reload().is_ok() { DEV_ROTATION } else { Duration::from_secs(3600) };
                rotate_at = Instant::now() + delay;
            }
            reply = reloads.recv() => match reply {
                Some(reply) => { let _ = reply.send(certs.reload_pem(true)); }
                None => return,
            }
        }
    }
}

struct Listeners {
    listener: TcpListener,
    endpoint: quinn::Endpoint,
    tls: TlsAcceptor,
    certs: Arc<Certificates>,
    permits: Arc<Semaphore>,
    pending_quic: PendingPool,
    pending_tcp: PendingPool,
    queues: Arc<LinkQueues>,
    policy: ControlPolicy,
    handshake_timeout: Duration,
    files: Option<FileRoutes>,
    downloads: Arc<Semaphore>,
    stop: watch::Receiver<bool>,
    tasks: JoinSet<()>,
    sequence: u64,
    counters: Arc<AdmissionCounters>,
}

impl Listeners {
    /// Reserves a pending slot on the listener for `kind`. The connection's
    /// link exists from here on, so the pool can close it before it joins.
    fn admission(&mut self, peer: SocketAddr, kind: TransportKind) -> Option<Admission> {
        let pending = if kind == TransportKind::WebTransport {
            &self.pending_quic
        } else {
            &self.pending_tcp
        };
        let (link, mut io) = pair(kind, true);
        let Some(slot) = pending.admit(peer, &self.permits, &io.shared) else {
            self.counters.refused(kind);
            return None;
        };
        io.admission = Some(slot);
        self.sequence = self.sequence.checked_add(1)?;
        Some(Admission {
            id: ConnId(self.sequence),
            queues: self.queues.clone(),
            policy: self.policy.clone(),
            handshake_timeout: self.handshake_timeout,
            stop: self.stop.clone(),
            counters: self.counters.clone(),
            link,
            io,
        })
    }

    async fn accept(&mut self) {
        loop {
            tokio::select! {
                incoming = self.endpoint.accept() => {
                    let Some(incoming) = incoming else { break };
                    let Some(incoming) = validate_quic_address(incoming) else { continue };
                    if let Some(admission) = self.admission(incoming.remote_address(), TransportKind::WebTransport) {
                        let files = self.files.clone().map(|routes| (routes, self.downloads.clone()));
                        self.tasks.spawn_local(accept_quic(incoming, files, admission));
                    } else {
                        incoming.refuse();
                    }
                }
                stream = self.listener.accept() => {
                    if let Ok((stream, peer)) = stream {
                        if let Some(admission) = self.admission(peer, TransportKind::WebSocket) {
                            let files = self.files.clone().map(|routes| (routes, self.downloads.clone()));
                            self.tasks.spawn_local(accept_tcp(stream, peer, self.tls.clone(), self.certs.clone(), files, admission));
                        }
                    } else {
                        time::sleep(Duration::from_millis(100)).await;
                    }
                }
                _ = self.tasks.join_next(), if !self.tasks.is_empty() => {}
            }
        }
    }
}

pub(super) fn validate_quic_address(incoming: quinn::Incoming) -> Option<quinn::Incoming> {
    if incoming.remote_address_validated() {
        Some(incoming)
    } else {
        let _ = incoming.retry();
        None
    }
}

struct Admission {
    id: ConnId,
    queues: Arc<LinkQueues>,
    policy: ControlPolicy,
    handshake_timeout: Duration,
    stop: watch::Receiver<bool>,
    counters: Arc<AdmissionCounters>,
    link: GameLink,
    io: IoLink,
}

impl Admission {
    fn open(
        self,
        peer: SocketAddr,
        kind: TransportKind,
        max_datagram: usize,
    ) -> Option<(IoLink, ControlPolicy, watch::Receiver<bool>)> {
        self.queues
            .publish(self.id, peer, self.link, &self.io, kind, max_datagram)
            .then_some((self.io, self.policy, self.stop))
    }
}

/// Serves a file on an admitted connection. That is not a match connection, so its pending slot
/// is given back first.
async fn download<T>(admission: Admission, serve: impl Future<Output = T>) {
    let mut stop = admission.stop.clone();
    drop(admission);
    tokio::select! {
        _ = time::timeout(DOWNLOAD_LIMIT, serve) => {}
        _ = stop.changed() => {}
    }
}

/// Runs a match connection, and asks it to close when the server stops.
async fn run_until_stop(
    run: impl Future<Output = ()>,
    shared: &Shared,
    mut stop: watch::Receiver<bool>,
) {
    tokio::pin!(run);
    tokio::select! {
        _ = &mut run => {}
        _ = stop.changed() => {
            shared.request_close(Close::from_code(5), "server shutting down");
            run.await;
        }
    }
}

async fn accept_quic(
    incoming: quinn::Incoming,
    files: Option<(FileRoutes, Arc<Semaphore>)>,
    admission: Admission,
) {
    let deadline = time::Instant::now() + admission.handshake_timeout;
    let request = async |conn| {
        let request = web_transport_quinn::Request::accept(conn).await?;
        if request.url.path() != MATCH_PATH || request.url.query().is_some() {
            if files.is_some() {
                return Ok(Some(Err(request)));
            }
            request.reject(StatusCode::NOT_FOUND).await?;
            return Ok::<_, Error>(None);
        }
        let peer = request.conn().remote_address();
        Ok(Some(Ok((request.ok().await?, peer))))
    };
    let handshake = async {
        // Dropping an unfinished QUIC handshake closes it.
        let conn = match time::timeout_at(deadline, incoming).await? {
            Ok(conn) => conn,
            Err(error) => return Ok(Err(error.into())),
        };
        let request = request(conn.clone());
        tokio::pin!(request);
        let result = time::timeout_at(deadline, &mut request).await;
        if result.is_err() {
            // Before the streams are dropped: their reset would hide the reason.
            conn.close(HANDSHAKE_TIMED_OUT, b"handshake timed out");
        }
        result
    };
    let handshake = tokio::select! {
        result = handshake => result,
        // The pending pool gave this slot to another source.
        _ = admission.io.shared.closing() => return,
    };
    let Ok(handshake) = handshake else {
        admission.counters.timed_out(TransportKind::WebTransport);
        return;
    };
    let (session, peer) = match handshake {
        Ok(Some(Ok(session))) => session,
        Ok(Some(Err(request))) => {
            let Some((routes, downloads)) = files else {
                return;
            };
            return download(admission, serve_session(request, &routes, &downloads)).await;
        }
        _ => return,
    };
    let opened = Instant::now();
    let Some((io, policy, mut stop)) =
        admission.open(peer, TransportKind::WebTransport, datagram_limit(&session))
    else {
        wt::close_session(&session, REFUSED, "connection queue full").await;
        return;
    };
    let control = tokio::select! {
        biased;
        request = io.shared.closing() => Err((request.close, request.reason.as_str())),
        _ = stop.changed() => Err((Close::from_code(5), "server shutting down")),
        streams = time::timeout_at(opened + JOIN_TIMEOUT, session.accept_bi()) => match streams {
            Ok(Ok(streams)) => Ok(streams),
            Ok(Err(error)) => Err((session_close(error), "control stream closed")),
            Err(_) => Err((Close::from_code(2), "control stream timed out")),
        }
    };
    match control {
        Ok(streams) => {
            let shared = io.shared.clone();
            let run = wt::run(session, streams, io, Some(policy), opened);
            run_until_stop(run, &shared, stop).await;
        }
        Err((close, reason)) => {
            io.finish(close);
            wt::close_session(&session, close, reason).await;
        }
    }
}

async fn accept_tcp(
    stream: TcpStream,
    peer: SocketAddr,
    tls: TlsAcceptor,
    certs: Arc<Certificates>,
    files: Option<(FileRoutes, Arc<Semaphore>)>,
    admission: Admission,
) {
    let handshake = async {
        stream.set_nodelay(true)?;
        let mut first = [0];
        if certs.is_dev() && stream.peek(&mut first).await? == 1 && first[0] == b'G' {
            serve_hash(stream, &certs).await?;
            return Ok::<_, Error>(None);
        }
        let mut stream = Prefixed::new(tls.accept(stream).await?);
        if files.is_some() {
            let path = stream.read_request_head().await?;
            if path.as_deref() != Some(WS_PATH) {
                return Ok(Some(Err((stream, path))));
            }
        }
        let socket =
            accept_hdr_async_with_config(stream, check_upgrade, Some(ws::config())).await?;
        Ok(Some(Ok(socket)))
    };
    let handshake = tokio::select! {
        result = time::timeout(admission.handshake_timeout, handshake) => result,
        // The pending pool gave this slot to another source.
        _ = admission.io.shared.closing() => return,
    };
    let Ok(handshake) = handshake else {
        admission.counters.timed_out(TransportKind::WebSocket);
        return;
    };
    let mut socket = match handshake {
        Ok(Some(Ok(socket))) => socket,
        Ok(Some(Err((stream, path)))) => {
            let offset = stream.range_start();
            let Some((routes, downloads)) = files else {
                return;
            };
            return download(
                admission,
                serve_get(stream, path, offset, &routes, &downloads),
            )
            .await;
        }
        _ => return,
    };
    let opened = Instant::now();
    let Some((io, policy, stop)) = admission.open(peer, TransportKind::WebSocket, MAX_DATAGRAM)
    else {
        ws::close_socket(&mut socket, REFUSED, "connection queue full").await;
        return;
    };
    let shared = io.shared.clone();
    let run = ws::run(socket, io, Some(policy), opened);
    run_until_stop(run, &shared, stop).await;
}

#[expect(
    clippy::result_large_err,
    reason = "Tungstenite's callback returns an HTTP response by value"
)]
pub(super) fn check_upgrade(
    request: &Request,
    response: Response,
) -> Result<Response, ErrorResponse> {
    if request.uri().path() == WS_PATH && request.uri().query().is_none() {
        Ok(response)
    } else {
        let mut error = ErrorResponse::new(None);
        *error.status_mut() = StatusCode::NOT_FOUND;
        Err(error)
    }
}

/// A stream that first replays what was read from it: the request head, read here to route
/// the request, is read again by the WebSocket upgrade.
struct Prefixed<S> {
    read: Vec<u8>,
    replayed: usize,
    inner: S,
}

impl<S: tokio::io::AsyncRead + Unpin> Prefixed<S> {
    fn new(inner: S) -> Self {
        Self {
            read: Vec::new(),
            replayed: 0,
            inner,
        }
    }

    /// The first byte a `Range: bytes=<offset>-` header asks for. Any other range is ignored, as
    /// a server may, and gets the whole file.
    fn range_start(&self) -> u64 {
        let head = String::from_utf8_lossy(&self.read);
        super::header(&head, "range")
            .and_then(|range| range.strip_prefix("bytes="))
            .and_then(|range| range.strip_suffix('-'))
            .and_then(|start| start.parse().ok())
            .unwrap_or(0)
    }

    /// Reads up to the end of the request head and returns the path of a `GET`, or `None` for
    /// any other request. Everything read is replayed to the next reader.
    async fn read_request_head(&mut self) -> io::Result<Option<String>> {
        let mut chunk = [0; 1024];
        while !self.read.windows(4).any(|end| end == b"\r\n\r\n") {
            if self.read.len() >= MAX_REQUEST_HEAD {
                return Ok(None);
            }
            let count = self.inner.read(&mut chunk).await?;
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.read.extend_from_slice(&chunk[..count]);
        }
        let line = self.read.split(|&b| b == b'\n').next().unwrap_or_default();
        let line = std::str::from_utf8(line).unwrap_or_default().trim_end();
        let mut words = line.split(' ');
        Ok(
            match (words.next(), words.next(), words.next(), words.next()) {
                (Some("GET"), Some(path), Some("HTTP/1.1" | "HTTP/1.0"), None)
                    if path.starts_with('/') =>
                {
                    Some(path.to_owned())
                }
                _ => None,
            },
        )
    }
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Prefixed<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let this = &mut *self;
        if this.replayed < this.read.len() {
            let count = buf.remaining().min(this.read.len() - this.replayed);
            buf.put_slice(&this.read[this.replayed..this.replayed + count]);
            this.replayed += count;
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for Prefixed<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Answers one HTTPS GET from `routes` and closes the connection. A file starts at `offset`;
/// a small body made for the request is always sent whole.
async fn serve_get<S>(
    mut stream: S,
    path: Option<String>,
    offset: u64,
    routes: &FileRoutes,
    downloads: &Semaphore,
) -> io::Result<()>
where
    S: tokio::io::AsyncWrite + Unpin,
{
    async fn head<S: tokio::io::AsyncWrite + Unpin>(
        stream: &mut S,
        status: &str,
        content_type: &str,
        length: u64,
    ) -> io::Result<()> {
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {length}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
        );
        stalled(stream.write_all(head.as_bytes())).await
    }
    let permit = downloads.try_acquire();
    let reply = match path
        .as_deref()
        .map(|path| routes.resolve(path, permit.is_ok()))
    {
        Some(Ok(reply)) => reply,
        Some(Err(status)) => {
            let status = format!(
                "{} {}",
                status.as_str(),
                status.canonical_reason().unwrap_or("")
            );
            head(&mut stream, &status, "text/plain", 0).await?;
            return stalled(stream.shutdown()).await;
        }
        None => None,
    };
    let file = match &reply {
        Some(FileReply::File { path, .. }) => std::fs::File::open(path).ok(),
        _ => None,
    };
    match reply {
        None if path.is_none() => {
            head(&mut stream, "405 Method Not Allowed", "text/plain", 0).await?
        }
        Some(_) if permit.is_err() => {
            head(&mut stream, "503 Service Unavailable", "text/plain", 0).await?;
        }
        Some(FileReply::Bytes { body, content_type }) => {
            head(&mut stream, "200 OK", content_type, body.len() as u64).await?;
            stalled(stream.write_all(&body)).await?;
        }
        Some(FileReply::File { size, .. }) if file.is_some() => {
            use std::io::Read;
            let mut file = file.expect("checked above");
            if offset > 0 && offset >= size {
                let status = format!("416 Range Not Satisfiable\r\nContent-Range: bytes */{size}");
                head(&mut stream, &status, "text/plain", 0).await?;
                return stalled(stream.shutdown()).await;
            }
            let status = if offset > 0 {
                io::Seek::seek(&mut file, io::SeekFrom::Start(offset))?;
                format!(
                    "206 Partial Content\r\nContent-Range: bytes {offset}-{}/{size}",
                    size - 1
                )
            } else {
                "200 OK\r\nAccept-Ranges: bytes".into()
            };
            let mut left = size - offset;
            head(&mut stream, &status, "application/octet-stream", left).await?;
            let mut chunk = vec![0; 64 * 1024];
            while left > 0 {
                let want = chunk.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                // A local disk read of one chunk: brief beside the network write.
                let count = file.read(&mut chunk[..want])?;
                if count == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                stalled(stream.write_all(&chunk[..count])).await?;
                left -= count as u64;
            }
        }
        _ => head(&mut stream, "404 Not Found", "text/plain", 0).await?,
    }
    stalled(stream.shutdown()).await
}

/// Answers one file request made as a WebTransport session: the body's length as eight
/// big-endian bytes, then the body, down one unidirectional stream. `?offset=<n>` leaves out
/// the first `n` bytes and counts only the rest. The session closes once
/// the client has acknowledged the last byte.
async fn serve_session(
    request: web_transport_quinn::Request,
    routes: &FileRoutes,
    downloads: &Semaphore,
) -> Result<(), Error> {
    let permit = downloads.try_acquire();
    let offset = match request.url.query() {
        None => Some(0),
        Some(query) => query
            .strip_prefix(super::OFFSET_QUERY)
            .and_then(|offset| offset.parse::<u64>().ok()),
    };
    let reply = match offset {
        Some(_) => match routes.resolve(request.url.path(), permit.is_ok()) {
            Ok(reply) => reply,
            Err(status) => {
                drop(permit);
                return Ok(request.reject(status).await?);
            }
        },
        None => None,
    };
    let offset = offset.unwrap_or(0);
    let (mut file, length) = match &reply {
        Some(FileReply::File { path, size }) => match std::fs::File::open(path) {
            Ok(file) => (Some(file), *size),
            Err(_) => {
                drop(permit);
                return Ok(request.reject(StatusCode::NOT_FOUND).await?);
            }
        },
        Some(FileReply::Bytes { body, .. }) => (None, body.len() as u64),
        None => {
            drop(permit);
            return Ok(request.reject(StatusCode::NOT_FOUND).await?);
        }
    };
    let Ok(_permit) = permit else {
        return Ok(request.reject(StatusCode::SERVICE_UNAVAILABLE).await?);
    };
    if offset > 0 && offset >= length {
        drop(_permit);
        return Ok(request.reject(StatusCode::RANGE_NOT_SATISFIABLE).await?);
    }
    if let Some(file) = &mut file {
        io::Seek::seek(file, io::SeekFrom::Start(offset))?;
    }
    let length = length - offset;
    let session = within(request.ok()).await?;
    let mut stream = within(session.open_uni()).await?;
    let sent = async {
        within(stream.write_all(&length.to_be_bytes())).await?;
        if let Some(FileReply::Bytes { body, .. }) = &reply {
            // Shorter than the whole length, which is a `usize`.
            within(stream.write_all(&body[offset as usize..])).await?;
        }
        if let Some(file) = &mut file {
            use std::io::Read;
            let mut chunk = vec![0; 64 * 1024];
            let mut left = length;
            while left > 0 {
                let want = chunk.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                // A local disk read of one chunk: brief beside the network write.
                let count = file.read(&mut chunk[..want])?;
                if count == 0 {
                    return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
                }
                within(stream.write_all(&chunk[..count])).await?;
                left -= count as u64;
            }
        }
        stream.finish()?;
        // Resolves when the client has every byte, or gave up on the stream.
        within(stream.stopped()).await?;
        Ok::<_, Error>(())
    }
    .await;
    if sent.is_err() {
        // A body cut short must not look like its end.
        let _ = stream.reset(1);
    }
    session.close(u32::from(sent.is_err()), b"");
    sent
}

/// One step of a file response over QUIC, which may stall as long as one over TCP.
async fn within<T, E>(step: impl Future<Output = Result<T, E>>) -> Result<T, Error>
where
    E: Into<Error>,
{
    match time::timeout(DOWNLOAD_STALL, step).await {
        Ok(result) => result.map_err(Into::into),
        Err(_) => Err(io::Error::from(io::ErrorKind::TimedOut).into()),
    }
}

async fn stalled(io: impl Future<Output = io::Result<()>>) -> io::Result<()> {
    time::timeout(DOWNLOAD_STALL, io)
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

async fn serve_hash(mut stream: TcpStream, certs: &Certificates) -> io::Result<()> {
    use std::fmt::Write;
    let mut request = [0; 4_096];
    let mut len = 0;
    loop {
        let count = stream.read(&mut request[len..]).await?;
        if count == 0 {
            return Ok(());
        }
        len += count;
        if request[..len].windows(4).any(|end| end == b"\r\n\r\n") {
            break;
        }
    }
    let first = request[..len].split(|&byte| byte == b'\n').next();
    if !matches!(
        first,
        Some(b"GET /cert-hash HTTP/1.1\r" | b"GET /cert-hash HTTP/1.0\r")
    ) {
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
    } else if let Some(hash) = certs.hash() {
        let mut hex = String::with_capacity(64);
        for byte in hash {
            write!(hex, "{byte:02x}").expect("writing to a string cannot fail");
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 64\r\nConnection: close\r\n\r\n").await?;
        stream.write_all(hex.as_bytes()).await?;
    }
    stream.shutdown().await
}

#[cfg(test)]
mod tests;
