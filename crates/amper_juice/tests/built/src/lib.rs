//! Plays the same game with rules from a folder and with rules that were built in.
#![cfg(test)]
use amper_edit::{Component, Entity, JsonScene};
use amper_juice::{Effect, Host, Physics, Rules, code};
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
fn play(mut rules: Rules) -> Vec<String> {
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
    let mut log = vec![];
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
            log.push(format!(
                "{round} {tick} {result:?} {:x} {:?} {:?}",
                rules.world().hash(),
                std::mem::take(&mut host.1),
                scene.entities
            ));
        }
        rules.restore(&start, &mut scene).unwrap();
    }
    log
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
    let mistake = "rules.juice:26: there is no item 2";
    assert!(built.iter().any(|line| line.contains(mistake)));
}

#[test]
fn rules_come_from_the_folder_while_the_game_is_written() {
    assert_eq!(code!("rules").folder().is_some(), cfg!(debug_assertions));
    let mut rules = Rules::open(code!("rules").built()).unwrap();
    assert!(!rules.poll().unwrap());
}
