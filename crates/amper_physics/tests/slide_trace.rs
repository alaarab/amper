//! Default 60 Hz movement, independent of the batch and single-move implementations.
use amper_physics::dim2::{Body2D, CharacterBody2D, World, rapier::prelude::*};
use std::fmt::Write;

const REFERENCE: &str = "";

const RECORD: &str = r#"Missing slide trace. From the repository root, record on 663b28fd with:
mkdir -p target && d=$(mktemp -d target/slide.XXXXXXXX) && git archive 663b28fd | tar -x -C "$d" &&
cp crates/amper_physics/tests/slide_trace.rs "$d/crates/amper_physics/tests/" &&
(cd "$d" && cargo test --locked -p amper_physics --test slide_trace record_slide_trace -- --ignored --exact --nocapture)
Replace REFERENCE with the printed declaration."#;

fn bits(v: Vector<Real>) -> [u32; 2] {
    [v.x.to_bits(), v.y.to_bits()]
}

fn trace() -> String {
    let mut world = World::new();
    let (lift, _) = world.spawn(
        Body2D::CharacterBody2D,
        Isometry::translation(0., 1.1),
        ColliderBuilder::cuboid(2., 0.1),
    );
    world.spawn(
        Body2D::StaticBody2D,
        Isometry::translation(0.7, 0.),
        ColliderBuilder::cuboid(0.1, 1.),
    );
    let (body, collider) = world.spawn(
        Body2D::CharacterBody2D,
        Isometry::translation(0., 0.35),
        ColliderBuilder::capsule_y(0.3, 0.25),
    );
    world.sync_queries();
    let mut player = CharacterBody2D::new(collider);
    let mut trace = String::new();
    for tick in 0..16 {
        world.bodies[lift]
            .set_next_kinematic_translation(vector![0., 1.1 - 0.01 * (tick + 1) as f32]);
        player.velocity.x = if tick < 7 { 4. } else { -2. };
        player.velocity.y = if tick == 7 {
            -2.
        } else {
            player.velocity.y + 0.8
        };
        let mut hits = Vec::new();
        let travel = player
            .move_and_slide(&mut world, |collision| {
                let hit = collision.hit;
                hits.push((
                    collision.handle.into_raw_parts(),
                    bits(collision.character_pos.translation.vector),
                    collision.character_pos.rotation.cos_angle().to_bits(),
                    collision.character_pos.rotation.sin_angle().to_bits(),
                    bits(collision.translation_applied),
                    bits(collision.translation_remaining),
                    hit.time_of_impact.to_bits(),
                    bits(*hit.normal1),
                    bits(*hit.normal2),
                    bits(hit.witness1.coords),
                    bits(hit.witness2.coords),
                    hit.status,
                ));
            })
            .unwrap();
        world.step(&mut Vec::new());
        let state = (
            bits(travel),
            bits(*world.bodies[body].translation()),
            bits(player.velocity),
            player.floor_normal.map(bits),
            player.platform.map(|h| h.into_raw_parts()),
            bits(player.platform_velocity),
            player.on_wall,
            player.on_ceiling,
        );
        writeln!(trace, "{tick} {state:?} {hits:?}").unwrap();
    }
    trace
}

#[test]
fn default_slide_matches_frozen_trace() {
    assert!(!REFERENCE.trim().is_empty(), "{RECORD}");
    let actual = trace();
    let mut lines = REFERENCE.trim().lines();
    for (tick, line) in actual.lines().enumerate() {
        assert_eq!(lines.next(), Some(line), "tick {tick}");
    }
    assert_eq!(lines.next(), None, "trace ended early");
}

#[test]
#[ignore = "record only on 663b28fd"]
fn record_slide_trace() {
    println!("const REFERENCE: &str = r#\"\n{}\"#;", trace());
}
