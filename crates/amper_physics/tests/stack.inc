fn stack() -> World {
    let mut w = World::new();
    let floor = w.bodies.insert(RigidBodyBuilder::fixed());
    w.attach(floor, ColliderBuilder::cuboid(5., 0.1, 5.));
    for i in 0..4 {
        let b = w.bodies.insert(
            RigidBodyBuilder::dynamic()
                .can_sleep(false)
                .translation(vector![0., 1. + i as f32, 0.]),
        );
        w.attach(b, ColliderBuilder::cuboid(0.5, 0.5, 0.5));
    }
    w
}
fn trace(mut w: World, n: usize) -> Vec<u64> {
    (0..n)
        .map(|_| {
            w.step(&mut vec![]);
            w.snapshot().hash()
        })
        .collect()
}
fn verify() {
    let a = trace(stack(), 1000);
    let b = trace(stack(), 1000);
    let mut h = amper_core::Hasher64::new();
    for (i, (&x, y)) in a.iter().zip(b).enumerate() {
        assert_eq!(x, y, "step {i}");
        h.u64(x);
    }
    println!("trace hash {:016x}", h.finish());
}
