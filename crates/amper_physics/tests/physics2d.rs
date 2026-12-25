use amper_2d::{Transform2D, Vec2};
use amper_physics::dim2::{
    Body2D::*, CharacterBody2D as Controller, Shape2D, World, canvas_transform, rapier::prelude::*,
    rigid_pose,
};

fn floor(w: &mut World, x: f32, y: f32) -> ColliderHandle {
    w.spawn(
        StaticBody2D,
        Isometry::translation(x, y + 0.1),
        ColliderBuilder::cuboid(2., 0.1),
    )
    .1
}
fn stack() -> World {
    let mut w = World::new();
    floor(&mut w, 0., 0.);
    for i in 0..4 {
        w.spawn(
            RigidBody2D,
            Isometry::translation(0., -1. - i as f32),
            ColliderBuilder::cuboid(0.5, 0.5),
        );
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
#[test]
fn determinism_and_rollback() {
    let mut w = stack();
    for _ in 0..60 {
        w.step(&mut vec![])
    }
    let copy = World::restore(&w.snapshot());
    assert_eq!(trace(w, 120), trace(copy, 120));
    assert_eq!(trace(stack(), 1000), trace(stack(), 1000));
}
#[test]
fn joints() {
    for joint in [
        GenericJoint::from(
            FixedJointBuilder::new()
                .local_anchor1(point![0., 1.])
                .build(),
        ),
        RevoluteJointBuilder::new()
            .local_anchor1(point![0., 1.])
            .build()
            .into(),
        PrismaticJointBuilder::new(Vector::x_axis())
            .local_anchor1(point![0., 1.])
            .build()
            .into(),
    ] {
        let mut w = World::new();
        let a = w.bodies.insert(RigidBodyBuilder::fixed());
        let (b, _) = w.spawn(
            RigidBody2D,
            Isometry::translation(0., 1.),
            ColliderBuilder::ball(0.25),
        );
        w.joints.insert(a, b, joint, true);
        for _ in 0..60 {
            w.step(&mut vec![])
        }
        assert!((w.bodies[b].translation().y - 1.).abs() < 0.01);
        let copy = World::restore(&w.snapshot());
        assert_eq!(trace(w, 10), trace(copy, 10));
    }
}
#[test]
fn triggers_and_layers() {
    let mut w = World::new();
    let group = InteractionGroups::new(Group::GROUP_1, Group::GROUP_1);
    let (a, _) = w.spawn(
        Area2D,
        Isometry::identity(),
        ColliderBuilder::ball(1.).collision_groups(group),
    );
    let (b, _) = w.spawn(
        CharacterBody2D,
        Isometry::identity(),
        ColliderBuilder::ball(0.2).collision_groups(group),
    );
    w.spawn(
        StaticBody2D,
        Isometry::identity(),
        ColliderBuilder::ball(0.2)
            .collision_groups(InteractionGroups::new(Group::GROUP_2, Group::GROUP_2)),
    );
    let mut events = vec![];
    w.step(&mut events);
    assert_eq!(events.len(), 1);
    assert!(events[0].started() && events[0].sensor());
    w.bodies[b].set_next_kinematic_translation(vector![3., 0.]);
    for _ in 0..2 {
        w.step(&mut events)
    }
    assert_eq!(events.len(), 2);
    assert!(events[1].stopped());
    w.remove_body(a).unwrap();
}
#[test]
fn casts_and_removal() {
    let mut w = World::new();
    let h = floor(&mut w, 0., 1.);
    w.sync_queries();
    let ray = Ray::new(Point::origin(), Vector::y());
    let filter = QueryFilter::default();
    assert_eq!(w.raycast(&ray, 2., filter).unwrap().0, h);
    let ball = Ball::new(0.25);
    let (_, hit) = w
        .shape_cast(&Isometry::identity(), &vector![0., 2.], &ball, filter)
        .unwrap();
    assert!((hit.time_of_impact - 0.375).abs() < 0.001);
    assert_eq!(
        w.overlap(&Isometry::translation(0., 1.), &ball, filter),
        vec![h]
    );
    w.remove_collider(h).unwrap();
    assert!(w.raycast(&ray, 2., filter).is_none());
}
fn player(w: &mut World, x: f32, y: f32) -> (RigidBodyHandle, Controller) {
    let (b, c) = w.spawn(
        CharacterBody2D,
        Isometry::translation(x, y),
        ColliderBuilder::ball(0.2),
    );
    w.sync_queries();
    (b, Controller::new(c))
}
fn advance(w: &mut World, c: &mut Controller, v: Vector<f32>, n: usize) {
    for _ in 0..n {
        c.velocity = v;
        c.move_and_slide(w, |_| {}).unwrap();
        w.step(&mut vec![]);
    }
}
#[test]
fn platformer() {
    let mut w = World::new();
    let p = floor(&mut w, 0., 0.);
    w.set_one_way(p, true);
    let (b, mut c) = player(&mut w, 0., 1.);
    advance(&mut w, &mut c, vector![0., -6.], 20);
    assert!(w.bodies[b].translation().y < -0.9);
    advance(&mut w, &mut c, vector![0., 6.], 20);
    assert!(c.floor_normal.is_some());
    assert!((w.bodies[b].translation().y + 0.2).abs() < 0.005);
    c.drop_through = true;
    advance(&mut w, &mut c, vector![0., 6.], 10);
    assert!(w.bodies[b].translation().y > 0.7);
}
#[test]
fn snap_and_jump() {
    let mut w = World::new();
    floor(&mut w, -2., 0.);
    floor(&mut w, 2., 0.08);
    let (b, mut c) = player(&mut w, -0.2, -0.201);
    advance(&mut w, &mut c, vector![0., 1.], 1);
    advance(&mut w, &mut c, vector![18., 0.], 2);
    assert!(c.floor_normal.is_some());
    assert!((w.bodies[b].translation().y + 0.121).abs() < 0.005);
    advance(&mut w, &mut c, vector![0., -2.], 1);
    assert!(c.floor_normal.is_none());
}
#[test]
fn slope() {
    let mut w = World::new();
    w.spawn(
        StaticBody2D,
        Isometry::new(vector![0., 0.], -0.35),
        ColliderBuilder::cuboid(2., 0.1),
    );
    let (b, mut c) = player(&mut w, 0., -0.4);
    advance(&mut w, &mut c, vector![2., 1.], 30);
    assert!(c.floor_normal.is_some());
    assert!(w.bodies[b].translation().y < -0.5);
}
#[test]
fn geometry() {
    let t = Transform2D {
        position: Vec2::new(80., 100.),
        rotation: 0.3,
        ..Default::default()
    };
    let mut w = World::new();
    let (b, _) = w.spawn(
        StaticBody2D,
        rigid_pose(t, 40.).unwrap(),
        ColliderBuilder::ball(1.),
    );
    assert_eq!(canvas_transform(&w.bodies[b], 40.).position, t.position);
    for s in [
        Shape2D::Circle(1.),
        Shape2D::Rectangle(Vec2::new(1., 0.7)),
        Shape2D::Capsule {
            radius: 0.55,
            half_segment: 0.7,
        },
        Shape2D::ConvexPolygon(vec![Vec2::NEG_Y, Vec2::X, Vec2::Y, Vec2::NEG_X]),
        Shape2D::Segment([Vec2::NEG_X, Vec2::X]),
        Shape2D::ConcavePolygon(vec![[Vec2::NEG_X, Vec2::Y], [Vec2::Y, Vec2::X]]),
    ] {
        let g = s.gizmo(t, 40.).unwrap();
        assert!(!g.lines.is_empty());
        assert_eq!(g.pick(g.handles[0], 4.), Some(0));
        assert!(s.drag(t, 40., 0, g.handles[0] + Vec2::X).is_some());
    }
    assert!(Shape2D::Circle(-1.).builder().is_err());
}

#[test]
fn editor_drag_and_undo() {
    use amper_edit::{Entity, History, JsonScene};
    use amper_physics::{
        dim2::gizmo::{CollisionShape2D, ShapeSelection},
        scene::PhysicsComponent,
    };
    let mut scene = JsonScene::new(Default::default(), Default::default());
    let mut entity = Entity::default();
    let collider = CollisionShape2D::new(Shape2D::Circle(1.));
    entity
        .components
        .insert(CollisionShape2D::NAME.into(), collider.fields());
    scene.entities.insert("circle".into(), entity);
    let selection = ShapeSelection {
        entity: "circle",
        component: CollisionShape2D::NAME,
        transform: Transform2D::IDENTITY,
        pixels_per_metre: 32.,
    };
    let mut history = History::default();
    for x in [48., 64.] {
        selection
            .drag(&mut scene, &mut history, 0, Vec2::X * x)
            .unwrap();
    }
    history.end_drag();
    assert_eq!(selection.gizmo(&scene).unwrap().handles[0].x, 64.);
    history.undo(&mut scene).unwrap();
    assert_eq!(selection.gizmo(&scene).unwrap().handles[0].x, 32.);
}

#[test]
fn one_way_rigid_body_replay() {
    let mut world = World::new();
    let p = floor(&mut world, 0., 0.);
    world.set_one_way(p, true);
    let (b, _) = world.spawn(
        RigidBody2D,
        Isometry::translation(0., 1.),
        ColliderBuilder::ball(0.15),
    );
    world.bodies[b].set_linvel(vector![0., -7.], true);
    for _ in 0..35 {
        world.step(&mut vec![])
    }
    assert!(world.bodies[b].translation().y < -1.);
    let mut restored = World::restore(&world.snapshot());
    for _ in 0..100 {
        world.step(&mut vec![]);
        restored.step(&mut vec![]);
        assert_eq!(world.snapshot().hash(), restored.snapshot().hash());
    }
    assert!((world.bodies[b].translation().y + 0.15).abs() < 0.01);
}

#[test]
fn rules_and_tied_queries() {
    use amper_core::Rules;
    let mut world = World::new();
    let a = floor(&mut world, 0., 1.);
    let b = floor(&mut world, 0., 1.);
    world.sync_queries();
    let initial = world.snapshot();
    let mut other = <World as Rules>::new(&initial, 0);
    let query = |w: &World| {
        w.raycast(
            &Ray::new(Point::origin(), Vector::y()),
            2.,
            QueryFilter::default(),
        )
        .unwrap()
        .0
    };
    assert_eq!(query(&world), query(&other));
    assert_eq!(
        world.overlap(
            &Isometry::translation(0., 1.),
            &Ball::new(0.1),
            QueryFilter::default()
        ),
        vec![a, b]
    );
    Rules::step(&mut other, &[], &mut vec![]);
    world.step(&mut vec![]);
    assert_eq!(world.hash(), other.hash());
    assert_eq!(other.tick(), 1);
}

#[test]
fn recover_at_wall_and_floor() {
    let mut w = World::new();
    floor(&mut w, 0., 0.);
    w.spawn(
        StaticBody2D,
        Isometry::translation(0.3, -1.),
        ColliderBuilder::cuboid(0.1, 1.),
    );
    let (b, mut c) = player(&mut w, 0.01, -0.19);
    advance(&mut w, &mut c, Vector::zeros(), 1);
    assert!(w.bodies[b].translation().y <= -0.2);
    assert!(w.bodies[b].translation().x <= 0.);
    advance(&mut w, &mut c, vector![1., 1.], 4);
    assert!(c.on_wall && c.floor_normal.is_some());
}
#[test]
fn one_way_segment_and_character_rollback() {
    let mut w = World::new();
    let (_, h) = w.spawn(
        StaticBody2D,
        Isometry::identity(),
        ColliderBuilder::segment(point![-2., -0.5], point![2., 0.5]),
    );
    w.set_one_way(h, true);
    let (_, mut c) = player(&mut w, 1., -0.4);
    advance(&mut w, &mut c, vector![0., 2.], 20);
    assert_eq!(c.platform, Some(h));
    let mut copy = World::restore(&w.snapshot());
    let mut replay = c;
    for (v, drop) in [(-2., false), (2., false), (2., true)] {
        c.drop_through = drop;
        replay.drop_through = drop;
        advance(&mut w, &mut c, vector![0., v], 10);
        advance(&mut copy, &mut replay, vector![0., v], 10);
        assert_eq!(c.floor_normal, replay.floor_normal);
        assert_eq!(w.snapshot().hash(), copy.snapshot().hash());
    }
    assert!(c.floor_normal.is_none());
}

#[test]
fn filtered_queries() {
    let mut w = World::new();
    let groups = InteractionGroups::new(Group::GROUP_1, Group::GROUP_1);
    let other = InteractionGroups::new(Group::GROUP_2, Group::GROUP_2);
    for (kind, layer) in [(Area2D, groups), (StaticBody2D, other)] {
        w.spawn(
            kind,
            Isometry::translation(0., 0.5),
            ColliderBuilder::ball(0.1).collision_groups(layer),
        );
    }
    let a = floor(&mut w, 0., 1.);
    let b = floor(&mut w, 0., 1.);
    w.sync_queries();
    let filter = QueryFilter::default()
        .groups(groups)
        .exclude_sensors()
        .exclude_collider(a);
    assert_eq!(
        w.raycast(&Ray::new(Point::origin(), Vector::y()), 2., filter)
            .unwrap()
            .0,
        b
    );
    let ball = Ball::new(0.2);
    assert_eq!(
        w.shape_cast(&Isometry::identity(), &vector![0., 2.], &ball, filter)
            .unwrap()
            .0,
        b
    );
    assert_eq!(
        w.overlap(&Isometry::translation(0., 0.8), &Ball::new(0.5), filter),
        vec![b]
    );
    assert!(
        w.overlap(
            &Isometry::translation(0., 0.8),
            &Ball::new(0.5),
            filter.exclude_rigid_body(w.colliders[b].parent().unwrap())
        )
        .is_empty()
    );
}

#[test]
fn validated_rotated_edges() {
    for s in [
        Shape2D::Rectangle(Vec2::ZERO),
        Shape2D::Circle(f32::NAN),
        Shape2D::Capsule {
            radius: 0.1,
            half_segment: -0.1,
        },
        Shape2D::Segment([Vec2::ZERO; 2]),
        Shape2D::ConvexPolygon(vec![Vec2::ZERO, Vec2::X, Vec2::X * 2.]),
        Shape2D::ConcavePolygon(vec![]),
    ] {
        assert!(s.builder().is_err());
    }
    let t = Transform2D {
        rotation: std::f32::consts::FRAC_PI_2,
        position: Vec2::splat(100.),
        ..Default::default()
    };
    let s = Shape2D::ConcavePolygon(vec![[Vec2::NEG_X, Vec2::ZERO], [Vec2::ZERO, Vec2::Y]]);
    let g = s.gizmo(t, 10.).unwrap();
    assert!(g.handles[0].distance(Vec2::new(100., 90.)) < 0.001);
    let edited = s
        .drag(t, 10., 1, Vec2::new(110., 110.))
        .unwrap()
        .gizmo(t, 10.)
        .unwrap();
    assert_eq!(edited.lines[0][1], edited.lines[1][0]);
}

#[test]
fn low_ceiling_does_not_snap_jump() {
    let mut w = World::new();
    floor(&mut w, 0., 0.);
    floor(&mut w, 0., -0.65);
    let (b, mut c) = player(&mut w, 0., -0.201);
    advance(&mut w, &mut c, vector![0., 1.], 1);
    assert!(c.floor_normal.is_some());
    advance(&mut w, &mut c, vector![0., -6.], 1);
    assert!(c.on_ceiling && c.floor_normal.is_none());
    assert!(w.bodies[b].translation().y < -0.24);
}
#[test]
fn incomplete_jump_falls_through() {
    let mut w = World::new();
    let h = floor(&mut w, 0., 0.);
    w.set_one_way(h, true);
    let (b, mut c) = player(&mut w, 0., 0.55);
    advance(&mut w, &mut c, vector![0., -6.], 7);
    advance(&mut w, &mut c, vector![0., 6.], 7);
    assert!(w.bodies[b].translation().y > 0.5);
    assert!(c.platform.is_none());
}
#[test]
fn rising_platform_lifts_stationary_character() {
    let mut w = World::new();
    let (p, h) = w.spawn(
        CharacterBody2D,
        Isometry::translation(0., 0.2),
        ColliderBuilder::cuboid(2., 0.1),
    );
    w.set_one_way(h, true);
    let (b, mut c) = player(&mut w, 0., -0.2);
    w.bodies[p].set_next_kinematic_translation(vector![0., 0.]);
    advance(&mut w, &mut c, Vector::zeros(), 1);
    assert!(w.bodies[b].translation().y < -0.299);
    assert_eq!(c.platform, Some(h));
}

#[test]
fn solid_elevator_picks_up_and_carries_both_directions() {
    let mut w = World::new();
    let (p, h) = w.spawn(
        CharacterBody2D,
        Isometry::translation(0., 1.),
        ColliderBuilder::cuboid(2., 0.1),
    );
    let (b, mut c) = player(&mut w, 0., -0.2);
    for y in [-1., -1.2, -1.4, -1., 0.] {
        w.bodies[p].set_next_kinematic_translation(vector![0., y]);
        advance(&mut w, &mut c, Vector::zeros(), 1);
        assert!((w.bodies[b].translation().y - (y - 0.301)).abs() < 0.002);
        assert_eq!(c.platform, Some(h));
    }
}
#[test]
fn overlapping_upper_edge_does_not_hide_lower_landing() {
    let mut w = World::new();
    let edges = Shape2D::ConcavePolygon(vec![
        [Vec2::NEG_X, Vec2::X],
        [Vec2::new(-1., 1.), Vec2::ONE],
    ]);
    let (_, h) = w.spawn(StaticBody2D, Isometry::identity(), edges.builder().unwrap());
    w.set_one_way(h, true);
    let (b, mut c) = player(&mut w, 0., -0.1);
    advance(&mut w, &mut c, vector![0., 90.], 1);
    assert_eq!(c.platform, Some(h));
    assert!((w.bodies[b].translation().y - 0.799).abs() < 0.002);
}

#[test]
fn rotating_platform_carries_rider_at_radius() {
    let mut w = World::new();
    let (p, h) = w.spawn(
        CharacterBody2D,
        Isometry::translation(0., 0.1),
        ColliderBuilder::cuboid(3., 0.1),
    );
    let (b, mut c) = player(&mut w, 2., -0.201);
    advance(&mut w, &mut c, vector![0., 1.], 1);
    assert_eq!(c.platform, Some(h));
    w.bodies[p].set_next_kinematic_rotation(Rotation::new(-0.05));
    advance(&mut w, &mut c, vector![0., 1.], 1);
    assert!((w.bodies[b].translation().y + 0.301).abs() < 0.01);
}
#[test]
fn rotating_platform_carries_and_releases_rider() {
    use amper_physics::dim2::PlatformOnLeave::*;
    for (mode, expected) in [
        (AddVelocity, vector![1.301, -3.]),
        (AddUpwardVelocity, vector![1.301, -4.]),
        (DoNothing, Vector::new(0., -4.)),
    ] {
        let mut w = World::new();
        let (p, h) = w.spawn(
            CharacterBody2D,
            Isometry::identity(),
            ColliderBuilder::cuboid(3., 0.1),
        );
        let (b, mut c) = player(&mut w, 1., -0.301);
        c.platform_on_leave = mode;
        advance(&mut w, &mut c, Vector::y(), 1);
        w.bodies[p].set_next_kinematic_position(Isometry::new(vector![1. / 60., 0.], 1. / 60.));
        advance(&mut w, &mut c, Vector::zeros(), 1);
        assert_eq!(c.platform, Some(h));
        assert!((c.platform_velocity - vector![1.0833, 1.0015]).norm() < 0.002);
        assert!((w.bodies[b].translation() - vector![1.0215, -0.2843]).norm() < 0.002);
        w.bodies[p].set_next_kinematic_position(Isometry::new(vector![2. / 60., 0.], 2. / 60.));
        advance(&mut w, &mut c, vector![0., -4.], 1);
        assert!(c.platform.is_none());
        assert!((c.velocity - expected).norm() < 0.025, "{:?}", c.velocity);
        assert_eq!(c.platform_velocity, Vector::zeros());
    }
}

#[test]
fn angular_velocity_lifts_one_way_rider() {
    let mut w = World::new();
    let p = w
        .bodies
        .insert(RigidBodyBuilder::kinematic_velocity_based().angvel(-0.6));
    let h = w.attach(p, ColliderBuilder::cuboid(3., 0.1));
    w.set_one_way(h, true);
    let (b, mut c) = player(&mut w, 1., -0.301);
    for _ in 0..30 {
        advance(&mut w, &mut c, Vector::y(), 1);
        assert_eq!(
            c.platform,
            Some(h),
            "tick {:?} pos {:?} rot {:?}",
            w.tick(),
            w.bodies[b].translation(),
            w.bodies[p].rotation()
        );
    }
    assert!(w.bodies[b].translation().y < -0.55);
    assert!(c.platform_velocity.y < -0.45);
}

#[test]
fn idle_slope_does_not_accumulate_snap_drift() {
    let mut w = World::new();
    let t = Isometry::new(Vector::zeros(), -0.35);
    w.spawn(StaticBody2D, t, ColliderBuilder::cuboid(3., 0.1));
    let start = t * Point::new(1., -0.301);
    let (b, mut c) = player(&mut w, start.x, start.y);
    advance(&mut w, &mut c, Vector::y(), 600);
    assert!(c.floor_normal.is_some());
    assert!((w.bodies[b].translation() - start.coords).norm() < 0.001);
}

#[test]
fn characters_move_at_other_tick_rates_and_up_directions() {
    use amper_physics::dim2::MoveOptions;
    // The same room, turned so that `up` points away from its floor.
    for up in [vector![0., -1.], vector![-1., 0.], vector![0.6, 0.8]] {
        let down = -up;
        let place = |x: f32, y: f32| vector![down.y, -down.x] * x + down * y;
        let turn = Rotation::rotation_between(&Vector::y(), &down).angle();
        for tick_rate in [60., 120.] {
            let mut w = World::new();
            w.gravity = down * 9.81;
            for (x, y, half) in [(0., 1.1, [5., 0.1]), (3., 0., [0.1, 3.])] {
                w.spawn(
                    StaticBody2D,
                    Isometry::new(place(x, y), turn),
                    ColliderBuilder::cuboid(half[0], half[1]),
                );
            }
            let start = place(0., 0.);
            let (b, mut c) = player(&mut w, start.x, start.y);
            let options = MoveOptions { tick_rate, up };
            // Two seconds take the character onto the floor and against the wall.
            for _ in 0..2 * tick_rate as usize {
                let fall = c.velocity.dot(&down) + 9.81 / tick_rate;
                c.velocity = place(2., fall);
                c.move_and_slide_with(&mut w, &options, |_| {}).unwrap();
                w.step_at(tick_rate, &mut vec![]);
            }
            let at = *w.bodies[b].translation();
            assert!(
                (at - place(2.7, 0.8)).norm() < 0.01,
                "{up} {tick_rate}: {at}"
            );
            assert!(c.on_wall && c.floor_normal.unwrap().dot(&up) > 0.99);
        }
    }
    let mut w = World::new();
    let (_, mut c) = player(&mut w, 0., 0.);
    for (tick_rate, up) in [(0., vector![0., -1.]), (60., Vector::zeros())] {
        let options = MoveOptions { tick_rate, up };
        assert!(c.move_and_slide_with(&mut w, &options, |_| {}).is_none());
    }
}
