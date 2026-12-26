//! Game rules in Koob. One program has the rules of the whole game, and a call of its `update`
//! is one step for all objects at once.
//!
//! ```no_run
//! # fn play(
//! #     scene: &mut dyn amper_edit::SceneAdapter,
//! #     host: &mut dyn amper_koob::Host,
//! # ) -> Result<(), amper_koob::Error> {
//! let mut rules = amper_koob::Rules::open("rules")?; // or `amper_koob::code!("rules")`
//! loop {
//!     if let Err(mistake) = rules.poll() {
//!         eprintln!("{mistake}"); // The rules from before the mistake go on.
//!     }
//!     rules.tick(scene, host)?;
//! }
//! # }
//! ```
//!
//! `amper.koob` says what the rules get and what they can call.
//!
//! [`code!`] needs a build script that calls `amper_koob_build::rules("rules")`. The rules are
//! then a part of the game, on every system. While you write the game on a computer, it loads
//! them from their folder instead, and [`Rules::poll`] takes in each change.
mod code;
mod inspect;
mod table;
mod view;
use amper_edit::{Component, Document, JsonScene, SceneAdapter};
use amper_physics::{
    Snapshot, World,
    character::Character,
    rapier::prelude::{QueryFilter, Ray, RigidBodyType},
};
pub use amper_script::{Effect, Host, Physics};
pub use code::Code;
#[doc(hidden)]
pub use koob;
pub use koob::{Engine, Quick, Script, Value};
use std::{
    collections::BTreeSet,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};
use table::Table;
pub use view::Pose;
use view::View;

/// What the rules get from Amper. [`Rules::open`] puts it beside them.
pub const TYPES: &str = include_str!("../../amper_koob_build/src/amper.koob");
const SECONDS: f64 = 1.0 / 60.0;

/// What went wrong, with the file and line if it was in the rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(
    /// The message.
    pub String,
);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}
impl From<String> for Error {
    fn from(e: String) -> Self {
        Self(e)
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self(e.to_string())
    }
}

/// What the rules reach while they run.
#[derive(Default)]
struct Reach {
    physics: Option<Arc<Mutex<Physics>>>,
    /// The objects' names by number.
    names: Vec<String>,
    /// The world from before the first change in this step.
    before: Option<Snapshot>,
}

/// The rules of a game, and the state that they keep.
pub struct Rules {
    reload: inspect::Reload,
    script: Script,
    generation: Arc<()>,
    world: Value,
    view: View,
    tables: Arc<[Table]>,
    reach: Arc<Mutex<Reach>>,
    // Before the first tick the scene has yet to be supplied.
    initial: Arc<OnceLock<Document>>,
    /// Signals from outside since the last step.
    signals: BTreeSet<String>,
    refused: Option<Refused>,
}

/// Files that had a mistake. Koob would compile them again in each poll.
struct Refused {
    /// Their hash. It only saves work: it doesn't know files outside of the folder, which the
    /// rules can import, so Koob is still asked now and then.
    files: u64,
    mistake: Error,
    /// How many polls there were since Koob was asked.
    polls: u32,
}
/// After so many polls Koob is asked again, although the files look the same. This isn't a time,
/// as browsers have no clock here.
const ASK: u32 = 60;

/// What one step comes to, before anything else has it.
struct Step {
    world: Value,
    /// The objects' names, if any object is new or gone.
    names: Option<Vec<String>>,
    /// Each with the number of the object that it is for.
    effects: Vec<(i64, Effect)>,
}

/// The rules' whole state at one moment. It shares its memory with the state that goes on from
/// there until one of them changes.
#[derive(Clone)]
pub struct Moment {
    initial: Option<Arc<OnceLock<Document>>>,
    generation: Arc<()>,
    world: Value,
    signals: BTreeSet<String>,
    tables: Arc<[Table]>,
}

fn engine(reach: &Arc<Mutex<Reach>>) -> Engine {
    let mut engine = Engine::default();
    let shared = reach.clone();
    engine.give(
        "Amper.raycast",
        move |(from, direction, length): ([f32; 3], [f32; 3], f64)| -> f64 {
            let zero = direction == [0.; 3];
            let finite = from.iter().chain(&direction).all(|x| x.is_finite());
            if zero || !finite || !(0.0..=f64::from(f32::MAX)).contains(&length) {
                return -1.0;
            }
            let reach = shared.lock().unwrap();
            let Some(physics) = &reach.physics else {
                return -1.0;
            };
            let ray = Ray::new(from.into(), direction.into());
            let world = &physics.lock().unwrap().world;
            world
                .raycast(&ray, length as f32, QueryFilter::default())
                .map_or(-1.0, |(_, hit)| f64::from(hit.time_of_impact))
        },
    );
    let shared = reach.clone();
    engine.give(
        "Amper.slide",
        move |(thing, velocity): (i64, [f32; 3])| -> [f32; 3] {
            slide(&mut shared.lock().unwrap(), thing, velocity).unwrap_or_default()
        },
    );
    engine
}
fn slide(reach: &mut Reach, thing: i64, velocity: [f32; 3]) -> Option<[f32; 3]> {
    let Reach {
        physics,
        names,
        before,
    } = reach;
    let mut physics = physics.as_ref()?.lock().unwrap();
    let name = names.get(usize::try_from(thing).ok()?)?;
    let &collider = physics.characters.get(name)?;
    let world = &mut physics.world;
    let body = world.bodies.get(world.colliders.get(collider)?.parent()?)?;
    if body.body_type() != RigidBodyType::KinematicPositionBased
        || !velocity.iter().all(|x| x.is_finite())
    {
        return None;
    }
    before.get_or_insert_with(|| world.snapshot());
    let moved = Character::default().move_and_slide(world, collider, velocity.into());
    Some(moved.translation.into())
}

impl Rules {
    /// Opens rules and calls their `start`. `code!("rules")` works on every system. The path of
    /// a folder does too, on a computer with the feature `live`.
    ///
    /// # Errors
    /// Says what is wrong in the rules, and where.
    pub fn open(code: impl Into<Code>) -> Result<Self, Error> {
        let code = code.into();
        if let Some(folder) = code.folder() {
            write_types(folder)?;
        }
        let reach = Arc::<Mutex<Reach>>::default();
        let reload = inspect::Reload::new(code.folder());
        let script = code.script(engine(&reach))?;
        Ok(Self {
            reload,
            generation: Arc::new(()),
            initial: Arc::default(),
            tables: tables(&script)?.into(),
            world: script.call("start", [])?,
            view: View::default(),
            signals: BTreeSet::new(),
            script,
            reach,
            refused: None,
        })
    }

    /// Compiles again if a file has changed, and goes on with the same state. Returns whether it
    /// did, which rules that are built in never do. A field that is new starts as what `start` gives it, or `newEnemy` in a row.
    ///
    /// # Errors
    /// Says what is wrong in the new rules, once for each change. The old ones stay in use.
    /// After a mistake, a change in a file outside of the folder can take 60 polls to be seen.
    pub fn poll(&mut self) -> Result<bool, Error> {
        let mut said = None;
        if let Some(mut old) = self.refused.take()
            && old.files == self.files()
        {
            old.polls += 1;
            if old.polls < ASK {
                self.refused = Some(old);
                return Ok(false);
            }
            said = Some(old.mistake);
        }
        self.reload().or_else(|mut mistake| {
            // Once more, with the hash from before: a file that changes meanwhile is new next time.
            let files = self.files();
            let known = said.as_ref() == Some(&mistake);
            if !known {
                match self.reload() {
                    // `false` too: then what runs is what the files hold by now.
                    Ok(changed) => return Ok(changed),
                    Err(e) => mistake = e,
                }
            }
            self.refused = Some(Refused {
                files,
                mistake: mistake.clone(),
                polls: 0,
            });
            if known { Ok(false) } else { Err(mistake) }
        })
    }
    /// A hash of the files in the rules' folder.
    fn files(&self) -> u64 {
        fn add(folder: &Path, hash: &mut DefaultHasher) {
            let inside = std::fs::read_dir(folder).into_iter().flatten().flatten();
            let mut inside: Vec<_> = inside.map(|f| (f.path(), f.file_type())).collect();
            inside.sort_by(|a, b| a.0.cmp(&b.0));
            for (path, kind) in inside {
                path.hash(hash);
                // Not a link to a folder, which could lead back here. The rules' own folder can be one.
                if kind.is_ok_and(|kind| kind.is_dir()) {
                    add(&path, hash);
                } else if path.extension().is_some_and(|e| e == "koob") {
                    std::fs::read(&path).ok().hash(hash);
                }
            }
        }
        let mut hash = DefaultHasher::new();
        if let Some(folder) = &self.reload.folder {
            // It can be away, or be a single file.
            folder.is_dir().hash(&mut hash);
            std::fs::read(folder).ok().hash(&mut hash);
            add(folder, &mut hash);
        }
        hash.finish()
    }
    fn reload(&mut self) -> Result<bool, Error> {
        let old = &self.world;
        let next = self.script.reload_with(|script| {
            let mut tables = tables(script)?;
            let fresh = script.call("start", [])?;
            let mut world = script.adopt_into(old, Some(fresh))?;
            for table in &mut tables {
                table.adopt(old, &mut world, script)?;
                if let Some(previous) = self.tables.iter().find(|t| t.row == table.row) {
                    table.remember(&world, previous)?;
                }
            }
            Ok((world, Arc::<[Table]>::from(tables)))
        });
        // Constructors run speculatively to supply defaults. Their physics
        // queries must never advance the live simulation.
        self.undo_physics();
        self.reload.record(&next);
        let next = next?;
        let changed = next.is_some();
        if let Some(next) = next {
            (self.world, self.tables) = next;
            self.generation = Arc::new(());
        }
        Ok(changed)
    }

    /// Lets the rules use this physics world. Whoever owns it steps it.
    pub fn physics(&mut self, physics: Arc<Mutex<Physics>>) {
        self.reach.lock().unwrap().physics = Some(physics);
    }
    /// Sends a signal that the rules hear in the next step.
    pub fn signal(&mut self, name: &str) {
        self.signals.insert(name.into());
    }
    /// Sets what `Amper.random` gives.
    ///
    /// # Errors
    /// Fails if the world has no `scene`.
    pub fn seed(&mut self, seed: i64) -> Result<(), Error> {
        Ok(self.world.set("scene.seed", seed)?)
    }
    /// The rules' state, to read parts of it by path, as in `rules.world().get("score")`.
    pub fn world(&self) -> &Value {
        &self.world
    }

    /// Remembers this moment. It costs next to nothing.
    pub fn save(&self) -> Moment {
        Moment {
            generation: self.generation.clone(),
            initial: (!self.view.started).then(|| self.initial.clone()),
            world: self.world.clone(),
            signals: self.signals.clone(),
            tables: self.tables.clone(),
        }
    }
    /// Goes back to a moment, and puts the scene's objects back to where they were.
    ///
    /// # Errors
    /// Fails if the scene refuses a change, or if the moment belongs to another rules instance or predates a reload.
    pub fn restore(&mut self, moment: &Moment, scene: &mut dyn SceneAdapter) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.generation, &moment.generation) {
            return Err(Error("this moment belongs to different rules".into()));
        }
        let world = moment.world.clone();
        let mut tables = moment.tables.clone();
        let names = if let Some(initial) = &moment.initial {
            // Standalone ticks can name objects before the first scene pull.
            let names = world.read("scene.names", "")?;
            if let Some(doc) = initial.get() {
                view::commit(JsonScene::new(Default::default(), doc.clone()), scene)?;
            }
            self.view = View::default();
            // The next first tick fills the cell. If this one is full, it belongs to an earlier start.
            self.initial = match initial.get() {
                Some(_) => Arc::default(),
                None => initial.clone(),
            };
            names
        } else {
            self.view.restore(&world, &mut tables, scene)?;
            self.view.names()
        };
        self.tables = tables;
        self.reach.lock().unwrap().names = names;
        self.world = world;
        self.signals.clone_from(&moment.signals);
        Ok(())
    }

    /// One step: takes in what else changed in the scene, runs `update`, and writes back what
    /// that changed.
    ///
    /// # Errors
    /// Says where the rules failed. The scene, the physics and the rules' state are then as they
    /// were before, and the host got no effects.
    pub fn tick(&mut self, scene: &mut dyn SceneAdapter, host: &mut dyn Host) -> Result<(), Error> {
        let before = (
            self.world.clone(),
            self.view.checkpoint(),
            self.tables.clone(),
        );
        let result = if self.view.started {
            self.prepare(scene, host)
        } else {
            let mut staged = view::stage(scene);
            let initial = (Arc::strong_count(&self.initial) > 1 && self.initial.get().is_none())
                .then(|| staged.entities.clone());
            self.prepare(&mut staged, host).and_then(|step| {
                view::commit(staged, scene)?;
                if let Some(doc) = initial {
                    let _ = self.initial.set(doc);
                }
                self.initial = Arc::default();
                Ok(step)
            })
        };
        if result.is_err() {
            self.world = before.0;
            self.view.go_back(before.1);
            self.tables = before.2;
            self.reach.lock().unwrap().names = self.view.names();
        }
        self.finish(result, host)
    }

    fn prepare(&mut self, scene: &mut dyn SceneAdapter, host: &dyn Host) -> Result<Step, Error> {
        if self
            .view
            .pull(&mut self.world, &mut self.tables, scene, &self.script)?
        {
            self.reach.lock().unwrap().names = self.view.names();
        }
        let step = self.advance(host)?;
        self.view
            .publish(&step.world, step.names.clone(), &mut self.tables, scene)?;
        Ok(step)
    }

    /// The same without a scene, for a game whose objects are all in the rules' world. This
    /// skips most of the work around `update`. [`Rules::poses`] has what a renderer needs.
    ///
    /// # Errors
    /// Says where the rules failed. Nothing has changed then.
    pub fn tick_alone(&mut self, host: &mut dyn Host) -> Result<(), Error> {
        let result = self.advance(host);
        self.finish(result, host)
    }

    fn advance(&self, host: &dyn Host) -> Result<Step, Error> {
        let mut world = self.world.clone();
        if !self.signals.is_empty() {
            let mut all = self.signals.clone();
            all.extend(world.read::<String>("scene.signals", "")?);
            world.write("scene.signals", "", all.into_iter().collect())?;
        }
        let names = host.actions();
        let values: Vec<i64> = names.iter().map(|name| host.input(name)).collect();
        self.step(world, names, values)
    }

    fn finish(&mut self, step: Result<Step, Error>, host: &mut dyn Host) -> Result<(), Error> {
        let step = match step {
            Ok(step) => step,
            Err(e) => {
                self.undo_physics();
                return Err(e);
            }
        };
        self.signals.clear();
        self.world = step.world;
        let mut reach = self.reach.lock().unwrap();
        reach.before = None;
        // An object that is gone still has its name in the effects of its last step.
        let old = match step.names {
            Some(names) => std::mem::replace(&mut reach.names, names),
            None => vec![],
        };
        for (thing, effect) in step.effects {
            let n = usize::try_from(thing).unwrap_or(usize::MAX);
            let mut names = [&reach.names, &old].into_iter().filter_map(|v| v.get(n));
            let name = names.find(|name| !name.is_empty());
            match name {
                Some(name) => host.effect(name, effect),
                None if thing < 0 => host.effect("", effect),
                None => host.vacant(effect),
            }
        }
        Ok(())
    }
    /// Puts the physics back to where they were before this step.
    fn undo_physics(&self) {
        let mut reach = self.reach.lock().unwrap();
        if let (Some(before), Some(physics)) = (reach.before.take(), &reach.physics) {
            physics.lock().unwrap().world = World::restore(&before);
        }
    }

    /// Runs `update` on a copy of the state, and takes the commands out of what it returns.
    fn step(&self, world: Value, names: Vec<String>, values: Vec<i64>) -> Result<Step, Error> {
        let mut actions = self.script.make("Actions")?;
        if !names.is_empty() {
            actions.write("names", "", names)?;
            actions.write("values", "", values)?;
        }
        let args = [world, actions, SECONDS.into()];
        let mut world = self.script.call("update", args)?;
        if !self.script.single() {
            // The scene has 32 bits for each number, and the rules go on from what it has.
            let poses: Vec<Pose> = world.read("scene.places", "")?;
            world.write("scene.places", "", poses)?;
        }
        let names = view::settle(&mut world, &self.tables, vec![])?;
        let commands: Vec<view::Command> = world.read("out", "")?;
        if !commands.is_empty() {
            world.arrange("out", &[])?;
        }
        let effects: Vec<_> = commands.into_iter().filter_map(view::effect).collect();
        let signals = effects.iter().filter_map(|(_, effect)| match effect {
            Effect::Signal(name) => Some(name.clone()),
            _ => None,
        });
        let signals: BTreeSet<String> = signals.collect();
        if !signals.is_empty() || world.len_at("scene.signals")? > 0 {
            world.write("scene.signals", "", signals.into_iter().collect())?;
        }
        let tick = world.get("scene.tick")?.int();
        let tick = tick
            .checked_add(1)
            .ok_or_else(|| Error("scene.tick overflow".into()))?;
        world.set("scene.tick", tick)?;
        Ok(Step {
            world,
            names,
            effects,
        })
    }

    /// A component that gives an object a row in the rules' list of `row`, such as `Enemy`. The
    /// named fields of the row are part of it, so an editor can show and change them.
    ///
    /// # Errors
    /// Fails if the rules have no such list or field.
    pub fn component(&self, row: &str, fields: &[&str]) -> Result<Component, Error> {
        let table = self.tables.iter().find(|table| table.row == row);
        let missing = || Error(format!("the World has no list of {row}"));
        let result = table.ok_or_else(missing)?.component(&self.script, fields);
        // Previewing a constructor in the inspector must not move a character.
        self.undo_physics();
        result
    }

    /// The pose of every object by number, for a renderer that reads them all.
    ///
    /// # Errors
    /// Fails if the world has no `scene`.
    pub fn poses(&self) -> Result<Vec<Pose>, Error> {
        Ok(self.world.read("scene.places", "")?)
    }
}

/// The tables of these rules, once it is clear that they can run.
fn tables(script: &Script) -> Result<Vec<Table>, String> {
    if script.signature("start") != Some((vec![], "World".into())) {
        return Err("the rules need `function start(): World`".into());
    }
    let wanted = ["World", "Actions", "number"].map(String::from).to_vec();
    if script.signature("update") != Some((wanted, "World".into())) {
        return Err(
            "the rules need `function update(world: World, actions: Actions, seconds: number): World`"
                .into(),
        );
    }
    let fields = script.fields("World").unwrap_or_default();
    for (name, kind) in [("scene", "Scene"), ("out", "Command[]")] {
        if !fields.contains(&(name.into(), kind.into())) {
            return Err(format!("World needs {name}: {kind}"));
        }
    }
    // The tick counter is read as an integer, and poses cross as arrays.
    // Even empty columns check the field names, order and enum cases.
    let world = script.make("World")?;
    if !matches!(world.get("scene.tick")?, Value::Int(_)) {
        return Err("Scene needs tick: int".into());
    }
    world.read::<view::Place>("scene.places", "")?;
    world.read::<view::Command>("out", "")?;
    Table::all(script)
}

fn write_types(folder: &Path) -> Result<(), Error> {
    let file = folder.join("amper.koob");
    if std::fs::read_to_string(&file).is_ok_and(|text| text == TYPES) {
        return Ok(());
    }
    Ok(std::fs::write(file, TYPES)?)
}
