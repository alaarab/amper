//! Share the native transport with statement hooks while the game loop is suspended.
use super::{Command, native::Bridge};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

pub(super) struct Transport(Arc<Mutex<State>>);
struct State {
    wire: Bridge,
    breaks: BTreeMap<String, Vec<usize>>,
    step: Option<usize>,
    conditions: serde_json::Value,
}
static SESSION: Mutex<Weak<Mutex<State>>> = Mutex::new(Weak::new());

impl Transport {
    pub(super) fn new(wire: Bridge) -> Self {
        let transport = Self(Arc::new(Mutex::new(State {
            wire,
            breaks: Default::default(),
            step: None,
            conditions: serde_json::Value::Null,
        })));
        *SESSION.lock().unwrap() = Arc::downgrade(&transport.0);
        transport
    }
    pub(super) fn configure(
        &self,
        points: BTreeMap<String, Vec<usize>>,
        conditions: serde_json::Value,
    ) {
        let mut state = self.0.lock().unwrap();
        state.breaks = points;
        state.conditions = conditions;
    }
    pub(super) fn send(&self, value: &impl serde::Serialize) {
        self.0.lock().unwrap().wire.send(value)
    }
    pub(super) fn poll(&self) -> Option<Vec<String>> {
        self.0.lock().unwrap().wire.poll()
    }
    pub(super) fn ready(&self) -> bool {
        self.0.lock().unwrap().wire.ready()
    }
    pub(super) fn dropped(&self) -> u64 {
        self.0.lock().unwrap().wire.dropped()
    }
    #[cfg(test)]
    pub(super) fn wait_for_input(&self, n: usize) {
        self.0.lock().unwrap().wire.wait_for_input(n)
    }
    #[cfg(test)]
    pub(super) fn flush(&self) {
        self.0.lock().unwrap().wire.flush()
    }
}

/// A script frame at a native breakpoint. Callers expose their call arguments.
#[derive(serde::Serialize)]
pub struct ScriptFrame {
    /// Function or entity at this stack depth.
    pub name: String,
    /// Resource name and one-based source line.
    pub source: String,
    /// Current scope values or arguments passed by the caller.
    pub locals: BTreeMap<String, String>,
}

/// Called from the game thread. Build expensive scope snapshots only for matching statements.
pub fn script_statement(resource: &str, line: usize, collect: impl FnOnce() -> Vec<ScriptFrame>) {
    inspect_statement(
        resource,
        line,
        0,
        collect,
        |_, _| String::new(),
        |_| Ok(true),
    )
}
/// Stop at a matching statement, with bounded expression evaluation supplied by the VM.
pub fn inspect_statement(
    resource: &str,
    line: usize,
    depth: usize,
    collect: impl FnOnce() -> Vec<ScriptFrame>,
    eval: impl Fn(usize, &str) -> String,
    condition: impl Fn(&str) -> Result<bool, String>,
) {
    let Some(session) = SESSION.lock().unwrap().upgrade() else {
        return;
    };
    let Ok(mut state) = session.try_lock() else {
        return;
    };
    let stepping = state.step.is_some_and(|limit| depth <= limit);
    if !stepping
        && !state
            .breaks
            .get(resource)
            .is_some_and(|lines| lines.contains(&line))
    {
        return;
    }
    let mut error = None;
    if !stepping && let Some(expr) = state.conditions[resource][line.to_string()].as_str() {
        match condition(expr) {
            Ok(false) => return,
            Ok(true) => {}
            Err(e) => error = Some(format!("Breakpoint condition: {e}")),
        }
    }
    state.step = None;
    let mut stop = json!({"v":1,"type":"script_stop","paused":true,"diagnostics":{"script":true,"stack":collect()}});
    if let Some(message) = error {
        stop["error"] = json!(message);
        stop["diagnostics"]["stack"][0]["locals"]["$condition"] = json!(message);
    }
    let lost = state.wire.dropped();
    state.wire.send(&stop);
    stop["type"] = json!("reply");
    stop["error"] = serde_json::Value::Null;
    if state.wire.dropped() != lost {
        state
            .wire
            .send(&json!({"v":1,"type":"reply","error":"Script snapshot exceeds packet budget"}));
        return;
    }
    let start = Instant::now();
    for _ in 0..60000 {
        if start.elapsed() >= Duration::from_secs(300) {
            break;
        }
        let Some(lines) = state.wire.poll() else {
            return;
        };
        let mut resume = false;
        for line in lines {
            match serde_json::from_str::<Command>(&line) {
                Ok(Command::Resume) => {resume=true; state.step=None;}
                Ok(Command::Step) => {resume=true; state.step=Some(usize::MAX);}
                Ok(Command::StepOver) => {resume=true; state.step=Some(depth);}
                Ok(Command::StepOut) => {resume=true; state.step=depth.checked_sub(1);}
                Ok(Command::Evaluate{expression,frame}) => {
                    if stop["diagnostics"]["stack"][frame]["locals"].is_object() {
                        stop["diagnostics"]["stack"][frame]["locals"]["$result"]=json!(eval(frame,&expression).chars().take(256).collect::<String>());
                    }
                    state.wire.send(&stop);
                }
                Ok(Command::Breakpoints{points,conditions}) => {
                    state.breaks=points;
                    state.conditions=conditions;
                    state.wire.send(&json!({"v":1,"type":"reply","paused":true}));
                }
                Ok(Command::Diagnostics|Command::Inspect|Command::Pause) => state.wire.send(&stop),
                _ => state.wire.send(&json!({"v":1,"type":"reply","paused":true,"error":"Resume script before editing the scene"})),
            }
        }
        if resume {
            state
                .wire
                .send(&json!({"v":1,"type":"reply","paused":false,"diagnostics":{}}));
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    state.wire.send(&json!({"v":1,"type":"reply","paused":false,"diagnostics":{},"error":"Script pause timed out after five minutes"}));
}
