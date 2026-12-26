//! Scene-local script workspace.
mod koob;
use super::*;
use amper_script::{API, LIMIT, Program, SAMPLE};
use std::{cell::Cell, io, path::PathBuf, rc::Rc};
use std::{
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};
#[derive(Default)]
pub struct PreviewState {
    pub(super) project: std::cell::OnceCell<PathBuf>,
    pub(super) rules: std::cell::RefCell<Option<amper_edit::rules::Snapshot>>,
    /// Why the game sent no rules.
    pub(super) trouble: std::cell::RefCell<Option<String>>,
    /// The debugger holds the game.
    pub(super) held: Cell<bool>,
    pub(super) inspecting_rules: Cell<bool>,
    pub(super) remote_conditions: std::cell::RefCell<
        std::collections::BTreeMap<String, std::collections::BTreeMap<usize, String>>,
    >,
    pub(super) points: std::cell::RefCell<std::collections::BTreeMap<String, BTreeSet<usize>>>,
    #[cfg(test)]
    pub(super) stop: Cell<(usize, bool, bool)>,
    pub(super) focused: Cell<bool>,
    open: Cell<bool>,
    pub(super) release_input: Cell<bool>,
    pub dt: Cell<f32>,
    poses: std::cell::RefCell<std::collections::BTreeMap<String, amper_edit::Transform>>,
}
impl PreviewState {
    pub fn get(&self) -> bool {
        self.open.get()
    }
    pub fn set(&self, visible: bool) {
        self.open.set(visible);
        if !visible {
            self.focused.set(false);
            self.poses.borrow_mut().clear();
        }
    }
    pub fn transform(&self, id: &str) -> Option<amper_edit::Transform> {
        self.poses.borrow().get(id).copied()
    }
}
pub type Toggle = Rc<PreviewState>;
struct Trial {
    scene: JsonScene,
    runtime: amper_script::Runtime,
    others: std::collections::BTreeMap<String, amper_script::Runtime>,
    physics: Option<(
        Arc<Mutex<amper_script::Physics>>,
        amper_physics::scene::BodyMap,
    )>,
    tick: u64,
    authored: std::collections::BTreeMap<String, amper_edit::Entity>,
}
impl Trial {
    fn load_physics(&mut self) -> Result<(), String> {
        let (world, bodies) = amper_physics::scene::load(&self.scene.entities)?;
        let characters = bodies
            .iter()
            .filter_map(|(id, handle)| {
                let body = world.bodies.get(*handle)?;
                if !body.is_kinematic() {
                    return None;
                }
                Some((id.clone(), *body.colliders().first()?))
            })
            .collect();
        let physics = Arc::new(Mutex::new(amper_script::Physics { world, characters }));
        self.runtime.physics(physics.clone());
        self.physics = Some((physics, bodies));
        Ok(())
    }
}

enum Update {
    Stop(usize, String, Option<String>),
    Done(Box<Trial>, Result<String, amper_script::Error>),
}
struct Session {
    resume: mpsc::Sender<bool>,
    updates: mpsc::Receiver<Update>,
    line: usize,
    id: String,
}
struct Inputs {
    action: &'static str,
    effect: String,
}
impl amper_script::Host for Inputs {
    fn input(&self, name: &str) -> i64 {
        i64::from(self.action == name)
    }
    fn effect(&mut self, _: &str, effect: amper_script::Effect) {
        if self.effect.len() < 1024 {
            if !self.effect.is_empty() {
                self.effect.push_str("  ");
            }
            self.effect.push_str(&format!("{effect:?}"));
        }
    }
}
/// Where F12 was pressed.
struct CallSite {
    resource: String,
    pos: usize,
    top: usize,
}
pub struct Script {
    rules: Option<koob::Panel>,
    last_scan: Option<std::time::Instant>,
    breaks: BTreeSet<usize>,
    callers: Vec<CallSite>,
    documents: std::collections::BTreeMap<String, Box<Script>>,
    watches: BTreeSet<String>,
    conditions: std::collections::BTreeMap<usize, String>,
    trial: Option<Trial>,
    session: Option<Session>,
    running: bool,
    elapsed: f32,
    right: bool,
    anchor: Option<usize>,
    shift: bool,
    completion: usize,
    resource: String,
    modules: Option<Result<std::collections::BTreeMap<String, String>, amper_script::Error>>,
    main: PathBuf,
    definition: Option<(String, String, usize)>,
    open: Toggle,
    path: PathBuf,
    source: String,
    disk: Option<String>,
    pos: usize,
    top: usize,
    scroll: usize,
    diagnostics: Option<(String, Vec<amper_script::Error>)>,
    ctrl: bool,
    status: String,
    was_open: bool,
    undo: Vec<ScriptEdit>,
    redo: Vec<ScriptEdit>,
}
struct ScriptEdit {
    source: String,
    pos: usize,
    first: usize,
    removed: usize,
    added: usize,
    lost: Vec<(usize, Option<String>)>,
    /// Where the text changed, and how many bytes this record takes out and puts in.
    at: usize,
    bytes: [usize; 2],
    /// Index and place of the call sites inside the text taken out.
    lost_sites: Vec<(usize, usize)>,
}

impl ScriptEdit {
    /// Keep the places F6 returns to on the text they were in.
    fn move_sites(&mut self, callers: &mut [CallSite], resource: &str) {
        let restored = std::mem::take(&mut self.lost_sites);
        let [cut, put] = self.bytes;
        for (i, site) in callers.iter_mut().enumerate() {
            if site.resource != resource || site.pos < self.at {
                continue;
            }
            let back = restored.iter().find(|(index, _)| *index == i);
            if let Some(&(_, pos)) = back.filter(|_| site.pos == self.at) {
                site.pos = pos;
            } else if site.pos >= self.at + cut {
                site.pos = site.pos - cut + put;
            } else {
                self.lost_sites.push((i, site.pos));
                site.pos = self.at;
            }
        }
        self.bytes = [put, cut];
    }
    // Keep breakpoints on surviving lines live, including toggles made after
    // typing. Only the lines that disappear need storage in the undo record.
    fn remap(
        &mut self,
        breaks: &mut BTreeSet<usize>,
        conditions: &mut std::collections::BTreeMap<usize, String>,
    ) {
        let mut restored = std::mem::take(&mut self.lost);
        for line in std::mem::take(breaks) {
            let condition = conditions.remove(&line);
            if line < self.first {
                restored.push((line, condition));
            } else if line >= self.first + self.removed {
                restored.push((line - self.removed + self.added, condition));
            } else {
                self.lost.push((line, condition));
            }
        }
        for (line, condition) in restored {
            breaks.insert(line);
            if let Some(expr) = condition {
                conditions.insert(line, expr);
            }
        }
        std::mem::swap(&mut self.removed, &mut self.added);
    }
}

fn read(path: &Path) -> io::Result<Option<String>> {
    use io::Read;
    match std::fs::File::open(path) {
        Ok(file) => {
            let mut text = String::new();
            file.take((LIMIT + 1) as u64).read_to_string(&mut text)?;
            if text.len() > LIMIT {
                return Err(io::Error::other("Script exceeds 64 KiB"));
            }
            Ok(Some(text))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
impl Script {
    pub fn new(open: Toggle, path: &Path) -> Self {
        let path = path.with_extension("amp");
        let (disk, status, source) = match read(&path) {
            Ok(Some(t)) => (Some(t.clone()), String::new(), t),
            Ok(None) => (None, String::new(), SAMPLE.into()),
            Err(e) => (None, e.to_string(), String::new()),
        };
        Self {
            rules: None,
            last_scan: None,
            trial: None,
            session: None,
            definition: None,
            running: false,
            elapsed: 0.,
            right: false,
            anchor: None,
            shift: false,
            completion: 0,
            resource: String::new(),
            modules: None,
            main: path.clone(),
            breaks: BTreeSet::new(),
            callers: Vec::new(),
            documents: Default::default(),
            watches: Default::default(),
            conditions: Default::default(),
            open,
            path,
            source,
            disk,
            pos: 0,
            top: 0,
            scroll: 0,
            diagnostics: None,
            ctrl: false,
            status,
            was_open: false,
            undo: vec![],
            redo: vec![],
        }
    }
    fn refresh(&mut self) -> bool {
        match read(&self.path) {
            Ok(text) if self.disk != text => {
                if text.is_none() {
                    self.status = "File removed • keeping buffer".into();
                    return false;
                }
                if self.unsaved() {
                    self.status = "Disk changed • save blocked".into();
                    return false;
                }
                self.disk = text;
                self.anchor = None;
                self.source = self.disk.clone().unwrap_or_else(|| SAMPLE.into());
                self.pos = 0;
                self.undo.clear();
                self.redo.clear();
                self.status = "Reloaded".into();
                return true;
            }
            Err(e) => self.status = e.to_string(),
            _ => {}
        }
        false
    }
    fn compile(&self, source: &str) -> Result<Program, amper_script::Error> {
        let modules = amper_script::load_modules(&self.path, source)?;
        Ok(Program::modules(source, &modules)?.named(&self.resource))
    }
    fn problems(&self) -> Vec<amper_script::Error> {
        let mut result = Vec::new();
        let mut lines = self.source.lines().collect::<Vec<_>>();
        for _ in 0..8 {
            let Err(error) = self.compile(&lines.join("\n")) else {
                break;
            };
            if error.module.is_some() {
                result.push(error);
                break;
            }
            let index = error.line.saturating_sub(1);
            result.push(error);
            let Some(line) = lines.get_mut(index) else {
                break;
            };
            if line.is_empty() {
                break;
            }
            *line = "";
            if lines.iter().all(|line| line.trim().is_empty()) {
                break;
            }
        }
        result
    }
    fn save(
        &mut self,
        scene: &mut dyn SceneAdapter,
        history: &mut amper_edit::History,
        attach: Option<&str>,
    ) -> io::Result<()> {
        use io::Write;
        let program = self.compile(&self.source);
        if attach.is_some()
            && let Err(err) = &program
        {
            return Err(io::Error::other(err.to_string()));
        }
        if let Some(expected) = &self.disk {
            amper_edit::save_if_unchanged(&self.path, expected.as_bytes(), self.source.as_bytes())?;
        } else {
            std::fs::File::create_new(&self.path)?.write_all(self.source.as_bytes())?;
        }
        let Ok(program) = program else {
            self.disk = Some(self.source.clone());
            self.status = "Saved source with errors. Scene unchanged".into();
            return Ok(());
        };
        let dropped = scene
            .ids()
            .into_iter()
            .filter(|id| {
                scene.read(id).is_some_and(|e| {
                    program.attached(&e) && !program.preserves(&e.components["Script"])
                })
            })
            .count();
        if let Err(err) = Self::sync(&program, scene, history, attach) {
            if let Some(previous) = &self.disk {
                amper_edit::save_if_unchanged(
                    &self.path,
                    self.source.as_bytes(),
                    previous.as_bytes(),
                )?;
            } else if read(&self.path)?.as_ref() == Some(&self.source) {
                std::fs::remove_file(&self.path)?;
            }
            return Err(err);
        }
        self.disk = Some(self.source.clone());
        if dropped > 0 {
            self.status =
                format!("Removed or reset fields on {dropped} entities. Undo in scene history.");
            return Ok(());
        }

        self.status = if attach.is_some() {
            "Attached"
        } else {
            "Saved"
        }
        .into();
        Ok(())
    }
    fn sync(
        program: &Program,
        scene: &mut dyn SceneAdapter,
        history: &mut amper_edit::History,
        attach: Option<&str>,
    ) -> io::Result<()> {
        let mut changes = std::collections::BTreeMap::new();
        for id in scene.ids() {
            if let Some(mut e) = scene.read(&id)
                && (attach == Some(&id) || program.attached(&e))
            {
                let before = e.clone();
                program.attach(&mut e);
                if before != e {
                    changes.insert(id, Some(e));
                }
            }
        }
        if !changes.is_empty() {
            history.batch(scene, changes, false)?;
        }
        Ok(())
    }
    fn step(
        &mut self,
        cx: &PanelCx<'_>,
        action: &'static str,
        single: bool,
    ) -> Result<String, amper_script::Error> {
        let Some(id) = cx.editor.selected.clone() else {
            return Ok("Select an entity".into());
        };
        if let Some(session) = &mut self.session {
            if session.line == 0 {
                return Ok("Running".into());
            }
            session.line = 0;
            if session.resume.send(single).is_err() {
                self.session = None;
                return Ok("Debugger expired".into());
            }
        } else {
            let modules = amper_script::load_modules(&self.path, &self.source)?;
            let program = if self
                .trial
                .as_ref()
                .is_some_and(|t| t.runtime.current(&self.source, &modules))
            {
                None
            } else {
                Some(Program::modules(&self.source, &modules)?.named(&self.resource))
            };
            let mut resources = BTreeSet::new();
            for entity in cx.scene.ids().iter().filter_map(|key| cx.scene.read(key)) {
                if !entity.components.contains_key("Script") {
                    continue;
                }
                let key = entity
                    .components
                    .get("ScriptResource")
                    .and_then(|c| c.get("source"))
                    .and_then(|f| match &f.value {
                        amper_edit::Value::Text(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .unwrap_or("");
                if key != self.resource {
                    resources.insert(key.to_owned());
                }
            }
            let mut loaded = vec![];
            for key in &resources {
                if key.len() > 64 || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    return Ok("Invalid script resource name".into());
                }
                let path = if key.is_empty() {
                    self.main.clone()
                } else {
                    self.main.with_file_name(format!("{key}.rhai"))
                };
                let text = match read(&path) {
                    Ok(Some(text)) => text,
                    Ok(None) if key == "enemy" => amper_script::ENEMY.into(),
                    Ok(None) if key.is_empty() => SAMPLE.into(),
                    _ => return Ok(format!("Missing resource {key}")),
                };
                let modules = amper_script::load_modules(&path, &text)?;
                if !self
                    .trial
                    .as_ref()
                    .and_then(|t| t.others.get(key))
                    .is_some_and(|r| r.current(&text, &modules))
                {
                    let other = Program::modules(&text, &modules)?.named(key);
                    loaded.push((key.clone(), text, other));
                }
            }
            let mut trial = self.trial.take().unwrap_or_else(|| Trial {
                scene: JsonScene::new(
                    PathBuf::new(),
                    cx.scene
                        .ids()
                        .into_iter()
                        .filter_map(|id| Some((id.clone(), cx.scene.read(&id)?)))
                        .collect(),
                ),
                runtime: Default::default(),
                others: Default::default(),
                physics: None,
                tick: 0,
                authored: Default::default(),
            });
            if let Some(program) = program {
                trial.runtime.install(&self.source, program);
            }
            trial.others.retain(|k, _| resources.contains(k));
            for (key, text, program) in loaded {
                trial.others.entry(key).or_default().install(&text, program);
            }
            let live_ids: BTreeSet<_> = cx.scene.ids().into_iter().collect();
            trial.authored.retain(|k, _| {
                if live_ids.contains(k) {
                    true
                } else {
                    trial.scene.entities.remove(k);
                    trial.physics = None;
                    false
                }
            });
            for key in live_ids {
                if let Some(live) = cx.scene.read(&key) {
                    if let Some(old) = trial.authored.insert(key.clone(), live.clone()) {
                        if old == live {
                            continue;
                        }
                        trial.physics = None;
                        if let Some(copy) = trial.scene.entities.get_mut(&key) {
                            copy.components.retain(|name, component| {
                                if let Some(before) = old.components.get(name) {
                                    if let Some(after) = live.components.get(name) {
                                        component.retain(|key, _| {
                                            !before.contains_key(key) || after.contains_key(key)
                                        });
                                    } else {
                                        return false;
                                    }
                                }
                                true
                            });
                            copy.local = live.local;
                            if old.transform != live.transform {
                                copy.transform = live.transform;
                            }
                            for (name, component) in &live.components {
                                for (k, v) in component {
                                    if old.components.get(name).and_then(|c| c.get(k)) != Some(v) {
                                        copy.components
                                            .entry(name.clone())
                                            .or_default()
                                            .insert(k.clone(), v.clone());
                                    }
                                }
                            }
                        }
                    } else {
                        trial.physics = None;
                        trial.scene.entities.insert(key, live);
                    }
                }
            }
            if trial.physics.is_none()
                && trial
                    .scene
                    .entities
                    .values()
                    .any(|e| e.components.contains_key("RigidBody"))
                && let Err(err) = trial.load_physics()
            {
                self.trial = Some(trial);
                return Ok(format!("Physics: {err}"));
            }
            let Some(e) = trial.scene.entities.get_mut(&id) else {
                self.running = false;
                self.trial = Some(trial);
                return Ok("Reset with F5".into());
            };
            if !trial.runtime.program().attached(e) {
                self.running = false;
                self.trial = Some(trial);
                return Ok("Attach this script or select an entity that uses it".into());
            }
            if let Some((physics, _)) = &trial.physics {
                for other in trial.others.values_mut() {
                    other.physics(physics.clone());
                }
            }

            let steps = if self.running {
                let count = ((self.elapsed * 60.).floor() as usize).clamp(1, 6);
                self.elapsed = (self.elapsed - count as f32 / 60.).max(0.);
                count
            } else {
                1
            };
            let (tx, updates) = mpsc::channel();
            let (resume, rx) = mpsc::channel();
            let breaks = self.breaks.clone();
            let conditions = self.conditions.clone();
            let watched = self.watches.clone();
            let imported = self
                .modules
                .as_ref()
                .and_then(|m| m.as_ref().ok())
                .cloned()
                .unwrap_or_default();
            let module_breaks = self
                .documents
                .iter()
                .map(|(key, s)| {
                    (
                        key.clone(),
                        (s.breaks.clone(), s.conditions.clone(), s.watches.clone()),
                    )
                })
                .collect::<std::collections::BTreeMap<_, _>>();
            let probe = trial.runtime.probe();
            let source = self.source.clone();
            self.session = Some(Session {
                resume,
                id,
                updates,
                line: 0,
            });
            std::thread::spawn(move || {
                let state = Mutex::new((single, rx, false));
                let channel = tx.clone();
                trial
                    .runtime
                    .debugger(Some(Arc::new(move |entity, site, scope| {
                        let module=site.module.map(|name|name.trim_end_matches(".rhai"));
                        let empty=Default::default();
                        let (breaks,conditions,watched)=if let Some(key)=module{
                            let (lines,checks,expressions)=module_breaks.get(key).unwrap_or(&empty);
                            (lines,checks,expressions)
                        }else{(&breaks,&conditions,&watched)};
                        let source=module.and_then(|key|imported.get(key)).unwrap_or(&source);
                        let line=site.line;
                        let mut control = state.lock().unwrap();
                        if control.2 {
                            return;
                        }
                        if !control.0&&!breaks.contains(&line){return;}
                        let condition = source
                            .lines()
                            .nth(line.saturating_sub(1))
                            .and_then(|s| s.split_once("// break if "))
                            .map(|(_, s)| s).or_else(||conditions.get(&line).map(String::as_str));

                        let mut problem = String::new();
                        if !control.0
                            && let Some(expr) = condition
                        {
                            match probe.condition(expr,scope) {
                                Ok(true) => {}
                                Ok(false) => return,
                                Err(e) => problem = format!("Condition error: {e}"),
                            }
                        }
                        let watches = source
                            .lines()
                            .filter_map(|l| l.trim().strip_prefix("// watch "))
                            .chain(watched.iter().map(String::as_str)).take(32)
                            .map(|expr| format!("{expr} = {}", probe.watch(expr,scope)))
                            .collect::<Vec<_>>()
                            .join("  ");
                        let values = scope
                            .iter()
                            .map(|(k, _, v)| format!("{k}={v}"))
                            .collect::<Vec<_>>()
                            .join("  ");
                        if channel
                            .send(Update::Stop(
                                line,
                                format!(
                                    "{entity}:{line} {problem}   Watch {watches}   Locals {values}   Stack {}",site.stack.join(" > ")
                                ),module.map(str::to_owned),
                            ))
                            .is_err()
                        {
                            control.2 = true;
                            return;
                        }
                        match control.1.recv_timeout(Duration::from_secs(600)) {
                            Ok(step) => control.0 = step,
                            Err(_) => control.2 = true,
                        }
                    })));
                let mut input = Inputs {
                    action,
                    effect: String::new(),
                };
                let result = (|| {
                    for _ in 0..steps {
                        let mut group = trial.others.values_mut().collect::<Vec<_>>();
                        group.push(&mut trial.runtime);
                        amper_script::tick_group(&mut group, &mut trial.scene, &mut input)?;
                        trial.tick += 1;
                        if let Some((physics, bodies)) = &trial.physics {
                            let mut physics = physics.lock().unwrap();
                            super::physics::step_attached(
                                &trial.scene,
                                &mut physics.world,
                                bodies,
                                &mut Vec::new(),
                            );
                            let mut updates = std::collections::BTreeMap::new();
                            for (id, h) in bodies {
                                if let Some(mut entity) = trial.scene.world_entity(id)
                                    && let Some(body) = physics.world.bodies.get(*h)
                                    && !body.is_fixed()
                                {
                                    entity.transform.translation =
                                        Vec3::from_array((*body.translation()).into());
                                    let q = body.rotation();
                                    entity.transform.rotation = Quat::from_xyzw(q.i, q.j, q.k, q.w);
                                    updates.insert(id.clone(), Some(entity));
                                }
                            }
                            amper_edit::tree::localize(&trial.scene, &mut updates);
                            trial
                                .scene
                                .entities
                                .extend(updates.into_iter().filter_map(|(id, e)| Some((id, e?))));
                        }
                    }
                    Ok(input.effect)
                })();
                trial.runtime.debugger(None);
                let _ = tx.send(Update::Done(Box::new(trial), result));
            });
        }
        Ok("Running".into())
    }
    fn update_trial(&mut self) -> Result<String, amper_script::Error> {
        let session = self.session.as_mut().unwrap();
        let id = session.id.clone();
        match session.updates.try_recv() {
            Err(mpsc::TryRecvError::Empty) => Ok("Running".into()),
            Ok(Update::Stop(line, text, module)) => {
                self.running = false;
                session.line = line;
                self.anchor = None;
                if let Some(key) = module
                    && let Some(source) = self
                        .modules
                        .as_ref()
                        .and_then(|m| m.as_ref().ok())
                        .and_then(|m| m.get(&key))
                {
                    self.definition = Some((
                        format!("{key}.rhai"),
                        source.clone(),
                        line.saturating_sub(1),
                    ));
                    return Ok(text);
                }
                self.pos = self
                    .source
                    .split_inclusive('\n')
                    .take(line.saturating_sub(1))
                    .map(str::len)
                    .sum();
                Ok(text)
            }
            Err(_) => {
                self.running = false;
                self.session = None;
                Ok("Debugger disconnected".into())
            }
            Ok(Update::Done(trial, result)) => {
                self.session = None;
                self.trial = Some(*trial);
                let effect = result?;
                let trial = self.trial.as_mut().unwrap();

                *self.open.poses.borrow_mut() = trial
                    .scene
                    .entities
                    .iter()
                    .filter(|(_, e)| e.local || e.components.contains_key("Script"))
                    .map(|(id, e)| (id.clone(), trial.scene.world_transform(id, e)))
                    .collect();
                let Some(e) = trial.scene.entities.get(&id) else {
                    return Ok("Despawned".into());
                };
                let state = e.components["Script"]
                    .iter()
                    .filter_map(|(name, f)| match f.value {
                        amper_edit::Value::Int { value, .. } => Some(format!("{name} {value}")),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("   ");
                Ok(format!(
                    "{} Tick {}   {}   {}",
                    trial.runtime.warnings.join(" "),
                    trial.tick,
                    effect,
                    state
                ))
            }
        }
    }
    fn find_occurrence(&mut self) {
        let p = self.pos;
        let (start, end) = if let Some(a) = self.anchor.filter(|a| *a != p) {
            (a.min(p), a.max(p))
        } else {
            let end = self.source[p..]
                .find(|c: char| !c.is_alphanumeric() && c != '_' && c != '.')
                .map_or(self.source.len(), |n| p + n);
            (self.word(), end)
        };
        let token = &self.source[start..end];
        if token.is_empty() {
            self.status = "Select text or place the cursor on a word".into();
            return;
        }
        let before = &self.source[..start];
        let after = &self.source[end..];
        let found = if self.shift {
            before
                .rfind(token)
                .or_else(|| after.rfind(token).map(|i| end + i))
        } else {
            after
                .find(token)
                .map(|i| end + i)
                .or_else(|| before.find(token))
        };
        let i = found.unwrap_or(start);
        self.anchor = Some(i);
        self.pos = i + token.len();
        self.status = if found.is_some() {
            String::new()
        } else {
            "Only occurrence".into()
        };
    }
    fn call_site(&self) -> CallSite {
        CallSite {
            resource: self.resource.clone(),
            pos: self.pos,
            top: self.top,
        }
    }
    fn word(&self) -> usize {
        self.source[..self.pos]
            .rfind(|c: char| !c.is_alphanumeric() && c != '_' && c != '.')
            .map_or(0, |i| {
                i + self.source[i..].chars().next().unwrap().len_utf8()
            })
    }
    fn hint<'a>(&'a self) -> Option<&'a str> {
        let start = self.word();
        let prefix = &self.source[start..self.pos];
        if prefix.is_empty() {
            return None;
        }
        let mut choices = Vec::new();
        let mut add = |item: &'a str| {
            if item.starts_with(prefix) && item != prefix && !choices.contains(&item) {
                choices.push(item)
            }
        };
        let before = &self.source[..start];
        if before.ends_with('"') {
            for line in self.source.lines() {
                for keyword in ["emit(\"", "connect(\""] {
                    if let Some((_, tail)) = line.split_once(keyword)
                        && let Some((name, _)) = tail.split_once('"')
                    {
                        add(name)
                    }
                }
            }
        } else {
            let mut source = self.source.as_str();
            if let Some(alias) = before
                .strip_suffix("::")
                .and_then(|s| s.rsplit(|c: char| !c.is_alphanumeric() && c != '_').next())
            {
                let (name, _) = amper_script::imports(source).find(|(_, a)| *a == alias)?;
                source = self.modules.as_ref()?.as_ref().ok()?.get(name)?;
            } else {
                for item in API {
                    add(item)
                }
            }
            for line in source.lines() {
                let line = line.trim_start().trim_start_matches("export ");
                if let Some(declaration) = line.strip_prefix("fn ") {
                    if let Some((signature, _)) = declaration.split_once('{') {
                        add(signature.trim());
                    }
                } else if let Some(rest) = line
                    .strip_prefix("let ")
                    .or_else(|| line.strip_prefix("const "))
                {
                    add(rest
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .next()
                        .unwrap_or_default());
                }
            }
        }
        choices.get(self.completion % choices.len().max(1)).copied()
    }
    fn edit(&mut self, start: usize, end: usize, text: &str) {
        let (start, end) = if let Some(a) = self.anchor.filter(|a| *a != self.pos) {
            (a.min(self.pos), a.max(self.pos))
        } else {
            (start, end)
        };
        if self.source.len() + text.len() - (end - start) > LIMIT {
            self.status = format!(
                "Edit exceeds 64 KiB · {} bytes in buffer",
                self.source.len()
            );
            return;
        }
        self.anchor = None;
        if self.undo.len() == 64 {
            self.undo.remove(0);
        }
        let mut edit = ScriptEdit {
            source: self.source.clone(),
            pos: self.pos,
            first: 1
                + self.source[..start].matches('\n').count()
                + usize::from(start != 0 && !self.source[..start].ends_with('\n')),
            removed: self.source[start..end].matches('\n').count(),
            added: text.matches('\n').count(),
            lost: Vec::new(),
            at: start,
            bytes: [end - start, text.len()],
            lost_sites: Vec::new(),
        };
        edit.remap(&mut self.breaks, &mut self.conditions);
        edit.move_sites(&mut self.callers, &self.resource);
        self.undo.push(edit);
        self.redo.clear();
        self.publish_breaks();
        self.completion = 0;
        self.source.replace_range(start..end, text);
        self.pos = start + text.len();
        self.status.clear();
    }
    fn publish_breaks(&self) {
        let mut conditions = self.open.remote_conditions.borrow_mut();
        if self.conditions.is_empty() {
            conditions.remove(&self.resource);
        } else {
            conditions.insert(self.resource.clone(), self.conditions.clone());
        }
        let mut points = self.open.points.borrow_mut();
        if self.breaks.is_empty() {
            points.remove(&self.resource);
        } else {
            points.insert(self.resource.clone(), self.breaks.clone());
        }
    }
    fn switch(&mut self, key: String) {
        if key == self.resource {
            return;
        }
        if self.unsaved() {
            self.status = "Save before switching scripts".into();
            return;
        }
        let mut next = if let Some(cached) = self.documents.remove(&key) {
            *cached
        } else {
            let mut next = Self::new(self.open.clone(), &self.main);
            if !key.is_empty() {
                next.resource = key.clone();
                next.path = self.main.with_file_name(format!("{key}.rhai"));
                next.disk = match read(&next.path) {
                    Ok(disk) => disk,
                    Err(err) => {
                        self.status = err.to_string();
                        return;
                    }
                };
                next.source = next
                    .disk
                    .clone()
                    .unwrap_or_else(|| amper_script::ENEMY.into());
            }
            next
        };
        self.running = false;
        next.callers = std::mem::take(&mut self.callers);
        next.documents = std::mem::take(&mut self.documents);
        if let Some(mut trial) = self.trial.take() {
            let runtime = trial.others.remove(&key).unwrap_or_default();
            trial.others.insert(
                self.resource.clone(),
                std::mem::replace(&mut trial.runtime, runtime),
            );
            next.trial = Some(trial);
        }
        let old = std::mem::replace(self, next);
        self.documents.insert(old.resource.clone(), Box::new(old));
    }
    fn key(&mut self, key: &KeyStroke, cx: &mut PanelCx<'_>) {
        let PhysicalKey::Code(code) = key.physical else {
            return;
        };
        if let Some(panel) = &mut self.rules {
            if key.pressed {
                match code {
                    Escape => self.rules = None,
                    F6 => {
                        if !panel.next() {
                            self.rules = None;
                            self.switch(String::new());
                        }
                    }
                    _ => panel.scroll(code),
                }
            }
            return;
        }
        if code == ArrowRight {
            self.right = key.pressed;
            if self.running {
                return;
            }
        }
        if matches!(code, ControlLeft | ControlRight | SuperLeft | SuperRight) {
            self.ctrl = key.pressed;
            return;
        }
        if matches!(code, ShiftLeft | ShiftRight) {
            self.shift = key.pressed;
            return;
        }
        if !key.pressed {
            return;
        }
        if self.session.is_some() && matches!(code, F6 | F12) {
            self.status = "Finish the tick before switching scripts".into();
            return;
        }
        if self.definition.is_some() {
            if matches!(code, F4 | F5 | F10 | F11) && self.session.is_some() {
                self.definition = None;
            } else {
                if matches!(code, Escape | F12) {
                    self.definition = None;
                }
                return;
            }
        }
        let p = self.pos;
        let left = self.source[..p]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        let right = p + self.source[p..].chars().next().map_or(0, char::len_utf8);
        let home = self.source[..p].rfind('\n').map_or(0, |i| i + 1);
        let end = self.source[p..]
            .find('\n')
            .map_or(self.source.len(), |i| i + p);
        if matches!(
            code,
            ArrowUp | ArrowDown | ArrowLeft | ArrowRight | Home | End
        ) {
            if self.shift {
                self.anchor.get_or_insert(p);
            } else {
                self.anchor = None;
            }
        }
        match code {
            KeyB | KeyW if self.ctrl => {
                let line = self.source[..p].matches('\n').count() + 1;
                let selection = self
                    .anchor
                    .map(|a| self.source[a.min(p)..a.max(p)].trim().to_owned())
                    .unwrap_or_default();
                if code == KeyB {
                    if selection.is_empty() {
                        self.conditions.remove(&line);
                        self.breaks.remove(&line);
                    } else {
                        self.conditions.insert(line, selection);
                        self.breaks.insert(line);
                    }
                    self.publish_breaks();
                } else if !selection.is_empty() && !self.watches.remove(&selection) {
                    self.watches.insert(selection);
                }
            }
            KeyA if self.ctrl => {
                self.anchor = Some(0);
                self.pos = self.source.len();
            }
            KeyC | KeyX if self.ctrl => {
                if let Some(a) = self.anchor {
                    match arboard::Clipboard::new()
                        .and_then(|mut c| c.set_text(&self.source[a.min(p)..a.max(p)]))
                    {
                        Ok(()) if code == KeyX => self.edit(p, p, ""),
                        Err(e) => self.status = e.to_string(),
                        _ => {}
                    }
                }
            }
            KeyV if self.ctrl => match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                Ok(t) => self.edit(p, p, &t.replace("\r\n", "\n")),
                Err(e) => self.status = e.to_string(),
            },
            KeyF if self.ctrl => {
                self.find_occurrence();
            }
            F2 => {
                self.running = !self.running;
            }
            F6 => {
                let elsewhere = self
                    .callers
                    .last()
                    .is_none_or(|site| site.resource != self.resource);
                if elsewhere && self.unsaved() {
                    self.status = "Save before switching scripts".into();
                    return;
                }
                if let Some(site) = self.callers.pop() {
                    self.switch(site.resource.clone());
                    if self.resource != site.resource {
                        // The file could not be read. Keep the way back.
                        self.callers.push(site);
                        return;
                    }
                    self.pos = self.source.floor_char_boundary(site.pos);
                    self.top = site.top;
                    self.anchor = None;
                    return;
                }
                let mut keys = vec![String::new(), "enemy".into()];
                if let Some(parent) = self.main.parent()
                    && let Ok(files) = std::fs::read_dir(parent)
                {
                    let mut others = BTreeSet::new();
                    for entry in files.flatten().take(1024) {
                        let path = entry.path();
                        if path.extension().is_some_and(|ext| ext == "rhai")
                            && !path.is_symlink()
                            && let Some(key) = path.file_stem().and_then(|s| s.to_str())
                            && key != "enemy"
                            && key.len() <= 64
                            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        {
                            others.insert(key.to_string());
                        }
                    }
                    keys.extend(others);
                }
                let index = keys
                    .iter()
                    .position(|k| k == &self.resource)
                    .unwrap_or_default();
                if index + 1 == keys.len()
                    && let Some(panel) = koob::Panel::open(self)
                {
                    self.running = false;
                    self.ctrl = false;
                    self.shift = false;
                    self.right = false;
                    self.rules = Some(panel);
                    return;
                }
                let key = keys[(index + 1) % keys.len()].clone();
                self.switch(key);
            }
            F5 => {
                self.running = false;
                self.session = None;
                self.trial = None;
                self.open.poses.borrow_mut().clear();
                self.status = "Trial reset".into();
            }
            F4 | F10 | F11 => {
                self.status = self
                    .step(cx, if code == F11 { "right" } else { "" }, code == F4)
                    .unwrap_or_else(|e| e.to_string());
            }
            Escape => {
                self.open.set(false);
                *cx.focused = false
            }
            KeyS if self.ctrl => {
                if let Err(e) = self.save(cx.scene, &mut cx.editor.history, None) {
                    self.status = e.to_string()
                }
            }
            KeyZ | KeyY if self.ctrl => {
                let (src, dst) = if code == KeyZ {
                    (&mut self.undo, &mut self.redo)
                } else {
                    (&mut self.redo, &mut self.undo)
                };
                if let Some(mut edit) = src.pop() {
                    std::mem::swap(&mut self.source, &mut edit.source);
                    std::mem::swap(&mut self.pos, &mut edit.pos);
                    edit.remap(&mut self.breaks, &mut self.conditions);
                    edit.move_sites(&mut self.callers, &self.resource);
                    dst.push(edit);
                    self.anchor = None;
                    self.publish_breaks();
                }
            }
            F12 => {
                let start = self.word();
                let token = self.source[start..]
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .next();
                if let Some(alias) = self.source[..start]
                    .strip_suffix("::")
                    .and_then(|s| s.rsplit(|c: char| !c.is_alphanumeric() && c != '_').next())
                    && let Some((module, _)) = {
                        let mut imports = amper_script::imports(&self.source);
                        imports.find(|(_, a)| *a == alias)
                    }
                    && let Ok(Some(text)) =
                        read(&self.path.with_file_name(format!("{module}.rhai")))
                    && let Some((i, _)) = text.lines().enumerate().find(|(_, l)| {
                        l.trim()
                            .starts_with(&format!("fn {}(", token.unwrap_or("")))
                    })
                {
                    let name = module.to_string();
                    if self.unsaved() {
                        self.definition = Some((format!("{name}.rhai"), text, i));
                    } else {
                        let site = self.call_site();
                        self.switch(name);
                        if self.resource == site.resource {
                            return;
                        }
                        self.callers.push(site);
                        self.pos = self
                            .source
                            .split_inclusive('\n')
                            .take(i)
                            .map(str::len)
                            .sum();
                        self.anchor = None;
                    }
                    return;
                }
                let mut offset = 0;
                for line in self.source.split_inclusive('\n') {
                    let mut words = line
                        .trim()
                        .trim_start_matches("export ")
                        .split(|c: char| c.is_whitespace() || c == '(');
                    if token.is_some()
                        && matches!(words.next(), Some("fn" | "let" | "const"))
                        && words.next() == token
                    {
                        let line = offset..offset + line.len();
                        if !line.contains(&self.pos) {
                            let site = self.call_site();
                            self.callers.push(site);
                        }
                        self.pos = offset;
                        self.anchor = None;
                        return;
                    }
                    offset += line.len();
                }
                self.status = "No definition".into();
            }
            ArrowLeft => self.pos = left,
            ArrowRight => self.pos = right,
            Home => self.pos = home,
            End => self.pos = end,
            ArrowUp | ArrowDown => {
                let col = self.source[home..p].chars().count();
                let target = if code == ArrowUp {
                    self.source[..home.saturating_sub(1)]
                        .rfind('\n')
                        .map_or(0, |i| i + 1)
                } else {
                    (end + 1).min(self.source.len())
                };
                self.pos = target
                    + self.source[target..]
                        .chars()
                        .take_while(|c| *c != '\n')
                        .take(col)
                        .map(char::len_utf8)
                        .sum::<usize>();
            }
            Backspace => self.edit(left, p, ""),
            Delete => self.edit(p, right, ""),
            Enter => {
                let line = &self.source[home..p];
                let indent = line.len() - line.trim_start().len()
                    + if line.trim_end().ends_with('{') { 4 } else { 0 };
                self.edit(p, p, &format!("\n{}", " ".repeat(indent)))
            }
            Space if self.ctrl => {
                self.completion = self.completion.wrapping_add(1);
            }
            Tab => {
                if let Some(sig) = self.hint().map(str::to_owned) {
                    self.edit(self.word(), p, &sig)
                } else {
                    self.edit(p, p, "  ")
                }
            }
            _ if !self.ctrl => {
                if let Some(t) = &key.text
                    && !t.chars().any(char::is_control)
                {
                    self.edit(p, p, t)
                }
            }
            _ => {}
        }
    }
}
impl EditorPanel<PanelCx<'_>> for Script {
    fn scene_switched(&mut self, path: &Path) {
        self.open.points.borrow_mut().clear();
        self.open.remote_conditions.borrow_mut().clear();
        self.open.set(false);
        *self = Self::new(self.open.clone(), path);
    }
    fn dock(&self) -> Dock {
        Dock::Workspace
    }
    fn extent(&self) -> f32 {
        if self.open.get() { 1.0 } else { 0. }
    }
    fn unsaved(&self) -> bool {
        self.source
            != self.disk.as_deref().unwrap_or(if self.resource.is_empty() {
                SAMPLE
            } else {
                amper_script::ENEMY
            })
    }
    fn save_resource(
        &mut self,
        scene: &mut dyn SceneAdapter,
        history: &mut amper_edit::History,
    ) -> io::Result<()> {
        if self.unsaved() {
            self.save(scene, history, None)?
        }
        Ok(())
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        if !self.open.get() {
            self.running = false;
            self.session = None;
            self.trial = None;
            self.was_open = false;
            *cx.focused = false;
            self.ctrl = false;
            self.shift = false;
            self.right = false;
            return;
        }
        if !self.was_open || cx.pressed {
            *cx.focused = true;
            self.was_open = true;
        }
        if self.rules.is_none()
            && self
                .last_scan
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(50))
        {
            self.last_scan = Some(std::time::Instant::now());
            let changed = self.refresh();
            let modules = amper_script::load_modules(&self.path, &self.source);
            if self.modules.as_ref() != Some(&modules) {
                self.diagnostics = None;
                self.modules = Some(modules);
            }
            if changed && let Ok(program) = self.compile(&self.source) {
                if cx.scene.ids().iter().any(|id| {
                    cx.scene.read(id).is_some_and(|e| {
                        program.attached(&e)
                            && e.components
                                .get("Script")
                                .is_some_and(|c| !program.preserves(c))
                    })
                }) {
                    self.status = "Save to remove or retype fields".into();
                } else if let Err(e) = Self::sync(&program, cx.scene, &mut cx.editor.history, None)
                {
                    self.status = e.to_string();
                }
            }
        }
        if self.open.release_input.take() || !*cx.focused {
            self.ctrl = false;
            self.shift = false;
            self.right = false;
        }
        if self.session.as_ref().is_some_and(|s| s.line == 0) {
            self.status = self.update_trial().unwrap_or_else(|e| {
                self.running = false;
                e.to_string()
            });
        }
        if self.running {
            self.elapsed = (self.elapsed + self.open.dt.get()).min(0.1);
        } else {
            self.elapsed = 0.;
        }
        if self.running
            && self.elapsed >= 1. / 60.
            && self.session.is_none()
            && let Err(e) = self.step(cx, if self.right { "right" } else { "" }, false)
        {
            self.running = false;
            self.status = e.to_string();
        }
        let previous = self.pos;
        for key in cx.keys {
            self.key(key, cx)
        }
        self.open.focused.set(*cx.focused);
        self.open.inspecting_rules.set(self.rules.is_some());
        if let Some(panel) = &mut self.rules {
            panel.refresh(&self.main, &self.open);
            panel.show(cx, b, &self.open);
            return;
        }
        #[cfg(test)]
        self.open.stop.set((
            self.session.as_ref().map_or(0, |s| s.line),
            self.definition.is_some(),
            *cx.focused,
        ));
        let rows = ((b.height - 134.) / 21.).max(1.) as usize;
        if let Some((name, text, first)) = &mut self.definition {
            if cx.wheel != 0. {
                *first = first
                    .saturating_add_signed(if cx.wheel > 0. { -3 } else { 3 })
                    .min(text.lines().count().saturating_sub(1));
            }
            let o = Vec2::new(b.x, b.y);
            cx.frame
                .panels
                .push(Rect::new(o, Vec2::new(b.width, b.height)));
            cx.frame.labels.push((
                o + Vec2::new(14., 8.),
                if self.session.is_some() {
                    format!("{name}   Paused   F4 Step   F10 Resume")
                } else {
                    format!("{name}    Definition    Esc Back")
                },
                [0.31, 0.83, 1., 1.],
            ));
            if self.session.is_some() {
                for (i, part) in self.status.split("   ").take(4).enumerate() {
                    cx.frame.labels.push((
                        o + Vec2::new(14., b.height - 96. + 21. * i as f32),
                        part.chars()
                            .take(((b.width - 24.) / 10.) as usize)
                            .collect(),
                        [0.7, 0.86, 1., 1.],
                    ));
                }
            }
            for (line, body) in text.lines().enumerate().skip(*first).take(rows) {
                cx.frame.code.push((
                    o + Vec2::new(12., 36. + 21. * (line - *first) as f32),
                    format!("{:>4}  {body}", line + 1)
                        .chars()
                        .take(((b.width - 24.) / 10.) as usize)
                        .collect(),
                    [0.91, 0.92, 1., 1.],
                ));
            }
            return;
        }
        if cx.wheel != 0. {
            self.top = self
                .top
                .saturating_add_signed(if cx.wheel > 0. { -3 } else { 3 });
        }
        if (cx.pressed || cx.held)
            && let Some(pt) = cx.cursor
        {
            let (x, y) = (pt.x - b.x, pt.y - b.y);
            if cx.pressed && y < 34. && (180. ..390.).contains(&x) {
                let selected = cx.editor.selected.clone();
                let attach = if x < 290. { selected.as_deref() } else { None };
                if x < 290. && attach.is_none() {
                    self.status = "Select an entity first".into();
                } else if let Err(e) = self.save(cx.scene, &mut cx.editor.history, attach) {
                    self.status = e.to_string();
                }
            } else if y >= 34. {
                let line = self.top + ((y - 34.) / 21.) as usize;
                if cx.pressed && x < 52. && line < self.source.lines().count() {
                    if self.breaks.remove(&(line + 1)) {
                        self.conditions.remove(&(line + 1));
                    } else {
                        self.breaks.insert(line + 1);
                    }
                    self.publish_breaks();
                }
                let offset: usize = self
                    .source
                    .split_inclusive('\n')
                    .take(line)
                    .map(str::len)
                    .sum();
                if cx.pressed {
                    self.anchor = None;
                } else {
                    self.anchor.get_or_insert(self.pos);
                }
                self.pos = offset
                    + self.source[offset..]
                        .chars()
                        .take_while(|c| *c != '\n')
                        .take(self.scroll + ((x - 62.) / 10.).round() as usize)
                        .map(char::len_utf8)
                        .sum::<usize>();
            }
        }
        let row = self.source[..self.pos].matches('\n').count();
        if self.pos != previous || !cx.keys.is_empty() {
            self.top = self.top.clamp((row + 1).saturating_sub(rows), row);
        }
        self.top = self
            .top
            .min(self.source.split('\n').count().saturating_sub(rows));
        let first = self.top;
        let o = Vec2::new(b.x, b.y);
        cx.frame
            .panels
            .push(Rect::new(o, Vec2::new(b.width, b.height)));
        let cyan = [0.31, 0.83, 1., 1.];
        let muted = [0.57, 0.66, 0.76, 1.];
        let red = [1., 0.47, 0.44, 1.];
        let mut label = |x: f32, y: f32, s: String, color| {
            if x < b.width - 10. && y < b.height - 14. {
                cx.frame.labels.push((
                    o + Vec2::new(x, y),
                    s.chars().take(((b.width - x) / 10.) as usize).collect(),
                    color,
                ))
            }
        };
        label(
            14.,
            7.,
            format!(
                "{}{}",
                self.path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .chars()
                    .take(15)
                    .collect::<String>(),
                if self.unsaved() { " *" } else { "" }
            ),
            [1.; 4],
        );
        label(185., 7., "+ Attach".into(), cyan);
        label(300., 7., "Save".into(), cyan);
        label(
            365.,
            7.,
            "F2 Run   F6 Script   F10 Tick   F11 Right".into(),
            muted,
        );
        if self
            .diagnostics
            .as_ref()
            .is_none_or(|(s, _)| s != &self.source)
        {
            self.diagnostics = Some((self.source.clone(), self.problems()));
        }
        let problems = &self.diagnostics.as_ref().unwrap().1;
        let error = problems.first();
        for (i, e) in problems.iter().take(3).enumerate() {
            label(
                14.,
                b.height - 94. + i as f32 * 20.,
                format!("Problem  {e}"),
                red,
            );
        }
        let col = self.source[..self.pos]
            .rsplit('\n')
            .next()
            .unwrap()
            .chars()
            .count();
        let width = ((b.width - 80.) / 10.).max(1.) as usize;
        let scroll = col.saturating_sub(width);
        self.scroll = scroll;
        for (i, line) in self.source.split('\n').enumerate().skip(first).take(rows) {
            let y = 36. + (i - first) as f32 * 21.;
            label(
                13.,
                y,
                format!("{:>3}", i + 1),
                if i == row { cyan } else { muted },
            );
            if i == row {
                let start = o + Vec2::new(5., y + 10.);
                cx.frame.lines.push((
                    start,
                    start + Vec2::X * (b.width - 10.),
                    20.,
                    [0.1, 0.25, 0.36, 0.4],
                ));
            }
            if self.breaks.contains(&(i + 1)) {
                label(2., y, "•".into(), red);
            }
            if self.session.as_ref().is_some_and(|s| s.line == i + 1) {
                label(44., y, ">".into(), cyan)
            }
            if let Some(a) = self.anchor {
                let offset = line.as_ptr() as usize - self.source.as_ptr() as usize;
                let left = a.min(self.pos).saturating_sub(offset).min(line.len());
                let right = a.max(self.pos).saturating_sub(offset).min(line.len());
                if right > left {
                    let x = |i| {
                        62. + line[..i].chars().count().saturating_sub(scroll).min(width) as f32
                            * 10.
                    };
                    cx.frame.lines.push((
                        o + Vec2::new(x(left), y + 10.),
                        o + Vec2::new(x(right), y + 10.),
                        19.,
                        [0.2, 0.48, 0.78, 0.85],
                    ));
                }
            }
            let mut comment = false;
            let mut word = 0;
            for (j, ch) in line.chars().enumerate() {
                if ch == '/' && line.chars().nth(j + 1) == Some('/') {
                    comment = true
                }
                if ch.is_whitespace() {
                    if word > 0 {
                        word = 2
                    }
                    continue;
                }
                if word == 0 {
                    word = 1
                }
                if j < scroll || j > scroll + width {
                    continue;
                }
                let color = if comment {
                    [0.5, 0.76, 0.58, 1.]
                } else if word == 1 {
                    cyan
                } else if ch.is_ascii_digit() {
                    [1., 0.76, 0.4, 1.]
                } else {
                    [0.91, 0.92, 1., 1.]
                };
                cx.frame.code.push((
                    o + Vec2::new(62. + (j - scroll) as f32 * 10., y),
                    ch.to_string(),
                    color,
                ));
            }
            if i == row && *cx.focused {
                let p = o + Vec2::new(61. + (col - scroll) as f32 * 10., y);
                cx.frame.lines.push((p, p + Vec2::Y * 19., 1.5, cyan));
            }
            if let Some(e) = problems
                .iter()
                .find(|e| e.module.is_none() && e.line == i + 1)
            {
                let offset = e.column.saturating_sub(1);
                let length = line
                    .chars()
                    .skip(offset)
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .count()
                    .max(1);
                if (scroll..scroll + width).contains(&offset) {
                    let left = o + Vec2::new(62. + (offset - scroll) as f32 * 10., y + 19.);
                    cx.frame.lines.push((
                        left,
                        left + Vec2::X * (length.min(width + scroll - offset) as f32 * 10.),
                        2.,
                        red,
                    ));
                }
                label(
                    90. + line.chars().count() as f32 * 10.,
                    y,
                    e.message.clone(),
                    red,
                );
            }
        }
        if self.session.as_ref().is_some_and(|s| s.line != 0) && problems.is_empty() {
            for (row, part) in self.status.split("   ").skip(1).take(3).enumerate() {
                label(
                    14.,
                    b.height - 94. + row as f32 * 21.,
                    part.into(),
                    if row == 0 { cyan } else { muted },
                );
            }
        }
        if self.session.is_none()
            && problems.is_empty()
            && let Some(pt) = cx.cursor
            && pt.x >= b.x + 62.
            && pt.y >= b.y + 36.
            && let Some(line) = self
                .source
                .lines()
                .nth(first + ((pt.y - b.y - 36.) / 21.) as usize)
        {
            let x = scroll + ((pt.x - b.x - 62.) / 10.) as usize;
            let word: String = line
                .chars()
                .take(x)
                .collect::<String>()
                .rsplit(|c: char| !c.is_alphanumeric() && c != '_' && c != '.')
                .next()
                .unwrap_or("")
                .chars()
                .chain(
                    line.chars()
                        .skip(x)
                        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.'),
                )
                .collect();
            if let Some(sig) = API.iter().find(|sig| sig.split('(').next() == Some(&word)) {
                let doc = match word.as_str() {
                    "translate" => "Move the current entity by a Vec3 displacement.",
                    "query" => "Return matching entities in stable ID order.",
                    "connect" => "Call a named function when the signal arrives.",
                    "emit" => "Deliver a signal next tick.",
                    "timer" => "Schedule a signal for this entity.",
                    "random" => "Draw from the seeded stream in [0, 1).",
                    "input" => "Read the current action value.",
                    "play" => "Start the registered animation clip.",
                    "blend" => "Crossfade to a clip over seconds.",
                    "audio" => "Play a registered sound.",
                    "stop" => "Stop this entity’s last voice for the sound.",
                    "spatial" => "Play a sound at a world position.",
                    "raycast" => "Return time of impact or -1 on a miss.",
                    "move_and_slide" => "Move a character at velocity in metres per second.",
                    "actor.get" => "Read a component field.",
                    "actor.set" => "Write a field of the same type.",
                    "spawn" => "Create an entity with one component.",
                    "despawn" => "Remove a live entity.",
                    "scene" => "Request a scene change from the host.",
                    _ => "",
                };
                label(14., b.height - 54., format!("{sig}   {doc}"), cyan);
            }
        }
        let (message, color) = if let Some(e) = error {
            (e.to_string(), red)
        } else {
            (
                if self.session.is_some() {
                    self.status.split("   ").next().unwrap_or_default().into()
                } else if self.status.is_empty() {
                    "Tab Complete    F12 Definition    F4 Step line".into()
                } else {
                    self.status.clone()
                },
                muted,
            )
        };
        label(
            14.,
            b.height - 27.,
            format!(
                "Ln {}   Col {}     {}     {}",
                row + 1,
                col + 1,
                self.hint().unwrap_or_default(),
                message
            ),
            color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oversized_paste_preserves_selection() {
        let mut tab = Script::new(Default::default(), Path::new("absent.json"));
        tab.source = "abc".into();
        tab.anchor = Some(0);
        tab.pos = 2;
        tab.edit(2, 2, &"x".repeat(LIMIT));
        assert_eq!(tab.source, "abc");
        assert_eq!(tab.anchor, Some(0));
        assert!(tab.status.contains("64 KiB"));
    }
    #[test]
    fn word_search_wraps_in_both_directions() {
        let mut tab = Script::new(Default::default(), Path::new("absent.json"));
        tab.source = "α α α".into();
        tab.pos = 2;
        tab.find_occurrence();
        assert_eq!(tab.anchor, Some(3));
        tab.shift = true;
        tab.find_occurrence();
        tab.find_occurrence();
        assert_eq!(tab.anchor, Some(6));
    }
    #[test]
    fn critic_disabled_condition() {
        let mut scene = JsonScene::new(Default::default(), Default::default());
        let mut tab = Script::new(Default::default(), Path::new("absent.json"));
        tab.open.set(true);
        tab.source = "a\nb\nc".into();
        tab.breaks.extend([2, 3]);
        tab.conditions.insert(2, "x".into());
        tab.edit(0, 0, "\n");
        let mut cx = PanelCx {
            resource_bounds: None,
            scene: &mut scene,
            editor: &mut Default::default(),
            frame: &mut Default::default(),
            cursor: Some(Vec2::new(14., 78.)),
            pressed: true,
            held: false,
            released: false,
            focused: &mut true,
            keys: &[],
            wheel: 0.,
        };
        tab.show(
            &mut cx,
            Bounds {
                width: 800.,
                height: 500.,
                ..Default::default()
            },
        );
        assert_eq!(tab.breaks, [4].into());
        tab.ctrl = true;
        tab.key(&KeyStroke::text(KeyZ, "", true), &mut cx);
        assert_eq!(tab.breaks, [3].into());
        assert!(tab.conditions.is_empty());
        assert!(tab.open.remote_conditions.borrow().is_empty());
    }
    #[test]
    fn nested_definitions_restore_call_sites() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("scene.json");
        std::fs::write(
            path.with_extension("amp"),
            "import \"one\" as a;\na::first();",
        )?;
        std::fs::write(
            dir.path().join("one.rhai"),
            "import \"two\" as b;\nfn first() {\nb::second();\n}",
        )?;
        std::fs::write(dir.path().join("two.rhai"), "fn second() {}")?;
        let mut tab = Script::new(Default::default(), &path);
        let mut scene = JsonScene::new(path, Default::default());
        let mut cx = PanelCx {
            resource_bounds: None,
            scene: &mut scene,
            editor: &mut Default::default(),
            frame: &mut Default::default(),
            cursor: None,
            pressed: false,
            held: false,
            released: false,
            focused: &mut true,
            keys: &[],
            wheel: 0.,
        };
        let mut sites = Vec::new();
        for (token, target, top) in [("first", "one", 1), ("second", "two", 2)] {
            tab.pos = tab.source.find(token).unwrap() + 1;
            tab.top = top;
            sites.push((tab.resource.clone(), tab.pos, tab.top));
            tab.key(&KeyStroke::text(F12, "", true), &mut cx);
            assert_eq!(tab.resource, target);
        }
        for site in sites.into_iter().rev() {
            tab.key(&KeyStroke::text(F6, "", true), &mut cx);
            assert_eq!((tab.resource.clone(), tab.pos, tab.top), site);
        }
        Ok(())
    }

    #[test]
    fn a_definition_in_the_same_script_returns_to_the_call() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("scene.json");
        std::fs::write(
            path.with_extension("amp"),
            "fn near() {}\nimport \"one\" as a;\na::first();\nnear();\n",
        )?;
        std::fs::write(dir.path().join("one.rhai"), "fn first() {}")?;
        let mut tab = Script::new(Default::default(), &path);
        let mut scene = JsonScene::new(path, Default::default());
        let mut cx = PanelCx {
            resource_bounds: None,
            scene: &mut scene,
            editor: &mut Default::default(),
            frame: &mut Default::default(),
            cursor: None,
            pressed: false,
            held: false,
            released: false,
            focused: &mut true,
            keys: &[],
            wheel: 0.,
        };
        // Through the import first, so its call site waits below the local one.
        tab.pos = tab.source.find("first").unwrap() + 1;
        let import = tab.pos;
        tab.key(&KeyStroke::text(F12, "", true), &mut cx);
        tab.key(&KeyStroke::text(F6, "", true), &mut cx);
        assert_eq!((tab.resource.as_str(), tab.pos), ("", import));

        let call = tab.source.rfind("near").unwrap() + 1;
        (tab.pos, tab.top) = (call, 3);
        tab.key(&KeyStroke::text(F12, "", true), &mut cx);
        assert_eq!(tab.pos, 0);
        // A second press on the definition itself is no new call.
        tab.key(&KeyStroke::text(F12, "", true), &mut cx);
        // An edit above the call moves it, and unsaved changes do not block the way back.
        tab.edit(0, 0, "// é\n");
        tab.top = 0;
        tab.key(&KeyStroke::text(F6, "", true), &mut cx);
        assert_eq!((tab.pos, tab.top), (call + "// é\n".len(), 3));
        assert!(tab.callers.is_empty());

        // Undo and redo move it too, also when the call itself was deleted for a while.
        let call = tab.pos;
        tab.key(&KeyStroke::text(F12, "", true), &mut cx);
        let source = tab.source.clone();
        tab.edit(0, 0, "// more\n");
        let site = |tab: &Script| tab.callers.last().unwrap().pos;
        assert_eq!(site(&tab), call + 8);
        tab.edit(call, source.len() + 8, "");
        assert_eq!(site(&tab), call);
        tab.ctrl = true;
        for (code, pos) in [
            (KeyZ, call + 8),
            (KeyZ, call),
            (KeyY, call + 8),
            (KeyY, call),
            (KeyZ, call + 8),
            (KeyZ, call),
        ] {
            tab.key(&KeyStroke::text(code, "", true), &mut cx);
            assert_eq!(site(&tab), pos);
        }
        assert_eq!(tab.source, source);
        tab.ctrl = false;
        tab.key(&KeyStroke::text(F6, "", true), &mut cx);
        assert_eq!(tab.pos, call);
        Ok(())
    }

    #[test]
    fn critic_script_history() {
        let mut scene = JsonScene::new(Default::default(), Default::default());
        let mut tab = Script::new(Default::default(), Path::new("absent.json"));
        tab.source = "a\nb\nc".into();
        tab.breaks.insert(2);
        tab.conditions.insert(2, "x".into());
        tab.edit(0, 0, "\n");
        tab.breaks.insert(4);
        tab.ctrl = true;
        for (code, line) in [(KeyZ, 2), (KeyY, 3), (KeyZ, 3), (KeyY, 0)] {
            if code == KeyZ && line == 3 {
                tab.edit(3, 5, "");
                assert!(tab.conditions.is_empty());
            }
            tab.key(
                &KeyStroke::text(code, "", true),
                &mut PanelCx {
                    resource_bounds: None,
                    scene: &mut scene,
                    editor: &mut Default::default(),
                    frame: &mut Default::default(),
                    cursor: None,
                    pressed: false,
                    held: false,
                    released: false,
                    focused: &mut true,
                    keys: &[],
                    wheel: 0.,
                },
            );
            if line == 0 {
                assert_eq!(tab.breaks, [3].into());
                assert!(tab.open.remote_conditions.borrow().is_empty());
                continue;
            }
            assert_eq!(tab.breaks, [line, line + 1].into());
            assert_eq!(tab.open.points.borrow()[&tab.resource], tab.breaks);
            assert_eq!(
                tab.open.remote_conditions.borrow()[&tab.resource][&line],
                "x"
            );
        }
    }
    #[test]
    fn attach_undo_and_conflict() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut scene = JsonScene::new(
            dir.path().join("game.json"),
            [("player".into(), amper_edit::Entity::default())].into(),
        );
        let mut history = amper_edit::History::default();
        let mut tab = Script::new(Default::default(), scene.path());
        tab.save(&mut scene, &mut history, Some("player"))?;
        assert_eq!(scene.entities["player"].components["Script"].len(), 3);
        history.undo(&mut scene)?;
        assert!(!scene.entities["player"].components.contains_key("Script"));
        tab.edit(0, 0, "// local\n");
        std::fs::write(&tab.path, "// external")?;
        tab.refresh();
        assert!(tab.save(&mut scene, &mut history, None).is_err());
        assert_eq!(std::fs::read_to_string(tab.path)?, "// external");
        Ok(())
    }
    #[test]
    fn switching_tabs_rebinds_source_and_clears_trial_state() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("a.json");
        let second = dir.path().join("b.json");
        std::fs::write(first.with_extension("amp"), "# first")?;
        std::fs::write(second.with_extension("amp"), "export speed 2")?;
        let mut tab = Script::new(Default::default(), &first);
        tab.open.set(true);
        tab.breaks.insert(1);
        tab.scene_switched(&second);
        assert!(!tab.open.get());
        assert!(tab.breaks.is_empty());
        assert_eq!(tab.source, "export speed 2");
        tab.edit(0, 0, "# changed\n");
        let mut scene = JsonScene::new(second.clone(), Default::default());
        tab.save(&mut scene, &mut Default::default(), None)?;
        assert_eq!(
            std::fs::read_to_string(first.with_extension("amp"))?,
            "# first"
        );
        assert_eq!(
            std::fs::read_to_string(second.with_extension("amp"))?,
            "# changed\nexport speed 2"
        );
        Ok(())
    }
    #[test]
    fn save_incomplete_source_without_applying_it() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut scene = JsonScene::new(dir.path().join("draft.json"), Default::default());
        let mut tab = Script::new(Default::default(), scene.path());
        tab.edit(0, tab.source.len(), "fn draft(");
        let mut history = amper_edit::History::default();
        assert!(tab.save(&mut scene, &mut history, Some("player")).is_err());
        assert!(!tab.path.exists());
        tab.save(&mut scene, &mut history, None)?;
        assert_eq!(std::fs::read_to_string(&tab.path)?, "fn draft(");
        assert!(!tab.unsaved());
        Ok(())
    }
    #[test]
    fn complete_api() {
        let mut tab = Script::new(Default::default(), Path::new("absent.json"));
        tab.edit(0, tab.source.len(), "imp");
        assert_eq!(tab.hint(), Some("impulse(axis,value)"));
    }

    #[test]
    #[ignore = "real time reload benchmark"]
    #[allow(clippy::disallowed_methods, reason = "editor reload benchmark")]
    fn editor_reload() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut scene = JsonScene::new(
            dir.path().join("game.json"),
            [("player".into(), amper_edit::Entity::default())].into(),
        );
        let mut tab = Script::new(Default::default(), scene.path());
        let mut history = amper_edit::History::default();
        tab.save(&mut scene, &mut history, Some("player"))?;
        let mut runtime = amper_script::Runtime::default();
        runtime.reload(SAMPLE).unwrap();
        // wall-clock: real time from resource save through the first tick.
        let now = std::time::Instant::now();
        std::fs::write(&tab.path, SAMPLE.replace("1000", "500"))?;
        assert!(tab.refresh());
        let p = tab.compile(&tab.source).unwrap();
        Script::sync(&p, &mut scene, &mut history, None)?;
        runtime.install(&tab.source, p);
        runtime
            .tick(
                &mut scene,
                &mut Inputs {
                    action: "right",
                    effect: String::new(),
                },
            )
            .unwrap();
        assert!(scene.entities["player"].transform.translation.x > 0.);
        assert!(
            now.elapsed() < Duration::from_millis(100),
            "{:?}",
            now.elapsed()
        );
        Ok(())
    }
    #[test]
    fn multiple_errors() {
        let mut tab = Script::new(Default::default(), Path::new("absent.json"));
        tab.source = "let a = ;\nlet b = ;".into();
        let errors = tab.problems();
        assert_eq!(errors.len(), 2);
        assert!(errors[0].column > 1);
    }
}

#[test]
fn local_script_trial_publishes_attached_world_poses() {
    let mut scene = JsonScene::new("test.json".into(), Default::default());
    let root = scene.entities.entry("p".into()).or_default();
    root.components.insert("Script".into(), Default::default());
    root.transform.translation.x = 7.;
    root.transform.scale.x = 2.;
    let child = scene.entities.entry("p/c".into()).or_default();
    child.local = true;
    child.transform.translation.x = 3.;
    use amper_physics::scene::{PhysicsComponent, RigidBody};
    child
        .components
        .insert("RigidBody".into(), RigidBody::Static.fields());
    let mut script = Script::new(Default::default(), scene.path());
    let (tx, updates) = mpsc::channel();
    script.session = Some(Session {
        resume: mpsc::channel().0,
        updates,
        line: 0,
        id: "p".into(),
    });
    let mut trial = Trial {
        scene,
        runtime: Default::default(),
        others: Default::default(),
        physics: None,
        tick: 1,
        authored: Default::default(),
    };
    trial.load_physics().unwrap();
    let (physics, ids) = trial.physics.as_ref().unwrap();
    assert_eq!(
        physics.lock().unwrap().world.bodies[ids["p/c"]]
            .translation()
            .x,
        13.
    );
    tx.send(Update::Done(Box::new(trial), Ok(String::new())))
        .unwrap();
    script.update_trial().unwrap();
    assert_eq!(script.open.transform("p/c").unwrap().translation.x, 13.);
}

#[test]
fn koob_panel_follows_live_data_without_editing_or_stepping() -> io::Result<()> {
    use amper_edit::rules::{Problem, Snapshot, Version};
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("rules");
    std::fs::create_dir_all(root.join("logic"))?;
    std::fs::write(root.join("amper.koob"), "generated")?;
    std::fs::write(root.join("a.koob"), "first")?;
    let file = root.join("logic/b.koob");
    std::fs::write(&file, "function score(): int {\n  return missing\n}")?;
    let path = dir.path().join("scene.json");
    let mut tab = Script::new(Default::default(), &path);
    tab.open.set(true);
    let mut scene = JsonScene::new(path, Default::default());
    let next = [KeyStroke::text(F6, "", true)];
    let mut cx = PanelCx {
        resource_bounds: None,
        scene: &mut scene,
        editor: &mut Default::default(),
        frame: &mut Default::default(),
        cursor: None,
        pressed: false,
        held: false,
        released: false,
        focused: &mut true,
        keys: &next,
        wheel: 0.,
    };
    let bounds = Bounds {
        x: 0.,
        y: 0.,
        width: 1100.,
        height: 600.,
    };
    tab.key(&next[0], &mut cx);
    assert_eq!(tab.resource, "enemy");
    let source = tab.source.clone();
    tab.show(&mut cx, bounds);
    assert!(
        cx.frame
            .labels
            .iter()
            .any(|(_, s, _)| s == "[a.koob]   logic/b.koob")
    );
    let data = Snapshot {
        version: Version::Previous,
        world: vec![("score".into(), "6".into())],
        problems: vec![Problem {
            location: Some(("logic/b.koob".into(), 2)),
            message: "unknown name".into(),
        }],
    };
    tab.open.rules.replace(Some(data));
    *cx.frame = Default::default();
    tab.show(&mut cx, bounds);
    let has = |s: &str| cx.frame.labels.iter().any(|(_, text, _)| text.contains(s));
    assert!(has("Previous rules") && has("No stepping") && has("score = 6"));
    assert!(has("logic/b.koob:2  unknown name"));
    assert!(
        cx.frame
            .code
            .iter()
            .any(|(_, s, _)| s.starts_with("!   2") && s.contains("missing"))
    );
    for code in [F2, F4, F10, KeyX] {
        tab.key(&KeyStroke::text(code, "x", true), &mut cx);
    }
    assert!(!tab.running && tab.session.is_none() && tab.trial.is_none());
    assert_eq!(tab.source, source);
    assert!(!tab.unsaved());
    std::fs::write(&file, "fixed")?;
    tab.open.rules.replace(Some(Snapshot {
        version: Version::Live,
        problems: vec![],
        world: vec![("score".into(), "7".into())],
    }));
    tab.rules.as_mut().unwrap().scan = None;
    *cx.frame = Default::default();
    cx.keys = &[];
    tab.show(&mut cx, bounds);
    assert!(cx.frame.labels.iter().any(|(_, s, _)| s == "score = 7"));
    assert!(cx.frame.labels.iter().any(|(_, s, _)| s.contains("Live")));
    assert_eq!(cx.frame.code.len(), 1);
    assert!(cx.frame.code[0].1.ends_with("fixed"));
    assert!(!cx.frame.code[0].1.contains('!'));
    tab.key(&next[0], &mut cx);
    assert!(tab.rules.is_none() && tab.resource.is_empty());
    Ok(())
}

#[test]
fn koob_page_opens_only_with_something_to_show() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let tab = Script::new(Default::default(), &dir.path().join("scene.json"));
    assert!(koob::Panel::open(&tab).is_none());
    tab.open.rules.replace(Some(amper_edit::rules::Snapshot {
        version: amper_edit::rules::Version::BuiltIn,
        problems: vec![],
        world: vec![],
    }));
    assert!(koob::Panel::open(&tab).is_some());
    tab.open.rules.take();
    #[cfg(unix)]
    {
        let real = dir.path().join("real");
        std::fs::create_dir(&real)?;
        std::fs::write(real.join("a.koob"), "first")?;
        std::os::unix::fs::symlink(&real, dir.path().join("rules"))?;
        assert!(koob::Panel::open(&tab).is_some());
    }
    Ok(())
}

#[test]
fn koob_page_says_what_it_leaves_out() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("rules");
    std::fs::create_dir(&root)?;
    let path = dir.path().join("scene.json");
    let open = Toggle::default();
    let page = |open: &Toggle, name: &str| {
        let tab = Script::new(open.clone(), &path);
        let mut panel = koob::Panel::open(&tab).unwrap();
        while panel.name() != name && panel.next() {}
        assert_eq!(panel.name(), name);
        let mut frame = Default::default();
        panel.show(
            &mut PanelCx {
                resource_bounds: None,
                scene: &mut JsonScene::new(path.clone(), Default::default()),
                editor: &mut Default::default(),
                frame: &mut frame,
                cursor: None,
                pressed: false,
                held: false,
                released: false,
                focused: &mut true,
                keys: &[],
                wheel: 0.,
            },
            Bounds {
                x: 0.,
                y: 0.,
                width: 1100.,
                height: 600.,
            },
            open,
        );
        let labels = frame.labels.iter().map(|l| l.1.as_str());
        let code: Vec<_> = frame.code.iter().map(|l| l.1.clone()).collect();
        (labels.collect::<Vec<_>>().join("\n"), code)
    };
    // Over Rhai's limit, which isn't Koob's.
    std::fs::write(root.join("a.koob"), "// a line\n".repeat(7000))?;
    let (labels, code) = page(&open, "a.koob");
    assert!(code[0].contains("// a line") && !labels.contains("64 KiB"));
    assert!(!labels.contains("paused") && !labels.contains("Not all files"));
    std::fs::File::create(root.join("b.koob"))?.set_len((4 << 20) + 1)?;
    let (labels, code) = page(&open, "b.koob");
    assert!(code.is_empty() && labels.contains("over 4 MiB"));
    #[cfg(unix)]
    {
        // Koob loads a link to a file, and doesn't follow one to a folder.
        std::fs::write(dir.path().join("shared.koob"), "// shared")?;
        std::os::unix::fs::symlink("../shared.koob", root.join("c.koob"))?;
        std::os::unix::fs::symlink("..", root.join("circle"))?;
        let (labels, code) = page(&open, "c.koob");
        assert!(code[0].contains("// shared") && !labels.contains("circle"));
    }
    open.held.set(true);
    open.trouble.replace(Some("Snapshot exceeds".into()));
    // In a folder of their own, as nobody knows which of them come first.
    std::fs::create_dir(root.join("more"))?;
    for i in 0..1025 {
        std::fs::write(root.join("more").join(format!("{i}.txt")), "")?;
    }
    let (labels, _) = page(&open, "a.koob");
    for said in [
        "paused, nothing reloads",
        "Snapshot exceeds",
        "Not all files",
    ] {
        assert!(labels.contains(said), "{said}: {labels}");
    }
    // The files beside the scene come instead, and those of `rules` can still be missing.
    std::fs::remove_dir_all(&root)?;
    std::fs::create_dir(&root)?;
    for i in 0..1025 {
        std::fs::write(root.join(format!("{i}.txt")), "")?;
    }
    std::fs::write(dir.path().join("beside.koob"), "// beside")?;
    let (labels, code) = page(&open, "beside.koob");
    assert!(code[0].contains("// beside") && labels.contains("Not all files"));
    Ok(())
}
