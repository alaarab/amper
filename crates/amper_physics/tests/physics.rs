use amper_physics::{
    World,
    rapier::prelude::*,
    scene::{self, Constraint, Joint, PhysicsComponent, Shape},
};

include!("stack.inc");
#[test]
fn determinism() {
    verify()
}
#[test]
fn rollback() {
    let mut w = stack();
    for _ in 0..40 {
        w.step(&mut vec![]);
    }
    let s = w.snapshot();
    let restored = World::restore(&s);
    assert_eq!(restored.tick(), 40);
    assert_eq!(s.hash(), restored.snapshot().hash());
    for (i, (a, b)) in trace(w, 80)
        .into_iter()
        .zip(trace(restored, 80))
        .enumerate()
    {
        assert_eq!(a, b, "step {i}");
    }
}

#[test]
fn queries() {
    let mut w = stack();
    w.sync_queries();
    let ray = Ray::new(point![0., 7., 0.], -Vector::y());
    let (id, hit) = w.raycast(&ray, 10., QueryFilter::default()).unwrap();
    assert_eq!(hit.time_of_impact, 2.5);
    let pose = Isometry::translation(0., 7., 0.);
    let ball = Ball::new(0.5);
    let (other, hit) = w
        .shape_cast(&pose, &vector![0., -4., 0.], &ball, QueryFilter::default())
        .unwrap();
    assert_eq!(other, id);
    assert!((hit.time_of_impact - 0.5).abs() < 0.001);
    assert_eq!(
        w.overlap(
            &Isometry::translation(0., 3.5, 0.),
            &ball,
            QueryFilter::default()
        )
        .len(),
        2
    );
    assert!(
        w.raycast(
            &ray,
            10.,
            QueryFilter::default().groups(InteractionGroups::none())
        )
        .is_none()
    );
}

#[test]
fn layers_and_events() {
    for sensor in [false, true] {
        for enabled in [false, true] {
            let mut w = World::default();
            let a = w.bodies.insert(RigidBodyBuilder::fixed());
            let b = w
                .bodies
                .insert(RigidBodyBuilder::kinematic_position_based());
            w.attach(
                a,
                ColliderBuilder::ball(1.)
                    .sensor(sensor)
                    .collision_groups(InteractionGroups::new(Group::GROUP_1, Group::GROUP_2)),
            );
            w.attach(
                b,
                ColliderBuilder::ball(1.).collision_groups(InteractionGroups::new(
                    Group::GROUP_2,
                    if enabled {
                        Group::GROUP_1
                    } else {
                        Group::GROUP_3
                    },
                )),
            );
            let mut events = vec![];
            w.step(&mut events);
            assert_eq!(events.len(), usize::from(enabled));
            w.bodies[b].set_next_kinematic_translation(vector![5., 0., 0.]);
            w.step(&mut events);
            w.step(&mut events);
            assert_eq!(events.len(), 2 * usize::from(enabled));
            if enabled {
                assert!(events[0].started() && !events[1].started());
                assert!(events.iter().all(|e| e.sensor() == sensor));
            }
        }
    }
}
fn motion(constraint: Constraint) -> (Vector<f32>, Vector<f32>) {
    let mut w = World::default();
    let a = w.bodies.insert(RigidBodyBuilder::fixed());
    let b = w.bodies.insert(
        RigidBodyBuilder::dynamic()
            .linvel(vector![1., 1., 0.])
            .angvel(vector![1., 1., 0.]),
    );
    w.attach(b, ColliderBuilder::ball(0.5));
    let j = Joint {
        target: "a".into(),
        local: [0.; 3],
        remote: [0.; 3],
        constraint,
    };
    w.joints.insert(a, b, j.build().unwrap(), true);
    for _ in 0..30 {
        w.step(&mut vec![]);
    }
    (*w.bodies[b].translation(), *w.bodies[b].angvel())
}
#[test]
fn fixed() {
    let (p, v) = motion(Constraint::Fixed);
    assert!(p.norm() < 0.001 && v.norm() < 0.001);
}
#[test]
fn hinge() {
    let (p, v) = motion(Constraint::Hinge([0., 1., 0.]));
    assert!(p.norm() < 0.001 && v.x.abs() < 0.001 && v.y > 0.9);
}
#[test]
fn slider() {
    let (p, v) = motion(Constraint::Slider([1., 0., 0.]));
    assert!(p.x > 0.49 && p.y.abs() < 0.001 && v.norm() < 0.001);
}
#[test]
fn ball() {
    let (p, v) = motion(Constraint::Ball);
    assert!(p.norm() < 0.001 && v.norm() > 1.);
}
#[test]
fn spring() {
    let (p, _) = motion(Constraint::Spring {
        length: 0.,
        stiffness: 100.,
        damping: 10.,
    });
    assert!(p.norm() < 0.2);
}
#[test]
fn terrain() {
    let mut w = World::new();
    let id = w.bodies.insert(RigidBodyBuilder::fixed());
    let field = Shape::Heightfield {
        rows: vec![vec![0., 1., 2.], vec![2., 0., 3.]],
        spacing: 2.,
        removed_cells: vec![[1, 0]],
    };
    w.attach(id, field.builder().unwrap());
    w.sync_queries();
    let cast = |x| {
        w.raycast(
            &Ray::new(point![x, 5., 0.5], -Vector::y()),
            10.,
            QueryFilter::default(),
        )
    };
    assert!((cast(0.5).unwrap().1.time_of_impact - 4.25).abs() < 0.001);
    assert!(cast(3.).is_none());
}
#[test]
fn document() {
    let mut doc = amper_edit::Document::new();
    let mut node = amper_edit::Entity::default();
    node.components
        .insert("RigidBody".into(), scene::RigidBody::Dynamic.fields());
    node.components.insert(
        "Collider".into(),
        scene::Collider::new(Shape::Sphere(1.)).fields(),
    );
    node.components.insert(
        "Joint".into(),
        Joint {
            target: "z".into(),
            local: [0.; 3],
            remote: [0.; 3],
            constraint: Constraint::Fixed,
        }
        .fields(),
    );
    let mut trigger = scene::Collider::new(Shape::Sphere(0.25));
    trigger.trigger = true;
    trigger.offset = [2., 0., 0.];
    node.components
        .insert("Collider:pickup".into(), trigger.fields());
    doc.insert("a".into(), node);
    let mut other = amper_edit::Entity::default();
    other
        .components
        .insert("RigidBody".into(), scene::RigidBody::Static.fields());
    doc.insert("z".into(), other);
    let mut doc: amper_edit::Document =
        serde_json::from_str(&serde_json::to_string(&doc).unwrap()).unwrap();
    let (w, _) = scene::load(&doc).unwrap();
    assert_eq!(w.joints.len(), 1);
    let hits = w.overlap(
        &Isometry::translation(2., 0., 0.),
        &Ball::new(0.1),
        QueryFilter::default(),
    );
    assert_eq!(hits.len(), 1);
    assert!(w.colliders[hits[0]].is_sensor());
    doc.get_mut("a")
        .unwrap()
        .components
        .get_mut("Collider")
        .unwrap()
        .remove("version");
    assert!(scene::load(&doc).is_err());
}

#[test]
fn rules_driver() {
    use amper_core::Rules;
    let mut direct = stack();
    let mut driven = <World as Rules>::new(&direct.snapshot(), 0);
    direct.step(&mut Vec::new());
    Rules::step(&mut driven, &[()], &mut Vec::new());
    assert_eq!(Rules::tick(&driven), 1);
    assert_eq!(direct.hash(), driven.hash());
}

#[test]
fn geometry() {
    let vertices = vec![[0.; 3], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
    for shape in [
        Shape::Capsule {
            half_height: 1.,
            radius: 0.4,
        },
        Shape::Cylinder {
            half_height: 1.,
            radius: 0.4,
        },
        Shape::ConvexHull(vertices.clone()),
        Shape::Trimesh {
            vertices: vertices.clone(),
            indices: vec![[0, 1, 2]],
        },
    ] {
        let mut w = World::new();
        let b = w.bodies.insert(RigidBodyBuilder::fixed());
        w.attach(b, shape.builder().unwrap());
        w.sync_queries();
        let ray = Ray::new(point![0.1, 0.1, 2.], -Vector::z());
        assert!(w.raycast(&ray, 4., QueryFilter::default()).is_some());
    }
    assert!(
        Shape::Trimesh {
            vertices,
            indices: vec![[0, 0, 1]]
        }
        .builder()
        .is_err()
    );
    assert!(Shape::Sphere(f32::NAN).builder().is_err());
}

#[test]
fn tied_queries_and_removal() {
    let mut w = World::default();
    let a = w.bodies.insert(RigidBodyBuilder::fixed());
    let b = w
        .bodies
        .insert(RigidBodyBuilder::kinematic_position_based());
    let first = w.attach(a, ColliderBuilder::ball(1.));
    let second = w.attach(b, ColliderBuilder::ball(1.).sensor(true));
    let ray = Ray::new(point![0., 3., 0.], -Vector::y());
    let pick = |w: &World| w.raycast(&ray, 4., QueryFilter::default()).map(|x| x.0);
    let sweep = |w: &World| {
        w.shape_cast(
            &Isometry::translation(0., 3., 0.),
            &vector![0., -4., 0.],
            &Ball::new(0.5),
            QueryFilter::default(),
        )
        .map(|x| x.0)
    };
    w.step(&mut Vec::new());
    let mut restored = World::restore(&w.snapshot());
    assert!(pick(&w).is_some() && sweep(&w).is_some());
    assert_eq!(pick(&w), pick(&restored));
    assert_eq!(sweep(&w), sweep(&restored));
    for world in [&mut w, &mut restored] {
        world.remove_collider(second).unwrap();
        assert_eq!(pick(world), Some(first));
        let mut events = Vec::new();
        world.step(&mut events);
        assert!(events.iter().any(|e| e.stopped() && e.sensor()));
        world.remove_body(a).unwrap();
        assert!(pick(world).is_none() && world.colliders.is_empty());
    }
    assert_eq!(w.snapshot().hash(), restored.snapshot().hash());
}

#[test]
fn inspector_variants_round_trip() {
    for shape in [
        Shape::Box([0.3, 0.4, 0.5]),
        Shape::Sphere(0.4),
        Shape::Capsule {
            radius: 0.3,
            half_height: 0.6,
        },
        Shape::Cylinder {
            radius: 0.25,
            half_height: 0.5,
        },
    ] {
        let c = scene::Collider::new(shape);
        let fields = c.inspector();
        let reloaded = scene::Collider::read(&fields).unwrap();
        assert_eq!(c.fields(), reloaded.fields());
    }
    for constraint in [
        Constraint::Fixed,
        Constraint::Hinge([1., 0., 0.]),
        Constraint::Slider([0., 0., 1.]),
        Constraint::Spring {
            length: 0.75,
            stiffness: 10.,
            damping: 2.,
        },
        Constraint::Ball,
    ] {
        let j = Joint {
            local: [0.; 3],
            remote: [1.; 3],
            target: "other".into(),
            constraint,
        };
        let fields = j.inspector();
        assert_eq!(j.fields(), Joint::read(&fields).unwrap().fields());
    }
}

#[test]
fn mesh_requires_static_body_after_inspector_change() {
    let mut e = amper_edit::Entity::default();
    e.components
        .insert("RigidBody".into(), scene::RigidBody::Dynamic.fields());
    e.components.insert(
        "Collider".into(),
        scene::Collider::new(Shape::Trimesh {
            vertices: vec![[0.; 3], [1., 0., 0.], [0., 1., 0.]],
            indices: vec![[0, 1, 2]],
        })
        .fields(),
    );
    let doc = amper_edit::Document::from([("floor".to_string(), e)]);
    let error = scene::load(&doc).err().unwrap();
    assert!(error.contains("floor Collider") && error.contains("Static"));
}
