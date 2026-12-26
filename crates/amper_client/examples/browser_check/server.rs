//! `--serve`: one match on a loopback port, WebTransport and WSS, with a dev certificate. It prints
//! one JSON object per line: the port and certificate hash first, then each connection event and,
//! four times a second, where seat 0's unit stands and how long the seat's datagrams paused.
//!
//! For the hidden-tab measurement (`ci/browser-check.sh --long-hidden-seconds`):
//! - `--silent-close SECONDS` sets how long the match keeps a silent seat before it closes it, in
//!   place of the default 5 s, so the measurement can record a long gap.
//! - `--stalls` reads `stall SECONDS` lines from stdin. For that long the server sends the seat's
//!   connection nothing: no snapshot, no chatter. The connection stays open, and the transport's
//!   own pings, which no page script sees, go on. When the first datagram after the stall arrives
//!   the server prints the longest gap between two datagrams that overlapped the stall.
//!
//! The session checks also give it `--stalls`, for `burst KEYFRAMES` lines: the server holds the
//! seat's sends until the match has sent that many keyframes, then sends them all at once, as a
//! path that recovers delivers every keyframe stream opened meanwhile. A seat that stops
//! acknowledging gets a keyframe about every 250 ms, so the count, not the host's speed, decides
//! how many streams reach the page together.

use crate::rules::{self, BOTS, Replicator, SEATS, World};
use amper_client::Error;
use amper_core::{Predicted, Rules};
use amper_net::{
    server::{ServerLoop, ServerMatch},
    transport::{
        AdmissionStats, CertificateConfig, Channel, ConnId, ControlPolicy, QuicServer, SendError,
        ServerConfig, ServerEvent, ServerTransport, TransportStats,
    },
};
use serde_json::json;
use std::{
    io::{BufRead, Write},
    net::{Ipv4Addr, SocketAddr},
    sync::mpsc,
    time::{Duration, Instant},
};

// The kind byte follows a version byte.
const JOIN: u8 = 1;
const LEAVE: u8 = 2;
const CHAT: u8 = 3;
/// `--serve --chatter`: a 1 KiB control frame to the seat four times a second, numbered from zero,
/// as a busy room sends. A client that stops polling must still get every one, in order.
const CHATTER: u8 = 9;

fn say(line: serde_json::Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// The transport with one connection's sends held back, as a stalled path to that client does.
/// Datagrams sent meanwhile are lost. Control frames are delivered when the stall ends, with the
/// held keyframes after them: for a stall the newest only (a later keyframe replaces an earlier
/// one), for a burst every one, in order.
struct Stalled {
    inner: QuicServer,
    conn: Option<ConnId>,
    control: Vec<Vec<u8>>,
    keyframes: Vec<Vec<u8>>,
    /// Holding for a burst of this many keyframes, not for a stall.
    burst: Option<usize>,
}

impl Stalled {
    fn stall(&mut self, conn: ConnId, burst: Option<usize>) {
        self.conn = Some(conn);
        self.burst = burst;
    }

    /// Whether a burst has all its keyframes.
    fn burst_ready(&self) -> bool {
        self.burst
            .is_some_and(|count| self.keyframes.len() >= count)
    }

    fn resume(&mut self) {
        let Some(conn) = self.conn.take() else { return };
        self.burst = None;
        for frame in self.control.drain(..) {
            let _ = self.inner.send_frame(conn, Channel::Control, &frame);
        }
        for frame in self.keyframes.drain(..) {
            let _ = self.inner.send_frame(conn, Channel::Keyframe, &frame);
        }
    }
}

impl ServerTransport for Stalled {
    fn poll(&mut self, sink: &mut dyn FnMut(ConnId, ServerEvent<'_>)) {
        self.inner.poll(sink);
    }
    fn send_datagram(&mut self, conn: ConnId, payload: &[u8]) -> Result<(), SendError> {
        if self.conn == Some(conn) {
            return Ok(());
        }
        self.inner.send_datagram(conn, payload)
    }
    fn send_frame(
        &mut self,
        conn: ConnId,
        channel: Channel,
        payload: &[u8],
    ) -> Result<(), SendError> {
        if self.conn != Some(conn) {
            return self.inner.send_frame(conn, channel, payload);
        }
        match channel {
            Channel::Control => self.control.push(payload.to_vec()),
            Channel::Keyframe => {
                if self.burst.is_none() {
                    self.keyframes.clear();
                }
                self.keyframes.push(payload.to_vec());
            }
        }
        Ok(())
    }
    fn close(&mut self, conn: ConnId, code: u16, reason: &str) {
        self.inner.close(conn, code, reason);
    }
    fn stats(&self, conn: ConnId) -> TransportStats {
        self.inner.stats(conn)
    }
    fn keyframe_pending(&self, conn: ConnId) -> bool {
        self.inner.keyframe_pending(conn)
    }
    fn report_malformed_datagram(&mut self, conn: ConnId) {
        self.inner.report_malformed_datagram(conn);
    }
    fn admission_stats(&self) -> AdmissionStats {
        self.inner.admission_stats()
    }
}

/// A stall of the seat's connection, on the server's clock, and the longest gap so far between
/// two of the seat's datagrams that overlapped it.
struct Stall {
    from: Duration,
    until: Duration,
    gap: Duration,
}

enum Command {
    Stall(Duration),
    Burst(usize),
}

/// `stall SECONDS` and `burst KEYFRAMES` lines from stdin, for `--stalls`.
fn stall_commands() -> mpsc::Receiver<Command> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let stall = line
                .strip_prefix("stall ")
                .and_then(|s| s.trim().parse().ok())
                .filter(|seconds: &f64| seconds.is_finite() && *seconds > 0.0)
                .map(|seconds| Command::Stall(Duration::from_secs_f64(seconds)));
            let burst = line
                .strip_prefix("burst ")
                .and_then(|s| s.trim().parse().ok())
                .filter(|&count: &usize| count > 0)
                .map(Command::Burst);
            if let Some(command) = stall.or(burst)
                && sender.send(command).is_err()
            {
                break;
            }
        }
    });
    receiver
}

pub fn run() -> Result<(), Error> {
    let arguments: Vec<String> = std::env::args().collect();
    let flag = |name: &str| arguments.iter().any(|argument| argument == name);
    let value = |name: &str| {
        let at = arguments.iter().position(|argument| argument == name)?;
        arguments.get(at + 1)
    };
    let silent_close = match value("--silent-close") {
        Some(seconds) => Some(Duration::from_secs(
            seconds
                .parse()
                .map_err(|_| "--silent-close takes whole seconds")?,
        )),
        None => None,
    };
    let stall_commands = flag("--stalls").then(stall_commands);
    let policy = ControlPolicy::new(JOIN, CHAT);
    let bind = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let server = QuicServer::bind(ServerConfig::new(bind, CertificateConfig::dev(), policy))?;
    let mut server = Stalled {
        inner: server,
        conn: None,
        control: Vec::new(),
        keyframes: Vec::new(),
        burst: None,
    };
    let hash = server
        .inner
        .cert_hash()
        .ok_or("the dev certificate has no hash")?;
    say(json!({
        "event": "listening",
        "port": server.inner.local_addr().port(),
        "cert_hash": hash.iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
    }));

    let config = rules::session_config();
    let generation = config.protocol.generation;
    let mut matches = ServerLoop::<World, Replicator, BOTS, 0>::with_capacity(1);
    let mut authority = ServerMatch::new(
        World::new(&rules::BUILT_IN, 1),
        Replicator,
        generation,
        SEATS,
        Duration::ZERO,
    );
    if let Some(close) = silent_close {
        authority.set_timeouts(authority.timeouts().with_close(close));
    }
    matches.insert(authority);
    let start = Instant::now();
    let mut replaced: Vec<ConnId> = Vec::new();
    let mut reported = Duration::ZERO;
    // The seat's connection, its datagram count when last looked at, when that count last rose,
    // and the longest gap between rises since the last report.
    let mut seat: Option<(ConnId, u64, Duration)> = None;
    let mut gap = Duration::ZERO;
    let chatter = flag("--chatter");
    let mut chatter_sent = 0u32;
    let mut stall: Option<Stall> = None;
    let mut previous_step = Duration::ZERO;
    let mut last_movement_tick = 0;
    let mut last_received = None;
    let mut receipts = 0u64;
    let mut last_active = None;
    let mut last_active_tick = 0;
    let mut previous_position = None;
    loop {
        let now = start.elapsed();
        if let Some((conn, count, last)) = &mut seat {
            let received = server.stats(*conn).datagrams_received;
            if received != *count {
                gap = gap.max(now - *last);
                if let Some(stalled) = &mut stall {
                    if *last < stalled.until && now > stalled.from {
                        stalled.gap = stalled.gap.max(now - *last);
                    }
                    // The datagram that ends the gap across the end of the stall.
                    if now >= stalled.until {
                        say(json!({
                            "event": "stall_gap",
                            "from_ms": stalled.from.as_millis() as u64,
                            "gap_ms": stalled.gap.as_millis() as u64,
                        }));
                        stall = None;
                    }
                }
                (*count, *last) = (received, now);
            }
        }
        if server.burst_ready() {
            let keyframes = server.keyframes.len();
            server.resume();
            say(json!({
                "event": "burst_end", "keyframes": keyframes, "server_ms": now.as_millis() as u64,
            }));
        } else if server.conn.is_some()
            && server.burst.is_none()
            && stall.as_ref().is_none_or(|stalled| now >= stalled.until)
        {
            server.resume();
            say(json!({"event": "stall_end"}));
        }
        // A stall or burst asked for while one runs, or with no seat, is dropped: the script
        // spaces them.
        let command = stall_commands
            .as_ref()
            .and_then(|commands| commands.try_recv().ok());
        if let Some(Command::Burst(count)) = command
            && let Some((conn, ..)) = seat.filter(|_| server.conn.is_none())
        {
            server.stall(conn, Some(count));
            say(json!({
                "event": "burst", "keyframes": count, "server_ms": now.as_millis() as u64,
            }));
        }
        if let Some(Command::Stall(length)) = command
            && let Some((conn, _, last)) = seat.filter(|_| server.conn.is_none())
        {
            // No datagram has come since the last stall ended: its gap is still growing.
            if let Some(open) = stall.take() {
                say(json!({
                    "event": "stall_gap", "open": true,
                    "from_ms": open.from.as_millis() as u64,
                    "gap_ms": open.gap.max(now - last).as_millis() as u64,
                }));
            }
            server.stall(conn, None);
            stall = Some(Stall {
                from: now,
                until: now + length,
                gap: Duration::ZERO,
            });
            say(json!({
                "event": "stall", "from_ms": now.as_millis() as u64,
                "ms": length.as_millis() as u64,
            }));
        }
        server.poll(&mut |conn, event| {
            matches.receive(now, conn, &event);
            match event {
                ServerEvent::Opened { .. } => say(json!({"event": "opened", "conn": conn.0})),
                ServerEvent::Frame(Channel::Control, [_, JOIN, ..]) => {
                    let authority = matches.get_mut(generation).expect("the match is running");
                    match authority.attach(conn, 0, config, now) {
                        Ok(old) => {
                            seat = Some((conn, 0, now));
                            replaced.extend(old);
                            say(json!({"event": "joined", "conn": conn.0}));
                        }
                        Err(error) => say(
                            json!({"event": "refused", "conn": conn.0, "why": format!("{error:?}")}),
                        ),
                    }
                }
                ServerEvent::Frame(Channel::Control, [_, LEAVE, ..]) => {
                    say(json!({"event": "leave", "conn": conn.0}));
                }
                ServerEvent::Closed(close) => {
                    say(json!({"event": "closed", "conn": conn.0, "code": close.code}));
                }
                _ => {}
            }
        });
        let authority = matches.get_mut(generation).expect("the match is running");
        let link = authority.seat_link(0);
        let tick_before = authority.tick();
        if let Some(link) = link {
            if last_received
                .replace(link.last_received)
                .is_some_and(|last| last != link.last_received)
            {
                receipts += 1;
            }
            if last_active.replace(link.last_active) != Some(link.last_active) {
                last_active_tick = tick_before;
            }
        }
        let steps = matches.advance(&mut server, now, |_, closed| {
            if let Some(link) = link.filter(|link| link.conn == closed.conn) {
                say(json!({
                    "event": "match_close", "conn": closed.conn.0, "code": closed.cause.code(),
                    "tick": tick_before, "silent_ms": link.silence(now).as_millis() as u64,
                    "previous_silent_ms": link.silence(previous_step).as_millis() as u64,
                }));
            }
        });
        if steps > 0 {
            previous_step = now;
            let world = matches
                .get_mut(generation)
                .expect("the match is running")
                .world();
            let mut unit = rules::Checkpoint::default();
            world.capture(0, &mut unit);
            let position = unit.position();
            if previous_position.is_some_and(|previous| previous != position.y) {
                last_movement_tick = world.tick();
            }
            previous_position = Some(position.y);
        }
        for old in replaced.drain(..) {
            server.close(old, 4, "replaced");
        }
        if now >= reported + Duration::from_millis(250) {
            reported = now;
            let world = matches
                .get_mut(generation)
                .expect("the match is running")
                .world();
            let mut unit = rules::Checkpoint::default();
            world.capture(0, &mut unit);
            let position = unit.position();
            // `gap_ms` is the longest time between two datagrams from the seat since the last
            // line, and `silent_ms` how long ago its newest one came: what a hidden tab's keepalive
            // looks like from here. `datagrams` is how many the seat has sent in all.
            let silent = seat.map_or(Duration::ZERO, |(_, _, last)| now - last);
            if let Some((conn, ..)) = seat.filter(|_| chatter && server.conn.is_none()) {
                let mut body = [0; 1024];
                body[..2].copy_from_slice(&[1, CHATTER]);
                body[2..6].copy_from_slice(&chatter_sent.to_le_bytes());
                match server.send_frame(conn, Channel::Control, &body) {
                    Ok(()) => chatter_sent += 1,
                    Err(error) => {
                        say(
                            json!({"event": "chatter_refused", "sent": chatter_sent, "why": format!("{error:?}")}),
                        );
                        seat = None;
                    }
                }
            }
            say(json!({
                "event": "unit", "tick": world.tick(), "position": [position.x, position.y],
                "gap_ms": gap.as_millis() as u64, "silent_ms": silent.as_millis() as u64,
                "datagrams": seat.map_or(0, |(_, count, _)| count),
                "chatter": chatter_sent, "server_ms": now.as_millis() as u64,
                "active_tick": last_active_tick, "movement_tick": last_movement_tick,
                "receipts": receipts,
            }));
            gap = Duration::ZERO;
        }
        let wait = matches
            .next_deadline()
            .map_or(Duration::from_millis(4), |deadline| {
                deadline.saturating_sub(start.elapsed())
            });
        std::thread::sleep(wait.clamp(Duration::from_millis(1), Duration::from_millis(8)));
    }
}
