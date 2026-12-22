use amper_anim::{
    Pose, RootMotion, Skeleton, SpringPreset,
    modifiers::{Modifiers, Solver},
};
#[cfg(feature = "physics")]
use amper_anim::{modifiers::FootProbe, ragdoll::Ragdoll};
use amper_assets::{Bone, Skin, Trs};
#[cfg(feature = "physics")]
use amper_physics::{World, rapier::prelude::*};
use glam::{Affine3A, Mat4, Quat, Vec3};

fn chain() -> Skeleton {
    let bones = (0..4u32)
        .map(|i| Bone {
            name: format!("joint{i}"),
            parent: i.checked_sub(1),
            rest: Trs {
                translation: if i == 0 { Vec3::ZERO } else { Vec3::NEG_Y },
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
            },
        })
        .collect();
    Skeleton::from_skin(&Skin {
        bones,
        joints: vec![],
        sockets: vec![],
    })
    .unwrap()
}

#[test]
fn reach_under_rotated_parent() {
    let s = chain();
    for method in [Solver::TwoBone(Vec3::Z), Solver::Fabrik, Solver::Ccd] {
        let mut p = Pose::rest(&s);
        p.rotations[0] = Quat::from_rotation_y(0.7);
        let mut w = Modifiers::default();
        let mut pass = w.begin(&s, &mut p, Mat4::IDENTITY);
        let goal = Vec3::new(1., -2., 0.);
        assert!(pass.solve(&[1, 3], goal, method, 20, 1.).is_none());
        assert!(pass.solve(&[1, 2, 3], goal, method, 20, 0.).unwrap() > 1.);
        assert!(pass.solve(&[1, 2, 3], goal, method, 20, 1.).unwrap() < 0.001);
        assert!(pass.solve(&[1, 2, 3], goal * 10., method, 20, 1.).unwrap() > 10.);
        assert!(p.rotations.iter().all(|q| q.is_normalized()));
        assert_eq!(p.translations, Pose::rest(&s).translations);
    }
}
#[test]
fn aim_and_spring_share_pose() {
    let s = chain();
    let mut p = Pose::rest(&s);
    Modifiers::default()
        .begin(&s, &mut p, Mat4::IDENTITY)
        .look_at(0, Vec3::Z, Vec3::X, 0.6, 0.5);
    assert!((p.rotations[0].to_scaled_axis().length() - 0.3).abs() < 0.001);
    let preset:SpringPreset=serde_json::from_str(r#"{"chains":[{"joints":["joint1"],"stiffness":2,"damping":1,"gravity":[1,0,0],"bend":10}]}"#).unwrap();
    preset.bind(&s).unwrap()[0].apply(&mut p, Vec3::ZERO, 1.);
    assert!((0.1..0.18).contains(&p.rotations[1].to_scaled_axis().length()));
}
#[cfg(feature = "physics")]
#[test]
fn ground_hit_and_miss() {
    let s = chain();
    let mut p = Pose::rest(&s);
    let mut world = World::new();
    let mut w = Modifiers::default();
    let mut pass = w.begin(&s, &mut p, Mat4::from_translation(Vec3::Y * 2.9));
    let probe = FootProbe {
        range: 0.5,
        sole: 0.05,
        pole: Vec3::Z,
        weight: 1.,
    };
    assert!(
        pass.plant(&world, QueryFilter::default(), [1, 2, 3], probe)
            .is_none()
    );
    world
        .colliders
        .insert(ColliderBuilder::cuboid(2., 0.1, 2.).rotation([0., 0., 0.2].into()));
    world.sync_queries();
    assert!(
        pass.plant(&world, QueryFilter::default(), [1, 2, 3], probe)
            .unwrap()
            < 0.001
    );
    let mut g = [Mat4::IDENTITY; 4];
    s.globals(&p, Mat4::IDENTITY, &mut g);
    assert!((g[3].transform_vector3(Vec3::Y).x + 0.2).abs() < 0.01);
}
#[cfg(feature = "physics")]
#[test]
fn physical_chain_falls_and_blends() {
    let s = chain();
    let mut world = World::new();
    let mut p = Pose::rest(&s);
    let doll = Ragdoll::spawn(&mut world, &s, &p, Mat4::IDENTITY, 0.1).unwrap();
    assert_eq!(world.joints.len(), 3);
    for _ in 0..30 {
        world.step(&mut vec![])
    }
    let mut full = p.clone();
    assert!(doll.blend(&world, &mut full, Mat4::IDENTITY, 1.));
    assert!(full.translations[0].y < -0.1);
    assert!(doll.blend(&world, &mut p, Mat4::IDENTITY, 0.5));
    assert_eq!(p.translations[0], full.translations[0] * 0.5);
    let recovery = Mat4::from_translation(full.translations[0]);
    let mut recovered = Pose::rest(&s);
    assert!(doll.blend(&world, &mut recovered, recovery, 0.));
    assert_eq!(
        recovered.translations,
        s.skin()
            .bones
            .iter()
            .map(|b| b.rest.translation)
            .collect::<Vec<_>>()
    );
    assert!(!doll.blend(&world, &mut recovered, Mat4::ZERO, 1.));
    doll.remove(&mut world);
    assert_eq!(world.bodies.len(), 0);
    assert_eq!(world.joints.len(), 0);
}
#[test]
fn displacement_uses_pre_turn_heading() {
    let mut root = Affine3A::IDENTITY;
    for _ in 0..2 {
        RootMotion {
            translation: Vec3::Z,
            yaw: std::f32::consts::FRAC_PI_2,
        }
        .apply(&mut root)
    }
    assert!(Vec3::from(root.translation).abs_diff_eq(Vec3::X + Vec3::Z, 1e-5));
}

#[test]
fn iterative_solvers_bend_a_straight_chain() {
    let s = chain();
    for solver in [Solver::Ccd, Solver::Fabrik] {
        let mut p = Pose::rest(&s);
        let error = Modifiers::default()
            .begin(&s, &mut p, Mat4::IDENTITY)
            .solve(&[0, 1, 2, 3], Vec3::NEG_Y * 2., solver, 64, 1.)
            .unwrap();
        assert!(error < 0.002, "{error}");
    }
}

#[test]
fn fabrik_bends_an_interior_joint() {
    let s = chain();
    for distance in [0.5, 1., 1.6] {
        let mut p = Pose::rest(&s);
        let error = Modifiers::default()
            .begin(&s, &mut p, Mat4::IDENTITY)
            .solve(&[0, 1, 2], Vec3::NEG_Y * distance, Solver::Fabrik, 64, 1.)
            .unwrap();
        assert!(error < 0.002, "{distance} {error}");
    }
}

#[test]
fn folded_tip_can_leave_the_base() {
    let s = chain();
    for solver in [Solver::Fabrik, Solver::Ccd] {
        let mut p = Pose::rest(&s);
        p.rotations[1] = Quat::from_rotation_z(std::f32::consts::PI);
        let error = Modifiers::default()
            .begin(&s, &mut p, Mat4::IDENTITY)
            .solve(&[0, 1, 2], Vec3::NEG_Y * 0.5, solver, 64, 1.)
            .unwrap();
        assert!(error < 0.002, "{error}");
    }
}

#[test]
fn fabrik_can_recover_when_backward_pass_would_fold() {
    let s = chain();
    let mut p = Pose::rest(&s);
    p.rotations[1] = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
    let error = Modifiers::default()
        .begin(&s, &mut p, Mat4::IDENTITY)
        .solve(&[0, 1, 2], Vec3::NEG_Y * 0.5, Solver::Fabrik, 64, 1.)
        .unwrap();
    assert!(error < 0.001, "{error}");
}
