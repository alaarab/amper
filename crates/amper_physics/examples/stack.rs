//! A headless stack and swinging door. Fire a ray through the lowest box.
use amper_physics::{
    World,
    rapier::prelude::*,
    scene::{Constraint, Joint},
};

fn main() {
    let mut world = World::new();
    let ground = world.bodies.insert(RigidBodyBuilder::fixed());
    world.attach(
        ground,
        ColliderBuilder::cuboid(10., 0.1, 10.).translation(vector![0., -0.1, 0.]),
    );
    let mut bottom = None;
    for i in 0..6 {
        let id = world
            .bodies
            .insert(RigidBodyBuilder::dynamic().translation(vector![
                0.,
                0.51 + i as f32 * 1.01,
                0.
            ]));
        bottom.get_or_insert(world.attach(id, ColliderBuilder::cuboid(0.5, 0.5, 0.5)));
    }
    let door = world.bodies.insert(
        RigidBodyBuilder::dynamic()
            .translation(vector![4., 1.1, 0.])
            .angvel(vector![0., 1., 0.]),
    );
    world.attach(door, ColliderBuilder::cuboid(1., 1., 0.05));
    let hinge = Joint {
        target: "ground".into(),
        local: [-1., 0., 0.],
        remote: [3., 1.1, 0.],
        constraint: Constraint::Hinge([0., 1., 0.]),
    };
    world
        .joints
        .insert(door, ground, hinge.build().unwrap(), true);
    let mut events = Vec::new();
    for _ in 0..90 {
        world.step(&mut events);
    }
    let ray = Ray::new(point![0., 0.5, 5.], -Vector::z());
    let (id, hit) = world.raycast(&ray, 10., QueryFilter::default()).unwrap();
    assert_eq!(Some(id), bottom);
    println!(
        "Picked {id:?} at {} m. Door centre {:?}.",
        hit.time_of_impact,
        world.bodies[door].translation()
    );
}
