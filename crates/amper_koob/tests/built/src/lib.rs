//! Plays the same game with rules from a folder and with rules that were built in.
#![cfg(test)]
use amper_edit::{Component, Entity, JsonScene};
use amper_koob::{Effect, Engine, Host, Physics, Rules, code};
use amper_physics::rapier::prelude::*;
use std::sync::{Arc, Mutex};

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

/// A ship beside a wall, and what the game says about every step.
fn play(rules: Rules) -> Vec<String> {
    play_and_hash(rules).0
}

/// The same, with the hash of the rules' state after each step.
fn play_and_hash(mut rules: Rules) -> (Vec<String>, Vec<i64>) {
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
    let mut scene = JsonScene::new("game.json".into(), all);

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
    rules.physics(Arc::new(Mutex::new(physics)));
    rules.seed(7).unwrap();

    let mut host = Player::default();
    let (mut log, mut hashes) = (vec![], vec![]);
    rules.tick(&mut scene, &mut host).unwrap();
    let start = rules.save();
    for round in 0..2 {
        for tick in 0..38 {
            host.0 = vec![("right", tick % 7 - 3)];
            if tick % 9 == 0 {
                // The fourth shot breaks the ship, which is a mistake in these rules.
                host.0.push(("fire", 1));
            }
            if tick % 5 == 0 {
                host.0.push(("slide", 1));
            }
            let result = rules.tick(&mut scene, &mut host);
            hashes.push(rules.world().hash());
            log.push(format!(
                "{round} {tick} {result:?} {:x} {:?} {:?}",
                rules.world().hash(),
                std::mem::take(&mut host.1),
                scene.entities
            ));
        }
        rules.restore(&start, &mut scene).unwrap();
    }
    (log, hashes)
}

#[test]
fn built_rules_do_the_same_as_live_ones() {
    let built = play(Rules::open(code!("rules").built()).unwrap());
    let live = play(Rules::open(concat!(env!("CARGO_MANIFEST_DIR"), "/rules")).unwrap());
    for (built, live) in built.iter().zip(&live) {
        // A game that ships doesn't have the whole path of the file.
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/");
        assert_eq!(*built, live.replace(folder, ""));
    }
    assert_eq!(built.len(), live.len());
    assert!(built[0].contains(" Ok(()) "));
    let mistake = "rules.koob:26: there is no item 2";
    assert!(built.iter().any(|line| line.contains(mistake)));
}

#[test]
fn rules_come_from_the_folder_while_the_game_is_written() {
    assert_eq!(code!("rules").folder().is_some(), cfg!(debug_assertions));
    let mut rules = Rules::open(code!("rules").built()).unwrap();
    assert!(!rules.poll().unwrap());
}

/// A new version of the compiler must not change a game. A recorded match would play differently.
#[test]
fn a_match_ends_as_it_did_with_earlier_compilers() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/rules");
    for rules in [Rules::open(code!("rules").built()), Rules::open(folder)] {
        let (_, hashes) = play_and_hash(rules.unwrap());
        let (first, second) = hashes.split_at(38);
        assert_eq!(first, second, "going back and again is the same");
        let all = hashes
            .iter()
            .fold(0, |all: i64, &h| all.wrapping_mul(31).wrapping_add(h));
        assert_eq!((hashes.len(), all), (76, -4_663_847_954_996_977_140));
    }
}

/// What a function in `faults` says, built in and live.
fn both(name: &str) -> [String; 2] {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/faults");
    [code!("faults").built(), folder.into()].map(|code| {
        let script = code.script(Engine::default()).unwrap();
        script.call(name, []).unwrap().text()
    })
}

#[test]
fn a_loop_keeps_what_it_only_sometimes_writes() {
    assert_eq!(both("loops"), ["3 3 start below not below"; 2]);
}

#[test]
fn a_slice_keeps_the_lists_in_its_items() {
    let right = "[1, 5, 3] [6, 5, 3] [7, 5, 3] [[4, 2], [3]] [[4, 5], [3]]";
    assert_eq!(both("slices"), [right; 2]);
}

#[path = "../../stress/model.rs"]
mod model;

#[test]
fn built() {
    model::play(code!("stress").built(), None);
}

#[test]
#[ignore = "200,000 ticks, run separately in release mode"]
fn long_built() {
    model::endurance(code!("stress").built());
}

#[test]
fn inspection_identifies_built_in_rules() {
    let rules = Rules::open(code!("rules").built()).unwrap();
    assert_eq!(rules.inspect().version, amper_edit::rules::Version::BuiltIn);
}
