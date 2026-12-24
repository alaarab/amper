//! Rules in a scene: objects that come and go, mistakes, going back, physics and reloading.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::disallowed_methods, reason = "tests write their own rules")]
use amper_edit::{Component, Entity, JsonScene, Value};
use amper_juice::{Effect, Host, Physics, Rules};
use amper_physics::rapier::prelude::*;
use std::sync::{Arc, Mutex};

const RULES: &str = r#"
const FLOAT_BITS = 32
interface Ship { thing: int, speed: number, hull: int, label: string, heat: number }
interface Shot { thing: int, left: int }
interface World { scene: Scene, out: Command[], ships: Ship[], shots: Shot[], score: int, mode: string }

function newShip(): Ship { return { thing: 0, speed: 1, hull: 3, label: "new", heat: 0 } }
function start(): World {
  return { scene: Amper.scene(), out: [], ships: [], shots: [], score: 0, mode: "play" }
}
function update(world: World, actions: Actions, seconds: number): World uses Engine {
  if (Amper.heard(world.scene, "hit")) world.score += 10
  for (const s of world.ships) {
    s.heat += Amper.random(world.scene, s.thing)
    world.scene.places[s.thing].position.x += s.speed * Amper.value(actions, "right")
    if (Amper.held(actions, "fire")) {
      world.scene = Amper.add(world.scene, world.scene.places[s.thing].position)
      world.shots.push({ thing: world.scene.last, left: 2 })
      world.out.push(Amper.play(world.scene.last, "fly"))
      s.hull--
    }
    if (Amper.held(actions, "slide")) {
      const by = Amper.slide(s.thing, { x: 300, y: 0, z: 0 })
      world.scene.places[s.thing].position.x += by.x
      s.heat = Amper.raycast({ x: 0, y: 0, z: 0 }, { x: 1, y: 0, z: 0 }, 100)
    }
    if (s.hull < 0) s.hull = [1][s.thing + 1]
  }
  for (const s of world.shots) {
    s.left--
    if (s.left == 0) {
      world.scene = Amper.remove(world.scene, s.thing)
      world.out.push(Amper.signal(s.thing, "hit"))
    }
  }
  return world
}
"#;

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
    std::fs::write(folder.path().join("rules.juice"), rules).unwrap();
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
    assert!(e.0.contains("rules.juice:27: there is no item 2"), "{e}");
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
    let file = folder.path().join("rules.juice");
    let mut host = Player(vec![("fire", 1), ("right", 1)], vec![]);
    rules.tick(&mut scene, &mut host).unwrap();
    assert!(!rules.poll().unwrap());
    host.0 = vec![("right", 1)];
    // A mistake doesn't stop the game.
    std::fs::write(&file, RULES.replace("s.left--", "s.left = nothing")).unwrap();
    assert!(rules.poll().unwrap_err().0.contains("rules.juice:"));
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
