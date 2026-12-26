//! Going back to a saved moment puts the scene back as it was, whatever happened to it since.
#![cfg(feature = "live")]
#![allow(clippy::disallowed_methods, reason = "tests write their own rules")]
use amper_edit::{Component, Document, Entity, Field, JsonScene, SceneAdapter, Value};
use amper_koob::{Effect, Host, Rules};
use std::{io, path::Path, time::Instant};

const RULES: &str = include_str!("built/rules/rules.koob");
#[derive(Default)]
struct Player(Vec<(&'static str, i64)>);
impl Host for Player {
    fn input(&self, a: &str) -> i64 {
        self.0.iter().find(|x| x.0 == a).map_or(0, |a| a.1)
    }
    fn actions(&self) -> Vec<String> {
        self.0.iter().map(|a| a.0.into()).collect()
    }
    fn effect(&mut self, _: &str, _: Effect) {}
}
fn number(x: f64) -> Field {
    Field {
        kind: "f64".into(),
        value: Value::Number(x),
        doc: None,
        range: None,
    }
}
fn foreign(n: usize) -> Entity {
    let mut e = Entity::default();
    for c in 0..n {
        let c1: Component = (0..6)
            .map(|f| (format!("field{f}"), number(f as f64)))
            .collect();
        e.components.insert(format!("Foreign{c}"), c1);
    }
    e
}
fn setup(src: &str) -> (tempfile::TempDir, Rules, JsonScene) {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("rules.koob"), src).unwrap();
    let rules = Rules::open(folder.path()).unwrap();
    let mut ship = foreign(1);
    ship.components.insert(
        "Ship".into(),
        rules
            .component("Ship", &["speed", "hull", "label"])
            .unwrap(),
    );
    let mut rock = foreign(1);
    rock.components.insert("Rock".into(), Component::default());
    (
        folder,
        rules,
        JsonScene::new(
            "g.json".into(),
            [("rock".into(), rock), ("ship".into(), ship)].into(),
        ),
    )
}

/// Restore, start another level, save, tick, and go back to that save.
#[test]
fn a_second_start_has_its_own_first_scene() {
    let (_f, mut rules, mut scene) = setup(RULES);
    let mut host = Player::default();
    let boot = rules.save();
    rules.tick(&mut scene, &mut host).unwrap();
    rules.restore(&boot, &mut scene).unwrap();
    let ship = scene.entities.remove("ship").unwrap();
    scene.entities.clear();
    scene.entities.insert("other_level".into(), ship);
    let before: Vec<_> = scene.ids();
    let second = rules.save();
    rules.tick(&mut scene, &mut host).unwrap();
    rules.restore(&second, &mut scene).unwrap();
    assert_eq!(scene.ids(), before);
}
/// Physics or the host puts a NaN into a pose. Going back to a good moment repairs it.
#[test]
fn going_back_repairs_a_nan_pose() {
    let (_f, mut rules, mut scene) = setup(RULES);
    let mut host = Player(vec![("right", 1)]);
    rules.tick(&mut scene, &mut host).unwrap();
    let saved = rules.save();
    let before = scene.entities.clone();
    rules.tick(&mut scene, &mut host).unwrap();
    scene
        .entities
        .get_mut("ship")
        .unwrap()
        .transform
        .translation
        .x = f32::NAN;
    rules.tick(&mut scene, &mut host).unwrap_err();
    rules.restore(&saved, &mut scene).unwrap();
    assert_eq!(scene.entities, before);
}
/// A NaN in a component that the rules don't have, in an object that doesn't move.
#[test]
fn a_foreign_nan_does_not_stop_going_back() {
    let (_f, mut rules, mut scene) = setup(RULES);
    let mut host = Player(vec![("right", 1)]);
    rules.tick(&mut scene, &mut host).unwrap();
    let saved = rules.save();
    let c = scene
        .entities
        .get_mut("rock")
        .unwrap()
        .components
        .get_mut("Foreign0")
        .unwrap();
    c.insert("live".into(), number(f64::NAN));
    rules.tick(&mut scene, &mut host).unwrap();
    rules.restore(&saved, &mut scene).unwrap();
    assert_eq!(scene.entities["ship"].transform.translation.x, 1.);
}
/// The rules only know the scene of their last tick.
#[test]
fn an_object_added_after_the_last_tick_is_taken_out() {
    let (_f, mut rules, mut scene) = setup(RULES);
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    let before = scene.entities.clone();
    scene.entities.insert("new".into(), foreign(1));
    let saved = rules.save();
    rules.restore(&saved, &mut scene).unwrap();
    assert_eq!(scene.entities, before);
}
/// Nobody has the components that only the game knew.
#[test]
fn an_object_the_game_removed_comes_back_with_what_the_rules_know() {
    let (_f, mut rules, mut scene) = setup(RULES);
    rules.tick(&mut scene, &mut Player::default()).unwrap();
    let saved = rules.save();
    let mut ship = scene.entities.remove("ship").unwrap();
    rules.restore(&saved, &mut scene).unwrap();
    ship.components.remove("Foreign0");
    let back = &scene.entities["ship"];
    assert_eq!(back.transform, ship.transform);
    assert_eq!(
        back.components["Ship"].keys().collect::<Vec<_>>(),
        ship.components["Ship"].keys().collect::<Vec<_>>()
    );
    assert!(!back.components.contains_key("Foreign0"));
}
#[test]
fn what_the_rules_do_not_own_stays() {
    let src = RULES.replace("if (s.hull < 0)", "if (Amper.held(actions, \"sink\")) world.scene = Amper.remove(world.scene, s.thing)\n    if (s.hull < 0)");
    let (_f, mut rules, mut scene) = setup(&src);
    let mut child = foreign(2);
    child.local = true;
    child.hidden = true;
    child.detached = true;
    child.sibling_order = vec![3, 1];
    child.opaque = vec![1, 2, 3];
    child.transform.translation.y = 4.;
    scene.entities.insert("ship/turret".into(), child.clone());
    child
        .components
        .insert("Ship".into(), rules.component("Ship", &["hull"]).unwrap());
    scene
        .entities
        .insert("ship/turret/barrel".into(), child.clone());
    child.local = false;
    scene.entities.insert("z".into(), child);
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    let (saved, before) = (rules.save(), scene.entities.clone());
    for inputs in [
        vec![("right", 2)],
        vec![("sink", 1)],
        vec![("fire", 1)],
        vec![("right", 1), ("fire", 1)],
    ] {
        host.0 = inputs;
        rules.tick(&mut scene, &mut host).unwrap();
        host.0 = vec![("right", 1)];
        rules.tick(&mut scene, &mut host).unwrap();
        rules.restore(&saved, &mut scene).unwrap();
        assert_eq!(scene.entities, before);
    }
}
#[test]
fn early_moments_cloned_dropped_and_failed() {
    let src = RULES.replace("scene: Amper.scene(),", "scene: Amper.add(Amper.scene(), { x: 3, y: 0, z: 0 }),")
        .replace("return world", "if (Amper.held(actions, \"fail\")) world.score = [0][world.scene.last + 1]\n  return world");
    let (_f, mut rules, mut scene) = setup(&src);
    let mut host = Player(vec![("fail", 1)]);
    let first = scene.entities.clone();
    let (a, b) = (rules.save(), rules.save());
    let c = a.clone();
    drop(a);
    rules.tick(&mut scene, &mut host).unwrap_err();
    assert_eq!(scene.entities, first);
    let d = rules.save();
    host.0 = vec![("right", 1)];
    rules.tick(&mut scene, &mut host).unwrap();
    let after = (scene.entities.clone(), rules.world().hash());
    for m in [&b, &c, &d, &b] {
        for _ in 0..3 {
            rules.tick(&mut scene, &mut host).unwrap();
        }
        rules.restore(m, &mut scene).unwrap();
        assert_eq!(scene.entities, first);
        rules.tick(&mut scene, &mut host).unwrap();
        assert_eq!((scene.entities.clone(), rules.world().hash()), after);
    }
}

/// `tick`, then `tick_alone`, save and restore: the scene has the components at once.
#[test]
fn standalone_steps_between_scene_steps() {
    let (_f, mut rules, mut scene) = setup(RULES);
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    host.0 = vec![("fire", 1)];
    rules.tick_alone(&mut host).unwrap();
    let saved = rules.save();
    rules.restore(&saved, &mut scene).unwrap();
    assert!(scene.entities["made-1-2"].components.contains_key("Shot"));
}
#[test]
fn a_list_with_a_new_name_after_a_reload() {
    let (f, mut rules, mut scene) = setup(RULES);
    let mut host = Player(vec![("fire", 1)]);
    rules.tick(&mut scene, &mut host).unwrap();
    let new = RULES.replace("ships", "fleet");
    std::fs::write(f.path().join("rules.koob"), new).unwrap();
    assert!(rules.poll().unwrap());
    let (saved, before) = (rules.save(), scene.entities.clone());
    rules.restore(&saved, &mut scene).unwrap();
    assert_eq!(scene.entities, before);
    host.0.clear();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().read::<i64>("fleet", "hull").unwrap(), [2]);
    rules.restore(&saved, &mut scene).unwrap();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().read::<i64>("fleet", "hull").unwrap(), [2]);
}
#[test]
fn a_field_with_a_new_type_after_a_reload() {
    let (f, mut rules, mut scene) = setup(RULES);
    let mut host = Player(vec![("fire", 1)]);
    rules.tick(&mut scene, &mut host).unwrap();
    let new = RULES
        .replace("hull: int", "hull: number")
        .replace("if (s.hull < 0) s.hull = [1][s.thing + 1]", "")
        .replace("s.hull--", "s.hull -= 1");
    std::fs::write(f.path().join("rules.koob"), new).unwrap();
    assert!(rules.poll().unwrap());
    let before = scene.entities.clone();
    let saved = rules.save();
    rules.restore(&saved, &mut scene).unwrap();
    assert_eq!(scene.entities, before);
    host.0.clear();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().read::<f64>("ships", "hull").unwrap(), [3.]);
}
/// An adapter that lends no document, counts what is written, and can refuse.
struct Live {
    s: JsonScene,
    applied: usize,
    refuse: Option<String>,
}
impl SceneAdapter for Live {
    fn ids(&self) -> Vec<String> {
        let mut v = self.s.ids();
        v.reverse();
        v
    }
    fn read(&self, id: &str) -> Option<Entity> {
        self.s.read(id)
    }
    fn apply(&mut self, id: &str, e: Entity) -> io::Result<()> {
        if self.refuse.as_deref() == Some(id) {
            return Err(io::Error::other("no"));
        }
        self.applied += 1;
        self.s.apply(id, e)
    }
    fn spawn(&mut self, id: &str, e: Entity) -> io::Result<()> {
        self.s.spawn(id, e)
    }
    fn remove(&mut self, id: &str) -> io::Result<()> {
        self.s.remove(id)
    }
    fn path(&self) -> &Path {
        self.s.path()
    }
    fn encode(&self) -> io::Result<Vec<u8>> {
        self.s.encode()
    }
}
#[test]
fn an_adapter_without_a_document() {
    let (_f, mut rules, scene) = setup(RULES);
    let mut live = Live {
        s: scene,
        applied: 0,
        refuse: None,
    };
    let mut host = Player(vec![("right", 1)]);
    rules.tick(&mut live, &mut host).unwrap();
    let (saved, before, hash) = (rules.save(), live.s.entities.clone(), rules.world().hash());
    live.applied = 0;
    rules.restore(&saved, &mut live).unwrap();
    assert_eq!(live.applied, 0);
    host.0 = vec![("right", 1), ("fire", 1)];
    rules.tick(&mut live, &mut host).unwrap();
    let (later, now) = (live.s.entities.clone(), rules.world().hash());
    live.refuse = Some("ship".into());
    rules.restore(&saved, &mut live).unwrap_err();
    assert!(live.s.entities == later && rules.world().hash() == now);
    live.refuse = None;
    rules.restore(&saved, &mut live).unwrap();
    assert!(live.s.entities == before && rules.world().hash() == hash);
}

const BENCH: &str = "const FLOAT_BITS = 32
interface Mover { thing: int, speed: number, count: int }
interface World { scene: Scene, out: Command[], movers: Mover[] }
function newMover(): Mover { return { thing: 0, speed: 1, count: 7 } }
function start(): World { return { scene: Amper.scene(), out: [], movers: [] } }
function update(w: World, actions: Actions, seconds: number): World {
  for (const m of w.movers) { m.count++
    w.scene.places[m.thing].position.x += m.speed }
  return w
}";
#[test]
#[ignore = "measures, run it alone in release mode"]
fn cost() {
    for (all, movers, comps) in [
        (256, 256, 0),
        (256, 256, 3),
        (256, 16, 3),
        (4096, 4096, 0),
        (4096, 4096, 3),
        (4096, 256, 3),
        (4096, 0, 3),
    ] {
        let f = tempfile::tempdir().unwrap();
        std::fs::write(f.path().join("rules.koob"), BENCH).unwrap();
        let mut rules = Rules::open(f.path()).unwrap();
        let mut doc = Document::new();
        for i in 0..all {
            let mut e = foreign(comps);
            if i < movers {
                e.components.insert(
                    "Mover".into(),
                    rules.component("Mover", &["speed"]).unwrap(),
                );
            }
            doc.insert(format!("n{i:05}"), e);
        }
        let mut scene = JsonScene::new("b.json".into(), doc);
        let mut host = Player::default();
        for _ in 0..4 {
            rules.tick(&mut scene, &mut host).unwrap();
        }
        let (mut back, mut quiet, mut ticks) = (vec![], vec![], vec![]);
        for _ in 0..60 {
            let m = rules.save();
            for _ in 0..4 {
                // wall-clock: real time
                let t = Instant::now();
                rules.tick(&mut scene, &mut host).unwrap();
                ticks.push(t.elapsed().as_secs_f64() * 1e6);
            }
            // wall-clock: real time
            let t = Instant::now();
            rules.restore(&m, &mut scene).unwrap();
            back.push(t.elapsed().as_secs_f64() * 1e6);
            // wall-clock: real time
            let t = Instant::now();
            rules.restore(&m, &mut scene).unwrap();
            quiet.push(t.elapsed().as_secs_f64() * 1e6);
        }
        let mid = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            (v[v.len() / 10], v[v.len() / 2])
        };
        println!(
            "COST {all} objects, {movers} move, {comps} other components: restore p10/median {:.0?} us, nothing changed {:.0?} us, tick {:.0?} us",
            mid(&mut back),
            mid(&mut quiet),
            mid(&mut ticks)
        );
    }
}
