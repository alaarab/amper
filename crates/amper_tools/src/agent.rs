//! `amper agent`: an MCP server on standard input and output that runs one game for an agent.
//!
//! The person who starts it names the game. The agent can only start and stop that game and talk
//! to it over the debug link; it gets no shell and writes only into the run folder.
#![allow(clippy::disallowed_methods)] // Timeouts of an outside process use wall time.
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

type Fail = String;
const LOG_LINES: usize = 2000;
const PACKET: u64 = 4 * 1024 * 1024;
const REPLY: Duration = Duration::from_secs(30);
/// A contact sheet's most frames, and each frame's width on it.
const SHEET: usize = 12;
const SHEET_WIDTH: u32 = 480;

/// Runs `amper agent`, the server that lets an agent start and play one game.
pub fn run(args: &[String]) -> Result<(), Fail> {
    let mut dir = None;
    let mut rest = args;
    loop {
        match rest {
            [flag, value, tail @ ..] if flag == "--dir" => {
                dir = Some(PathBuf::from(value));
                rest = tail;
            }
            [flag, tail @ ..] if flag == "--" => {
                rest = tail;
                break;
            }
            _ => break,
        }
    }
    let [program, game_args @ ..] = rest else {
        return Err("usage: amper agent [--dir DIR] -- GAME [ARGS...]".into());
    };
    let dir = dir.unwrap_or_else(|| PathBuf::from("agent-runs"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut agent = Agent {
        program: std::path::absolute(program).map_err(|e| e.to_string())?,
        args: game_args.to_vec(),
        dir: dir.canonicalize().map_err(|e| e.to_string())?,
        game: None,
        runs: 0,
    };
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = agent.message(&line) {
            writeln!(out, "{reply}")
                .and_then(|()| out.flush())
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

struct Agent {
    program: PathBuf,
    args: Vec<String>,
    dir: PathBuf,
    game: Option<Game>,
    runs: u32,
}

/// A running game. Dropping it ends the process.
struct Game {
    child: Child,
    socket: TcpStream,
    messages: mpsc::Receiver<Value>,
    key: String,
    seq: u64,
    dir: PathBuf,
    logs: Arc<Mutex<VecDeque<String>>>,
    frame: Value,
    scene: Value,
    /// Every request that changed the game, so a failure can be run again.
    history: Vec<Value>,
}

impl Drop for Game {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn collect(pipe: impl Read + Send + 'static, logs: Arc<Mutex<VecDeque<String>>>) {
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).split(b'\n').map_while(Result::ok) {
            let mut line = String::from_utf8_lossy(&line).into_owned();
            line.truncate(line.floor_char_boundary(2000));
            let mut logs = logs.lock().unwrap();
            if logs.len() == LOG_LINES {
                logs.pop_front();
            }
            logs.push_back(line);
        }
    });
}

/// 32 hexadecimal digits from the system's random hasher keys.
fn one_time_key() -> String {
    use std::hash::{BuildHasher, Hasher};
    (0..2)
        .map(|_| {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u32(std::process::id());
            format!("{:016x}", hasher.finish())
        })
        .collect()
}

impl Game {
    fn start(
        program: &Path,
        args: &[String],
        dir: PathBuf,
        seed: Option<u64>,
    ) -> Result<Self, Fail> {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let key = one_time_key();
        let mut command = Command::new(program);
        command
            .args(args)
            .env("AMPER_DEBUG_PORT", port.to_string())
            .env("AMPER_AGENT_KEY", &key)
            .env("AMPER_AGENT_DIR", &dir)
            .env("AMPER_PROFILE_DIR", dir.join("profile"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(seed) = seed {
            command.env("AMPER_AGENT_SEED", seed.to_string());
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("{}: {e}", program.display()))?;
        let logs = Arc::new(Mutex::new(VecDeque::new()));
        collect(child.stdout.take().unwrap(), logs.clone());
        collect(child.stderr.take().unwrap(), logs.clone());
        let deadline = Instant::now() + Duration::from_secs(120);
        let socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    let _ = child.kill();
                    return Err(e.to_string());
                }
            }
            let ended = child.try_wait().ok().flatten();
            if ended.is_some() || Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                let tail = tail(&logs, 20);
                return Err(match ended {
                    Some(status) => {
                        format!("the game exited with {status} before connecting\n{tail}")
                    }
                    None => format!(
                        "the game did not connect in 2 minutes; is it a development build?\n{tail}"
                    ),
                });
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let reader = (|| {
            socket.set_nonblocking(false)?;
            socket.set_nodelay(true)?;
            socket.set_write_timeout(Some(REPLY))?;
            socket.try_clone()
        })();
        let reader = match reader {
            Ok(reader) => reader,
            Err(e) => {
                let _ = child.kill();
                return Err(e.to_string());
            }
        };
        let (send, messages) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            loop {
                let mut line = String::new();
                match reader.by_ref().take(PACKET + 1).read_line(&mut line) {
                    Ok(n) if n > 0 && line.ends_with('\n') => {}
                    _ => return,
                }
                if let Ok(message) = serde_json::from_str(&line)
                    && send.send(message).is_err()
                {
                    return;
                }
            }
        });
        let mut game = Self {
            child,
            socket,
            messages,
            key,
            seq: 0,
            dir,
            logs,
            frame: Value::Null,
            scene: Value::Null,
            history: Vec::new(),
        };
        // Proves the game was built with the agent link, and holds it on its first frame.
        game.ask(json!({"do": "step", "frames": 1}), Duration::from_secs(120))
            .map_err(|e| format!("{e}\nBuild the game with amper_client's `agent` feature in a development profile."))?;
        Ok(game)
    }

    fn send(&mut self, message: &Value) -> Result<(), Fail> {
        writeln!(self.socket, "{message}").map_err(|_| self.gone())
    }

    fn gone(&mut self) -> Fail {
        std::thread::sleep(Duration::from_millis(200));
        let status = self.child.try_wait().ok().flatten();
        format!(
            "the game {}\n{}",
            status.map_or("closed its connection".into(), |s| format!(
                "ended with {s}"
            )),
            tail(&self.logs, 30)
        )
    }

    fn ask(&mut self, request: Value, timeout: Duration) -> Result<Value, Fail> {
        self.seq += 1;
        let seq = self.seq;
        if matches!(
            request["do"].as_str(),
            Some("step" | "input" | "click" | "act")
        ) {
            self.history.push(request.clone());
        }
        let message = json!({"op": "agent", "seq": seq, "key": self.key, "request": request});
        self.send(&message)?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.messages.recv_timeout(left) {
                Ok(message) => {
                    if message["type"] == "agent" && message["seq"] == seq {
                        return match message["error"].as_str() {
                            Some(error) => Err(error.into()),
                            None => Ok(message["data"].clone()),
                        };
                    }
                    self.absorb(message);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(format!("no answer in {} s", timeout.as_secs()));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(self.gone()),
            }
        }
    }

    fn absorb(&mut self, mut message: Value) {
        if message["tree"].is_array() {
            self.scene = message["tree"].take();
        }
        if message["type"] == "frame" {
            self.frame = message["data"].take();
        }
    }

    fn step(&mut self, frames: u32, shot: Option<&str>) -> Result<Value, Fail> {
        let timeout = Duration::from_secs(60 + u64::from(frames) / 5);
        self.ask(
            json!({"do": "step", "frames": frames, "shot": shot}),
            timeout,
        )
    }
}

fn tail(logs: &Mutex<VecDeque<String>>, lines: usize) -> String {
    let logs = logs.lock().unwrap();
    let skip = logs.len().saturating_sub(lines);
    logs.iter()
        .skip(skip)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

const TOOLS: &[(&str, &str, &str)] = &[
    (
        "start",
        "Start the game in a fresh throwaway profile, held on its first frame. Ends a running one.",
        r#"{"seed":{"type":"integer","minimum":0,"description":"Passed as AMPER_AGENT_SEED for games that read it."}}"#,
    ),
    ("stop", "End the game.", "{}"),
    (
        "step",
        "Run this many frames, then hold.",
        r#"{"frames":{"type":"integer","minimum":1,"maximum":36000}}"#,
    ),
    (
        "resume",
        "Let the game run freely until the next step.",
        "{}",
    ),
    (
        "input",
        "Set named input actions, move the cursor in pixels, or type text, on the next frame. An action stays held until set again.",
        r#"{"actions":{"type":"array","items":{"type":"object","properties":{"name":{"type":"string"},"held":{"type":"boolean"},"axis":{"type":"array","items":{"type":"number"},"minItems":2,"maxItems":2}},"required":["name"]}},"cursor":{"type":"array","items":{"type":"number"},"minItems":2,"maxItems":2},"text":{"type":"string"}}"#,
    ),
    (
        "ui",
        "List the visible controls with ids, labels and bounds.",
        "{}",
    ),
    (
        "click",
        "Press a control by id from `ui`. It takes effect on the next step.",
        r#"{"node":{"type":"string"}}"#,
    ),
    (
        "state",
        "The game's own state, goals and legal moves, and its scene entities.",
        r#"{"scene":{"type":"boolean","description":"Include every scene entity."}}"#,
    ),
    (
        "reload",
        "Take in rules or scripts that you changed on disk, without a restart. The game keeps its state. Says what is wrong if they don't compile, and the old ones stay in use.",
        "{}",
    ),
    (
        "act",
        "Play one of the legal moves from `state`.",
        r#"{"action":{"type":"string"}}"#,
    ),
    (
        "logs",
        "The game's last log lines.",
        r#"{"lines":{"type":"integer","minimum":1,"maximum":2000}}"#,
    ),
    ("screenshot", "Run one frame and return its picture.", "{}"),
    (
        "sheet",
        "Run frames and return up to 12 of them on one picture, in reading order.",
        r#"{"shots":{"type":"integer","minimum":1,"maximum":12},"every":{"type":"integer","minimum":1,"maximum":3600,"description":"Frames between pictures."}}"#,
    ),
    (
        "profile",
        "Where the last frame's time went, slowest first.",
        "{}",
    ),
    (
        "compare_replays",
        "Name the first tick where two replay files' recorded state hashes differ.",
        r#"{"a":{"type":"string"},"b":{"type":"string"}}"#,
    ),
    (
        "playtest",
        "Play legal moves at random from a seed until every goal is reached or the time is up. Reports each goal, and saves the moves so the run can be repeated.",
        r#"{"seed":{"type":"integer","minimum":0},"moves":{"type":"integer","minimum":1,"maximum":5000},"frames":{"type":"integer","minimum":1,"maximum":3600,"description":"Frames between moves."}}"#,
    ),
];
/// Arguments a tool cannot do without.
fn required(tool: &str) -> &'static [&'static str] {
    match tool {
        "step" => &["frames"],
        "click" => &["node"],
        "act" => &["action"],
        "compare_replays" => &["a", "b"],
        _ => &[],
    }
}

enum Answer {
    Text(String),
    Picture(PathBuf),
}
fn pretty(value: &Value) -> Answer {
    Answer::Text(serde_json::to_string_pretty(value).unwrap_or_default())
}

impl Agent {
    fn message(&mut self, line: &str) -> Option<Value> {
        let message: Value = match serde_json::from_str(line) {
            Ok(message) => message,
            Err(e) => {
                return Some(
                    json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":e.to_string()}}),
                );
            }
        };
        let id = message.get("id")?.clone();
        let params = &message["params"];
        let result = match message["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "amper", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Runs one Amper game on this PC. Call start first. The game holds between steps. It cannot reach servers other than this PC's own.",
            }),
            Some("ping") => json!({}),
            Some("tools/list") => {
                let tools: Vec<Value> = TOOLS
                    .iter()
                    .map(|(name, about, properties)| {
                        let properties: Value = serde_json::from_str(properties).expect("tool schema");
                        json!({"name": name, "description": about, "inputSchema":
                            {"type": "object", "properties": properties, "required": required(name)}})
                    })
                    .collect();
                json!({ "tools": tools })
            }
            Some("tools/call") => {
                let name = params["name"].as_str().unwrap_or_default();
                match self.call(name, &params["arguments"]).and_then(content) {
                    Ok(content) => json!({"content": content, "isError": false}),
                    Err(e) => json!({"content": [{"type":"text","text":e}], "isError": true}),
                }
            }
            _ => {
                return Some(
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unknown method"}}),
                );
            }
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }

    fn start(&mut self, seed: Option<u64>) -> Result<&mut Game, Fail> {
        self.game = None;
        // Never reuse a folder: an earlier run's pictures and moves are evidence.
        let dir = loop {
            self.runs += 1;
            let dir = self.dir.join(format!("run-{}", self.runs));
            if !dir.exists() {
                break dir;
            }
        };
        let game = Game::start(&self.program, &self.args, dir, seed)?;
        Ok(self.game.insert(game))
    }

    fn call(&mut self, tool: &str, args: &Value) -> Result<Answer, Fail> {
        match tool {
            "start" => {
                let game = self.start(args["seed"].as_u64())?;
                return Ok(Answer::Text(format!(
                    "Running and held. Files go to {}",
                    game.dir.display()
                )));
            }
            "stop" => {
                self.game = None;
                return Ok(Answer::Text("Stopped.".into()));
            }
            "compare_replays" => {
                return compare(text(args, "a")?, text(args, "b")?).map(Answer::Text);
            }
            "playtest" => {
                return self.playtest(
                    args["seed"].as_u64().unwrap_or(1),
                    args["moves"].as_u64().unwrap_or(200).clamp(1, 5000),
                    args["frames"].as_u64().unwrap_or(30).clamp(1, 3600) as u32,
                );
            }
            _ => {}
        }
        let game = self.game.as_mut().ok_or("no game is running; call start")?;
        while let Ok(message) = game.messages.try_recv() {
            game.absorb(message);
        }
        let done = Answer::Text("Done.".into());
        match tool {
            "step" => {
                let frames = args["frames"]
                    .as_u64()
                    .ok_or("frames must be a whole number")?;
                game.step(frames.min(u64::from(u32::MAX)) as u32, None)?;
                Ok(done)
            }
            "resume" => {
                game.history.push(json!({"do": "resume"}));
                game.send(&json!({"op": "resume"}))?;
                Ok(done)
            }
            "input" => {
                let mut request = args.as_object().cloned().unwrap_or_default();
                request.insert("do".into(), "input".into());
                game.ask(request.into(), REPLY)?;
                Ok(done)
            }
            "ui" => {
                // One control a line: indenting would triple what the agent has to read.
                let controls = game.ask(json!({"do": "ui"}), REPLY)?;
                let lines = controls.as_array().into_iter().flatten();
                Ok(Answer::Text(
                    lines.map(Value::to_string).collect::<Vec<_>>().join("\n"),
                ))
            }
            "click" => {
                game.ask(json!({"do": "click", "node": text(args, "node")?}), REPLY)?;
                Ok(done)
            }
            "act" => {
                game.ask(json!({"do": "act", "action": text(args, "action")?}), REPLY)?;
                Ok(done)
            }
            "reload" => {
                let said = game.ask(json!({"do": "reload"}), REPLY)?;
                Ok(Answer::Text(said.as_str().unwrap_or("Done.").to_owned()))
            }
            "state" => {
                let mut state = game.ask(json!({"do": "state"}), REPLY)?;
                if args["scene"] == true {
                    state["scene"] = game.scene.clone();
                }
                Ok(Answer::Text(state.to_string()))
            }
            "logs" => {
                let lines = args["lines"].as_u64().unwrap_or(100) as usize;
                Ok(Answer::Text(tail(&game.logs, lines)))
            }
            "screenshot" => {
                let name = format!("shot-{}", game.seq + 1);
                shot(game, 1, &name).map(Answer::Picture)
            }
            "sheet" => {
                let shots = args["shots"].as_u64().unwrap_or(6).clamp(1, SHEET as u64);
                let every = args["every"].as_u64().unwrap_or(15).clamp(1, 3600) as u32;
                let base = game.seq + 1;
                let files = (0..shots)
                    .map(|i| shot(game, every, &format!("sheet-{base}-{i}")))
                    .collect::<Result<Vec<_>, _>>()?;
                let path = game.dir.join(format!("sheet-{base}.png"));
                sheet(&files, &path)?;
                Ok(Answer::Picture(path))
            }
            "profile" => Ok(pretty(&slowest(&game.frame))),
            _ => Err(format!("no tool named {tool}")),
        }
    }

    fn playtest(&mut self, seed: u64, moves: u64, frames: u32) -> Result<Answer, Fail> {
        let game = self.start(Some(seed))?;
        let mut random = seed ^ 0x9e37_79b9_7f4a_7c15;
        let mut reached = BTreeMap::new();
        let mut goals: Vec<String> = Vec::new();
        let mut outcome = "timed out";
        let mut crash = None;
        let mut played = 0;
        let mut quiet = 0;
        while played < moves {
            let state = match game.ask(json!({"do": "state"}), REPLY) {
                Ok(state) => state,
                Err(error) => {
                    crash = Some(error);
                    break;
                }
            };
            goals = state["goals"]
                .as_object()
                .map(|g| g.keys().cloned().collect())
                .unwrap_or_default();
            if goals.is_empty() {
                return Err(
                    "this game names no goals; implement Game::agent_goals and agent_actions"
                        .into(),
                );
            }
            for (goal, done) in state["goals"].as_object().into_iter().flatten() {
                if done == &Value::Bool(true) {
                    reached.entry(goal.clone()).or_insert(played);
                }
            }
            if reached.len() == goals.len() {
                outcome = "all goals reached";
                break;
            }
            let legal = state["actions"].as_array().cloned().unwrap_or_default();
            let result = if legal.is_empty() {
                quiet += 1;
                if quiet > 100 {
                    outcome = "stuck: no legal move for 100 turns";
                    break;
                }
                Ok(Value::Null)
            } else {
                quiet = 0;
                random = random
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let pick = (random >> 33) as usize % legal.len();
                game.ask(json!({"do": "act", "action": legal[pick]}), REPLY)
            };
            if let Err(error) = result.and_then(|_| game.step(frames, None)) {
                crash = Some(error);
                break;
            }
            played += 1;
        }
        if crash.is_some() {
            outcome = "crashed or stopped answering";
        }
        let last = crash
            .is_none()
            .then(|| shot(game, 1, "last").ok())
            .flatten();
        let moves_file = game.dir.join("moves.json");
        let report = json!({
            "outcome": outcome,
            "seed": seed,
            "moves_played": played,
            "reached_after_moves": reached,
            "not_reached": goals.iter().filter(|g| !reached.contains_key(*g)).collect::<Vec<_>>(),
            "crash": crash,
            "last_picture": last,
            "moves": moves_file,
            "log": tail(&game.logs, 20),
        });
        let write = |path: PathBuf, value: &Value| {
            std::fs::write(&path, value.to_string()).map_err(|e| format!("{}: {e}", path.display()))
        };
        write(moves_file, &json!(game.history))?;
        write(game.dir.join("report.json"), &report)?;
        Ok(pretty(&report))
    }
}

fn text<'a>(args: &'a Value, name: &str) -> Result<&'a str, Fail> {
    args[name]
        .as_str()
        .ok_or_else(|| format!("{name} must be text"))
}

fn shot(game: &mut Game, frames: u32, name: &str) -> Result<PathBuf, Fail> {
    let reply = game.step(frames, Some(name))?;
    let path = PathBuf::from(reply["shot"].as_str().ok_or("the game saved no picture")?);
    // The game reports the path. Read back only what it wrote into this run's folder.
    if path != game.dir.join(format!("{name}.png")) {
        return Err("the game saved its picture somewhere else".into());
    }
    Ok(path)
}

fn content(answer: Answer) -> Result<Value, Fail> {
    Ok(match answer {
        Answer::Text(text) => json!([{"type": "text", "text": text}]),
        Answer::Picture(path) => {
            let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
            json!([
                {"type": "image", "data": base64(&bytes), "mimeType": "image/png"},
                {"type": "text", "text": path},
            ])
        }
    })
}

pub(crate) fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// Shrinks each picture by whole pixels and lays them out in rows of up to four.
fn sheet(files: &[PathBuf], out: &Path) -> Result<(), Fail> {
    let mut tiles = Vec::new();
    for file in files {
        let open = std::fs::File::open(file).map_err(|e| e.to_string())?;
        let mut reader = png::Decoder::new(BufReader::new(open))
            .read_info()
            .map_err(|e| e.to_string())?;
        let mut data = vec![0; reader.output_buffer_size().ok_or("picture too large")?];
        let info = reader.next_frame(&mut data).map_err(|e| e.to_string())?;
        if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
            return Err("expected an RGBA picture".into());
        }
        let skip = info.width.div_ceil(SHEET_WIDTH).max(1);
        let (w, h) = ((info.width / skip).max(1), (info.height / skip).max(1));
        let mut tile = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let at = ((y * skip * info.width + x * skip) * 4) as usize;
                tile.extend_from_slice(&data[at..at + 4]);
            }
        }
        tiles.push((w, h, tile));
    }
    let columns = tiles.len().min(4);
    let w = tiles.iter().map(|t| t.0).max().unwrap_or(1);
    let h = tiles.iter().map(|t| t.1).max().unwrap_or(1);
    let (width, height) = (
        w * columns as u32,
        h * tiles.len().div_ceil(columns.max(1)) as u32,
    );
    let mut image = vec![0; (width * height * 4) as usize];
    for (i, (tw, th, tile)) in tiles.iter().enumerate() {
        let (left, top) = ((i % columns) as u32 * w, (i / columns) as u32 * h);
        for y in 0..*th {
            let to = (((top + y) * width + left) * 4) as usize;
            let from = (y * tw * 4) as usize;
            let bytes = (tw * 4) as usize;
            image[to..to + bytes].copy_from_slice(&tile[from..from + bytes]);
        }
    }
    let file = std::fs::File::create(out).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&image))
        .map_err(|e| e.to_string())
}

fn slowest(frame: &Value) -> Value {
    let ms = |ns: &Value| ns.as_u64().unwrap_or(0) as f64 / 1e6;
    let mut scopes: BTreeMap<&str, f64> = BTreeMap::new();
    for scope in frame["scopes"].as_array().into_iter().flatten() {
        *scopes
            .entry(scope["name"].as_str().unwrap_or("?"))
            .or_default() += ms(&scope["ns"]);
    }
    let mut scopes: Vec<_> = scopes.into_iter().collect();
    scopes.sort_by(|a, b| b.1.total_cmp(&a.1));
    scopes.truncate(20);
    json!({"frame": frame["frame"], "cpu_ms": ms(&frame["ns"]), "scopes_ms": scopes,
        "passes": frame["passes"], "monitors": frame["monitors"]})
}

fn compare(a: &str, b: &str) -> Result<String, Fail> {
    use amper_core::replay::Replay;
    let read = |path: &str| {
        let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
        Replay::from_bytes(&bytes).map_err(|e| format!("{path}: {e}"))
    };
    Ok(first_difference(&read(a)?, &read(b)?))
}

fn first_difference(a: &amper_core::replay::Replay, b: &amper_core::replay::Replay) -> String {
    if a.header != b.header {
        return "The two start from different settings: seed, seats or game configuration.".into();
    }
    let other: BTreeMap<_, _> = b.hashes.iter().copied().collect();
    let mut shared = 0;
    let mut same_until = 0;
    for (tick, hash) in &a.hashes {
        if let Some(found) = other.get(tick) {
            shared += 1;
            if found != hash {
                return format!(
                    "First difference at tick {tick}: {hash:016x} against {found:016x}. The last tick known to match is {same_until}."
                );
            }
            same_until = *tick;
        }
    }
    if a.ticks != b.ticks {
        return format!(
            "No difference in {shared} shared hashes, up to tick {same_until}, but they last {} and {} ticks.",
            a.ticks, b.ticks
        );
    }
    if a.final_hash != b.final_hash {
        return format!(
            "The final states differ. The last tick known to match is {same_until}; record a hash every tick to find the step."
        );
    }
    format!(
        "The same: {shared} shared hashes and the final state match over {} ticks.",
        a.ticks
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_pads_every_length() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
        ] {
            assert_eq!(base64(input.as_bytes()), expected);
        }
    }

    #[test]
    fn answers_the_protocol_without_a_game() {
        let mut agent = Agent {
            program: "none".into(),
            args: vec![],
            dir: ".".into(),
            game: None,
            runs: 0,
        };
        let list = agent
            .message(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
            .unwrap();
        assert_eq!(
            list["result"]["tools"].as_array().unwrap().len(),
            TOOLS.len()
        );
        assert!(
            agent
                .message(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );
        let call = agent
            .message(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"step","arguments":{"frames":1}}}"#)
            .unwrap();
        assert_eq!(call["result"]["isError"], true);
    }
}
