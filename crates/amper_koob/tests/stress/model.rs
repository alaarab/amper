//! The same rules in Rust. Keep private fields by name, independent of slot reuse.
use amper_edit::{Component, Document, Entity, Field, JsonScene, Value};
use amper_koob::{Code, Effect, Host, Pose, Rules};
use std::{collections::BTreeMap, path::Path};

pub const SOURCE: &str = include_str!("../built/stress/stress.koob");
type Effects = Vec<(String, Effect)>;

#[derive(Default, Debug)]
struct Input {
    step: i64,
    target: i64,
    force: i64,
    fault: i64,
    add: bool,
    remove: bool,
    send: bool,
    effects: Effects,
}
impl Host for Input {
    fn actions(&self) -> Vec<String> {
        ["step", "target", "force", "fault", "add", "remove", "send"]
            .map(String::from)
            .into()
    }
    fn input(&self, action: &str) -> i64 {
        match action {
            "step" => self.step,
            "target" => self.target,
            "force" => self.force,
            "fault" => self.fault,
            "add" => self.add.into(),
            "remove" => self.remove.into(),
            "send" => self.send.into(),
            _ => unreachable!(),
        }
    }
    fn effect(&mut self, id: &str, effect: Effect) {
        self.effects.push((id.into(), effect));
    }
}

fn mover(speed: Option<f64>, count: Option<i64>) -> Entity {
    let mut component = Component::new();
    let mut add = |name: &str, kind: &str, value| {
        component.insert(
            name.into(),
            Field {
                kind: kind.into(),
                value,
                doc: None,
                range: None,
            },
        );
    };
    if let Some(x) = speed {
        add("speed", "f64", Value::Number(x));
    }
    if let Some(value) = count {
        add("count", "i64", Value::Int { value, step: 1 });
    }
    Entity {
        components: [("Mover".into(), component)].into(),
        ..Entity::default()
    }
}

#[derive(Clone, Debug)]
struct Row {
    thing: usize,
    speed: f32,
    count: i64,
}
#[derive(Clone, Default)]
struct Model {
    tick: i64,
    hits: i64,
    last: usize,
    names: Vec<String>,
    poses: Vec<Pose>,
    free: Vec<usize>,
    rows: Vec<Row>,
    push: bool,
    echo: bool,
    extra: bool,
}

fn pose(e: &Entity) -> Pose {
    let t = e.transform;
    let [x, y, z] = t.translation.to_array();
    let [a, b, c, d] = t.rotation.to_array();
    let [i, j, k] = t.scale.to_array();
    [x, y, z, a, b, c, d, i, j, k]
}

impl Model {
    fn put(&mut self, id: String, n: usize, e: &Entity) {
        if n == self.names.len() {
            self.names.push(id);
            self.poses.push(pose(e));
        } else {
            self.names[n] = id;
            self.poses[n] = pose(e);
        }
    }

    fn pull(&mut self, scene: &Document) {
        let mut kept: BTreeMap<_, _> = self
            .rows
            .drain(..)
            .map(|r| (self.names[r.thing].clone(), r))
            .collect();
        let mut changed = false;
        for id in &mut self.names {
            if !id.is_empty() && !scene.contains_key(id) {
                id.clear();
                changed = true;
            }
        }
        for (id, e) in scene {
            let n = self.names.iter().position(|x| x == id).unwrap_or_else(|| {
                changed = true;
                self.names
                    .iter()
                    .position(String::is_empty)
                    .unwrap_or(self.names.len())
            });
            self.put(id.clone(), n, e);
            if let Some(c) = e.components.get("Mover") {
                let mut r = kept.remove(id).unwrap_or(Row {
                    thing: n,
                    count: 7,
                    speed: 1.,
                });
                if let Some(Value::Number(x)) = c.get("speed").map(|f| &f.value) {
                    r.speed = *x as f32;
                }
                if let Some(Value::Int { value, .. }) = c.get("count").map(|f| &f.value) {
                    r.count = *value;
                }
                self.rows.push(r);
            }
        }
        if changed {
            self.free = (0..self.names.len())
                .rev()
                .filter(|&i| self.names[i].is_empty())
                .collect();
        }
    }

    fn tick(&mut self, scene: &mut Document, input: &Input) -> Effects {
        if input.fault != 0 {
            return vec![];
        }
        self.pull(scene);
        self.update(scene, input)
    }

    fn update(&mut self, scene: &mut Document, input: &Input) -> Effects {
        self.hits += 2 * i64::from(self.push) + i64::from(self.echo);
        self.push = false;
        self.echo = input.send;
        for row in &mut self.rows {
            row.count += 1;
            let e = scene.get_mut(&self.names[row.thing]).unwrap();
            e.transform.translation.x += input.step as f32 * row.speed;
            self.poses[row.thing] = pose(e);
            if let Some(f) = e.components.get_mut("Mover").unwrap().get_mut("count") {
                f.value = Value::Int {
                    value: row.count,
                    step: 1,
                };
            }
        }
        let mut effects = vec![];
        if input.add {
            let thing = self.free.pop().unwrap_or(self.names.len());
            self.last = thing;
            let id = format!("made-{}-{thing}", self.tick);
            let mut e = mover(None, None);
            e.transform.translation.x = 3.;
            self.put(id.clone(), thing, &e);
            assert!(scene.insert(id.clone(), e).is_none());
            self.rows.push(Row {
                thing,
                speed: 1.,
                count: 7,
            });
            effects.push((id, Effect::Animate("arrive".into())));
        }
        let n = input.target as usize;
        let id = self.names.get(n).cloned().unwrap_or_default();
        if input.remove && !id.is_empty() {
            self.names[n].clear();
            self.free.push(n);
            self.rows.retain(|r| r.thing != n);
            scene.remove(&id);
        }
        if input.send {
            effects.push((id.clone(), Effect::Signal("echo".into())));
        }
        effects.push((id, Effect::Impulse(1, input.force)));
        self.tick += 1;
        effects
    }

    fn check(&self, rules: &Rules, expected: &Document, actual: &Document) {
        assert_eq!(actual, expected);
        for (id, e) in expected {
            assert_eq!(
                pose(&actual[id]).map(f32::to_bits),
                pose(e).map(f32::to_bits)
            );
            if let Some(Value::Number(speed)) = e.components["Mover"].get("speed").map(|f| &f.value)
            {
                let Value::Number(x) = actual[id].components["Mover"]["speed"].value else {
                    unreachable!()
                };
                assert_eq!(x.to_bits(), speed.to_bits());
            }
        }
        let w = rules.world();
        assert_eq!(w.get("scene.tick").unwrap().int(), self.tick);
        assert_eq!(w.get("scene.last").unwrap().int(), self.last as i64);
        assert_eq!(w.get("scene.seed").unwrap().int(), 0);
        assert_eq!(w.get("hits").unwrap().int(), self.hits);
        assert_eq!(w.read::<String>("scene.names", "").unwrap(), self.names);
        assert_eq!(
            w.read::<i64>("scene.free", "").unwrap(),
            self.free.iter().map(|&n| n as i64).collect::<Vec<_>>()
        );
        let signals = if self.echo { vec!["echo"] } else { vec![] };
        assert_eq!(w.read::<String>("scene.signals", "").unwrap(), signals);
        for path in ["scene.added", "scene.removed", "out"] {
            assert_eq!(w.len_at(path).unwrap(), 0);
        }
        let poses = rules.poses().unwrap();
        assert_eq!(poses.len(), self.poses.len());
        for (a, b) in poses.iter().zip(&self.poses) {
            assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits));
        }
        assert_eq!(
            w.read::<i64>("movers", "thing").unwrap(),
            self.rows.iter().map(|r| r.thing as i64).collect::<Vec<_>>()
        );
        assert_eq!(
            w.read::<i64>("movers", "count").unwrap(),
            self.rows.iter().map(|r| r.count).collect::<Vec<_>>()
        );
        let speeds = w.read::<f32>("movers", "speed").unwrap();
        assert_eq!(speeds.len(), self.rows.len());
        for (x, r) in speeds.iter().zip(&self.rows) {
            assert_eq!(x.to_bits(), r.speed.to_bits());
        }
        if self.extra {
            assert_eq!(w.get("bonus").unwrap().int(), 13);
            assert_eq!(
                w.read::<i64>("movers", "age").unwrap(),
                vec![5; self.rows.len()]
            );
        } else {
            assert!(w.get("bonus").is_err());
        }
    }
}

struct Random(u64);
impl Random {
    fn pick(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        (self.0 >> 16) % n
    }
}

fn reload(rules: &mut Rules, file: Option<&Path>, source: &str, valid: bool) -> bool {
    if let Some(file) = file {
        std::fs::write(file, source).unwrap();
        if valid {
            assert!(rules.poll().unwrap());
            return true;
        }
        rules.poll().unwrap_err();
    }
    assert!(!rules.poll().unwrap());
    false
}

fn tick(
    model: &mut Model,
    expected: &mut Document,
    rules: &mut Rules,
    scene: &mut JsonScene,
    mut input: Input,
) {
    let result = rules.tick(scene, &mut input);
    if input.fault == 0 {
        result.unwrap();
    } else {
        let error = result.unwrap_err();
        let message = ["", "there is no item", "overflow", "took too long"][input.fault as usize];
        assert!(error.0.contains(message), "{error}");
    }
    let effects = model.tick(expected, &input);
    assert_eq!(input.effects, effects);
}

pub fn play(code: Code, file: Option<&Path>) {
    let mut rules = Rules::open(code).unwrap();
    let mut model = Model::default();
    let mut expected = Document::new();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut saved = Vec::new();
    let mut synced = Document::new();
    let extra = SOURCE
        .replace("count: int }", "count: int, age: int }")
        .replace("count: 7 }", "count: 7, age: 5 }")
        .replace("hits: int }", "hits: int, bonus: int }")
        .replace("hits: 0 }", "hits: 0, bonus: 13 }");
    let reordered = SOURCE
        .replace(
            "thing: int, speed: number, count: int",
            "count: int, speed: number, thing: int",
        )
        .replace(
            "scene: Scene, out: Command[], movers: Mover[], hits: int",
            "hits: int, movers: Mover[], out: Command[], scene: Scene",
        );
    let broken = SOURCE.replace("w.hits++", "w.hits = missing");
    let seed = 0x85d4_9ac3;
    let mut rng = Random(seed);
    let steps: usize = std::env::var("AMPER_KOOB_STEPS").map_or(8192, |n| n.parse().unwrap());
    for i in 0..steps {
        let phase = i % 1024;
        let op = match phase {
            600..=602 => 19,
            _ => rng.pick(32),
        };
        let target = rng.pick(model.names.len().max(1) as u64) as usize;
        let name = model.names.get(target).filter(|s| !s.is_empty()).cloned();
        let mut input = Input {
            target: if name.is_some() { target as i64 } else { -1 },
            step: rng.pick(9) as i64 - 4,
            force: rng.pick(1 << 48) as i64 - (1 << 47),
            send: rng.pick(4) == 0,
            remove: rng.pick(8) == 0,
            add: model.rows.len() < 20 && rng.pick(9) == 0,
            ..Input::default()
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match (phase, op) {
                (250 | 760, _) => {
                    let add = phase == 250;
                    if reload(
                        &mut rules,
                        file,
                        if add { &extra } else { &reordered },
                        true,
                    ) {
                        model.extra = add;
                    }
                    saved.clear();
                    saved.push((rules.save(), model.clone(), synced.clone()));
                }
                (510, _) => {
                    reload(&mut rules, file, &broken, false);
                }
                (511, _) | (_, 0..=2) if !saved.is_empty() => {
                    let (moment, state, doc) = &saved[rng.pick(saved.len() as u64) as usize];
                    rules.restore(moment, &mut scene).unwrap();
                    model.clone_from(state);
                    expected.clone_from(doc);
                    synced.clone_from(doc);
                }
                (_, 3..=5) => {
                    if saved.len() == 8 {
                        saved.remove(0);
                    }
                    saved.push((rules.save(), model.clone(), synced.clone()));
                }
                (_, 6..=8) => {
                    model.push = true;
                    rules.signal("push");
                }
                _ => {
                    let id = name.unwrap_or_else(|| format!("node-{}", rng.pick(12)));
                    if (9..=16).contains(&op) {
                        let speed = (rng.pick(3) != 0).then(|| rng.pick(25) as f64 / 10.);
                        let count = (rng.pick(2) == 0).then(|| rng.pick(100) as i64);
                        let mut e = mover(speed, count);
                        e.transform.translation.y = rng.pick(25) as f32;
                        if op == 9 {
                            input.target = -1;
                        }
                        for doc in [&mut expected, &mut scene.entities] {
                            if op == 9 {
                                doc.remove(&id);
                            } else {
                                let key = if op < 13 {
                                    format!("node-{}", target % 12)
                                } else {
                                    id.clone()
                                };
                                doc.insert(key, e.clone());
                            }
                        }
                        model.check(&rules, &expected, &scene.entities);
                    }
                    input.fault = match (phase, op) {
                        (600..=602, _) => 3,
                        (_, 17) => 1,
                        (_, 18) => 2,
                        _ => 0,
                    };
                    let success = input.fault == 0;
                    tick(&mut model, &mut expected, &mut rules, &mut scene, input);
                    if success {
                        synced.clone_from(&expected);
                    }
                }
            }
            model.check(&rules, &expected, &scene.entities);
        }));
        if let Err(error) = result {
            eprintln!("seed {seed}, step {i}, operation {op}");
            std::panic::resume_unwind(error);
        }
    }
    tick(
        &mut model,
        &mut expected,
        &mut rules,
        &mut scene,
        Input::default(),
    );
    model.check(&rules, &expected, &scene.entities);
}

fn memory() -> (Option<usize>, i64) {
    let kib = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            let line = s.lines().find(|l| l.starts_with("VmRSS:"))?;
            line.split_whitespace().nth(1)?.parse().ok()
        });
    (kib, amper_koob::Script::live())
}

/// Run alone so the process memory samples only include this test.
#[allow(
    clippy::disallowed_methods,
    reason = "time the same rule on both sides"
)]
pub fn endurance(code: Code) {
    use std::time::{Duration, Instant};
    const TICKS: u32 = 200_000;
    let mut rules = Rules::open(code).unwrap();
    let mut expected: Document = (0..256)
        .map(|i| (format!("n{i:03}"), mover(Some(f64::from(i) / 10.), None)))
        .collect();
    let mut scene = JsonScene::new(Default::default(), expected.clone());
    let mut model = Model::default();
    tick(
        &mut model,
        &mut expected,
        &mut rules,
        &mut scene,
        Input::default(),
    );
    let start = memory();
    let mut middle = None;
    let mut times = [Duration::ZERO; 2];
    let mut input = Input {
        force: -16_777_219,
        ..Input::default()
    };
    for i in 1..=TICKS {
        input.step = i64::from(i % 7) - 3;
        input.send = i % 13 == 0;
        input.effects.clear();
        // wall-clock: real time per Koob tick in the ignored benchmark
        let t = Instant::now();
        rules.tick(&mut scene, &mut input).unwrap();
        times[0] += t.elapsed();
        // wall-clock: real time for the same update in Rust
        let t = Instant::now();
        let effects = model.update(&mut expected, &input);
        times[1] += t.elapsed();
        assert_eq!(input.effects, effects);
        model.check(&rules, &expected, &scene.entities);
        if i == TICKS / 2 {
            middle = Some(memory());
        }
    }
    let end = memory();
    let middle = middle.unwrap();
    let [koob, rust] = times.map(|d| d.as_secs_f64() * 1e6 / f64::from(TICKS));
    println!(
        "256 objects, {TICKS} ticks, RSS KiB and live lists and texts {start:?} {middle:?} {end:?}"
    );
    println!("Koob {koob:.2} us/tick, Rust {rust:.2} us/tick");
    assert_eq!(middle.1, end.1);
    if let (Some(mid), Some(last)) = (middle.0, end.0) {
        // Allow for allocator pages and the test harness.
        assert!(
            last <= mid + 4096,
            "RSS kept growing from {mid} to {last} KiB"
        );
    }
}
