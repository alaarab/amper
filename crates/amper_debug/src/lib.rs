//! One opt-in runtime recorder per process. No sockets or clocks on the disabled path.
#![allow(clippy::disallowed_methods)] // Profiling measures wall time outside the simulation.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use web_time::Instant;

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
use native::Bridge;
#[cfg(not(target_arch = "wasm32"))]
mod script;
#[cfg(not(target_arch = "wasm32"))]
use script::Transport;
#[cfg(not(target_arch = "wasm32"))]
pub use script::{ScriptFrame, inspect_statement, script_statement};
#[cfg(target_arch = "wasm32")]
type Transport = Bridge;
#[cfg(target_arch = "wasm32")]
mod browser;
#[cfg(target_arch = "wasm32")]
use browser::Bridge;

pub mod agent;

/// Whether this build may open the debug link. Shipped games must not: the link pauses and edits
/// the game.
pub const LINK: bool = cfg!(any(debug_assertions, feature = "link"));
const LIMIT: usize = 4 * 1024 * 1024;
#[derive(Default)]
struct PacketWriter(Vec<u8>);
impl std::io::Write for PacketWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + b.len() >= LIMIT {
            return Err(std::io::Error::other("packet too large"));
        }
        self.0.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Node {
    pub id: String,
    pub parent: Option<String>,
    pub name: String,
    pub components: Value,
}
#[derive(Serialize, Deserialize, Debug)]
pub struct Edit {
    pub id: String,
    pub path: String,
    pub value: Value,
}
#[derive(Deserialize, Debug)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Command {
    #[cfg(not(target_arch = "wasm32"))]
    Breakpoints {
        points: std::collections::BTreeMap<String, Vec<usize>>,
        #[serde(default)]
        conditions: Value,
    },
    Pause,
    Resume,
    Step,
    StepOver,
    StepOut,
    Evaluate {
        expression: String,
        #[serde(default)]
        frame: usize,
    },
    Edit(Edit),
    History {
        frame: u64,
    },
    Inspect,
    Diagnostics,
    Subscribe {
        every: u64,
    },
    #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
    Agent {
        seq: u64,
        key: String,
        request: agent::Op,
    },
}

#[derive(Default, Serialize, Debug)]
pub struct Monitors {
    pub draws: usize,
    pub entities: usize,
    pub allocations: Option<usize>,
    pub live_bytes: Option<usize>,
    pub peak_bytes: Option<usize>,
    pub sent: u64,
    pub received: u64,
}
#[derive(Serialize, Debug)]
struct Span {
    depth: usize,
    thread: u64,
    name: &'static str,
    start_ns: u64,
    ns: u64,
}
#[derive(Serialize, Debug)]
struct Pass {
    frame: u64,
    name: &'static str,
    source: &'static str,
    ms: f64,
}
#[derive(Default, Serialize, Debug)]
pub struct Frame {
    pub frame: u64,
    pub ns: u64,
    pub interval_ns: u64,
    pub monitors: Monitors,
    scopes: Vec<Span>,
    passes: Vec<Pass>,
    dropped: usize,
}
const MAX_SCOPES: usize = 8192;
static ACTIVE: AtomicU64 = AtomicU64::new(0);
static OWNED: AtomicBool = AtomicBool::new(false);
static THREADS: AtomicU64 = AtomicU64::new(1);
static NEXT: AtomicU64 = AtomicU64::new(1);
thread_local! {
    static THREAD:u64=THREADS.fetch_add(1,Ordering::Relaxed);
    static DEPTH:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};
}
static CURRENT: Mutex<Option<(Instant, Frame)>> = Mutex::new(None);
static GPU: Mutex<Vec<Pass>> = Mutex::new(Vec::new());
pub fn active() -> bool {
    frame_id() != 0
}
pub fn frame_id() -> u64 {
    ACTIVE.load(Ordering::Relaxed)
}
pub struct Scope {
    depth: usize,
    local: std::marker::PhantomData<std::rc::Rc<()>>,
    id: u64,
    name: &'static str,
    start: Instant,
    thread: u64,
}
#[inline]
#[must_use]
pub fn scope(name: &'static str) -> Option<Scope> {
    let id = frame_id();
    if id == 0 {
        return None;
    }
    Some(Scope {
        depth: DEPTH.with(|d| d.replace(d.get() + 1)),
        local: std::marker::PhantomData,
        id,
        name,
        start: Instant::now(),
        thread: THREAD.with(|t| *t),
    })
}
impl Scope {
    /// Lay out CPU stage totals in nanoseconds from this scope's start.
    /// Zero durations are omitted. Overlapping totals stay inside the parent.
    pub fn children(&self, stages: &[(&'static str, u64)]) {
        let elapsed = self.start.elapsed().as_nanos() as u64;
        if let Some((base, f)) = CURRENT.lock().unwrap().as_mut()
            && self.id == f.frame
        {
            let start = self.start.saturating_duration_since(*base).as_nanos() as u64;
            let mut offset = 0_u64;
            for &(name, ns) in stages {
                if ns == 0 {
                    continue;
                }
                // Leave room for the enclosing scope.
                if f.scopes.len() >= MAX_SCOPES - 1 {
                    f.dropped += 1;
                    continue;
                }
                let ns = ns.min(elapsed);
                offset = offset.min(elapsed - ns);
                f.scopes.push(Span {
                    depth: self.depth + 1,
                    thread: self.thread,
                    name,
                    start_ns: start + offset,
                    ns,
                });
                offset += ns;
            }
        }
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        let ns = self.start.elapsed().as_nanos() as u64;
        if let Some((base, f)) = CURRENT.lock().unwrap().as_mut()
            && self.id == f.frame
        {
            if f.scopes.len() < MAX_SCOPES {
                f.scopes.push(Span {
                    depth: self.depth,
                    thread: self.thread,
                    name: self.name,
                    start_ns: self.start.saturating_duration_since(*base).as_nanos() as u64,
                    ns,
                });
            } else {
                f.dropped += 1
            }
        }
    }
}
pub fn network(sent: u64, received: u64) {
    if let Some((_, f)) = CURRENT.lock().unwrap().as_mut() {
        f.monitors.sent += sent;
        f.monitors.received += received;
    }
}
pub fn pass(frame: u64, name: &'static str, ms: f64, gpu: bool) {
    let mut pending = GPU.lock().unwrap();
    if pending.len() < 256 {
        pending.push(Pass {
            frame,
            name,
            ms,
            source: if gpu { "gpu" } else { "cpu" },
        });
    }
}

pub struct Session {
    bridge: Transport,
    history: VecDeque<Frame>,
    capacity: usize,
    paused: bool,
    steps: u32,
    connected: bool,
    refresh: bool,
    diagnostics: bool,
    every: u64,
    index: u64,
    last_start: Option<Instant>,
    #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
    agent: agent::Pending,
}
#[derive(PartialEq, Debug)]
pub enum Action {
    Run,
    Hold,
    Step,
}
impl Session {
    pub fn connect() -> Option<Self> {
        let bridge = Bridge::connect()?;
        Self::with_bridge(bridge)
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn connect_to(port: u16) -> Option<Self> {
        Self::with_bridge(Bridge::dial(port)?)
    }
    fn with_bridge(bridge: Bridge) -> Option<Self> {
        if OWNED.swap(true, Ordering::AcqRel) {
            return None;
        }
        Some(Self {
            every: 30,
            index: 0,
            last_start: None,
            #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
            agent: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            bridge: Transport::new(bridge),
            #[cfg(target_arch = "wasm32")]
            bridge,
            history: VecDeque::new(),
            capacity: 120,
            paused: false,
            steps: 0,
            connected: true,
            refresh: true,
            diagnostics: false,
        })
    }
    /// Collect expensive diagnostics only on an explicit editor request.
    pub fn diagnostics(&mut self, collect: impl FnOnce() -> Value) {
        if std::mem::take(&mut self.diagnostics) {
            let response = serde_json::json!({"v":1,"type":"reply","paused":self.paused,"diagnostics":collect()});
            if serde_json::to_writer(PacketWriter::default(), &response).is_err() {
                self.bridge.send(&serde_json::json!({"v":1,"type":"reply","error":"Snapshot exceeds the 4 MiB packet limit"}));
            } else {
                self.bridge.send(&response)
            }
        }
    }
    pub fn set_capacity(&mut self, n: usize) {
        self.capacity = n.clamp(1, 4096);
        self.history.truncate(self.capacity);
    }
    pub fn begin(&mut self, mut edit: impl FnMut(Edit) -> Result<(), String>) -> Action {
        if !self.connected {
            return Action::Run;
        }
        let Some(lines) = self.bridge.poll() else {
            self.connected = false;
            return Action::Run;
        };
        let late = std::mem::take(&mut *GPU.lock().unwrap());
        self.merge_passes(late);
        self.refresh = false;
        for line in lines {
            let command = serde_json::from_str::<Command>(&line);
            self.refresh |= matches!(
                command,
                Ok(Command::Pause
                    | Command::Resume
                    | Command::Step
                    | Command::Edit(_)
                    | Command::Inspect)
            );
            let result = match command {
                #[cfg(not(target_arch = "wasm32"))]
                Ok(Command::Breakpoints { points, conditions }) => {
                    self.bridge.configure(points, conditions);
                    Ok(())
                }
                Ok(Command::StepOver | Command::StepOut) => {
                    Err("Stop in a native script first".into())
                }
                Ok(Command::Evaluate { expression, frame }) => Err(format!(
                    "Cannot evaluate {} bytes in frame {frame} outside a script stop",
                    expression.len()
                )),
                Ok(Command::Pause) => {
                    self.paused = true;
                    self.steps = 0;
                    Ok(())
                }
                Ok(Command::Resume) => {
                    self.paused = false;
                    self.steps = 0;
                    Ok(())
                }
                Ok(Command::Step) => {
                    self.paused = true;
                    self.steps = self.steps.saturating_add(1);
                    Ok(())
                }
                Ok(Command::Edit(e)) => edit(e),
                Ok(Command::Inspect) => Ok(()),
                Ok(Command::Diagnostics) => {
                    self.diagnostics = true;
                    continue;
                }
                Ok(Command::Subscribe { every }) => {
                    self.every = every;
                    Ok(())
                }
                Ok(Command::History { frame }) => {
                    if let Some(f) = self.history.iter().find(|f| f.frame == frame) {
                        self.bridge
                            .send(&serde_json::json!({"v":1,"type":"history","data":f}));
                        continue;
                    } else {
                        Err("frame expired".into())
                    }
                }
                #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
                Ok(Command::Agent {
                    seq,
                    key,
                    request: op,
                }) => {
                    if !agent::allowed(&key) {
                        self.agent_reply(seq, Err("wrong agent key".into()));
                    } else if let agent::Op::Step { frames, shot } = op {
                        if self.agent.stepping.is_some() || !(1..=36_000).contains(&frames) {
                            self.agent_reply(
                                seq,
                                Err("step 1 to 36000 frames, one step at a time".into()),
                            );
                        } else {
                            self.paused = true;
                            self.steps = frames;
                            self.agent.stepping = Some((seq, shot));
                        }
                    } else {
                        self.agent.ops.push((seq, op));
                    }
                    continue;
                }
                Err(e) => Err(e.to_string()),
            };
            self.bridge.send(&serde_json::json!({"v":1,"type":"reply","error":result.err(),"paused":self.paused}));
        }
        if self.paused && self.steps == 0 {
            #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
            if let Some((seq, _)) = self.agent.stepping.take() {
                let shot = agent::take_result();
                self.agent_reply(
                    seq,
                    shot.transpose()
                        .map(|path| serde_json::json!({ "shot": path })),
                );
            }
            return Action::Hold;
        }
        let frame = NEXT.fetch_add(1, Ordering::Relaxed);
        self.refresh |= self.every != 0 && self.index.is_multiple_of(self.every);
        self.index += 1;
        let start = Instant::now();
        let interval_ns = self
            .last_start
            .replace(start)
            .map_or(0, |last| start.duration_since(last).as_nanos() as u64);
        *CURRENT.lock().unwrap() = Some((
            start,
            Frame {
                frame,
                interval_ns,
                ..Default::default()
            },
        ));
        ACTIVE.store(frame, Ordering::Relaxed);
        if self.paused {
            self.steps -= 1;
            #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
            if self.steps == 0
                && let Some((_, Some(name))) = &self.agent.stepping
            {
                agent::request_shot(name);
            }
            Action::Step
        } else {
            Action::Run
        }
    }
    /// Agent requests received since the last frame, for the client to answer.
    #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
    pub fn agent_ops(&mut self) -> Vec<(u64, agent::Op)> {
        std::mem::take(&mut self.agent.ops)
    }
    /// Answers the agent request `seq`.
    #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
    pub fn agent_reply(&mut self, seq: u64, result: Result<Value, String>) {
        let (data, error) = match result {
            Ok(data) => (data, None),
            Err(error) => (Value::Null, Some(error)),
        };
        self.bridge
            .send(&serde_json::json!({"v":1,"type":"agent","seq":seq,"data":data,"error":error}));
    }
    fn merge_passes(&mut self, late: Vec<Pass>) {
        if late.is_empty() {
            return;
        }
        self.bridge
            .send(&serde_json::json!({"v":1,"type":"passes","passes":late}));
        for pass in late {
            if let Some(f) = self.history.iter_mut().find(|f| f.frame == pass.frame) {
                f.passes.push(pass);
            }
        }
    }
    pub fn finish(&mut self, tree: &[Node], monitors: Monitors) {
        self.sample(Some(tree), monitors)
    }
    pub fn sample(&mut self, tree: Option<&[Node]>, mut monitors: Monitors) {
        if !self.connected {
            return;
        }
        let data = if let Some((start, mut f)) = CURRENT.lock().unwrap().take() {
            ACTIVE.store(0, Ordering::Relaxed);
            f.ns = start.elapsed().as_nanos() as u64;
            monitors.sent = f.monitors.sent;
            monitors.received = f.monitors.received;
            f.monitors = monitors;
            let late;
            (f.passes, late) = std::mem::take(&mut *GPU.lock().unwrap())
                .into_iter()
                .partition(|p| p.frame == f.frame);
            self.merge_passes(late);
            if self.history.len() == self.capacity {
                self.history.pop_back();
            }
            self.history.push_front(f);
            self.history.front()
        } else {
            None
        };
        #[derive(Serialize)]
        struct Packet<'a> {
            v: u8,
            #[serde(rename = "type")]
            kind: &'static str,
            paused: bool,
            data: Option<&'a Frame>,
            tree: Option<&'a [Node]>,
            lost: u64,
        }
        self.bridge.send(&Packet {
            v: 1,
            lost: self.bridge.dropped(),
            kind: if data.is_some() { "frame" } else { "scene" },
            paused: self.paused,
            data,
            tree,
        });
    }
    pub fn refresh(&self) -> bool {
        self.refresh && self.bridge.ready()
    }
    /// Frames left in the current step: 0 while held or running freely.
    pub fn steps_left(&self) -> u32 {
        self.steps
    }
    pub fn connected(&self) -> bool {
        self.connected
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        ACTIVE.store(0, Ordering::Relaxed);
        *CURRENT.lock().unwrap() = None;
        let late = std::mem::take(&mut *GPU.lock().unwrap());
        self.merge_passes(late);
        self.bridge
            .send(&serde_json::json!({"v":1,"type":"end","lost":self.bridge.dropped()}));
        OWNED.store(false, Ordering::Release);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        time::Duration,
    };
    #[test]
    fn protocol_and_scope_budgets() {
        let measure = |n: u32| {
            // wall-clock: real time is the subject of the scope overhead budget.
            let now = Instant::now();
            for _ in 0..n {
                drop(std::hint::black_box(scope("work")));
            }
            now.elapsed() / n
        };
        let off = (0..3).map(|_| measure(100000)).min().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut session = Session::connect_to(listener.local_addr().unwrap().port()).unwrap();
        session.set_capacity(1);
        listener.set_nonblocking(true).unwrap();
        let mut client = (0..2000)
            .find_map(|_| {
                let result = listener.accept().ok();
                if result.is_none() {
                    // wall-clock: poll backoff for local socket readiness.
                    std::thread::sleep(Duration::from_millis(1));
                }
                result
            })
            .expect("accept timed out")
            .0;
        client.set_nodelay(true).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        reader
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(10)))
            .unwrap();
        let mut send = |session: &Session, bytes: &[u8]| {
            client.write_all(bytes).unwrap();
            session.bridge.wait_for_input(bytes.len());
        };
        let mut read = |session: &mut Session| {
            let mut bytes = vec![];
            for _ in 0..500 {
                session.bridge.flush();
                match reader.read_until(b'\n', &mut bytes) {
                    Ok(0) => panic!("unexpected EOF"),
                    Ok(_) => return serde_json::from_slice::<Value>(&bytes).unwrap(),
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(e) => panic!("{e}"),
                }
            }
            panic!("packet timeout")
        };
        assert_eq!(session.begin(|_| unreachable!()), Action::Run);
        send(
            &session,
            b"{\"op\":\"breakpoints\",\"points\":{\"\":[9]}}\n",
        );
        assert_eq!(session.begin(|_| unreachable!()), Action::Run);
        assert_eq!(read(&mut session)["paused"], false);
        script_statement("", 8, || panic!("unmatched line"));
        send(&session, b"{\"op\":\"step\"}\n");
        script_statement("", 9, || {
            vec![ScriptFrame {
                name: "actor".into(),
                source: "scene:9".into(),
                locals: [("speed".into(), "3".into())].into(),
            }]
        });
        assert_eq!(
            read(&mut session)["diagnostics"]["stack"][0]["locals"]["speed"],
            "3"
        );
        assert_eq!(read(&mut session)["paused"], false);
        send(&session, b"{\"op\":\"resume\"}\n");
        script_statement("", 10, Vec::new);
        assert_eq!(read(&mut session)["paused"], true);
        assert_eq!(read(&mut session)["paused"], false);
        script_statement("", 11, || panic!("resumed"));
        let on = measure(2000);
        eprintln!("off {off:?}, on {on:?}");
        assert!(off < Duration::from_nanos(250) && on < Duration::from_micros(5));
        std::thread::spawn(|| {
            let _s = scope("worker");
            let _nested = scope("nested");
        })
        .join()
        .unwrap();
        session.finish(&[], Monitors::default());
        let f = read(&mut session);
        let scopes = &f["data"]["scopes"];
        assert_ne!(scopes[0]["thread"], scopes[2000]["thread"]);
        assert_eq!(scopes[2000]["depth"], 1);
        send(
            &session,
            br#"{"op":"pause"}
{"op":"edit","id":"n","path":"/x","value":7}
bad
"#,
        );
        let mut x = 0;
        assert_eq!(
            session.begin(|e| {
                x = e.value.as_i64().unwrap();
                Ok(())
            }),
            Action::Hold
        );
        assert_eq!(x, 7);
        assert_eq!(read(&mut session)["paused"], true);
        assert!(read(&mut session)["error"].is_null());
        assert!(read(&mut session)["error"].is_string());
        let id = f["data"]["frame"].as_u64().unwrap();
        pass(id, "Opaque", 1.5, true);
        send(
            &session,
            format!("{{\"op\":\"history\",\"frame\":{id}}}\n").as_bytes(),
        );
        assert_eq!(session.begin(|_| unreachable!()), Action::Hold);
        assert_eq!(read(&mut session)["type"], "passes");
        assert_eq!(read(&mut session)["data"]["passes"][0]["ms"], 1.5);
        let large = "x".repeat(LIMIT);
        session.bridge.send(&large);
        assert_eq!(session.bridge.dropped(), 1);
        send(
            &session,
            br#"{"op":"step"}
"#,
        );
        assert_eq!(session.begin(|_| unreachable!()), Action::Step);
        session.finish(&[], Monitors::default());
        assert_eq!(session.history.len(), 1);
        assert_ne!(f["data"]["frame"], session.history[0].frame);
        assert_eq!(session.begin(|_| unreachable!()), Action::Hold);
        send(
            &session,
            br#"{"op":"resume"}
"#,
        );
        assert_eq!(session.begin(|_| unreachable!()), Action::Run);
    }
}
