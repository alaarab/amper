use amper_client::debug::Node;
use serde::Deserialize;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::{
    collections::VecDeque,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
pub struct Span {
    pub name: String,
    pub thread: u64,
    pub depth: usize,
    pub start_ns: u64,
    pub ns: u64,
}
#[derive(Deserialize)]
pub struct Pass {
    pub frame: u64,
    pub name: String,
    pub source: String,
    pub ms: f64,
}
#[derive(Deserialize)]
pub struct Frame {
    #[serde(skip)]
    pub gap: Option<&'static str>,
    pub frame: u64,
    pub ns: u64,
    pub interval_ns: u64,
    pub scopes: Vec<Span>,
    pub dropped: usize,
    pub passes: Vec<Pass>,
    pub monitors: Value,
}
#[derive(Deserialize)]
pub struct Packet {
    v: u8,
    #[serde(rename = "type")]
    kind: String,
    paused: Option<bool>,
    tree: Option<Vec<Node>>,
    diagnostics: Option<Value>,
    data: Option<Frame>,
    #[serde(default)]
    passes: Vec<Pass>,
    error: Option<String>,
    #[serde(default)]
    lost: u64,
}
pub enum Event {
    Packet(Box<Packet>),

    Closed(String),
}
const LIMIT: u64 = 4 * 1024 * 1024;
fn packet(reader: &mut impl BufRead) -> io::Result<Option<Packet>> {
    let mut line = String::new();
    if reader.take(LIMIT).read_line(&mut line)? == 0 {
        return Ok(None);
    }
    if !line.ends_with('\n') {
        return Err(io::Error::other("Incomplete or oversized packet"));
    }
    let msg: Packet = serde_json::from_str(&line)?;
    if msg.v != 1 {
        return Err(io::Error::other("Unsupported protocol version"));
    }
    if msg.kind == "frame" && msg.data.is_none() {
        return Err(io::Error::other("Missing frame data"));
    }
    Ok(Some(msg))
}
#[derive(Default)]
pub struct Capture {
    pub frames: VecDeque<Frame>,
    pub nodes: Vec<Node>,
    pub diagnostics: Value,
    pub paused: bool,
    pub stopped: bool,
    pub ended: bool,
    pub lost: u64,
    pub logs: VecDeque<(bool, String)>,
    pub errors: usize,
    pub evicted: usize,
    spans: usize,
    skipped: bool,
    loss_gap: bool,
    pub rejection: Option<String>,
}
impl Capture {
    pub fn log(&mut self, error: bool, line: String) {
        if self.logs.len() == 2000 {
            self.logs.pop_front();
        }
        self.errors += usize::from(error);
        self.logs.push_back((error, line));
    }
    pub fn apply(&mut self, mut p: Packet) {
        if let Some(d) = p.diagnostics {
            self.diagnostics = d;
        }
        if let Some(f) = &p.data
            && self.frames.back().is_some_and(|last| last.frame >= f.frame)
        {
            self.log(
                true,
                format!("Ignored duplicate or out-of-order frame #{}", f.frame),
            );
            return;
        }
        self.loss_gap |= p.lost > self.lost;
        self.skipped |= self.stopped && p.data.is_some();
        if p.kind == "reply" {
            self.rejection = p.error.clone()
        }
        self.lost = self.lost.max(p.lost);
        self.ended = p.kind == "end";
        if let Some(paused) = p.paused {
            self.paused = paused
        }
        if let Some(nodes) = p.tree {
            self.nodes = nodes;
        }
        if let Some(error) = p.error {
            self.log(true, error)
        }
        if let Some(mut f) = p.data.filter(|_| !self.stopped) {
            f.gap = if self.skipped && !self.loss_gap {
                Some("Recording stopped")
            } else if self.loss_gap
                || self
                    .frames
                    .back()
                    .is_some_and(|prev| prev.frame.checked_add(1) != Some(f.frame))
            {
                Some("Missing data")
            } else {
                None
            };
            self.skipped = false;
            self.loss_gap = false;
            f.scopes.sort_by_key(|s| (s.thread, s.start_ns));
            p.passes.append(&mut f.passes);
            self.spans += f.scopes.len();
            self.frames.push_back(f);
            while self.frames.len() > 4096 || (self.spans > 500_000 && self.frames.len() > 1) {
                self.spans -= self.frames.pop_front().unwrap().scopes.len();
                self.evicted += 1;
            }
        }
        for pass in p.passes {
            if let Some(frame) = self.frames.iter_mut().rev().find(|f| f.frame == pass.frame)
                && frame.passes.len() < 4096
            {
                frame.passes.push(pass)
            }
        }
    }
    pub fn load(mut input: impl BufRead) -> io::Result<Self> {
        let mut c = Self::default();
        loop {
            match packet(&mut input) {
                Ok(Some(p)) => c.apply(p),
                Ok(None) => break,
                Err(e) if !c.frames.is_empty() => {
                    c.log(
                        true,
                        format!("Stopped after {} frames: {e}", c.frames.len()),
                    );
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        if c.frames.is_empty() {
            return Err(io::Error::other("No frames in recording"));
        }
        if !c.ended {
            c.log(true, "Missing end marker".into())
        }
        c.stopped = true;
        Ok(c)
    }
}

pub struct DebugSession {
    listener: Option<TcpListener>,
    child: Option<Child>,
    web: Option<SyncSender<String>>,
    socket: Option<TcpStream>,
    events: Receiver<Event>,
    sender: SyncSender<Event>,
    deadline: Instant,
    pending: Option<Instant>,
    /// When `inspect_rules` stops waiting for its reply. It doesn't hold up the user's commands.
    quiet: Option<Instant>,
    /// How many of its replies never came since the game last sent something. Each makes the next wait longer, so that a game that
    /// stands still doesn't collect requests.
    lost: u32,
    /// Why the last one had no rules.
    pub trouble: Option<String>,
    /// A snapshot that the user asked for meanwhile. The game answers two at once only once.
    snapshot: bool,
    refresh: Instant,
    output: Arc<Mutex<Output>>,
    drain_deadline: Option<Instant>,
}
#[derive(Default)]
struct Output {
    lines: VecDeque<(bool, String)>,
    dropped: usize,
    closed: u8,
}
impl Output {
    fn push(&mut self, error: bool, line: String) {
        if self.lines.len() >= 2000 {
            self.lines.pop_front();
            self.dropped += 1;
        }
        self.lines.push_back((error, line))
    }
}
fn output(stream: impl Read + Send + 'static, buffer: Arc<Mutex<Output>>, error: bool) {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            match reader.by_ref().take(8192).read_until(b'\n', &mut bytes) {
                Ok(0) => break,
                Err(e) => {
                    buffer.lock().unwrap().push(true, e.to_string());
                    break;
                }
                Ok(_) => {
                    let line = String::from_utf8_lossy(&bytes).trim_end().to_owned();
                    buffer.lock().unwrap().push(error, line);
                }
            }
        }
        buffer.lock().unwrap().closed += 1;
    });
}
fn receive(socket: TcpStream, tx: SyncSender<Event>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(socket);
        let reason = loop {
            match packet(&mut reader) {
                Ok(Some(p)) => {
                    if tx.send(Event::Packet(Box::new(p))).is_err() {
                        return;
                    }
                }
                Ok(None) => break "Game disconnected".into(),
                Err(e) => break e.to_string(),
            }
        };
        let _ = tx.send(Event::Closed(reason));
    });
}
impl DebugSession {
    pub fn browser() -> io::Result<(Self, u16)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let (sender, events) = mpsc::sync_channel(32);
        Ok((
            Self {
                listener: Some(listener),
                child: None,
                web: None,
                socket: None,
                sender,
                events,
                deadline: Instant::now() + Duration::from_secs(90),
                pending: None,
                quiet: None,
                lost: 0,
                trouble: None,
                snapshot: false,
                refresh: Instant::now() + Duration::from_secs(2),
                output: Default::default(),
                drain_deadline: None,
            },
            port,
        ))
    }
    pub fn launch(
        program: &str,
        dir: &std::path::Path,
        scene: &std::path::Path,
    ) -> io::Result<Self> {
        Self::spawn(
            Command::new(std::path::Path::new(program).canonicalize()?)
                .current_dir(dir)
                .env("AMPER_SCENE", scene),
        )
    }
    fn spawn(command: &mut Command) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let mut child = command
            .env(
                "AMPER_DEBUG_PORT",
                listener.local_addr()?.port().to_string(),
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (sender, events) = mpsc::sync_channel(32);
        let pipes = Arc::new(Mutex::new(Output::default()));
        output(child.stdout.take().unwrap(), pipes.clone(), false);
        output(child.stderr.take().unwrap(), pipes.clone(), true);
        Ok(Self {
            child: Some(child),
            web: None,
            listener: Some(listener),
            socket: None,
            events,
            sender,
            deadline: Instant::now() + Duration::from_secs(60),
            pending: None,
            quiet: None,
            lost: 0,
            trouble: None,
            snapshot: false,
            refresh: Instant::now() + Duration::from_secs(15),
            output: pipes,
            drain_deadline: None,
        })
    }
    pub fn status(&self, paused: bool) -> &'static str {
        if self.listener.is_some() {
            return "Connecting…";
        }
        if self.socket.is_none() {
            return "Disconnected";
        }
        if self.overdue() {
            return "Reply overdue";
        }
        if self.pending.is_some() {
            return "Waiting for game";
        }
        if paused { "Paused" } else { "Running" }
    }
    pub fn overdue(&self) -> bool {
        self.socket.is_some() && (self.lost > 0 || self.pending.is_some_and(|t| Instant::now() > t))
    }
    pub fn disconnect(&mut self) {
        if let Some(socket) = self.socket.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
        self.pending = None;
        self.quiet = None;
        self.snapshot = false;
    }
    pub(super) fn native_ready(&self) -> bool {
        self.child.is_some() && self.ready()
    }
    pub(super) fn connected(&self) -> bool {
        self.socket.is_some()
    }
    pub fn ready(&self) -> bool {
        self.socket.is_some() && self.pending.is_none()
    }
    pub fn command(&mut self, cmd: Value) -> io::Result<()> {
        if !self.ready() {
            return Err(io::Error::other("Waiting for game"));
        }
        if self.quiet.is_some() && cmd["op"] == "diagnostics" {
            self.snapshot = true;
        } else {
            self.send(&cmd)?;
        }
        self.pending = Some(Instant::now() + Duration::from_secs(5));
        Ok(())
    }
    /// Ask for the running rules, unless the game still owes an answer. The user's commands can
    /// go out before the reply.
    pub(super) fn inspect_rules(&mut self) -> io::Result<()> {
        if self.ready() && self.quiet.is_none() {
            self.send(&serde_json::json!({"op":"diagnostics"}))?;
            self.quiet = Some(Instant::now() + Duration::from_secs(5 << self.lost.min(6)));
        }
        Ok(())
    }
    fn send(&mut self, cmd: &Value) -> io::Result<()> {
        let line = format!("{cmd}\n");
        if line.len() >= 65536 {
            return Err(io::Error::other("Command too large. Not sent."));
        }
        let result = if let Some(web) = &self.web {
            web.try_send(cmd.to_string()).map_err(io::Error::other)
        } else {
            self.socket.as_mut().unwrap().write_all(line.as_bytes())
        };
        if let Err(e) = result {
            self.disconnect();
            return Err(io::Error::other(format!(
                "Delivery uncertain. Disconnected: {e}"
            )));
        }
        Ok(())
    }
    pub fn poll(&mut self, c: &mut Capture) -> io::Result<bool> {
        if let Some(listener) = &self.listener {
            match listener.accept() {
                Ok((socket, _)) => {
                    socket.set_write_timeout(Some(Duration::from_millis(50)))?;
                    socket.set_read_timeout(Some(Duration::from_secs(60)))?;
                    if self.child.is_none() {
                        // A command of the user can follow a request for the rules at once.
                        let (tx, rx) = mpsc::sync_channel(2);
                        self.web = Some(tx);
                        let stream = socket.try_clone()?;
                        let sender = self.sender.clone();
                        thread::spawn(move || {
                            let reason = websocket(stream, &sender, rx).unwrap_err();
                            let _ = sender.send(Event::Closed(reason.to_string()));
                        });
                    } else {
                        receive(socket.try_clone()?, self.sender.clone());
                    }
                    self.socket = Some(socket);
                    self.listener = None;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
        for event in self.events.try_iter().take(64) {
            match event {
                Event::Packet(mut p) => {
                    self.lost = 0;
                    if p.kind == "reply" {
                        // Other replies that can come first have no diagnostics. The game leaves
                        // out `paused` where a snapshot is too large.
                        if self.quiet.is_some() && (p.diagnostics.is_some() || p.paused.is_none()) {
                            self.quiet = None;
                            p.kind = "rules".into();
                            // It is asked four times a second, but logged only once.
                            let error = p.error.take();
                            if error != self.trouble {
                                p.error.clone_from(&error);
                                self.trouble = error;
                            }
                        } else {
                            self.pending = None;
                        }
                    }
                    c.apply(*p)
                }

                Event::Closed(reason) => {
                    self.socket = None;
                    c.log(!c.ended, reason)
                }
            }
        }
        if self.quiet.is_some_and(|t| Instant::now() > t) {
            self.quiet = None;
            self.lost += 1;
        }
        if self.quiet.is_none() && self.socket.is_some() && std::mem::take(&mut self.snapshot) {
            self.send(&serde_json::json!({"op":"diagnostics"}))?;
        }
        let (lines, dropped, closed) = {
            let mut out = self.output.lock().unwrap();
            (
                std::mem::take(&mut out.lines),
                std::mem::take(&mut out.dropped),
                out.closed,
            )
        };
        for (error, line) in lines {
            c.log(error, line)
        }
        if dropped > 0 {
            c.log(
                true,
                format!("Output overflow: {dropped} earlier lines discarded"),
            )
        }
        // Keep the idle connection alive without advancing a paused simulation.
        if c.paused && self.ready() && Instant::now() > self.refresh {
            self.refresh =
                Instant::now() + Duration::from_secs(if self.web.is_some() { 2 } else { 15 });
            self.command(serde_json::json!({"op":"inspect"}))?;
        }
        if self.listener.is_some() && Instant::now() > self.deadline {
            self.listener = None;
            c.log(true, "Game connection timed out".into());
        }
        if self.socket.is_none()
            && let Some(child) = &mut self.child
            && let Some(status) = child.try_wait()?
        {
            if closed < 2 {
                let deadline = self
                    .drain_deadline
                    .get_or_insert_with(|| Instant::now() + Duration::from_secs(2));
                if Instant::now() < *deadline {
                    return Ok(true);
                }
                c.log(true, "Output drain timed out".into());
            }
            c.log(!status.success(), status.to_string());
            return Ok(false);
        }
        Ok(self.child.is_some() || self.socket.is_some() || self.listener.is_some())
    }
}
impl Drop for DebugSession {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket {
            let _ = socket.shutdown(Shutdown::Both);
        }
        let Some(child) = &mut self.child else { return };
        let _ = child.kill();
        for _ in 0..50 {
            if !matches!(child.try_wait(), Ok(None)) {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_client::debug::{Action, Session};
    use serde_json::json;

    #[test]
    fn test_game() {
        if std::env::var_os("AMPER_TEST_CHILD").is_none() {
            return;
        }
        let mut session = Session::connect().unwrap();
        let mut health = 80;
        let mut tick = 0;
        println!("game online");
        for _ in 0..2000 {
            let action = session.begin(|edit| {
                if edit.id != "entity-1" || edit.path != "/stats/health" {
                    return Err("Unknown property".into());
                }
                health = edit.value.as_i64().ok_or("Expected integer")?;
                Ok(())
            });
            session.diagnostics(|| {
                let rules = amper_edit::rules::Snapshot {
                    version: amper_edit::rules::Version::BuiltIn,
                    problems: vec![],
                    world: vec![("health".into(), health.to_string())],
                };
                json!({"rules": rules})
            });
            if action != Action::Hold {
                tick += 1
            }
            if action != Action::Hold || session.refresh() {
                session.finish(
                    &[Node {
                        id: "entity-1".into(),
                        name: "Entity".into(),
                        parent: None,
                        components: json!({"stats":{"health":health},"tick":tick}),
                    }],
                    Default::default(),
                );
            }
            // wall-clock: poll backoff for the child command loop, bounded above.
            thread::sleep(Duration::from_millis(3));
        }
        panic!("test game deadline exceeded")
    }
    fn await_packet(live: &mut DebugSession, c: &mut Capture, done: impl Fn(&Capture) -> bool) {
        for _ in 0..400 {
            assert!(live.poll(c).unwrap());
            if live.ready() && done(c) {
                return;
            }
            // wall-clock: poll backoff for nonblocking TCP events, bounded above.
            thread::sleep(Duration::from_millis(5));
        }
        panic!("timeout waiting for game: {:?}", c.logs)
    }
    #[test]
    fn running_rules_reach_the_script_panel() {
        use std::path::Path;
        let mut debugger = super::super::Debugger::new(Path::new("."), Path::new("scene.json"));
        let mut live = DebugSession::spawn(
            Command::new(std::env::current_exe().unwrap())
                .args(["editor::debugger::wire::tests::test_game", "--nocapture"])
                .env("AMPER_TEST_CHILD", "1"),
        )
        .unwrap();
        await_packet(&mut live, &mut debugger.capture, |c| !c.nodes.is_empty());
        debugger.live = Some(live);
        debugger.script.set(true);
        debugger.script.inspecting_rules.set(true);
        debugger.inspect_rules();
        await_packet(
            debugger.live.as_mut().unwrap(),
            &mut debugger.capture,
            |c| !c.diagnostics["rules"].is_null(),
        );
        debugger.inspect_rules();
        assert!(!debugger.capture.paused);
        let data = debugger.script.rules.take().unwrap();
        assert_eq!(data.version, amper_edit::rules::Version::BuiltIn);
        assert_eq!(data.world, [("health".into(), "80".into())]);
        debugger.script.rules.replace(Some(data));
        debugger.live = None;
        debugger.inspect_rules();
        assert!(debugger.script.rules.borrow().is_none());
    }

    #[test]
    fn asking_for_rules_leaves_the_users_commands_alone() {
        use std::path::Path;
        let mut debugger = super::super::Debugger::new(Path::new("."), Path::new("scene.json"));
        let mut live = DebugSession::spawn(
            Command::new(std::env::current_exe().unwrap())
                .args(["editor::debugger::wire::tests::test_game", "--nocapture"])
                .env("AMPER_TEST_CHILD", "1"),
        )
        .unwrap();
        await_packet(&mut live, &mut debugger.capture, |c| !c.nodes.is_empty());
        debugger.live = Some(live);
        debugger.script.set(true);
        debugger.script.inspecting_rules.set(true);
        let wait = |d: &mut super::super::Debugger, done: &dyn Fn(&Capture) -> bool| {
            await_packet(d.live.as_mut().unwrap(), &mut d.capture, done);
        };
        // The reason why an edit was refused stays through the next look at the rules.
        let edit = json!({"op":"edit","id":"missing","path":"/stats","value":37});
        debugger.live.as_mut().unwrap().command(edit).unwrap();
        wait(&mut debugger, &|c| c.rejection.is_some());
        debugger.inspect_rules();
        wait(&mut debugger, &|c| !c.diagnostics["rules"].is_null());
        assert!(debugger.capture.rejection.is_some());
        // A command right behind the request is accepted, and both get their answer.
        for (op, paused) in [("pause", true), ("resume", false)] {
            debugger.capture.diagnostics = Value::Null;
            debugger.last_rules = None;
            debugger.inspect_rules();
            let live = debugger.live.as_mut().unwrap();
            assert!(live.quiet.is_some());
            live.command(json!({"op":op})).unwrap();
            assert!(!live.ready());
            wait(&mut debugger, &|c| {
                c.paused == paused && !c.diagnostics["rules"].is_null()
            });
            assert!(debugger.live.as_ref().unwrap().quiet.is_none());
        }
        // So does a snapshot, which waits for the first reply.
        debugger.last_rules = None;
        debugger.inspect_rules();
        debugger.command(json!({"op":"diagnostics"}));
        assert!(debugger.capture.diagnostics.is_null());
        wait(&mut debugger, &|c| !c.diagnostics["rules"].is_null());
        let live = debugger.live.as_mut().unwrap();
        assert!(live.quiet.is_none() && !live.snapshot);
    }

    /// "Refresh" and "Disconnect" have the same place.
    #[test]
    fn a_click_refreshes_or_disconnects() {
        use super::super::{Bounds, Debugger, EditorPanel, PanelCx, Vec2};
        let game = TcpListener::bind("127.0.0.1:0").unwrap();
        for lost in [0, 1] {
            let (mut live, _) = DebugSession::browser().unwrap();
            live.listener = None;
            live.socket = Some(TcpStream::connect(game.local_addr().unwrap()).unwrap());
            live.lost = lost;
            let path = std::path::Path::new("scene.json");
            let mut debugger = Debugger::new(std::path::Path::new("."), path);
            debugger.open = true;
            debugger.live = Some(live);
            debugger.show(
                &mut PanelCx {
                    resource_bounds: None,
                    scene: &mut amper_edit::JsonScene::new(path.into(), Default::default()),
                    editor: &mut Default::default(),
                    frame: &mut Default::default(),
                    cursor: Some(Vec2::new(500., 45.)),
                    pressed: true,
                    held: false,
                    released: false,
                    focused: &mut false,
                    keys: &[],
                    wheel: 0.,
                },
                Bounds {
                    x: 0.,
                    y: 0.,
                    width: 1100.,
                    height: 400.,
                },
            );
            let live = debugger.live.unwrap();
            assert_eq!(live.connected(), lost == 0);
            assert_eq!(live.pending.is_some(), lost == 0);
            assert_eq!(debugger.capture.errors, lost as usize);
        }
    }

    #[test]
    fn a_lost_reply_blocks_nothing() {
        let mut live = DebugSession::spawn(
            Command::new(std::env::current_exe().unwrap())
                .args(["editor::debugger::wire::tests::test_game", "--nocapture"])
                .env("AMPER_TEST_CHILD", "1"),
        )
        .unwrap();
        let mut c = Capture::default();
        await_packet(&mut live, &mut c, |c| !c.nodes.is_empty());
        // The game never got this one. A snapshot of the user waits behind it.
        // wall-clock: epoch for a wait that is not over.
        live.quiet = Some(Instant::now() + Duration::from_secs(60));
        live.command(json!({"op":"diagnostics"})).unwrap();
        live.poll(&mut c).unwrap();
        assert!(live.snapshot && !live.ready());
        // wall-clock: epoch for a wait that is over.
        live.quiet = Some(Instant::now() - Duration::from_secs(1));
        live.poll(&mut c).unwrap();
        assert!(live.lost == 1 && live.overdue() && !live.snapshot);
        await_packet(&mut live, &mut c, |c| !c.diagnostics["rules"].is_null());
        assert!(!live.overdue());
        // The rules are asked for again, and Pause works.
        c.diagnostics = Value::Null;
        live.inspect_rules().unwrap();
        live.command(json!({"op":"pause"})).unwrap();
        await_packet(&mut live, &mut c, |c| {
            c.paused && !c.diagnostics["rules"].is_null()
        });
    }

    #[test]
    fn a_snapshot_that_is_too_large_is_logged_once() {
        let (mut live, _) = DebugSession::browser().unwrap();
        let mut c = Capture::default();
        let mut reply = |live: &mut DebugSession, packet: Value| {
            // wall-clock: epoch for a wait that is not over.
            live.quiet = Some(Instant::now() + Duration::from_secs(60));
            let packet = serde_json::from_value(packet).unwrap();
            live.sender.send(Event::Packet(Box::new(packet))).unwrap();
            live.poll(&mut c).unwrap();
            c.errors
        };
        let large = json!({"v":1,"type":"reply","error":"Snapshot exceeds the 4 MiB packet limit"});
        for _ in 0..5 {
            assert_eq!(reply(&mut live, large.clone()), 1);
            assert!(live.trouble.as_ref().unwrap().contains("4 MiB"));
        }
        let good = json!({"v":1,"type":"reply","paused":false,"diagnostics":{"rules":null}});
        assert_eq!(reply(&mut live, good), 1);
        assert!(live.trouble.is_none());
        assert_eq!(reply(&mut live, large), 2);
    }

    #[test]
    fn launch_pause_edit_step_resume() {
        let mut live = DebugSession::spawn(
            Command::new(std::env::current_exe().unwrap())
                .args(["editor::debugger::wire::tests::test_game", "--nocapture"])
                .env("AMPER_TEST_CHILD", "1"),
        )
        .unwrap();
        let mut c = Capture::default();
        await_packet(&mut live, &mut c, |c| !c.nodes.is_empty());
        live.command(json!({"op":"pause"})).unwrap();
        await_packet(&mut live, &mut c, |c| c.paused);
        // wall-clock: epoch for an immediately due refresh.
        live.refresh = Instant::now();
        assert!(live.poll(&mut c).unwrap());
        // wall-clock: epoch for an already overdue command.
        live.pending = Some(Instant::now() - Duration::from_secs(1));
        assert_eq!(live.status(true), "Reply overdue");
        await_packet(&mut live, &mut c, |c| c.paused);
        live.command(json!({"op":"edit","id":"missing","path":"/stats","value":37}))
            .unwrap();
        await_packet(&mut live, &mut c, |c| c.rejection.is_some());
        assert!(c.paused);
        live.command(json!({"op":"edit","id":"entity-1","path":"/stats/health","value":37}))
            .unwrap();
        await_packet(&mut live, &mut c, |c| {
            c.nodes[0].components["stats"]["health"] == 37
        });
        let tick = c.nodes[0].components["tick"].as_u64().unwrap();
        live.command(json!({"op":"step"})).unwrap();
        await_packet(&mut live, &mut c, |c| {
            c.nodes[0].components["tick"] == tick + 1
        });
        assert!(c.paused);
        live.command(json!({"op":"resume"})).unwrap();
        await_packet(&mut live, &mut c, |c| !c.paused);
        assert!(c.logs.iter().any(|(_, s)| s.contains("game online")));
        assert!(
            live.command(json!({"op":"edit","value":"a".repeat(65536)}))
                .is_err()
        );
        assert!(live.ready());
        live.socket
            .as_ref()
            .unwrap()
            .shutdown(Shutdown::Write)
            .unwrap();
        assert!(
            live.command(json!({"op":"inspect"}))
                .unwrap_err()
                .to_string()
                .contains("uncertain")
        );
        assert!(!live.ready());
    }
    #[test]
    fn overflow_keeps_terminal_error() {
        let mut out = Output::default();
        for _ in 0..2100 {
            out.push(false, String::new())
        }
        out.push(true, "final error".into());
        assert_eq!(out.dropped, 101);
        assert_eq!(out.lines.back().unwrap().1, "final error");
    }
    #[test]
    fn gaps_and_collection_breaks_are_distinct() {
        let mut c = Capture::default();
        let sample = |id: u64| {
            serde_json::from_value(json!({"v":1,"type":"frame","data":{"frame":id,"ns":11,"interval_ns":12,"scopes":[],"dropped":0,"passes":[],"monitors":{}}})).unwrap()
        };
        c.apply(sample(1));
        c.apply(sample(4));
        c.stopped = true;
        c.apply(sample(5));
        c.stopped = false;
        c.apply(sample(6));
        assert_eq!(c.frames.len(), 3);
        assert_eq!(c.frames[1].gap, Some("Missing data"));
        assert_eq!(c.frames[2].gap, Some("Recording stopped"));
    }
    #[test]
    fn recording_joins_late_pass_and_detects_loss() {
        let data = concat!(
            r#"{"v":1,"type":"frame","data":{"frame":5,"ns":22,"interval_ns":0,"scopes":[],"dropped":0,"passes":[],"monitors":{}}}"#,
            "\n",
            r#"{"v":1,"type":"passes","passes":[{"frame":5,"source":"gpu","ms":0.6,"name":"Post"}]}"#,
            "\n",
            r#"{"v":1,"type":"end","lost":2}"#,
            "\n"
        );
        let c = Capture::load(data.as_bytes()).unwrap();
        assert_eq!(c.frames[0].passes[0].name, "Post");
        assert_eq!(c.lost, 2);
        assert!(c.ended);
        let partial = Capture::load(data.trim_end().as_bytes()).unwrap();
        assert!(!partial.ended);
        assert_eq!(partial.frames.len(), 1);
        assert!(partial.errors > 0);
        assert!(Capture::load(&b"bad"[..]).is_err());
    }
}

#[allow(clippy::result_large_err)] // Tungstenite fixes the callback error type to an HTTP response.
fn websocket(stream: TcpStream, tx: &SyncSender<Event>, rx: Receiver<String>) -> io::Result<()> {
    use tungstenite::{
        Message,
        handshake::server::{Request, Response},
        protocol::WebSocketConfig,
    };
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let limit = Some(LIMIT as usize);
    let config = WebSocketConfig::default()
        .max_message_size(limit)
        .max_frame_size(limit);
    let mut ws = tungstenite::accept_hdr_with_config(
        stream,
        |req: &Request, res: Response| {
            let host = req
                .headers()
                .get("origin")
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.strip_prefix("http://"))
                .and_then(|s| s.split(':').next());
            if req.uri().path() == "/amper" && matches!(host, Some("localhost" | "127.0.0.1")) {
                Ok(res)
            } else {
                Err(tungstenite::http::Response::builder()
                    .status(403)
                    .body(None)
                    .unwrap())
            }
        },
        Some(config),
    )
    .map_err(|e| io::Error::other(e.to_string()))?;
    ws.get_mut()
        .set_read_timeout(Some(Duration::from_millis(10)))?;
    loop {
        if let Ok(cmd) = rx.try_recv() {
            ws.send(Message::text(cmd)).map_err(io::Error::other)?;
        }
        match ws.read() {
            Ok(Message::Text(line)) => {
                if line.contains('\n') {
                    return Err(io::Error::other(
                        "Expected one packet per WebSocket message",
                    ));
                }
                let mut bytes = line.to_string();
                bytes.push('\n');
                let p = packet(&mut bytes.as_bytes())?
                    .ok_or_else(|| io::Error::other("Empty message"))?;
                tx.send(Event::Packet(Box::new(p)))
                    .map_err(|_| io::Error::other("Editor closed"))?;
                ws.send(Message::text(r#"{"op":"ack"}"#))
                    .map_err(io::Error::other)?;
            }
            Ok(Message::Close(_)) => return Err(io::Error::other("Browser disconnected")),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) => {}
            Err(e) => return Err(io::Error::other(e)),
        }
    }
}
#[test]
fn browser_exchange() {
    use tungstenite::{Message, client::IntoClientRequest};
    let (mut live, port) = DebugSession::browser().unwrap();
    let peer = thread::spawn(move || {
        let mut req = format!("ws://127.0.0.1:{port}/amper")
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert("origin", "http://localhost:8000".parse().unwrap());
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let (mut ws, _) = tungstenite::client(req, stream).unwrap();
        ws.send(Message::text(r#"{"v":1,"type":"reply","paused":true}"#))
            .unwrap();
        assert_eq!(ws.read().unwrap().into_text().unwrap(), r#"{"op":"ack"}"#);
        assert_eq!(
            ws.read().unwrap().into_text().unwrap(),
            r#"{"op":"resume"}"#
        );
    });
    let mut c = Capture::default();
    for _ in 0..300 {
        live.poll(&mut c).unwrap();
        if c.paused {
            break;
        }
        thread::sleep(Duration::from_millis(5))
    }
    assert!(c.paused);
    live.command(serde_json::json!({"op":"resume"})).unwrap();
    peer.join().unwrap();
}

#[test]
fn frame_ids_stay_sorted() {
    let mut c = Capture::default();
    for id in [2, 1, 2, 3] {
        c.apply(serde_json::from_value(serde_json::json!({"type":"frame","v":1,"data":{"frame":id,"ns":0,"interval_ns":0,"scopes":[],"passes":[],"dropped":0,"monitors":{}}})).unwrap());
    }
    assert_eq!(c.frames.iter().map(|f| f.frame).collect::<Vec<_>>(), [2, 3]);
    assert_eq!(c.errors, 2);
}
