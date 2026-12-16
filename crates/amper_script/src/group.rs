//! Run all resources against one staging scene and publish effects only after success.
use super::*;
use amper_edit::JsonScene;

struct Buffered<'a> {
    host: &'a dyn Host,
    effects: Vec<(String, Effect)>,
}
impl Host for Buffered<'_> {
    fn actions(&self) -> Vec<String> {
        self.host.actions()
    }
    fn input(&self, name: &str) -> i64 {
        self.host.input(name)
    }
    fn effect(&mut self, id: &str, e: Effect) {
        self.effects.push((id.to_owned(), e))
    }
}

struct Savepoint {
    tick: u64,
    seed: u64,
    serial: u64,
    events: BTreeSet<String>,
    states: BTreeMap<String, Scope<'static>>,
    timers: BTreeSet<(u64, String, String)>,
    connections: BTreeMap<(String, String), String>,
}
impl Savepoint {
    fn new(r: &Runtime) -> Self {
        let f = r.program.bridge.lock().unwrap();
        Self {
            tick: r.tick,
            seed: r.seed,
            serial: f.serial,
            events: r.events.clone(),
            states: r.states.clone(),
            timers: f.timers.clone(),
            connections: f.connections.clone(),
        }
    }
    fn restore(self, r: &mut Runtime) {
        let mut f = r.program.bridge.lock().unwrap();
        r.tick = self.tick;
        r.seed = self.seed;
        r.events = self.events;
        r.states = self.states;
        f.timers = self.timers;
        f.connections = self.connections;
        f.serial = self.serial;
    }
}

/// Tick distinct resources in name order. Broadcast signals on the next tick.
pub fn tick_group(
    resources: &mut [&mut Runtime],
    scene: &mut dyn SceneAdapter,
    host: &mut dyn Host,
) -> Result<(), Error> {
    if let [only] = resources {
        return only.tick(scene, host);
    }
    resources.sort_by(|a, b| a.program.resource.cmp(&b.program.resource));
    if resources
        .windows(2)
        .any(|w| w[0].program.resource == w[1].program.resource)
    {
        return Err(Error::new("Duplicate script resource"));
    }
    let before: Vec<_> = resources.iter().map(|r| Savepoint::new(r)).collect();
    let mut worlds: Vec<(Arc<Mutex<Physics>>, amper_physics::Snapshot)> = Vec::new();
    for r in resources.iter() {
        if let Some(world) = r.program.bridge.lock().unwrap().physics.clone()
            && !worlds
                .iter()
                .any(|(existing, _)| Arc::ptr_eq(existing, &world))
        {
            let snapshot = world.lock().unwrap().world.snapshot();
            worlds.push((world, snapshot));
        }
    }
    let ids = scene.ids();
    let mut staged = JsonScene::new(
        Default::default(),
        ids.iter()
            .filter_map(|id| Some((id.clone(), scene.read(id)?)))
            .collect(),
    );
    let mut buffered = Buffered {
        host,
        effects: vec![],
    };
    let result = (|| {
        for r in resources.iter_mut() {
            r.tick(&mut staged, &mut buffered)?;
        }
        let mut changes = BTreeMap::new();
        for id in ids {
            if !staged.entities.contains_key(&id) {
                changes.insert(id, None);
            }
        }
        for (id, e) in std::mem::take(&mut staged.entities) {
            if scene.read(&id).as_ref() != Some(&e) {
                changes.insert(id, Some(e));
            }
        }
        amper_edit::History::default()
            .batch(scene, changes, false)
            .map_err(Error::new)
    })();
    if let Err(e) = result {
        for (snapshot, r) in before.into_iter().zip(resources) {
            snapshot.restore(r);
        }
        for (world, snapshot) in worlds {
            world.lock().unwrap().world = amper_physics::World::restore(&snapshot);
        }
        return Err(e);
    }
    for (id, e) in buffered.effects {
        if let Effect::Signal(name) = &e {
            for r in resources.iter_mut() {
                r.signal(name);
            }
        }
        host.effect(&id, e);
    }
    Ok(())
}
