//! One authoritative match per process. The game owns the serializable world.
use amper_accounts::ticket::{Keys, Verifier};
use amper_core::Rules;
use amper_net::{
    replicate::{Replicate, SessionConfig},
    server::{SeatHost, ServerMatch, rooms},
    transport::*,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{env, fs, io::Write, net::SocketAddr, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::{Instant, timeout},
};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub const JOIN: JoinProtocol = JoinProtocol::new(2, 2, 3, 4);

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Config {
    bind: Option<SocketAddr>,
    admin: Option<SocketAddr>,
    cert: Option<PathBuf>,
    key: Option<PathBuf>,
    keys: Option<PathBuf>,
    game: Option<String>,
    handoff: Option<PathBuf>,
    wait_for_players: Option<bool>,
}

impl Config {
    fn load() -> Result<Self, Error> {
        let mut config: Self = match env::var_os("SERVER_CONFIG") {
            Some(path) => serde_json::from_slice(&fs::read(path)?)?,
            None => Self::default(),
        };
        fn setting<T: std::str::FromStr>(name: &str, field: &mut Option<T>) -> Result<(), Error>
        where
            T::Err: Into<Error>,
        {
            if let Some(value) = env::var_os(name) {
                *field = Some(
                    value
                        .into_string()
                        .map_err(|_| format!("invalid encoding for {name}"))?
                        .parse()
                        .map_err(Into::into)?,
                );
            }
            Ok(())
        }
        setting("SERVER_BIND", &mut config.bind)?;
        setting("SERVER_ADMIN", &mut config.admin)?;
        setting("SERVER_CERT", &mut config.cert)?;
        setting("SERVER_KEY", &mut config.key)?;
        setting("SERVER_KEYS", &mut config.keys)?;
        setting("SERVER_GAME", &mut config.game)?;
        setting("SERVER_HANDOFF", &mut config.handoff)?;
        setting("SERVER_WAIT_FOR_PLAYERS", &mut config.wait_for_players)?;
        Ok(config)
    }
    fn network(&self) -> Result<ServerConfig, Error> {
        let bind = self.bind.unwrap_or("127.0.0.1:9445".parse()?);
        let tls = match (&self.cert, &self.key) {
            (Some(c), Some(k)) => CertificateConfig::pem(c, k),
            (None, None) if bind.ip().is_loopback() => CertificateConfig::dev(),
            _ => return Err("provide SERVER_CERT and SERVER_KEY for external connections".into()),
        };
        let policy = ControlPolicy::without_chat(JOIN.join);
        let policy = match (&self.keys, &self.game) {
            (Some(path), Some(game)) => {
                let keys: Keys = serde_json::from_slice(&fs::read(path)?)?;
                if keys.is_empty() || game.is_empty() || game.len() > 128 {
                    return Err("invalid account settings".into());
                }
                policy.with_accounts(Verifier::new(keys).for_game(game.clone()), Guests::Refuse)
            }
            (None, None) if bind.ip().is_loopback() => policy,
            _ => return Err("provide SERVER_KEYS and SERVER_GAME for external connections".into()),
        };
        Ok(ServerConfig::new(bind, tls, policy))
    }
}

#[derive(Serialize, Deserialize)]
struct Save<R> {
    game: Option<String>,
    generation: u32,
    owners: Vec<Option<i64>>,
    finished: bool,
    world: R,
}

struct Lobby {
    host: SeatHost,
    owners: Vec<Option<i64>>,
    offers: Vec<Option<(ConnId, Duration)>>,
    joins: Vec<ConnId>,
    authenticated: bool,
}

impl Lobby {
    fn forget(&mut self, id: ConnId) {
        if let Some(seat) = self.host.forget(id) {
            self.offers[seat as usize] = None;
        }
        self.joins.retain(|&other| other != id);
    }

    /// Frees the seat `id`'s own sign-in still holds through an earlier connection, and closes that
    /// connection. A dropped connection looks alive until it times out. The same account signed in
    /// elsewhere gives no right to the seat.
    fn take_over<R: Rules, P: Replicate<R>, const U: usize, const X: usize>(
        &mut self,
        m: &mut ServerMatch<R, P, U, X>,
        net: &mut impl ServerTransport,
        id: ConnId,
    ) -> Option<usize> {
        let (seat, old) = (0..self.owners.len()).find_map(|i| {
            let seated = m.seat_link(i as u8).map(|link| link.conn);
            let offered = self.offers[i].map(|(conn, _)| conn);
            let old = seated.or(offered)?;
            net.same_login(old, id).then_some((i, old))
        })?;
        self.forget(old);
        self.offers[seat] = None;
        m.detach(old);
        net.close(old, close_code::REPLACED, "the player connected again");
        Some(seat)
    }

    fn available<R: Rules, P: Replicate<R>, const U: usize, const X: usize>(
        &self,
        m: &ServerMatch<R, P, U, X>,
    ) -> Option<usize> {
        if m.ended_at().is_some() {
            return None;
        }
        self.owners.iter().enumerate().position(|(i, owner)| {
            owner.is_none() && self.offers[i].is_none() && m.seat_link(i as u8).is_none()
        })
    }

    fn pump<R: Rules, P: Replicate<R>, const U: usize, const X: usize>(
        &mut self,
        m: &mut ServerMatch<R, P, U, X>,
        net: &mut impl ServerTransport,
        session: SessionConfig,
        now: Duration,
    ) {
        m.poll(net, now, |m, id, event| match event {
            ServerEvent::Frame(Channel::Control, f) if self.host.is_join(f) => {
                if self.host.seat(id).is_none() && !self.joins.contains(&id) {
                    self.joins.push(id);
                }
            }
            ServerEvent::Frame(Channel::Control, f) if self.host.is_ready(f) => {
                if let Some(seat) = self.host.ready(id) {
                    self.offers[seat as usize] = None;
                    m.attach(id, seat, session, now)
                        .expect("reserved match seat");
                }
            }
            ServerEvent::Closed(_) => self.forget(id),
            _ => {}
        });
        for (index, offer) in self.offers.iter_mut().enumerate() {
            if let Some((id, deadline)) = *offer
                && now >= deadline
            {
                self.host.forget(id);
                net.close(id, close_code::IDLE, "ready timeout");
                *offer = None;
            }
            if let Some(link) = m.seat_link(index as u8)
                && self.owners[index].is_none()
            {
                self.owners[index] = net.player(link.conn).map(|p| p.account);
            }
        }
        let mut joins = std::mem::take(&mut self.joins);
        for id in joins.drain(..) {
            if m.ended_at().is_some() {
                net.close(id, close_code::REFUSED, "match finished");
                continue;
            }
            let account = net.player(id).map(|p| p.account);
            if self.authenticated && account.is_none() {
                net.close(id, close_code::REFUSED, "ticket required");
                continue;
            }
            let existing =
                account.and_then(|_| self.owners.iter().position(|&owner| owner == account));
            let returned = self.take_over(m, net, id);
            let pending = account.is_some()
                && self
                    .offers
                    .iter()
                    .flatten()
                    .any(|&(other, _)| net.player(other).map(|p| p.account) == account);
            let free = self.available(m);
            if !pending && let Some(i) = returned.or(existing).or(free) {
                if self.host.admit(m, id, i as u8).is_some() {
                    self.offers[i] = Some((id, now + Duration::from_secs(10)));
                }
            } else {
                net.close(id, close_code::REFUSED, "seat unavailable");
            }
        }
        self.joins = joins;
        for (id, _) in self.host.flush(net) {
            self.forget(id);
            net.close(id, close_code::REFUSED, "welcome failed");
        }
        if !m.started() && (0..self.owners.len()).all(|i| m.seat_link(i as u8).is_some()) {
            m.start(now);
        }
        m.advance(net, now);
        if m.ended_at().is_some() {
            for offer in &mut self.offers {
                if let Some((id, _)) = offer.take() {
                    self.host.forget(id);
                    net.close(id, close_code::REFUSED, "match finished");
                }
            }
        }
        for closed in m.drain_closed() {
            self.forget(closed.conn);
        }
    }
}

async fn probe(
    mut socket: tokio::net::TcpStream,
    tick: u32,
    players: usize,
    ready: bool,
    counters: amper_net::server::MatchCounters,
) -> std::io::Result<()> {
    let mut buf = [0; 1024];
    let mut n = 0;
    while n < buf.len() && !buf[..n].windows(4).any(|s| s == b"\r\n\r\n") {
        let count = socket.read(&mut buf[n..]).await?;
        if count == 0 {
            return Ok(());
        }
        n += count;
    }
    let (status, body) = if buf.starts_with(b"GET /health ") {
        ("200 OK", "ok\n".into())
    } else if buf.starts_with(b"GET /ready ") {
        if ready {
            ("200 OK", "ready\n".into())
        } else {
            ("503 Service Unavailable", "unavailable\n".into())
        }
    } else if buf.starts_with(b"GET /metrics ") {
        (
            "200 OK",
            format!(
                "amper_match_tick {tick}\namper_players {players}\namper_stalls_total {}\namper_deadline_misses_total {}\n",
                counters.stalls, counters.deadline_misses
            ),
        )
    } else {
        ("404 Not Found", String::new())
    };
    socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await
}

/// Run from a synchronous main. Keep all persistent game state in R.
/// Clients reconnect with fresh input and replication baselines after handoff.
pub fn serve<
    R: Rules + Serialize + DeserializeOwned + PartialEq,
    P: Replicate<R>,
    const U: usize,
    const X: usize,
>(
    mut world: R,
    replication: P,
    seats: usize,
    session: SessionConfig,
) -> Result<(), Error> {
    if !(1..=256).contains(&seats) {
        return Err("invalid seat count".into());
    }
    let config = Config::load()?;
    let generation = session.protocol.generation;
    let mut net = QuicServer::bind(config.network()?)?;
    let mut finished = false;
    let checkpoint = if let Some(path) = &config.handoff {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        Some((tempfile::NamedTempFile::new_in(parent)?, parent.to_owned()))
    } else {
        None
    };
    let mut owners = vec![None; seats];
    if let Some(path) = &config.handoff
        && path.try_exists()?
    {
        let save: Save<R> = serde_json::from_slice(&fs::read(path)?)?;
        if save.game != config.game || save.generation != generation || save.owners.len() != seats {
            return Err("incompatible match checkpoint".into());
        }
        finished = save.finished;
        world = save.world;
        owners = save.owners;
    }
    let mut m = ServerMatch::<R, P, U, X>::created(world, replication, generation, seats);
    if finished {
        m.finish();
    } else if !config.wait_for_players.unwrap_or(false) {
        m.start(Duration::ZERO);
    }
    let mut lobby = Lobby {
        host: SeatHost::new(JOIN, seats),
        owners,
        offers: vec![None; seats],
        joins: Vec::new(),
        authenticated: config.keys.is_some(),
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            #[cfg(unix)]
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
            #[cfg(not(unix))]
            let mut term = std::future::pending::<()>();
            #[cfg(unix)]
            let stop = term.recv();
            #[cfg(not(unix))]
            let stop = &mut term;
            tokio::pin!(stop);
            let admin =
                TcpListener::bind(config.admin.unwrap_or("127.0.0.1:9090".parse()?)).await?;
            println!("{}",serde_json::json!({"bind":net.local_addr(),"admin":admin.local_addr()?,"pin":net.cert_hash(),"tick":m.tick()}));
            let start = Instant::now();
            let mut timer = tokio::time::interval(Duration::from_millis(4));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut probes = tokio::task::JoinSet::new();
            let interrupt = tokio::signal::ctrl_c();
            tokio::pin!(interrupt);
            let mut failure = None;
            let mut admin_rests = start;
            loop {
                tokio::select! {
                    _ = &mut stop => break,
                    result = &mut interrupt => { result?; break },
                    _ = timer.tick() => {
                        // This match is the whole server, so a fault ends both, in order.
                        let pump = || lobby.pump(&mut m, &mut net, session, start.elapsed());
                        if let Err(error) = rooms::contain(std::panic::AssertUnwindSafe(pump)) {
                            failure = Some(error);
                            break;
                        }
                    },
                    Some(_) = probes.join_next() => {},
                    socket = admin.accept(), if probes.len() < 32 && Instant::now() >= admin_rests => {
                        // Out of file descriptors, for example. The match goes on without probes.
                        let socket = match socket {
                            Ok((socket, _)) => socket,
                            Err(error) => {
                                let _ = writeln!(std::io::stderr(), "admin port: {error}");
                                admin_rests = Instant::now() + Duration::from_secs(1);
                                continue;
                            }
                        };
                        let players = (0..seats).filter(|&s| m.seat_link(s as u8).is_some()).count();
                        let ready = lobby.available(&m).is_some();
                        let response = probe(socket, m.tick(), players, ready, *m.counters());
                        probes.spawn(timeout(Duration::from_secs(2), response));
                    }
                }
            }
            if let Some(failure) = failure {
                let offered = lobby.offers.iter().flatten().map(|&(conn, _)| conn);
                for conn in m.connections().chain(offered) {
                    net.close(conn, close_code::ROOM_FAILED, rooms::ROOM_FAILED);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                // The world may be half changed: the last good checkpoint stays as it is.
                return Err(failure.into());
            }
            for s in 0..seats {
                if let Some(link) = m.seat_link(s as u8) {
                    let conn=link.conn;
                    net.close(conn, close_code::SHUTDOWN, "server restarting");
                    m.detach(conn);
                }
            }
            if let (Some(path),Some((mut tmp,parent)))=(config.handoff,checkpoint){
                let bytes = serde_json::to_vec(&Save {
                    game: config.game, generation, owners: lobby.owners,
                    finished: m.ended_at().is_some(), world: m.world(),
                })?;
                let restored: Save<R> = serde_json::from_slice(&bytes)?;
                if &restored.world != m.world() {
                    return Err("match world changed during JSON round trip".into());
                }
                tmp.write_all(&bytes)?;
                tmp.as_file().sync_all()?;
                tmp.persist(path)?;
                // Only Unix can flush a folder. Elsewhere the file's own flush has to do.
                #[cfg(unix)]
                fs::File::open(parent)?.sync_all()?;
                #[cfg(not(unix))]
                drop(parent);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok::<_, Error>(())
        })
}

#[cfg(test)]
mod tests;
