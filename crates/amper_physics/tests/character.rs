use amper_physics::{World, character::Character, rapier::prelude::*};
fn level() -> (World, ColliderHandle) {
    let mut w = World::new();
    let b = w
        .bodies
        .insert(RigidBodyBuilder::kinematic_position_based().translation(vector![0., 0.505, 0.]));
    let h = w.attach(b, ColliderBuilder::cuboid(0.2, 0.5, 0.2));
    (w, h)
}
fn ground(w: &mut World) {
    let b = w.bodies.insert(RigidBodyBuilder::fixed());
    w.attach(
        b,
        ColliderBuilder::cuboid(5., 0.1, 5.).translation(vector![0., -0.1, 0.]),
    );
}
#[test]
fn slide_and_ceiling() {
    let (mut w, h) = level();
    ground(&mut w);
    let b = w.bodies.insert(RigidBodyBuilder::fixed());
    w.attach(
        b,
        ColliderBuilder::cuboid(0.1, 2., 3.).translation(vector![0.4, 0., 0.]),
    );
    w.attach(
        b,
        ColliderBuilder::cuboid(3., 0.1, 3.).translation(vector![0., 1.2, 0.]),
    );
    w.sync_queries();
    let k = Character::default();
    let m = k.move_and_slide(&mut w, h, vector![15., -1., 8.]);
    assert!(m.floor && m.wall && m.translation.z > 0.1, "{m:?}");
    let jump = k.move_and_slide(&mut w, h, vector![0., 12., 0.]);
    assert!(jump.ceiling && !jump.floor, "{jump:?}");
}
#[test]
fn step_and_snap() {
    let (mut w, h) = level();
    ground(&mut w);
    let b = w.bodies.insert(RigidBodyBuilder::fixed());
    w.attach(
        b,
        ColliderBuilder::cuboid(0.4, 0.05, 1.).translation(vector![0.7, 0.05, 0.]),
    );
    w.sync_queries();
    let k = Character::default();
    let m = k.move_and_slide(&mut w, h, vector![24., -1., 0.]);
    assert!(m.translation.y > 0.08, "{m:?}");
    w.step(&mut vec![]);
    let m = k.move_and_slide(&mut w, h, vector![-30., -1., 0.]);
    assert!(m.floor && m.translation.y < -0.08, "{m:?}");
}
#[test]
fn slopes() {
    for angle in [0.3f32, 1.] {
        let (mut w, h) = level();
        let b = w
            .bodies
            .insert(RigidBodyBuilder::fixed().rotation(vector![0., 0., angle]));
        w.attach(
            b,
            ColliderBuilder::cuboid(3., 0.1, 1.).translation(vector![0., -0.1, 0.]),
        );
        let id = w.colliders[h].parent().unwrap();
        w.bodies[id].set_translation(
            vector![0., 0.51 + 0.2 * amper_core::det::tan(angle), 0.],
            true,
        );
        w.sync_queries();
        let m = Character::default().move_and_slide(&mut w, h, vector![6., -2., 0.]);
        assert_eq!(m.floor, angle < 0.5, "{m:?}");
        assert_eq!(m.wall, angle > 0.5, "{m:?}");
        let start = w.bodies[id].translation().y;
        for _ in 0..12 {
            w.step(&mut vec![]);
            Character::default().move_and_slide(&mut w, h, vector![6., -2., 0.]);
        }
        let rise = w.bodies[id].translation().y - start;
        if angle > 0.5 {
            assert!(rise <= 0.001, "{rise}");
        } else {
            assert!(rise > 0.1, "{rise}");
        }
    }
}
#[test]
fn platform() {
    let (mut w, h) = level();
    let b = w
        .bodies
        .insert(RigidBodyBuilder::kinematic_velocity_based().linvel(vector![2., 0., 0.]));
    w.attach(
        b,
        ColliderBuilder::cuboid(3., 0.1, 1.).translation(vector![0., -0.1, 0.]),
    );
    w.sync_queries();
    let m = Character::default().move_and_slide(&mut w, h, vector![0., -1., 0.]);
    assert!((m.translation.x - 2. / 60.).abs() < 0.001, "{m:?}");
}
#[test]
fn deterministic_push() {
    let (mut w, h) = level();
    ground(&mut w);
    let b = w
        .bodies
        .insert(RigidBodyBuilder::dynamic().translation(vector![0.41, 0.5, 0.]));
    w.attach(b, ColliderBuilder::cuboid(0.2, 0.5, 0.2));
    w.sync_queries();
    let run = |mut w: World| {
        Character::default().move_and_slide(&mut w, h, vector![5., -1., 0.]);
        assert!(w.bodies[b].linvel().x > 0.);
        w.step(&mut vec![]);
        w.snapshot().hash()
    };
    assert_eq!(run(World::restore(&w.snapshot())), run(w));
}

#[test]
fn stairs_require_headroom() {
    let (mut w, h) = level();
    ground(&mut w);
    let id = w.bodies.insert(RigidBodyBuilder::fixed());
    for (y, height) in [(0.05, 0.05), (1.15, 0.1)] {
        w.attach(
            id,
            ColliderBuilder::cuboid(1., height, 1.).translation(vector![
                if y < 1. { 1.3 } else { 0. },
                y,
                0.
            ]),
        );
    }
    w.sync_queries();
    let m = Character::default().move_and_slide(&mut w, h, vector![24., -1., 0.]);
    assert!(
        m.wall && m.translation.x < 0.1 && m.translation.y < 0.01,
        "{m:?}"
    );
}

#[test]
fn idle_character_follows_lift_and_stops() {
    let (mut w, h) = level();
    let id = w
        .bodies
        .insert(RigidBodyBuilder::kinematic_position_based());
    w.attach(
        id,
        ColliderBuilder::cuboid(3., 0.1, 1.).translation(vector![0., -0.1, 0.]),
    );
    w.sync_queries();
    let delta = vector![0.02, 0.04, 0.];
    w.bodies[id].set_next_kinematic_translation(delta);
    let k = Character::default();
    for expected in [delta, Vector::zeros()] {
        let m = k.move_and_slide(&mut w, h, Vector::zeros());
        assert!(
            m.floor && (m.translation - expected).norm() < 0.001,
            "{m:?}"
        );
        w.step(&mut vec![]);
    }
}

include!("stairs.inc");
#[test]
fn capsule_walks_two_stairs_at_three_metres_per_second() {
    println!("stairs hash {:016x}", stairs_hash());
}
#[test]
fn rotating_platform_and_jump() {
    let (mut w, h) = level();
    let b = w
        .bodies
        .insert(RigidBodyBuilder::kinematic_position_based().translation(vector![-1., 0., 0.]));
    w.attach(
        b,
        ColliderBuilder::cuboid(3., 0.1, 3.).translation(vector![0., -0.1, 0.]),
    );
    w.sync_queries();
    w.bodies[b].set_next_kinematic_rotation(Rotation::from_scaled_axis(vector![0., 0.05, 0.]));
    let k = Character::default();
    let m = k.move_and_slide(&mut w, h, Vector::zeros());
    assert!(m.floor && m.translation.z < -0.025, "{m:?}");
    let jump = k.move_and_slide(&mut w, h, vector![0., 2., 0.]);
    assert!(!jump.floor && jump.translation.z.abs() < 0.001);
}

#[test]
fn standing_on_capsule_rim_inherits_platform_motion() {
    let mut w = World::new();
    let b = w
        .bodies
        .insert(RigidBodyBuilder::kinematic_position_based().translation(vector![0., 0.905, 0.]));
    let h = w.attach(b, ColliderBuilder::capsule_y(0.6, 0.3));
    let p = w
        .bodies
        .insert(RigidBodyBuilder::kinematic_velocity_based().linvel(vector![0., 0., 3.]));
    w.attach(
        p,
        ColliderBuilder::cuboid(1., 0.1, 1.).translation(vector![1.15, -0.1, 0.]),
    );
    w.sync_queries();
    let m = Character::default().move_and_slide(&mut w, h, Vector::zeros());
    assert!(m.floor && (m.translation.z - 0.05).abs() < 0.001, "{m:?}");
}

#[test]
fn leaving_a_platform_takes_its_speed_along_as_configured() {
    use amper_physics::character::{PlatformOnLeave::*, Ride};
    // The platform moves sideways and down, so only `AddVelocity` keeps the downward part.
    let speed = vector![0., -1., 3.];
    for (on_leave, taken) in [
        (AddVelocity, speed),
        (AddUpwardVelocity, vector![0., 0., 3.]),
        (DoNothing, Vector::zeros()),
    ] {
        for jump in [true, false] {
            let (mut w, h) = level();
            let b = w
                .bodies
                .insert(RigidBodyBuilder::kinematic_velocity_based().linvel(speed));
            w.attach(
                b,
                ColliderBuilder::cuboid(0.5, 0.1, 3.).translation(vector![0., -0.1, 0.]),
            );
            w.sync_queries();
            let k = Character::default();
            let mut ride = Ride {
                on_leave,
                ..Ride::default()
            };
            let mut left = None;
            for tick in 0..60 {
                let own = if jump && tick == 5 {
                    vector![0., 5., 0.]
                } else if jump {
                    vector![0., -0.1, 0.]
                } else {
                    vector![3., -0.1, 0.]
                };
                let mut velocity = own;
                let m = k.move_and_ride(&mut w, h, &mut velocity, &mut ride);
                w.step(&mut vec![]);
                if !m.floor {
                    left = Some(velocity - own);
                    break;
                }
                assert_eq!(velocity, own);
            }
            let left = left.expect("the character left the platform");
            assert!((left - taken).norm() < 0.001, "{on_leave:?} {jump}: {left}");
            assert!(!ride.floor);
        }
    }
}
