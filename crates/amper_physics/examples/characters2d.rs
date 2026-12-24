//! Time many moving 2D characters on one floor. Run with --release.
#![allow(clippy::disallowed_methods, reason = "benchmark clock")]
use amper_2d::Vec2;
use amper_core::Hasher64;
use amper_physics::dim2::{
    Body2D, CharacterBody2D, MoveOptions, Shape2D, World, rapier::prelude::*,
};
use std::time::Instant;

fn movement_hash(world: &World, players: &[CharacterBody2D]) -> u64 {
    let mut hash = Hasher64::new();
    for player in players {
        let p = world.colliders[player.collider].translation();
        // Hasher64 mixes a word in little-endian order, x then y.
        hash.u64(u64::from(p.x.to_bits()) | (u64::from(p.y.to_bits()) << 32));
    }
    hash.finish()
}

fn main() {
    for (n, together) in [50, 200, 400, 1600]
        .into_iter()
        .flat_map(|n| [(n, false), (n, true)])
    {
        let mut world = World::new();
        world.spawn(
            Body2D::StaticBody2D,
            Isometry::translation(0., 1.1),
            Shape2D::Rectangle(Vec2::new(2000., 0.1)).builder().unwrap(),
        );
        let mut players: Vec<_> = (0..n)
            .map(|i| {
                let (_, collider) = world.spawn(
                    Body2D::CharacterBody2D,
                    Isometry::translation(i as f32 * 1.5, 0.3),
                    Shape2D::Capsule {
                        radius: 0.25,
                        half_segment: 0.3,
                    }
                    .builder()
                    .unwrap(),
                );
                CharacterBody2D::new(collider)
            })
            .collect();
        world.sync_queries();
        let mut events = Vec::new();
        let mut times = Vec::new();
        for tick in 0..60 {
            let start = Instant::now();
            for (i, player) in players.iter_mut().enumerate() {
                player.velocity.x = if (i + tick / 20) % 2 == 0 { 2. } else { -2. };
                player.velocity.y += world.gravity.y / 60.;
                if !together {
                    player.move_and_slide(&mut world, |_| {}).unwrap();
                }
            }
            if together {
                CharacterBody2D::move_all(
                    &mut world,
                    &mut players,
                    &MoveOptions::default(),
                    |_, _| {},
                );
            }
            times.push(start.elapsed());
            events.clear();
            world.step(&mut events);
        }
        times.sort();
        println!(
            "{n} characters {}: p50 {:?} p99 {:?} a tick, hash {:016x}",
            if together { "together" } else { "one by one" },
            times[30],
            times[59],
            movement_hash(&world, &players)
        );
    }
}

#[test]
fn movement_hash_uses_both_coordinates_in_player_order() {
    let mut world = World::new();
    let players = [(1., -2.), (3., 4.)].map(|(x, y)| {
        let (_, collider) = world.spawn(
            Body2D::CharacterBody2D,
            Isometry::translation(x, y),
            ColliderBuilder::ball(0.25),
        );
        CharacterBody2D::new(collider)
    });
    assert_eq!(movement_hash(&world, &players), 0xd719_5b4e_aa92_c918);
}
