//! Bounded Rhai programs with one persistent scope per attached entity.
mod api;
mod group;
pub use group::tick_group;
#[cfg(feature = "client")]
pub mod client;
use amper_edit::{Component, Entity, Field, SceneAdapter, Value};
pub use api::API;
use rhai::{AST, CallFnOptions, Dynamic, Engine, Scope};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
pub const ENEMY: &str = include_str!("../examples/enemy.rhai");
pub const SAMPLE: &str = include_str!("../examples/race.amp");
pub const LIMIT: usize = 65536;

#[derive(Debug, PartialEq, Eq)]
pub struct Error {
    pub line: usize,
    pub column: usize,
    pub module: Option<String>,
    pub message: String,
}
impl Error {
    fn at(p: rhai::Position, msg: impl ToString) -> Self {
        Self {
            line: p.line().unwrap_or(1),
            module: None,
            column: p.position().unwrap_or(1),
            message: msg.to_string(),
        }
    }
    fn new(msg: impl ToString) -> Self {
        Self::at(rhai::Position::NONE, msg)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(name) = &self.module {
            write!(f, "{name}:")?;
        }
        write!(f, "{}:{} • {}", self.line, self.column, self.message)
    }
}
impl std::error::Error for Error {}
impl From<Box<rhai::EvalAltResult>> for Error {
    fn from(e: Box<rhai::EvalAltResult>) -> Self {
        Self::at(e.position(), e)
    }
}
fn field(d: Dynamic) -> Option<Field> {
    let (kind, value) = if d.is::<i64>() {
        (
            "i64",
            Value::Int {
                value: d.cast(),
                step: 1,
            },
        )
    } else if d.is::<rhai::ImmutableString>() {
        ("String", Value::Text(d.into_string().ok()?))
    } else if d.is::<f64>() {
        ("f64", Value::Number(d.cast()))
    } else if d.is::<bool>() {
        ("bool", Value::Bool(d.cast()))
    } else if d.is::<glam::Vec3>() {
        ("vec3", Value::Vec3(d.cast::<glam::Vec3>().to_array()))
    } else if d.is::<glam::Vec2>() {
        ("vec2", Value::Vec2(d.cast::<glam::Vec2>().to_array()))
    } else if d.is::<glam::Vec4>() {
        ("color", Value::Color(d.cast::<glam::Vec4>().to_array()))
    } else {
        return None;
    };
    Some(Field {
        kind: kind.into(),
        value,
        doc: None,
        range: None,
    })
}
fn dynamic(f: &Field) -> Dynamic {
    match f.value {
        Value::Int { value, .. } => value.into(),
        Value::Number(n) => n.into(),
        Value::Bool(b) => b.into(),
        Value::Text(ref v) => v.clone().into(),
        Value::Vec2(v) => Dynamic::from(glam::Vec2::from_array(v)),
        Value::Vec3(v) => Dynamic::from(glam::Vec3::from_array(v)),
        Value::Color(v) => Dynamic::from(glam::Vec4::from_array(v)),
        _ => Dynamic::UNIT,
    }
}
#[derive(Default)]
pub struct Program {
    exports: Component,
    resource: String,
    modules: BTreeMap<String, String>,
    ast: AST,
    initial: Scope<'static>,
    engine: Engine,
    bridge: Arc<Mutex<api::Frame>>,
}
impl Program {
    pub fn preserves(&self, c: &Component) -> bool {
        c.iter().all(|(k, v)| {
            self.exports.get(k).is_some_and(|f| {
                let mut retained = v.clone();
                retained.range = f.range;
                dynamic(f).type_id() == dynamic(v).type_id() && retained.valid()
            })
        })
    }
    pub fn compile(source: &str) -> Result<Self, Error> {
        Self::modules(source, &BTreeMap::new())
    }
    pub fn modules(source: &str, modules: &BTreeMap<String, String>) -> Result<Self, Error> {
        if source.trim().is_empty() {
            return Err(Error::new("Empty script"));
        }
        if source.len() + modules.values().map(String::len).sum::<usize>() > LIMIT {
            return Err(Error::new("Script exceeds 64 KiB"));
        }
        let bridge = Arc::default();
        let mut engine = api::engine(Arc::clone(&bridge));
        let mut resolver = rhai::module_resolvers::StaticModuleResolver::new();
        let mut pending = modules.iter().collect::<BTreeMap<_, _>>();
        if pending.len() > 16 {
            return Err(Error::new("At most 16 modules"));
        }
        for _ in 0..modules.len() {
            let Some(name) = pending
                .iter()
                .find(|(_, text)| {
                    imports(text).all(|(key, _)| !pending.keys().any(|k| k.as_str() == key))
                })
                .map(|(name, _)| *name)
            else {
                return Err(Error::new("Cyclic import"));
            };
            let text = pending.remove(name).unwrap();
            engine.set_module_resolver(resolver.clone());
            let mut ast = engine.compile(text).map_err(|e| Error {
                module: Some(format!("{name}.rhai")),
                ..Error::at(e.position(), e)
            })?;
            ast.set_source(format!("{name}.rhai"));
            let module =
                rhai::Module::eval_ast_as_new(Scope::new(), &ast, &engine).map_err(|e| Error {
                    module: Some(format!("{name}.rhai")),
                    ..Error::from(e)
                })?;
            for (path, alias) in imports(source) {
                if path == name {
                    engine.register_static_module(alias, module.clone().into());
                }
            }
            resolver.insert(name, module);
        }
        engine.set_module_resolver(resolver);
        let mut code = String::new();
        let mut names = vec![];
        for (i, line) in source.lines().enumerate() {
            if let Some(rest) = line.trim_start().strip_prefix("export let ") {
                let name = rest.split('=').next().unwrap().trim();
                let mut range = None;
                if let Some((_, spec)) = line.split_once("// range ") {
                    let values = spec
                        .split_whitespace()
                        .map(str::parse::<f64>)
                        .collect::<Result<Vec<_>, _>>()
                        .unwrap_or_default();
                    match values.as_slice() {
                        [a, b] if a.is_finite() && b.is_finite() && a <= b => {
                            range = Some([*a, *b])
                        }
                        _ => {
                            return Err(Error {
                                line: i + 1,
                                column: 1,
                                module: None,
                                message: "Expected range min max".into(),
                            });
                        }
                    }
                }
                names.push((name, range, i + 1));
                code.push_str(&line.replacen("export ", "       ", 1));
            } else {
                code.push_str(line)
            }
            code.push('\n');
        }
        let ast = engine
            .compile(code)
            .map_err(|e| Error::at(e.position(), e))?;
        let mut initial = Scope::new();
        engine.run_ast_with_scope(&mut initial, &ast)?;
        let mut exports = Component::default();
        for (name, range, line) in names {
            if initial.is_constant(name) == Some(true) {
                return Err(Error {
                    line,
                    column: 1,
                    module: None,
                    message: format!("Export {name} is shadowed by a constant"),
                });
            }
            let mut f = initial
                .get_value::<Dynamic>(name)
                .and_then(field)
                .ok_or_else(|| Error {
                    line,
                    column: 1,
                    module: None,
                    message: "Unsupported export".into(),
                })?;
            f.range = range;
            if !f.valid() || exports.contains_key(name) || matches!(name, "actor" | "tick") {
                return Err(Error {
                    line,
                    column: 1,
                    module: None,
                    message: "Invalid default, range or export name".into(),
                });
            }
            exports.insert(name.into(), f);
        }
        Ok(Self {
            engine,
            bridge,
            ast,
            initial,
            exports,
            resource: String::new(),
            modules: modules.clone(),
        })
    }
    /// A nonempty resource key isolates this program from other scripts in the scene.
    pub fn named(mut self, key: impl Into<String>) -> Self {
        self.resource = key.into();
        self
    }
    pub fn attached(&self, e: &Entity) -> bool {
        e.components.contains_key("Script")
            && e.components
                .get("ScriptResource")
                .and_then(|c| c.get("source"))
                .and_then(|f| match &f.value {
                    Value::Text(s) => Some(s.as_str()),
                    _ => None,
                })
                .unwrap_or_default()
                == self.resource
    }
    pub fn attach(&self, e: &mut Entity) {
        if self.resource.is_empty() {
            e.components.remove("ScriptResource");
        } else {
            e.components
                .entry("ScriptResource".into())
                .or_default()
                .insert(
                    "source".into(),
                    field(self.resource.clone().into()).unwrap(),
                );
        }
        let c = e.components.entry("Script".into()).or_default();
        c.retain(|k, _| self.exports.contains_key(k));
        for (name, f) in &self.exports {
            let old = c.entry(name.clone()).or_insert_with(|| f.clone());
            if dynamic(old).type_id() != dynamic(f).type_id() {
                *old = f.clone()
            } else {
                old.range = f.range;
                if !old.valid() {
                    *old = f.clone();
                }
            }
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Impulse(usize, i64),
    Animate(String),
    Audio(String),
    Signal(String),
    Blend(String, f64),
    Stop(String),
    Scene(String),
    Spatial(String, glam::Vec3),
}
pub trait Host {
    fn input(&self, action: &str) -> i64;
    fn effect(&mut self, entity: &str, effect: Effect);
    /// An effect for an object that doesn't exist, unlike an empty name, which asks for none.
    fn vacant(&mut self, effect: Effect) {
        self.effect("", effect)
    }
    fn actions(&self) -> Vec<String> {
        vec!["right".into()]
    }
}

// Rhai clones a closure by sharing its captured cells. Copy each cell once per
// scope so references from variables and nested closures still agree.
fn isolated<'a>(scope: &Scope<'a>) -> Scope<'a> {
    fn captured(value: &Dynamic) -> bool {
        value.is_shared()
            || (value.read_lock::<rhai::Array>()).is_some_and(|all| all.iter().any(captured))
            || (value.read_lock::<rhai::Map>()).is_some_and(|all| all.values().any(captured))
            || (value.read_lock::<rhai::FnPtr>()).is_some_and(|f| f.iter_curry().any(captured))
    }
    // Most scripts capture nothing, and this runs for each entity on every tick.
    if !scope.iter_raw().any(|(_, _, value)| captured(value)) {
        return scope.clone();
    }

    fn detach(value: &mut Dynamic, cells: &mut BTreeMap<*const Dynamic, Dynamic>) {
        if value.is_shared() {
            let copy = {
                let original = value.read_lock::<Dynamic>().unwrap();
                let key = std::ptr::from_ref(&*original);
                if let Some(cell) = cells.get(&key) {
                    cell.clone()
                } else {
                    // Record the cell before visiting a possible reference back to it.
                    let mut cell = original.clone().into_shared();
                    cells.insert(key, cell.clone());
                    detach(&mut cell.write_lock::<Dynamic>().unwrap(), cells);
                    cell
                }
            };
            *value = copy;
        } else if value.is::<rhai::Array>() {
            for item in value.write_lock::<rhai::Array>().unwrap().iter_mut() {
                detach(item, cells);
            }
        } else if value.is::<rhai::Map>() {
            for item in value.write_lock::<rhai::Map>().unwrap().values_mut() {
                detach(item, cells);
            }
        } else if value.is_fnptr() {
            for arg in value.write_lock::<rhai::FnPtr>().unwrap().iter_curry_mut() {
                detach(arg, cells);
            }
        }
    }

    let mut cells = BTreeMap::new();
    scope
        .into_iter()
        .map(|(name, value, _)| {
            let mut copy = value.clone();
            detach(&mut copy, &mut cells);
            (name.to_owned(), value.is_read_only(), copy)
        })
        .collect()
}

// Assign through a captured variable, keeping its closures connected.
fn assign(scope: &mut Scope<'_>, name: &str, value: Dynamic) {
    let target = scope.get_mut(name).unwrap();
    *target.write_lock::<Dynamic>().unwrap() = value;
}

// Only direct literal registrations are declarations. Replaying ready itself
// would repeat spawns, timers and other gameplay initialization.
fn ready_connections(ast: &AST) -> BTreeMap<String, String> {
    use rhai::{ASTNode, Expr, Stmt};
    let mut bindings = BTreeMap::new();
    let ready =
        ast.clone_functions_only_filtered(|_, _, _, name, args| name == "ready" && args == 0);
    ready.walk(&mut |path| {
        if let [ASTNode::Stmt(Stmt::FnCall(call, _))] = path
            && !call.is_qualified()
            && call.name == "connect"
            && let [
                Expr::StringConstant(signal, _),
                Expr::StringConstant(handler, _),
            ] = call.args.as_slice()
        {
            bindings.insert(signal.to_string(), handler.to_string());
        }
        true
    });
    bindings
}

#[derive(Default)]
pub struct Runtime {
    program: Program,
    source: String,
    pub tick: u64,
    pub seed: u64,
    events: BTreeSet<String>,
    states: BTreeMap<String, Scope<'static>>,
    pub warnings: Vec<String>,
}
impl Runtime {
    /// Copy widget state before replaying a gesture against another selected entity.
    pub fn fork_widget(&self) -> Result<Self, Error> {
        let program = Program::modules(&self.source, &self.program.modules)?;
        {
            let old = self.program.bridge.lock().unwrap();
            let mut new = program.bridge.lock().unwrap();
            new.connections.clone_from(&old.connections);
            new.timers.clone_from(&old.timers);
            new.serial = old.serial;
        }
        Ok(Self {
            program,
            source: self.source.clone(),
            states: self.states.clone(),
            tick: self.tick,
            seed: self.seed,
            events: self.events.clone(),
            warnings: vec![],
        })
    }
    pub fn current(&self, source: &str, modules: &BTreeMap<String, String>) -> bool {
        !source.is_empty() && self.source == source && self.program.modules == *modules
    }
    pub fn reload(&mut self, source: &str) -> Result<bool, Error> {
        if !source.is_empty() && source == self.source {
            return Ok(false);
        }
        self.install(
            source,
            Program::compile(source)?.named(self.program.resource.clone()),
        );
        Ok(true)
    }
    pub fn install(&mut self, source: &str, p: Program) {
        self.warnings.clear();
        for (id, scope) in &mut self.states {
            let mut next = isolated(&p.initial);
            for (name, constant, d) in scope.iter() {
                if constant {
                    continue;
                }
                if next.is_constant(name) == Some(false)
                    && next
                        .get_value::<Dynamic>(name)
                        .is_some_and(|v| v.type_id() == d.type_id())
                {
                    // Functions in the new program already capture the new scope.
                    if !d.is_fnptr() {
                        assign(&mut next, name, d);
                    }
                } else {
                    self.warnings.push(format!("{id}: dropped {name}"))
                }
            }
            *scope = next;
        }
        self.source = source.into();
        {
            let mut old = self.program.bridge.lock().unwrap();
            let mut new = p.bridge.lock().unwrap();
            new.physics = old.physics.take();
            new.debug = old.debug.take();
            new.connections = std::mem::take(&mut old.connections);
            let previous = ready_connections(&self.program.ast);
            let current = ready_connections(&p.ast);
            new.connections
                .retain(|(_, signal), handler| previous.get(signal) != Some(handler));
            for id in self.states.keys() {
                for (signal, handler) in &current {
                    if new.connections.len() >= 4096 {
                        break;
                    }
                    new.connections
                        .entry((id.clone(), signal.clone()))
                        .or_insert_with(|| handler.clone());
                }
            }
            new.timers = std::mem::take(&mut old.timers);
            new.serial = old.serial;
        }
        self.program = p;
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll(&mut self, path: &std::path::Path) -> Result<bool, Box<dyn std::error::Error>> {
        let text = read_script(path)?;
        let modules = load_modules(path, &text)?;
        if self.source == text && self.program.modules == modules {
            return Ok(false);
        }
        let program = Program::modules(&text, &modules)?.named(self.program.resource.clone());
        self.install(&text, program);
        Ok(true)
    }
    pub fn program(&self) -> &Program {
        &self.program
    }
    pub fn signal(&mut self, name: &str) {
        self.events.insert(name.into());
    }
    pub fn tick(&mut self, scene: &mut dyn SceneAdapter, host: &mut dyn Host) -> Result<(), Error> {
        let (timers, connections, serial) = {
            let f = self.program.bridge.lock().unwrap();
            f.operations.store(0, std::sync::atomic::Ordering::Relaxed);
            (f.timers.clone(), f.connections.clone(), f.serial)
        };
        let result = self.run_tick(scene, host);
        let mut f = self.program.bridge.lock().unwrap();
        let snapshot = f.checkpoint.take();
        if result.is_err() {
            f.timers = timers;
            f.connections = connections;
            f.serial = serial;
            if let (Some(snapshot), Some(physics)) = (snapshot, &f.physics) {
                physics.lock().unwrap().world = amper_physics::World::restore(&snapshot);
            }
        }
        result
    }
    fn run_tick(&mut self, scene: &mut dyn SceneAdapter, host: &mut dyn Host) -> Result<(), Error> {
        let p = &self.program;
        let mut ids = scene.ids();
        ids.sort();
        if ids.len() > LIMIT {
            return Err(Error::new("Scene too large"));
        }
        let mut states = BTreeMap::new();
        let mut f = p.bridge.lock().unwrap();
        f.entities = ids
            .iter()
            .filter_map(|id| Some((id.clone(), scene.read(id)?)))
            .collect();
        f.effects.clear();
        f.seed = self.seed;
        f.tick = self.tick;
        f.input = host
            .actions()
            .into_iter()
            .map(|k| {
                let v = host.input(&k);
                (k, v)
            })
            .collect();
        let active: Vec<_> = f
            .input
            .iter()
            .filter(|(_, v)| **v != 0)
            .map(|(k, _)| k.clone())
            .collect();
        let scripted: Vec<_> = f
            .entities
            .iter()
            .filter(|(_, e)| p.attached(e))
            .map(|(k, _)| k.clone())
            .collect();
        drop(f);
        for id in scripted {
            let mut f = p.bridge.lock().unwrap();
            f.id = id.clone();
            let Some(e) = f.entities.get_mut(&id) else {
                continue;
            };
            p.attach(e);
            let previous = self.states.get(&id);
            let fresh = previous.is_none();
            let scope = states
                .entry(id.clone())
                .or_insert_with(|| isolated(previous.unwrap_or(&p.initial)));
            for (k, v) in &e.components["Script"] {
                assign(scope, k, dynamic(v));
            }
            let depth = scope.len();
            scope
                .push_constant("tick", self.tick as i64)
                .push_constant("actor", api::Handle(id.clone()));
            let mut signals = self.events.clone();
            for (t, target, s) in &f.timers {
                if *t <= self.tick && target == &id {
                    signals.insert(s.clone());
                }
            }
            drop(f);
            let mut call = |name: &str, args: Vec<Dynamic>| -> Result<(), Error> {
                if p.ast
                    .iter_functions()
                    .any(|x| x.name == name && x.params.len() == args.len())
                {
                    let _ = p.engine.call_fn_with_options::<Dynamic>(
                        CallFnOptions::new().eval_ast(false),
                        scope,
                        &p.ast,
                        name,
                        args,
                    )?;
                }
                Ok(())
            };
            if fresh {
                call("ready", vec![])?
            }
            for event in &active {
                call("on_input", vec![event.clone().into()])?
            }
            for s in signals {
                let handler = p
                    .bridge
                    .lock()
                    .unwrap()
                    .connections
                    .get(&(id.clone(), s.clone()))
                    .cloned()
                    .unwrap_or_else(|| format!("on_{s}"));
                call(&handler, vec![])?;
            }
            for name in ["physics_process", "process"] {
                call(name, vec![(1.0 / 60.0).into()])?
            }
            scope.rewind(depth);
            if let Some(e) = p.bridge.lock().unwrap().entities.get_mut(&id) {
                for (k, v) in e.components.get_mut("Script").unwrap() {
                    let d = scope.get_value::<Dynamic>(k).ok_or_else(|| Error::new(k))?;
                    if dynamic(v).type_id() != d.type_id() {
                        return Err(Error::new(format!("Type changed for {k}")));
                    }
                    v.value = field(d).unwrap().value;
                }
            }
        }
        let mut f = p.bridge.lock().unwrap();
        let mut changes = BTreeMap::new();
        for id in ids {
            if !f.entities.contains_key(&id) {
                changes.insert(id, None);
            }
        }
        for (id, e) in std::mem::take(&mut f.entities) {
            if scene.read(&id).as_ref() != Some(&e) {
                changes.insert(id, Some(e));
            }
        }
        if !changes.is_empty() {
            amper_edit::History::default()
                .batch(scene, changes, false)
                .map_err(Error::new)?;
        }
        states.retain(|id, _| scene.inspect(id).is_some());
        f.connections.retain(|(id, _), _| states.contains_key(id));
        f.timers.retain(|(_, id, _)| states.contains_key(id));
        self.states = states;
        self.seed = f.seed;
        f.timers.retain(|(t, _, _)| *t > self.tick);
        self.events.clear();
        for (id, e) in f.effects.drain(..) {
            if let Effect::Signal(s) = &e {
                self.events.insert(s.clone());
            }
            host.effect(&id, e);
        }
        self.tick = self.tick.wrapping_add(1);
        Ok(())
    }
    pub fn debugger(&mut self, hook: Option<api::DebugHook>) {
        self.program.bridge.lock().unwrap().debug = hook
    }
    pub fn physics(&mut self, world: Arc<Mutex<Physics>>) {
        self.program.bridge.lock().unwrap().physics = Some(world)
    }
}
pub use api::{DebugHook, Location, Physics};
#[cfg(test)]
mod tests;
/// A debugger reads a snapshot. Watch expressions cannot change live gameplay.
pub struct Probe(std::sync::Weak<Mutex<api::Frame>>);
impl Runtime {
    pub fn probe(&self) -> Probe {
        Probe(Arc::downgrade(&self.program.bridge))
    }
}
impl Probe {
    fn engine(&self) -> Engine {
        let mut snapshot = api::Frame::default();
        if let Some(shared) = self.0.upgrade() {
            let current = shared.lock().unwrap();
            snapshot.entities = current.entities.clone();
            snapshot.input = current.input.clone();
            snapshot.seed = current.seed;
            snapshot.id = current.id.clone();
            snapshot.tick = current.tick;
        }
        let mut engine = api::engine(Arc::new(Mutex::new(snapshot)));
        engine
            .set_max_operations(512)
            .set_max_string_size(1024)
            .set_max_array_size(256);
        engine
    }
    pub fn condition(&self, expr: &str, scope: &Scope<'_>) -> Result<bool, Error> {
        self.engine()
            .eval_expression_with_scope::<bool>(&mut isolated(scope), expr)
            .map_err(Error::from)
    }
    pub fn watch(&self, expr: &str, scope: &Scope<'_>) -> String {
        self.engine()
            .eval_expression_with_scope::<Dynamic>(&mut isolated(scope), expr)
            .map_or_else(|e| e.to_string(), |v| v.to_string())
    }
}

/// Only identifier-sized resource names are accepted by the editor loader.
pub fn imports(source: &str) -> impl Iterator<Item = (&str, &str)> {
    source.lines().filter_map(|line| {
        let (name, alias) = line
            .trim()
            .strip_prefix("import \"")?
            .split_once("\" as ")?;
        let alias = alias.split(';').next()?.trim();
        [name, alias]
            .iter()
            .all(|n| {
                !n.is_empty()
                    && n.len() <= 64
                    && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
            .then_some((name, alias))
    })
}
#[cfg(not(target_arch = "wasm32"))]
fn read_script(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(path)?
        .take((LIMIT + 1) as u64)
        .read_to_string(&mut text)?;
    if text.len() > LIMIT {
        return Err(std::io::Error::other("Script exceeds 64 KiB"));
    }
    Ok(text)
}
#[cfg(not(target_arch = "wasm32"))]
pub fn load_modules(
    path: &std::path::Path,
    source: &str,
) -> Result<BTreeMap<String, String>, Error> {
    let mut out = BTreeMap::new();
    let mut pending = imports(source)
        .map(|(k, _)| k.to_owned())
        .collect::<BTreeSet<_>>();
    let mut bytes = source.len();
    for _ in 0..16 {
        let Some(k) = pending.pop_first() else { break };
        let file = path.with_file_name(format!("{k}.rhai"));
        if file.is_symlink() {
            return Err(Error::new("Module links are disabled"));
        }
        let text = read_script(&file).map_err(|err| Error::new(format!("{k}: {err}")))?;
        bytes += text.len();
        if bytes > LIMIT {
            return Err(Error::new("Script exceeds 64 KiB"));
        }
        pending.extend(
            imports(&text)
                .filter(|(dep, _)| !out.contains_key(*dep) && *dep != k)
                .map(|(dep, _)| dep.to_owned()),
        );
        out.insert(k, text);
    }
    if !pending.is_empty() {
        return Err(Error::new("Module budget exceeded"));
    }
    Ok(out)
}
