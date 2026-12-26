//! Rules in a scene: objects that come and go, mistakes, going back, physics and reloading.
#![cfg(feature = "live")]
#![allow(clippy::disallowed_methods, reason = "tests write their own rules")]
use amper_edit::{Component, Entity, JsonScene, Value};
use amper_koob::{Effect, Host, Physics, Rules};
use amper_physics::rapier::prelude::*;
use std::sync::{Arc, Mutex};

const RULES: &str = include_str!("built/rules/rules.koob");

#[derive(Default)]
struct Player(Vec<(&'static str, i64)>, Vec<(String, Effect)>);
impl Host for Player {
    fn input(&self, action: &str) -> i64 {
        self.0.iter().find(|a| a.0 == action).map_or(0, |a| a.1)
    }
    fn actions(&self) -> Vec<String> {
        self.0.iter().map(|a| a.0.into()).collect()
    }
    fn effect(&mut self, id: &str, e: Effect) {
        self.1.push((id.into(), e));
    }
}
fn setup(rules: &str) -> (tempfile::TempDir, Rules, JsonScene) {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("rules.koob"), rules).unwrap();
    let rules = Rules::open(folder.path()).unwrap();
    let mut ship = Entity::default();
    ship.components.insert(
        "Ship".into(),
        rules
            .component("Ship", &["speed", "hull", "label"])
            .unwrap(),
    );
    let mut rock = Entity::default();
    rock.components.insert("Rock".into(), Component::default());
    let all = [("rock".into(), rock), ("ship".into(), ship)].into();
    (folder, rules, JsonScene::new("game.json".into(), all))
}
fn field(scene: &JsonScene, id: &str, name: &str) -> Value {
    scene.entities[id].components["Ship"][name].value.clone()
}

#[test]
fn objects_come_and_go() {
    let (_folder, mut rules, mut scene) = setup(RULES);
    let mut host = Player(vec![("fire", 1), ("right", 2)], vec![]);
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(scene.entities["ship"].transform.translation.x, 2.);
    let made = "made-0-2";
    assert_eq!(scene.entities[made].transform.translation.x, 2.);
    assert!(scene.entities[made].components.contains_key("Shot"));
    assert_eq!(host.1, [(made.into(), Effect::Animate("fly".into()))]);
    assert!(matches!(
        field(&scene, "ship", "hull"),
        Value::Int { value: 2, .. }
    ));
    host.0.clear();
    host.1.clear();
    // Something else changes the scene between two steps.
    let ship = scene.entities.get_mut("ship").unwrap();
    ship.transform.translation.x = 50.;
    ship.components
        .get_mut("Ship")
        .unwrap()
        .get_mut("speed")
        .unwrap()
        .value = Value::Number(0.1);
    rules.tick(&mut scene, &mut host).unwrap();
    assert!(!scene.entities.contains_key(made));
    assert_eq!(host.1, [(made.into(), Effect::Signal("hit".into()))]);
    host.0 = vec![("right", 10)];
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().get("score").unwrap().int(), 10);
    assert_eq!(scene.entities["ship"].transform.translation.x, 51.);
    // The scene keeps what an editor wrote, although the rules round it to 32 bits.
    assert_eq!(field(&scene, "ship", "speed"), Value::Number(0.1));
    // The free number goes to the next object, wherever that comes from.
    scene
        .entities
        .insert("a".into(), scene.entities["ship"].clone());
    rules.tick(&mut scene, &mut host).unwrap();
    let names: Vec<String> = rules.world().read("scene.names", "").unwrap();
    assert_eq!(names, ["rock", "ship", "a"]);
    assert_eq!(rules.world().read::<i64>("ships", "thing").unwrap(), [2, 1]);
    scene.entities.remove("ship");
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().read::<i64>("ships", "thing").unwrap(), [2]);
}

#[test]
fn a_mistake_changes_nothing() {
    let (_folder, mut rules, mut scene) = setup(RULES);
    let mut host = Player(vec![("fire", 1)], vec![]);
    for _ in 0..3 {
        rules.tick(&mut scene, &mut host).unwrap();
    }
    let (entities, effects) = (scene.entities.clone(), host.1.len());
    let e = rules.tick(&mut scene, &mut host).unwrap_err();
    assert!(e.0.contains("rules.koob:26: there is no item 2"), "{e}");
    assert_eq!((&scene.entities, host.1.len()), (&entities, effects));
    assert_eq!(rules.world().get("scene.tick").unwrap().int(), 3);
}

#[test]
fn going_back_and_again_is_the_same() {
    let (_folder, mut rules, mut scene) = setup(RULES);
    let inputs = [
        vec![("fire", 1)],
        vec![("right", 1)],
        vec![("fire", 1), ("right", 3)],
        vec![],
        vec![("right", 1)],
    ];
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    let (moment, entities) = (rules.save(), scene.entities.clone());
    let mut ends = vec![];
    for _ in 0..3 {
        host.1.clear();
        for input in &inputs {
            host.0.clone_from(input);
            rules.tick(&mut scene, &mut host).unwrap();
        }
        ends.push((
            scene.entities.clone(),
            rules.world().hash(),
            std::mem::take(&mut host.1),
        ));
        rules.restore(&moment, &mut scene).unwrap();
        assert_eq!(scene.entities, entities);
    }
    assert!(ends[0] == ends[1] && ends[1] == ends[2]);
    // A shot that is still there wasn't at that moment.
    host.0 = vec![("fire", 1)];
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(scene.entities.len(), entities.len() + 1);
    rules.restore(&moment, &mut scene).unwrap();
    assert_eq!(scene.entities, entities);
}

#[test]
fn physics_goes_back_too() {
    let (_folder, mut rules, mut scene) = setup(RULES);
    let mut physics = Physics::default();
    let world = &mut physics.world;
    let body = world
        .bodies
        .insert(RigidBodyBuilder::kinematic_position_based());
    let ship =
        world
            .colliders
            .insert_with_parent(ColliderBuilder::ball(0.5), body, &mut world.bodies);
    let wall = ColliderBuilder::cuboid(0.5, 10., 10.).translation([3., 0., 0.].into());
    world.colliders.insert(wall);
    world.step(&mut vec![]);
    physics.characters.insert("ship".into(), ship);
    let physics = Arc::new(Mutex::new(physics));
    rules.physics(physics.clone());
    let mut host = Player(vec![("slide", 1)], vec![]);
    let before = physics.lock().unwrap().world.snapshot();
    rules.tick(&mut scene, &mut host).unwrap();
    let x = scene.entities["ship"].transform.translation.x;
    assert!((1.8..2.0).contains(&x), "stopped at {x}");
    assert!(physics.lock().unwrap().world.snapshot() != before);
    // A step that fails after a slide leaves the physics as they were.
    let ship = scene.entities.get_mut("ship").unwrap();
    ship.components
        .get_mut("Ship")
        .unwrap()
        .get_mut("hull")
        .unwrap()
        .value = Value::Int { value: -1, step: 1 };
    let before = physics.lock().unwrap().world.snapshot();
    rules.tick(&mut scene, &mut host).unwrap_err();
    assert!(physics.lock().unwrap().world.snapshot() == before);
}

#[test]
fn new_rules_go_on_with_the_same_state() {
    let (folder, mut rules, mut scene) = setup(RULES);
    let file = folder.path().join("rules.koob");
    let mut host = Player(vec![("fire", 1), ("right", 1)], vec![]);
    rules.tick(&mut scene, &mut host).unwrap();
    assert!(!rules.poll().unwrap());
    host.0 = vec![("right", 1)];
    // A mistake doesn't stop the game.
    std::fs::write(&file, RULES.replace("s.left--", "s.left = nothing")).unwrap();
    assert!(rules.poll().unwrap_err().0.contains("rules.koob:"));
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(scene.entities["ship"].transform.translation.x, 2.);
    // Neither does code that compiles and can't take over.
    for bad in [
        RULES.replace("function update(", "function updated("),
        RULES.replace("score: 0,", "score: [0][1],"),
    ] {
        std::fs::write(&file, bad).unwrap();
        rules.poll().unwrap_err();
        assert!(!rules.poll().unwrap());
        rules.world().get("ships.0.hull").unwrap();
        rules.tick(&mut scene, &mut host).unwrap();
        scene
            .entities
            .get_mut("ship")
            .unwrap()
            .transform
            .translation
            .x = 2.;
    }
    // New rules, with a new field in the world and one in each row.
    let new = RULES
        .replace("heat: number }", "heat: number, armor: int }")
        .replace("score: int,", "score: int, lives: int,")
        .replace("score: 0,", "score: 0, lives: 5,")
        .replace("heat: 0 }", "heat: 0, armor: 4 }")
        .replace("s.speed *", "100 * s.speed *");
    std::fs::write(&file, new).unwrap();
    assert!(rules.poll().unwrap());
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(scene.entities["ship"].transform.translation.x, 102.);
    assert_eq!(rules.world().get("lives").unwrap().int(), 5);
    assert_eq!(rules.world().get("score").unwrap().int(), 10);
    assert_eq!(rules.world().get("ships.0.hull").unwrap().int(), 2);
    assert_eq!(rules.world().get("ships.0.armor").unwrap().int(), 4);
}

#[test]
fn a_mistake_is_said_once_for_each_change() {
    let (folder, mut rules, _) = setup(RULES);
    let file = folder.path().join("rules.koob");
    let bad = RULES.replace("s.left--", "s.left = nothing");
    std::fs::write(&file, &bad).unwrap();
    rules.poll().unwrap_err();
    for _ in 0..3 {
        assert!(!rules.poll().unwrap());
    }
    // The same mistake after another change is news, also if that is in another file.
    std::fs::write(&file, format!("{bad}\n")).unwrap();
    rules.poll().unwrap_err();
    let other = folder.path().join("more");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(
        other.join("more.koob"),
        "function more(): int { return 1 }\n",
    )
    .unwrap();
    rules.poll().unwrap_err();
    assert!(!rules.poll().unwrap());
    std::fs::write(&file, RULES.replace("score: 0,", "score: more(),")).unwrap();
    assert!(rules.poll().unwrap());
    assert!(!rules.poll().unwrap());
}

#[cfg(unix)]
#[test]
fn a_mistake_in_a_linked_folder_can_be_mended() {
    let (real, ..) = setup(RULES);
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("rules");
    std::os::unix::fs::symlink(real.path(), &link).unwrap();
    let mut rules = Rules::open(link.as_path()).unwrap();
    let file = link.join("rules.koob");
    std::fs::write(&file, RULES.replace("s.left--", "s.left = nothing")).unwrap();
    rules.poll().unwrap_err();
    assert!(!rules.poll().unwrap());
    std::fs::write(&file, RULES.replace("score: 0,", "score: 1,")).unwrap();
    assert!(rules.poll().unwrap());
}

#[test]
fn a_mistake_outside_of_the_folder_can_be_mended() {
    // Files that import see nothing of `amper.koob`, so these have the types themselves. That is
    // enough to open and to poll, not for a step.
    let code = r#"import { points } from "../shared/points"
interface Vec3 { x: number, y: number, z: number }
interface Quat { x: number, y: number, z: number, w: number }
interface Place { position: Vec3, rotation: Quat, scale: Vec3 }
interface Scene {
  tick: int, seed: int, places: Place[], names: string[], signals: string[],
  last: int, added: int[], removed: int[], free: int[]
}
interface Actions { names: string[], values: int[] }
type Act = "play" | "blend" | "audio" | "spatial" | "stop" | "scene" | "signal" | "impulse"
interface Command { act: Act, thing: int, name: string, value: number, at: Vec3 }
interface World { scene: Scene, out: Command[], points: int }
function start(): World {
  const scene: Scene = {
    tick: 0, seed: 0, places: [], names: [], signals: [], last: 0, added: [], removed: [], free: []
  }
  return { scene: scene, out: [], points: points() }
}
function update(world: World, actions: Actions, seconds: number): World {
  return world
}
"#;
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("rules");
    std::fs::create_dir(&folder).unwrap();
    std::fs::create_dir(dir.path().join("shared")).unwrap();
    let points = |value: &str| {
        let text = format!("export function points(): int {{ return {value} }}\n");
        std::fs::write(dir.path().join("shared/points.koob"), text).unwrap();
    };
    points("1");
    std::fs::write(folder.join("rules.koob"), code).unwrap();
    let mut rules = Rules::open(folder.as_path()).unwrap();
    points("nothing");
    let mistake = rules.poll().unwrap_err();
    assert!(mistake.0.contains("points.koob:1"), "{mistake}");
    // It isn't said again while it stands.
    assert!((0..200).all(|_| !rules.poll().unwrap()));
    // Another one is, soon.
    points("nobody");
    let mistake = (0..60).find_map(|_| rules.poll().err()).unwrap();
    assert!(mistake.0.contains("nobody"), "{mistake}");
    points("2");
    assert!((0..60).any(|_| rules.poll().unwrap()));
}

#[test]
fn generated_names_preserve_authored_objects() {
    let (_folder, mut rules, mut scene) = setup(RULES);
    let rock = scene.entities.remove("rock").unwrap();
    scene.entities.insert("made-0-2".into(), rock.clone());
    let mut host = Player(vec![("fire", 1)], vec![]);
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(scene.entities["made-0-2"], rock);
    assert!(scene.entities["made-0-2-1"].components.contains_key("Shot"));
    assert_eq!(host.1[0].0, "made-0-2-1");
}

#[test]
fn restored_ship_publishes_its_saved_fields_before_the_next_pull() {
    let source = RULES.replace(
        "if (s.hull < 0)",
        "if (Amper.held(actions, \"sink\")) world.scene = Amper.remove(world.scene, s.thing)\n    if (s.hull < 0)",
    );
    let (_folder, mut rules, mut scene) = setup(&source);
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    let saved = rules.save();
    let before = scene.entities.clone();
    host.0 = vec![("fire", 1)];
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().get("ships.0.hull").unwrap().int(), 2);
    host.0 = vec![("sink", 1)];
    rules.tick(&mut scene, &mut host).unwrap();
    assert!(!scene.entities.contains_key("ship"));
    rules.restore(&saved, &mut scene).unwrap();
    assert_eq!(scene.entities, before);
    host.0.clear();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().get("ships.0.hull").unwrap().int(), 3);
}

#[test]
fn a_reused_number_does_not_transfer_private_state() {
    let source = RULES.replace(
        "s.heat += Amper.random(world.scene, s.thing)",
        "s.heat += 1",
    );
    let (_folder, mut rules, mut scene) = setup(&source);
    let mut host = Player::default();
    scene
        .entities
        .insert("twin".into(), scene.entities["ship"].clone());
    rules.tick(&mut scene, &mut host).unwrap();
    let ship = scene.entities.remove("ship").unwrap();
    scene.entities.insert("second".into(), ship);
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().read::<i64>("ships", "thing").unwrap(), [1, 2]);
    assert_eq!(
        rules.world().read::<f64>("ships", "heat").unwrap(),
        [1., 2.]
    );
}

#[test]
fn a_moment_replaces_pending_external_signals() {
    let (_folder, mut rules, mut scene) = setup(RULES);
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    let quiet = rules.save();
    rules.signal("hit");
    let hit = rules.save();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().get("score").unwrap().int(), 10);
    rules.restore(&hit, &mut scene).unwrap();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().get("score").unwrap().int(), 10);
    rules.signal("hit");
    rules.restore(&quiet, &mut scene).unwrap();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().get("score").unwrap().int(), 0);
}

fn with_start_object() -> String {
    RULES.replace(
        "scene: Amper.scene(),",
        "scene: Amper.add(Amper.scene(), { x: 3, y: 0, z: 0 }),",
    )
}

#[test]
fn a_failed_first_update_leaves_start_objects_unpublished() {
    let source = with_start_object().replace(
        "return world",
        "if (Amper.held(actions, \"fail\")) world.score = [0][world.scene.last + 1]\n  return world",
    );
    let (_folder, mut rules, mut scene) = setup(&source);
    let before = (scene.entities.clone(), rules.world().hash());
    let mut host = Player(vec![("fail", 1)], vec![]);
    rules.tick(&mut scene, &mut host).unwrap_err();
    assert_eq!((scene.entities.clone(), rules.world().hash()), before);
    assert!(host.1.is_empty());
    host.0.clear();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(scene.entities.len(), 3);
    assert_eq!(scene.entities["made-0-0"].transform.translation.x, 3.);
}

#[test]
fn invalid_boundaries_leave_the_previous_rules_running() {
    let (folder, mut rules, mut scene) = setup(RULES);
    let file = folder.path().join("rules.koob");
    let mut host = Player(vec![("right", 1)], vec![]);
    let bad = RULES
        .replace("out:", "pending:")
        .replace("world.out", "world.pending");
    std::fs::write(&file, bad).unwrap();
    assert!(rules.poll().unwrap_err().0.contains("out"));
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(scene.entities["ship"].transform.translation.x, 1.);

    std::fs::write(&file, RULES).unwrap();
    let types = amper_koob::TYPES.replace(
        "name: string, value: number, at: Vec3",
        "name: string, at: Vec3, value: number",
    );
    std::fs::write(folder.path().join("amper.koob"), types).unwrap();
    rules.poll().unwrap_err();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(scene.entities["ship"].transform.translation.x, 2.);
}

#[test]
fn start_must_return_a_world() {
    let folder = tempfile::tempdir().unwrap();
    let bad = RULES.replace(
        "function start(): World",
        "function start(): int { return 0 }\nfunction init(): World",
    );
    std::fs::write(folder.path().join("rules.koob"), bad).unwrap();
    assert!(
        Rules::open(folder.path())
            .err()
            .unwrap()
            .0
            .contains("start")
    );
}

#[test]
fn only_a_successful_reload_invalidates_a_saved_moment() {
    let (folder, mut rules, mut scene) = setup(RULES);
    let file = folder.path().join("rules.koob");
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    let saved = rules.save();
    std::fs::write(
        &file,
        RULES.replace("function update(", "function updated("),
    )
    .unwrap();
    rules.poll().unwrap_err();
    rules.restore(&saved, &mut scene).unwrap();
    let new = RULES
        .replace("score: int,", "score: int, lives: int,")
        .replace("score: 0,", "score: 0, lives: 5,");
    std::fs::write(&file, new).unwrap();
    assert!(rules.poll().unwrap());
    host.0.push(("right", 1));
    rules.tick(&mut scene, &mut host).unwrap();
    let before = (rules.world().hash(), scene.entities.clone());
    rules.restore(&saved, &mut scene).unwrap_err();
    assert_eq!((rules.world().hash(), scene.entities), before);
    assert_eq!(rules.world().get("lives").unwrap().int(), 5);
}

#[test]
fn startup_effects_keep_their_target_in_an_empty_scene() {
    let source = with_start_object().replace(
        "return world",
        "world.out.push(Amper.play(0, \"idle\"))\n  return world",
    );
    let (_folder, mut rules, mut scene) = setup(&source);
    scene.entities.clear();
    let mut host = Player::default();
    for _ in 0..2 {
        rules.tick(&mut scene, &mut host).unwrap();
    }
    assert!(scene.entities.contains_key("made-0-0"));
    assert_eq!(
        host.1,
        vec![("made-0-0".into(), Effect::Animate("idle".into())); 2]
    );
}

#[test]
fn integer_impulses_survive_single_precision_rules() {
    let source = RULES.replace(
        "return world",
        r#"
        world.out.push(Amper.impulse(1, "x", 16777217))
        world.out.push(Amper.impulse(1, "y", -16777217))
        world.out.push(Amper.impulse(1, "z", 9223372036854775807))
        world.out.push(Amper.command("impulse", 1, "x", 42))
        return world"#,
    );
    let (_folder, mut rules, mut scene) = setup(&source);
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(
        host.1,
        [
            ("ship".into(), Effect::Impulse(0, 16_777_217)),
            ("ship".into(), Effect::Impulse(1, -16_777_217)),
            ("ship".into(), Effect::Impulse(2, i64::MAX)),
            ("ship".into(), Effect::Impulse(0, 42)),
        ]
    );
}

#[test]
fn rejected_scene_edits_do_not_commit_inputs_or_cached_rows() {
    let source = RULES.replace(
        "s.heat += Amper.random(world.scene, s.thing)",
        "if (Amper.held(actions, \"bad\")) world.scene.places[s.thing].scale.x = 0",
    );
    let (_folder, mut rules, mut scene) = setup(&source);
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    let hash = rules.world().hash();
    let mut replacement = scene.entities.remove("ship").unwrap();
    replacement.transform.translation.x = 7.;
    replacement
        .components
        .get_mut("Ship")
        .unwrap()
        .get_mut("speed")
        .unwrap()
        .value = Value::Number(2.);
    scene.entities.insert("replacement".into(), replacement);
    let before = scene.entities.clone();
    rules.signal("hit");
    host.0 = vec![("bad", 1), ("fire", 1)];
    rules.tick(&mut scene, &mut host).unwrap_err();
    assert_eq!(scene.entities, before);
    assert_eq!(rules.world().hash(), hash);
    assert!(host.1.is_empty());
    host.0 = vec![("right", 1)];
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(rules.world().get("score").unwrap().int(), 10);
    assert_eq!(scene.entities["replacement"].transform.translation.x, 9.);
}

#[test]
fn a_failed_standalone_step_keeps_external_signals_for_retry() {
    let source = RULES.replace("return world",
        "if (Amper.held(actions, \"fail\")) world.score = [0][world.scene.tick + 1]\n  return world");
    let (_folder, mut rules, _) = setup(&source);
    let mut host = Player(vec![("fail", 1)], vec![]);
    let hash = rules.world().hash();
    rules.signal("hit");
    rules.tick_alone(&mut host).unwrap_err();
    assert_eq!(rules.world().hash(), hash);
    host.0.clear();
    rules.tick_alone(&mut host).unwrap();
    assert_eq!(rules.world().get("score").unwrap().int(), 10);
}

#[test]
fn failed_reload_constructors_cannot_move_live_characters() {
    let (folder, mut rules, mut scene) = setup(RULES);
    let mut physics = Physics::default();
    let world = &mut physics.world;
    let body = world
        .bodies
        .insert(RigidBodyBuilder::kinematic_position_based());
    let ship =
        world
            .colliders
            .insert_with_parent(ColliderBuilder::ball(0.5), body, &mut world.bodies);
    world.step(&mut vec![]);
    physics.characters.insert("ship".into(), ship);
    let physics = Arc::new(Mutex::new(physics));
    rules.physics(physics.clone());
    rules.tick(&mut scene, &mut Player::default()).unwrap();
    let before = physics.lock().unwrap().world.snapshot();
    let code = RULES
        .replace(
            "function start(): World {",
            r#"function start(): World uses Engine {
        const moved = Amper.slide(1, { x: 60, y: 0, z: 0 })"#,
        )
        .replace(
            "score: 0,",
            "score: [0][1 + Math.floor(Math.abs(moved.x))],",
        );
    std::fs::write(folder.path().join("rules.koob"), code).unwrap();
    let error = rules.poll().unwrap_err();
    assert!(error.0.contains("there is no item"), "{error}");
    assert!(physics.lock().unwrap().world.snapshot() == before);
}

#[test]
fn lifecycle_replay_preserves_field_membership_and_private_state() {
    let source = RULES.replace("if (s.hull < 0)",
        "if (Amper.held(actions, \"sink\")) world.scene = Amper.remove(world.scene, s.thing)\n    if (s.hull < 0)");
    let (_folder, mut rules, mut scene) = setup(&source);
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    let saved = rules.save();
    let before = (scene.entities.clone(), rules.world().hash());
    let mut first = None;
    for _ in 0..2 {
        let mut trace = vec![];
        let mut id = "ship".to_string();
        for turn in 0..4 {
            // Expose a formerly private field, remove its owner, then reuse
            // its number both with and without a gap between objects.
            let ship = scene.entities.get_mut(&id).unwrap();
            let component = ship.components.get_mut("Ship").unwrap();
            component.extend(rules.component("Ship", &["heat"]).unwrap());
            component.get_mut("speed").unwrap().value = Value::Number(0.1 + f64::from(turn));
            for action in ["fire", "sink", "right", "right"] {
                if action == "right" {
                    scene.entities.remove(&id);
                    id = format!("replacement-{turn}-{}", trace.len());
                    let mut replacement = Entity::default();
                    replacement.components.insert(
                        "Ship".into(),
                        rules.component("Ship", &["speed", "hull"]).unwrap(),
                    );
                    scene.entities.insert(id.clone(), replacement);
                }
                host.0 = vec![(action, 1)];
                rules.tick(&mut scene, &mut host).unwrap();
                trace.push((
                    scene.entities.clone(),
                    rules.world().hash(),
                    std::mem::take(&mut host.1),
                ));
            }
        }
        if let Some(first) = &first {
            assert_eq!(&trace, first);
        }
        first = Some(trace);
        rules.restore(&saved, &mut scene).unwrap();
        assert_eq!((scene.entities.clone(), rules.world().hash()), before);
    }
}

#[test]
fn tick_overflow_rejects_the_step() {
    let source = RULES.replace(
        "return world",
        "world.scene.tick = 9223372036854775807\n  return world",
    );
    let (_folder, mut rules, mut scene) = setup(&source);
    let before = (rules.world().hash(), scene.entities.clone());
    let mut host = Player(vec![("fire", 1)], vec![]);
    assert!(
        rules
            .tick(&mut scene, &mut host)
            .unwrap_err()
            .0
            .contains("overflow")
    );
    assert_eq!((rules.world().hash(), scene.entities), before);
    assert!(host.1.is_empty());
}

#[test]
fn exposing_one_field_keeps_the_other_rows_private_values() {
    let source = RULES.replace(
        "s.heat += Amper.random(world.scene, s.thing)",
        "s.heat += 1",
    );
    let (_folder, mut rules, mut scene) = setup(&source);
    scene
        .entities
        .insert("twin".into(), scene.entities["ship"].clone());
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    scene
        .entities
        .get_mut("ship")
        .unwrap()
        .components
        .get_mut("Ship")
        .unwrap()
        .extend(rules.component("Ship", &["heat"]).unwrap());
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(
        rules.world().read::<f64>("ships", "heat").unwrap(),
        [1., 2.]
    );
}

#[test]
fn making_an_inspector_component_leaves_physics_alone() {
    let source = RULES.replace("function newShip(): Ship { return",
        "function newShip(): Ship uses Engine {\n  const d = Amper.slide(1, { x: 60, y: 0, z: 0 })\n  return")
        .replace("speed: 1,", "speed: 1 + d.x,");
    let (_folder, mut rules, mut scene) = setup(&source);
    rules.tick(&mut scene, &mut Player::default()).unwrap();
    let mut physics = Physics::default();
    let world = &mut physics.world;
    let body = world
        .bodies
        .insert(RigidBodyBuilder::kinematic_position_based());
    let ship =
        world
            .colliders
            .insert_with_parent(ColliderBuilder::ball(0.5), body, &mut world.bodies);
    world.step(&mut vec![]);
    physics.characters.insert("ship".into(), ship);
    let before = world.snapshot();
    let physics = Arc::new(Mutex::new(physics));
    rules.physics(physics.clone());
    rules.component("Ship", &["speed"]).unwrap();
    assert!(physics.lock().unwrap().world.snapshot() == before);
}

#[test]
fn a_reordered_place_cannot_swap_position_and_scale() {
    let (folder, mut rules, mut scene) = setup(RULES);
    let mut host = Player(vec![("right", 1)], vec![]);
    rules.tick(&mut scene, &mut host).unwrap();
    let types = amper_koob::TYPES.replace(
        "position: Vec3, rotation: Quat, scale: Vec3",
        "scale: Vec3, rotation: Quat, position: Vec3",
    );
    std::fs::write(folder.path().join("amper.koob"), types).unwrap();
    rules.poll().unwrap_err();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(scene.entities["ship"].transform.translation.x, 2.);
}

#[test]
fn the_tick_counter_must_be_an_integer() {
    let (folder, mut rules, mut scene) = setup(RULES);
    let types = amper_koob::TYPES.replace("tick: int", "tick: number");
    std::fs::write(folder.path().join("amper.koob"), types).unwrap();
    rules.poll().unwrap_err();
    rules.tick(&mut scene, &mut Player::default()).unwrap();
    assert_eq!(rules.world().get("scene.tick").unwrap().int(), 1);
}

#[test]
fn save_immediately_after_reload_keeps_shared_fields() {
    let (folder, mut rules, mut scene) = setup(RULES);
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    let new = RULES
        .replace("heat: number }", "heat: number, armor: int }")
        .replace("heat: 0 }", "heat: 0, armor: 4 }");
    std::fs::write(folder.path().join("rules.koob"), new).unwrap();
    assert!(rules.poll().unwrap());
    let saved = rules.save();
    let before = scene.entities.clone();
    scene.entities.remove("ship");
    rules.tick(&mut scene, &mut host).unwrap();
    rules.restore(&saved, &mut scene).unwrap();
    assert_eq!(scene.entities, before);
}

#[test]
fn replaying_a_spawn_does_not_inherit_later_components() {
    let (_folder, mut rules, mut scene) = setup(RULES);
    let mut host = Player::default();
    rules.tick(&mut scene, &mut host).unwrap();
    let saved = rules.save();
    host.0 = vec![("fire", 1)];
    rules.tick(&mut scene, &mut host).unwrap();
    let before = scene.entities.clone();
    scene
        .entities
        .get_mut("made-1-2")
        .unwrap()
        .components
        .insert("Late".into(), Component::new());
    rules.restore(&saved, &mut scene).unwrap();
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(scene.entities, before);
}

#[test]
fn restore_sees_inspector_changes_since_the_last_tick() {
    let (_folder, mut rules, mut scene) = setup(RULES);
    rules.tick(&mut scene, &mut Player::default()).unwrap();
    let saved = rules.save();
    let before = scene.entities.clone();
    scene
        .entities
        .get_mut("rock")
        .unwrap()
        .transform
        .translation
        .x = 9.;
    scene.entities.remove("ship");
    rules.restore(&saved, &mut scene).unwrap();
    assert_eq!(scene.entities, before);
}

#[test]
fn restoring_before_the_first_tick_stages_start_again() {
    let (_folder, mut rules, mut scene) = setup(&with_start_object());
    let mut host = Player(vec![("right", 1)], vec![]);
    let before = scene.entities.clone();
    let saved = rules.save();
    rules.tick(&mut scene, &mut host).unwrap();
    let after = scene.entities.clone();
    rules.restore(&saved, &mut scene).unwrap();
    assert_eq!(scene.entities, before);
    rules.tick(&mut scene, &mut host).unwrap();
    assert_eq!(scene.entities, after);
}

#[test]
fn a_standalone_moment_keeps_effect_targets() {
    let source = with_start_object().replace(
        "return world",
        "world.out.push(Amper.play(0, \"idle\"))\n  return world",
    );
    let (_folder, mut rules, mut scene) = setup(&source);
    scene.entities.clear();
    let mut host = Player::default();
    rules.tick_alone(&mut host).unwrap();
    let saved = rules.save();
    rules.restore(&saved, &mut scene).unwrap();
    rules.tick_alone(&mut host).unwrap();
    assert_eq!(
        host.1,
        vec![("made-0-0".into(), Effect::Animate("idle".into())); 2]
    );
}
