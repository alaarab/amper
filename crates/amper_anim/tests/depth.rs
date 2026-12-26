#![allow(clippy::disallowed_methods)]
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
/// Two straight legs under a pelvis, with the toes and so the front towards `front` on Z.
#[cfg(feature = "physics")]
fn legs(front: f32) -> Skeleton {
    let mut bones = vec![("pelvis".to_owned(), None, Vec3::ZERO)];
    for (side, x) in [("l", 0.1), ("r", -0.1)] {
        let hip = bones.len() as u32;
        for (name, parent, offset) in [
            ("thigh", 0, Vec3::new(x * front, 0., 0.)),
            ("calf", hip, Vec3::new(0., -0.45, 0.)),
            ("foot", hip + 1, Vec3::new(0., -0.45, 0.)),
            ("toes", hip + 2, Vec3::new(0., -0.05, 0.15 * front)),
        ] {
            bones.push((format!("{name}_{side}"), Some(parent), offset));
        }
    }
    rig(bones)
}
#[cfg(feature = "physics")]
fn rig(bones: Vec<(String, Option<u32>, Vec3)>) -> Skeleton {
    let bones = bones
        .into_iter()
        .map(|(name, parent, translation)| Bone {
            name,
            parent,
            rest: Trs {
                translation,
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
/// A ragdoll without weight, so that only its joints and contacts move it.
#[cfg(feature = "physics")]
fn weightless(skeleton: &Skeleton, pose: &Pose, radius: f32) -> (World, Ragdoll) {
    let mut world = World::new();
    world.gravity = vector![0., 0., 0.];
    let doll = Ragdoll::spawn(&mut world, skeleton, pose, Mat4::IDENTITY, radius).unwrap();
    (world, doll)
}
/// The turn of a bone about the X axis of its rest frame, in radians.
#[cfg(feature = "physics")]
fn pitch(world: &World, doll: &Ragdoll, skeleton: &Skeleton, bone: usize) -> f32 {
    let mut pose = Pose::rest(skeleton);
    assert!(doll.blend(world, &mut pose, Mat4::IDENTITY, 1.));
    let q = pose.rotations[bone];
    2. * (q.x * q.w.signum()).clamp(-1., 1.).asin()
}
#[cfg(feature = "physics")]
#[test]
fn a_bone_cannot_cancel_a_scaled_ragdoll_root() {
    let mut skin = chain().skin().clone();
    skin.bones[0].rest.scale.x = 0.5;
    let s = Skeleton::from_skin(&skin).unwrap();
    let root = Mat4::from_scale(Vec3::new(2., 1., 1.));
    let mut world = World::new();
    assert!(Ragdoll::spawn(&mut world, &s, &Pose::rest(&s), root, 0.1).is_err());
    assert!(world.bodies.is_empty());
}
#[cfg(feature = "physics")]
#[test]
fn hands_that_start_just_touching_still_collide() {
    let s = rig(vec![
        ("hand_l".into(), None, Vec3::ZERO),
        ("hand_r".into(), None, Vec3::X * 0.25),
    ]);
    let (mut world, doll) = weightless(&s, &Pose::rest(&s), 0.125);
    let hands = doll.bodies();
    world.bodies[hands[0]].set_linvel(vector![1., 0., 0.], true);
    world.bodies[hands[1]].set_linvel(vector![-1., 0., 0.], true);
    for _ in 0..12 {
        world.step(&mut vec![]);
    }
    let gap = world.bodies[hands[1]].translation().x - world.bodies[hands[0]].translation().x;
    assert!(gap > 0.24, "{gap} m");
}
#[cfg(feature = "physics")]
#[test]
fn overlapping_roots_can_sleep_independently() {
    let s = rig(vec![
        ("first".into(), None, Vec3::ZERO),
        ("second".into(), None, Vec3::X * 0.1),
    ]);
    let (mut world, doll) = weightless(&s, &Pose::rest(&s), 0.1);
    let roots = doll.bodies();
    world.step(&mut vec![]);
    assert!(world.bodies[roots[0]].linvel().norm() < 0.01);
    world.bodies[roots[1]].set_linvel(vector![2., 0., 0.], true);
    for _ in 0..6 {
        world.step(&mut vec![]);
    }
    world.bodies[roots[0]].sleep();
    world.step(&mut vec![]);
    assert!(world.bodies[roots[0]].is_sleeping());
    assert!(!world.bodies[roots[1]].is_sleeping());
}
#[cfg(feature = "physics")]
#[test]
fn a_half_turn_allows_both_quaternion_signs() {
    let s = rig(vec![
        ("parent".into(), None, Vec3::ZERO),
        ("child".into(), Some(0), Vec3::NEG_Y),
    ]);
    for w in [0., 1e-7, -1e-7] {
        let mut pose = Pose::rest(&s);
        pose.rotations[1] = Quat::from_xyzw(-0.8, -0.6, 0., w).normalize();
        let (mut world, doll) = weightless(&s, &pose, 0.05);
        let (_, joint) = world.joints.iter().next().unwrap();
        let limit = joint.data.limits(JointAxis::AngX).unwrap();
        assert!(limit.min < -1.85 && limit.max > 1.85);
        world.step(&mut vec![]);
        for &body in doll.bodies() {
            let spin = world.bodies[body].angvel().norm();
            assert!(spin < 1., "{spin} rad/s");
        }
    }
}
#[cfg(feature = "physics")]
fn joint_between<'a>(
    world: &'a World,
    doll: &Ragdoll,
    parent: usize,
    child: usize,
) -> &'a GenericJoint {
    let handles = doll.bodies();
    let (_, joint) = world
        .joints
        .joints_between(handles[parent], handles[child])
        .next()
        .unwrap();
    &joint.data
}
#[cfg(feature = "physics")]
#[test]
fn knees_without_toes_follow_only_a_clear_bend_at_the_fall() {
    let s = rig(vec![
        ("pelvis".into(), None, Vec3::ZERO),
        ("left".into(), Some(0), Vec3::NEG_X * 0.16),
        ("left_knee".into(), Some(1), Vec3::NEG_Y * 0.55),
        ("left_foot".into(), Some(2), Vec3::NEG_Y * 0.55),
        ("right".into(), Some(0), Vec3::X * 0.16),
        ("right_knee".into(), Some(4), Vec3::NEG_Y * 0.55),
        ("right_foot".into(), Some(5), Vec3::NEG_Y * 0.55),
    ]);
    for sign in [1., -1.] {
        let mut pose = Pose::rest(&s);
        pose.rotations[1] = Quat::from_rotation_x(-0.3 * sign);
        pose.rotations[2] = Quat::from_rotation_x(0.6 * sign);
        pose.rotations[5] = Quat::from_rotation_x(0.001);
        let (world, doll) = weightless(&s, &pose, 0.05);
        let knee = joint_between(&world, &doll, 1, 2);
        let axis = knee.local_frame2.rotation * vector![1., 0., 0.];
        assert!(axis.x * sign > 0.99);
        assert!(knee.limits(JointAxis::AngX).unwrap().min > -0.1);
        let straight = joint_between(&world, &doll, 4, 5);
        assert!(straight.limits(JointAxis::AngY).unwrap().max > 1.);
    }
}
#[cfg(feature = "physics")]
#[test]
fn a_hock_never_takes_the_knee_limit() {
    for (name, named) in [
        ("LeftKnee", true),
        ("segment_l", false),
        ("knee_ctrl_l", false),
    ] {
        let s = rig(vec![
            ("pelvis".into(), None, Vec3::ZERO),
            ("thigh_l".into(), Some(0), Vec3::X),
            (name.into(), Some(1), Vec3::NEG_Y),
            ("hock_l".into(), Some(2), Vec3::NEG_Y),
            ("LeftFoot".into(), Some(3), Vec3::NEG_Y),
            ("LeftToes".into(), Some(4), Vec3::Z),
        ]);
        let (world, doll) = weightless(&s, &Pose::rest(&s), 0.05);
        let knee = joint_between(&world, &doll, 1, 2);
        let hock = joint_between(&world, &doll, 2, 3);
        assert_eq!(knee.limits(JointAxis::AngY).unwrap().max < 0.3, named);
        assert!(hock.limits(JointAxis::AngY).unwrap().max > 1.);
    }
}
#[cfg(feature = "physics")]
#[test]
fn each_leg_needs_its_own_identifiable_knee() {
    for pairs in [2, 3] {
        let mut bones = vec![("pelvis".into(), None, Vec3::ZERO)];
        let mut legs = Vec::new();
        for (pair, prefix) in ["front", "rear", "middle"]
            .into_iter()
            .take(pairs)
            .enumerate()
        {
            for (side, x) in [("l", -1.), ("r", 1.)] {
                let thigh = bones.len() as u32;
                let name = if side == "l" { "knee" } else { "segment" };
                let sign = if pair == 0 { 1. } else { -1. };
                for (part, parent, offset) in [
                    ("thigh", 0, Vec3::new(x, 0., pair as f32 * 2.)),
                    (name, thigh, Vec3::NEG_Y),
                    ("foot", thigh + 1, Vec3::NEG_Y),
                    ("toes", thigh + 2, Vec3::Z * sign),
                ] {
                    bones.push((format!("{prefix}_{part}_{side}"), Some(parent), offset));
                }
                legs.push((thigh as usize, side == "l", sign));
            }
        }
        let s = rig(bones);
        let (world, doll) = weightless(&s, &Pose::rest(&s), 0.05);
        for (thigh, named, sign) in legs {
            let knee = joint_between(&world, &doll, thigh, thigh + 1);
            assert_eq!(knee.limits(JointAxis::AngY).unwrap().max < 0.3, named);
            if named {
                let axis = knee.local_frame2.rotation * vector![1., 0., 0.];
                assert!(axis.x * sign > 0.99);
            }
        }
    }
}
#[cfg(feature = "physics")]
#[test]
fn a_fall_starts_in_the_pose_it_was_given() {
    // A knee drawn up to 130 degrees and an arm-like joint turned by 120.
    let s = legs(1.);
    let knee = s.find("calf_l").unwrap();
    let hip = s.find("thigh_r").unwrap();
    let mut pose = Pose::rest(&s);
    pose.rotations[knee] = Quat::from_rotation_x(130_f32.to_radians());
    pose.rotations[hip] = Quat::from_rotation_z(-120_f32.to_radians());
    let (mut world, doll) = weightless(&s, &pose, 0.05);
    for _ in 0..10 {
        world.step(&mut vec![]);
        for &body in doll.bodies() {
            let spin = world.bodies[body].angvel().norm();
            assert!(spin < 1., "{spin} rad/s");
        }
    }
    let mut now = Pose::rest(&s);
    assert!(doll.blend(&world, &mut now, Mat4::IDENTITY, 1.));
    for bone in [knee, hip] {
        let moved = pose.rotations[bone].angle_between(now.rotations[bone]);
        assert!(moved < 5_f32.to_radians(), "{moved} rad");
    }
}
#[cfg(feature = "physics")]
#[test]
fn a_knee_bends_only_backwards() {
    for front in [1., -1.] {
        let s = legs(front);
        let knee = s.find("calf_l").unwrap();
        for (kick, bends) in [(10., true), (-10., false)] {
            let (mut world, doll) = weightless(&s, &Pose::rest(&s), 0.05);
            world.bodies[doll.bodies()[knee]].set_angvel(vector![kick * front, 0., 0.], true);
            let mut furthest = [0_f32; 2];
            for _ in 0..30 {
                world.step(&mut vec![]);
                let angle = pitch(&world, &doll, &s, knee) * front;
                furthest = [furthest[0].min(angle), furthest[1].max(angle)];
            }
            assert!(furthest[0] > -0.2, "{front} {kick}: {furthest:?}");
            assert_eq!(furthest[1] > 1., bends, "{front} {kick}: {furthest:?}");
        }
    }
}
#[cfg(feature = "physics")]
#[test]
fn bones_that_overlap_at_the_start_do_not_push_each_other_apart() {
    let mut bones = vec![("palm".to_owned(), None, Vec3::ZERO)];
    for i in 0..4u8 {
        let offset = Vec3::new(0.02 * f32::from(i), -0.1, 0.);
        bones.push((format!("digit{i}"), Some(0), offset));
    }
    let s = rig(bones);
    let (mut world, doll) = weightless(&s, &Pose::rest(&s), 0.07);
    for _ in 0..60 {
        world.step(&mut vec![]);
    }
    for &body in doll.bodies() {
        let speed = world.bodies[body].linvel().norm();
        assert!(speed < 0.01, "{speed} m/s");
        let moved = world.bodies[body].translation() - world.bodies[doll.bodies()[0]].translation();
        assert!(moved.norm() < 0.13, "{moved:?}");
    }
    doll.remove(&mut world);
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
