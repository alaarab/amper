//! Time many moving 2D characters on one floor. Run with --release.
#![allow(clippy::disallowed_methods, reason = "benchmark clock")]
use amper_2d::Vec2;
use amper_physics::dim2::{Body2D, CharacterBody2D, Shape2D, World, rapier::prelude::*};
use std::time::Instant;

fn main() {
    for n in [50, 200, 400] {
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
                player.move_and_slide(&mut world, |_| {}).unwrap();
            }
            times.push(start.elapsed());
            events.clear();
            world.step(&mut events);
        }
        times.sort();
        println!(
            "{n} characters: p50 {:?} p99 {:?} a tick, hash {:016x}",
            times[30],
            times[59],
            world.hash()
        );
    }
}
