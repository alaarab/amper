//! Run with --release. Exclude construction and warm-up from the timing.
use amper_physics::{World, rapier::prelude::*};
use std::time::Instant;
fn main() {
    let mut w = World::new();
    let floor = w.bodies.insert(RigidBodyBuilder::fixed());
    w.attach(floor, ColliderBuilder::cuboid(20., 0.1, 20.));
    for i in 0..1000 {
        let id =
            w.bodies.insert(
                RigidBodyBuilder::dynamic()
                    .can_sleep(false)
                    .translation(vector![
                        (i % 10) as f32 * 1.1,
                        0.61 + (i / 100) as f32 * 1.01,
                        (i / 10 % 10) as f32 * 1.1
                    ]),
            );
        w.attach(id, ColliderBuilder::cuboid(0.5, 0.5, 0.5));
    }
    let mut events = Vec::new();
    for _ in 0..60 {
        events.clear();
        w.step(&mut events);
    }
    #[allow(
        clippy::disallowed_methods,
        reason = "measure benchmark time outside simulation"
    )]
    let start = Instant::now();
    for _ in 0..180 {
        events.clear();
        w.step(&mut events);
    }
    println!(
        "1000 awake boxes, 180 steps: {:.3} ms/step",
        start.elapsed().as_secs_f64() * 1000. / 180.
    );
}
