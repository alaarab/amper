use amper_physics::{World, character::Character, rapier::prelude::*};
fn main() {
    let mut world = World::new();
    for (x, y, width) in [(0., -0.1, 5.), (2., 0.1, 1.), (4., 0.3, 1.)] {
        let floor = world
            .bodies
            .insert(RigidBodyBuilder::fixed().translation(vector![x, y, 0.]));
        world.attach(floor, ColliderBuilder::cuboid(width, 0.1, 2.));
    }
    let body = world
        .bodies
        .insert(RigidBodyBuilder::kinematic_position_based().translation(vector![0., 0.905, 0.]));
    let feet = world.attach(body, ColliderBuilder::capsule_y(0.6, 0.3));
    world.sync_queries();
    for tick in 0..95 {
        let state = Character::default().move_and_slide(&mut world, feet, vector![3., -1., 0.]);
        world.step(&mut vec![]);
        if tick % 10 == 0 {
            println!(
                "{tick} {:?} floor {}",
                world.bodies[body].translation(),
                state.floor
            );
        }
    }
}
