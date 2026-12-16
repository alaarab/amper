fn stairs_hash() -> u64 {
    let mut hash = amper_core::Hasher64::new();
    let mut w = World::new();
    for (x, y, width) in [(0., -0.1, 5.), (2., 0.1, 1.), (4., 0.3, 1.)] {
        let b = w
            .bodies
            .insert(RigidBodyBuilder::fixed().translation(vector![x, y, 0.]));
        w.attach(b, ColliderBuilder::cuboid(width, 0.1, 2.));
    }
    let b = w
        .bodies
        .insert(RigidBodyBuilder::kinematic_position_based().translation(vector![0., 0.905, 0.]));
    let h = w.attach(b, ColliderBuilder::capsule_y(0.6, 0.3));
    w.sync_queries();
    let mut replay = World::restore(&w.snapshot());
    for i in 0..90 {
        let tick = |world: &mut World| {
            let m = Character::default().move_and_slide(world, h, vector![3., -1., 0.]);
            world.step(&mut vec![]);
            (m, world.snapshot().hash())
        };
        let result = tick(&mut w);
        assert_eq!(result, tick(&mut replay));
        hash.u64(result.1);
        assert!(
            result.0.floor,
            "lost floor at tick {i}, pose {:?}, motion {:?}",
            w.bodies[b].translation(),
            result.0
        );
    }
    let p = w.bodies[b].translation();
    assert!(p.x > 4. && p.y > 1.29, "{p:?}");
    hash.finish()
}
