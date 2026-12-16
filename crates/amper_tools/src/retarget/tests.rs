//! Retargeting between synthetic humanoids whose rest poses, bone rolls, names, facings and
//! proportions are chosen by each test. Poses are checked through `amper_anim`, the engine's
//! own sampler, not through the retarget code.

use std::{collections::BTreeMap, ffi::OsString, fs, path::PathBuf};

use amper_assets::{
    AnimSidecar, Bone, BoneTrack, Clip, ClipMarkers, Marker, Model, Skin, TexturePacking, Track,
    Trs, read_model, read_zpak, write_zpak,
};
use amper_client_core::{
    DataPath,
    glam::{EulerRot, Mat4, Quat, Vec3},
};

use super::{
    Rig, merge_clips,
    profile::{ProfileFile, Sides, auto_map, canonical, map_rig},
    retarget,
};

/// Left and right checked, as `map` checks them.
const CHECK: Sides<'static> = Sides {
    as_named: false,
    option: "--sides-as-named",
};

include!("../../../../tests/retarget/rigs.rs");

fn run(source: &Model, target: &Model) -> Result<super::Retargeted, amper_client_core::Error> {
    run_with(source, target, None)
}

/// The error of a retarget that must be refused, without printing a whole model if it is not.
fn refused(result: Result<super::Retargeted, amper_client_core::Error>, what: &str) -> String {
    match result {
        Ok(_) => panic!("{what}: retargeted without an error"),
        Err(error) => error.to_string(),
    }
}

fn run_with(
    source: &Model,
    target: &Model,
    target_profile: Option<&ProfileFile>,
) -> Result<super::Retargeted, amper_client_core::Error> {
    run_sides(source, target, target_profile, false)
}

/// A retarget whose target's left and right may be taken as named.
fn run_sides(
    source: &Model,
    target: &Model,
    target_profile: Option<&ProfileFile>,
    target_sides_as_named: bool,
) -> Result<super::Retargeted, amper_client_core::Error> {
    retarget(
        &Rig {
            label: "source",
            model: source,
            profile: None,
            sides_as_named: false,
        },
        &Rig {
            label: "target",
            model: target,
            profile: target_profile,
            sides_as_named: target_sides_as_named,
        },
        &[],
    )
}

/// Model-space bone matrices for one sample of a clip, through the engine's sampler.
fn pose(skin: &Skin, clip: &Clip, frame: usize) -> Vec<Mat4> {
    let skeleton = amper_anim::Skeleton::from_skin(skin).expect("skeleton");
    let mut sample = amper_anim::Pose::rest(&skeleton);
    let seconds = (frame as f32 / f32::from(clip.fps)).min(clip.duration);
    skeleton.sample(clip, seconds, false, &mut sample);
    let mut out = vec![Mat4::IDENTITY; skin.bones.len()];
    skeleton.globals(&sample, Mat4::IDENTITY, &mut out);
    out
}

fn position(pose: &[Mat4], bone: u32) -> Vec3 {
    pose[bone as usize].w_axis.truncate()
}

/// The pairs of (source, target) bone names whose head-to-head direction is compared.
const SEGMENTS: &[(&str, &str, &str, &str)] = &[
    ("pelvis", "spine_01", "Hips", "Spine"),
    ("spine_01", "spine_02", "Spine", "Spine1"),
    ("spine_02", "spine_03", "Spine1", "Spine2"),
    ("spine_03", "neck_01", "Spine2", "Neck"),
    ("neck_01", "head", "Neck", "Head"),
    ("clavicle_l", "upperarm_l", "LeftShoulder", "LeftArm"),
    ("upperarm_l", "lowerarm_l", "LeftArm", "LeftForeArm"),
    ("lowerarm_l", "hand_l", "LeftForeArm", "LeftHand"),
    ("upperarm_r", "lowerarm_r", "RightArm", "RightForeArm"),
    ("lowerarm_r", "hand_r", "RightForeArm", "RightHand"),
    ("thigh_l", "calf_l", "LeftUpLeg", "LeftLeg"),
    ("calf_l", "foot_l", "LeftLeg", "LeftFoot"),
    ("foot_l", "ball_l", "LeftFoot", "LeftToeBase"),
    ("thigh_r", "calf_r", "RightUpLeg", "RightLeg"),
    ("calf_r", "foot_r", "RightLeg", "RightFoot"),
    ("foot_r", "ball_r", "RightFoot", "RightToeBase"),
];

fn degrees(a: Vec3, b: Vec3) -> f32 {
    // atan2 of the cross and dot products stays accurate for tiny angles, unlike acos.
    a.cross(b).length().atan2(a.dot(b)).to_degrees()
}

#[test]
fn retargeting_a_rig_onto_itself_reproduces_every_sample() {
    let source = source_model();
    let mut target = source.clone();
    target.clips.clear();
    target.sidecar.clips.clear();
    let out = run(&source, &target).expect("retarget");
    let skin = source.skin.as_ref().expect("skin");
    let (input, output) = (&source.clips[0], &out.model.clips[0]);
    assert_eq!(output.sample_count, input.sample_count);
    assert_eq!(output.fps, input.fps);
    assert_eq!(output.duration, input.duration);
    for frame in 0..FRAMES {
        let mut expected = super::solve::Local::rest(skin);
        let mut actual = super::solve::Local::rest(skin);
        expected.sample(skin, input, super::solve::Position(frame, frame, 0.0));
        actual.sample(skin, output, super::solve::Position(frame, frame, 0.0));
        for index in 0..skin.bones.len() {
            let name = &skin.bones[index].name;
            if name.contains("twist") {
                // Twist helpers are not mapped; they stay at rest.
                continue;
            }
            let (a, b) = (expected.rotations[index], actual.rotations[index]);
            let b = if a.dot(b) < 0.0 { -b } else { b };
            assert!(a.abs_diff_eq(b, 2e-6), "{name} frame {frame}: {a:?} {b:?}");
            let (a, b) = (expected.translations[index], actual.translations[index]);
            assert!(a.abs_diff_eq(b, 1e-6), "{name} frame {frame}: {a:?} {b:?}");
        }
    }
    assert_eq!(
        out.model.sidecar.clips["walk"],
        source.sidecar.clips["walk"]
    );
}

#[test]
fn an_a_pose_target_with_other_rolls_and_a_turned_root_matches_limb_directions() {
    let source = source_model();
    let target = target_model(
        camel_style,
        Shape {
            arm_drop: 45_f32.to_radians(),
            roll: -1.1,
            root: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
            ..T_POSE
        },
        30,
    );
    let out = run(&source, &target).expect("retarget");
    let (source_skin, target_skin) = (
        source.skin.as_ref().expect("skin"),
        target.skin.as_ref().expect("skin"),
    );
    let output = &out.model.clips[0];
    let mut worst = 0.0_f32;
    for frame in 0..FRAMES {
        let a = pose(source_skin, &source.clips[0], frame);
        let b = pose(target_skin, output, frame);
        for (from, to, target_from, target_to) in SEGMENTS {
            let expected =
                position(&a, bone(source_skin, to)) - position(&a, bone(source_skin, from));
            let actual = position(&b, bone(target_skin, target_to))
                - position(&b, bone(target_skin, target_from));
            worst = worst.max(degrees(expected, actual));
        }
        // The hands are leaves: their own axis must follow the source hand's.
        for (hand, target_hand) in [("hand_l", "LeftHand"), ("hand_r", "RightHand")] {
            let expected = a[bone(source_skin, hand) as usize].y_axis.truncate();
            let actual = b[bone(target_skin, target_hand) as usize].y_axis.truncate();
            worst = worst.max(degrees(expected, actual));
        }
    }
    assert!(worst < 0.01, "worst limb direction difference {worst}°");
    // The rest poses differ by the arm drop, which the report shows per bone.
    let arm = out
        .report
        .lines()
        .find(|line| line.contains("upper_arm_l"))
        .expect("arm row");
    assert!(arm.contains("45.0°"), "{arm}");
    let quality = &out.quality[0].1;
    assert!(quality.bones.worst < 0.01, "{:?}", quality.bones);
}

/// Model-space rotations of a pose's bones.
fn rotations(pose: &[Mat4]) -> Vec<Quat> {
    pose.iter()
        .map(|matrix| Quat::from_mat4(matrix).normalize())
        .collect()
}

/// A clip with no tracks: every bone at rest.
fn still(name: &str) -> Clip {
    Clip {
        name: name.into(),
        fps: 30,
        duration: 0.0,
        sample_count: 1,
        tracks: Vec::new(),
    }
}

/// The angle of the rotation between `a` and `b` in degrees, for either sign of each.
fn turn(a: Quat, b: Quat) -> f32 {
    let q = a * b.conjugate();
    (2.0 * q.xyz().length().atan2(q.w.abs())).to_degrees()
}

#[test]
fn a_forearm_twist_carries_across_rigs_with_other_rest_poses_rolls_and_facing() {
    // The source only turns its left forearm 90° about the forearm's own axis. Bones point
    // along their local +Y, so a turn about local Y is pure twist.
    let mut source = source_model();
    let skin = source.skin.clone().expect("skin");
    let forearm = bone(&skin, "lowerarm_l");
    let rest = skin.bones[forearm as usize].rest.rotation;
    source.clips = vec![Clip {
        name: "twist".into(),
        fps: 30,
        duration: (FRAMES - 1) as f32 / 30.0,
        sample_count: FRAMES as u32,
        tracks: vec![BoneTrack {
            bone: forearm,
            rotation: Some(Track::Samples(
                (0..FRAMES)
                    .map(|frame| {
                        let a = frame as f32 / (FRAMES - 1) as f32;
                        (rest * Quat::from_rotation_y(std::f32::consts::FRAC_PI_2 * a)).normalize()
                    })
                    .collect(),
            )),
            translation: None,
        }],
    }];
    source.sidecar.clips.clear();
    // An A-pose target with other rolls, turned a quarter turn.
    let target = target_model(
        camel_style,
        Shape {
            arm_drop: 45_f32.to_radians(),
            roll: -1.1,
            facing: std::f32::consts::FRAC_PI_2,
            ..T_POSE
        },
        30,
    );
    let out = run(&source, &target).expect("retarget");
    let (source_skin, target_skin) = (
        source.skin.as_ref().expect("skin"),
        target.skin.as_ref().expect("skin"),
    );

    // C and each pair's Q, checked here against the rest poses rather than trusted.
    let source_map = map_rig(source_skin, None, None, CHECK).expect("source map");
    let target_map = map_rig(target_skin, None, None, CHECK).expect("target map");
    let plan =
        super::solve::Plan::new(source_skin, &source_map, target_skin, &target_map).expect("plan");
    let facing = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
    assert!(turn(plan.facing, facing) < 1e-3, "{:?}", plan.facing);
    let (source_rest, target_rest) = (
        pose(source_skin, &still("rest"), 0),
        pose(target_skin, &still("rest"), 0),
    );
    let mut checked = 0;
    for pair in &plan.pairs {
        let Some(tip) = pair.tip else {
            // Without a tip in both rigs a bone takes its nearest mapped parent's alignment.
            let mut parent = super::profile::CANONICAL[pair.canonical].parent;
            let inherited = loop {
                match parent {
                    Some(index) => match plan.pairs.iter().find(|p| p.canonical == index) {
                        Some(found) => break found.align,
                        None => parent = super::profile::CANONICAL[index].parent,
                    },
                    None => break Quat::IDENTITY,
                }
            };
            assert!(turn(pair.align, inherited) < 1e-3);
            continue;
        };
        let (source_tip, target_tip) = (
            source_map.get(tip).expect("tip"),
            target_map.get(tip).expect("tip"),
        );
        let from =
            (position(&target_rest, target_tip) - position(&target_rest, pair.target)).normalize();
        let to = facing
            * (position(&source_rest, source_tip) - position(&source_rest, pair.source))
                .normalize();
        let name = &super::profile::CANONICAL[pair.canonical].name;
        assert!(degrees(pair.align * from, to) < 1e-3, "{name}");
        // Q is the shortest turn from one direction to the other. A turn about the bone on top
        // of it would show only here: the solve applies the same Q on both sides of the
        // identity below, so any Q satisfies that.
        let (angle, arc) = (turn(pair.align, Quat::IDENTITY), degrees(from, to));
        assert!(
            (angle - arc).abs() < 1e-3,
            "{name}: Q turns {angle}°, the rest directions differ by {arc}°"
        );
        checked += 1;
    }
    assert!(checked > 10, "{checked} pairs with a tip");

    // For every mapped pair and frame: Gt·(Q·Rt)⁻¹ = C·Gs·Rs⁻¹·C⁻¹, through the engine's own
    // sampler on both sides. Twist about a bone's own axis is part of both sides.
    let (rs, rt) = (rotations(&source_rest), rotations(&target_rest));
    let mut worst = 0.0_f32;
    for frame in 0..FRAMES {
        let gs = rotations(&pose(source_skin, &source.clips[0], frame));
        let gt = rotations(&pose(target_skin, &out.model.clips[0], frame));
        for pair in &plan.pairs {
            let (s, t) = (pair.source as usize, pair.target as usize);
            let expected = facing * gs[s] * rs[s].conjugate() * facing.conjugate();
            let actual = gt[t] * (pair.align * rt[t]).conjugate();
            worst = worst.max(turn(actual, expected));
        }
    }
    assert!(worst < 0.01, "worst model-space delta difference {worst}°");
    // The same over the walk, which moves every pair in model space, so none goes unchecked.
    let walk = source_model();
    let walked = run(&walk, &target).expect("retarget the walk");
    let mut worst = 0.0_f32;
    let mut moved = vec![0.0_f32; plan.pairs.len()];
    for frame in 0..FRAMES {
        let gs = rotations(&pose(source_skin, &walk.clips[0], frame));
        let gt = rotations(&pose(target_skin, &walked.model.clips[0], frame));
        for (index, pair) in plan.pairs.iter().enumerate() {
            let (s, t) = (pair.source as usize, pair.target as usize);
            let delta = gs[s] * rs[s].conjugate();
            moved[index] = moved[index].max(turn(delta, Quat::IDENTITY));
            let expected = facing * delta * facing.conjugate();
            let actual = gt[t] * (pair.align * rt[t]).conjugate();
            worst = worst.max(turn(actual, expected));
        }
    }
    assert!(
        worst < 0.01,
        "worst model-space delta difference over the walk {worst}°"
    );
    for (pair, moved) in plan.pairs.iter().zip(moved) {
        assert!(
            moved > 1.0,
            "{} moves only {moved}° in the walk",
            super::profile::CANONICAL[pair.canonical].name
        );
    }

    // The forearm did turn 90° about its own axis in both rigs, without swinging.
    let last = FRAMES - 1;
    let (a, b) = (
        pose(source_skin, &source.clips[0], last),
        pose(target_skin, &out.model.clips[0], last),
    );
    let pair = plan
        .pairs
        .iter()
        .find(|pair| pair.source == forearm)
        .expect("forearm pair");
    let delta =
        rotations(&b)[pair.target as usize] * (pair.align * rt[pair.target as usize]).conjugate();
    assert!((turn(delta, Quat::IDENTITY) - 90.0).abs() < 0.01);
    let axis = |pose: &[Mat4], rig: &Skin, from: &str, to: &str| {
        position(pose, bone(rig, to)) - position(pose, bone(rig, from))
    };
    assert!(
        degrees(
            axis(&a, source_skin, "lowerarm_l", "hand_l"),
            axis(&source_rest, source_skin, "lowerarm_l", "hand_l")
        ) < 1e-3
    );
    assert!(
        degrees(
            axis(&b, target_skin, "LeftForeArm", "LeftHand"),
            facing * axis(&source_rest, source_skin, "lowerarm_l", "hand_l")
        ) < 0.01
    );
}

#[test]
fn a_rig_with_left_and_right_swapped_is_an_error_and_a_turned_rig_is_not() {
    let mirrored_source = {
        let skin = rig(
            mirrored_engine_style,
            Shape {
                roll: 0.4,
                ..T_POSE
            },
        );
        Model {
            clips: vec![source_clip(&skin, "walk")],
            skin: Some(skin),
            ..source_model()
        }
    };
    let target = target_model(camel_style, T_POSE, 30);
    let error = refused(run(&mirrored_source, &target), "mirrored source");
    assert!(
        error.starts_with("source source: left and right are swapped")
            && error.contains("thigh_l")
            && error.contains("toes"),
        "{error}"
    );
    let error = refused(
        run(
            &source_model(),
            &target_model(mirrored_camel_style, T_POSE, 30),
        ),
        "mirrored target",
    );
    assert!(
        error.starts_with("target target: left and right are swapped"),
        "{error}"
    );
    // Without toes, clearly bent knees tell.
    let error = refused(
        run(
            &source_model(),
            &target_model(
                mirrored_plain_style,
                Shape {
                    knee: 0.04,
                    ..T_POSE
                },
                30,
            ),
        ),
        "mirrored target without toes",
    );
    assert!(
        error.contains("left and right are swapped") && error.contains("knees"),
        "{error}"
    );
    // A profile that crosses the two leg chains of a correctly named rig.
    let mut crossed = String::from("{\"bones\": {");
    for (canonical, bone) in [
        ("upper_leg_l", "RightUpLeg"),
        ("lower_leg_l", "RightLeg"),
        ("foot_l", "RightFoot"),
        ("toes_l", "RightToeBase"),
        ("upper_leg_r", "LeftUpLeg"),
        ("lower_leg_r", "LeftLeg"),
        ("foot_r", "LeftFoot"),
        ("toes_r", "LeftToeBase"),
    ] {
        crossed.push_str(&format!("\"{canonical}\": \"{bone}\","));
    }
    crossed.pop();
    crossed.push_str("}}");
    let crossed = ProfileFile::from_json(crossed.as_bytes()).expect("profile");
    let error = refused(
        run_with(&source_model(), &target, Some(&crossed)),
        "crossed legs",
    );
    assert!(error.contains("left and right are swapped"), "{error}");
    // Crossing only the arms puts the arms on the other side from the legs.
    let arms = ProfileFile::from_json(
        br#"{"bones": {"upper_arm_l": "RightArm", "lower_arm_l": "RightForeArm",
            "hand_l": "RightHand", "shoulder_l": "RightShoulder",
            "upper_arm_r": "LeftArm", "lower_arm_r": "LeftForeArm",
            "hand_r": "LeftHand", "shoulder_r": "LeftShoulder"}}"#,
    )
    .expect("profile");
    let error = refused(
        run_with(&source_model(), &target, Some(&arms)),
        "crossed arms",
    );
    assert!(error.contains("RightArm"), "{error}");
    // A rig that is really turned half round is not mirrored.
    let turned = run(
        &source_model(),
        &target_model(
            camel_style,
            Shape {
                facing: std::f32::consts::PI,
                ..T_POSE
            },
            30,
        ),
    )
    .expect("turned rig");
    assert!(turned.report.contains("facing turn 180°"));
    // No toes and straight knees leave nothing to judge by, and the report says so.
    let straight = run(
        &source_model(),
        &target_model(
            plain_style,
            Shape {
                knee: -0.02,
                ..T_POSE
            },
            30,
        ),
    )
    .expect("straight knees");
    assert!(
        straight
            .report
            .contains("target handedness not checked: no toes, and the knees are straight at rest"),
        "{}",
        straight.report
    );
}

#[test]
fn a_target_facing_the_other_way_turns_the_motion_and_travel_with_it() {
    let source = source_model();
    let target = target_model(
        engine_style,
        Shape {
            facing: std::f32::consts::PI,
            ..T_POSE
        },
        30,
    );
    let out = run(&source, &target).expect("retarget");
    assert!(out.report.contains("facing turn 180°"), "{}", out.report);
    let travel = out.model.sidecar.clips["walk"].root_travel.expect("travel");
    assert!(
        travel.abs_diff_eq(Vec3::new(-0.2, 0.0, 1.0), 1e-5),
        "{travel:?}"
    );
    let skin = source.skin.as_ref().expect("skin");
    let turned = target.skin.as_ref().expect("skin");
    let half_turn = Quat::from_rotation_y(std::f32::consts::PI);
    for frame in 0..FRAMES {
        let a = pose(skin, &source.clips[0], frame);
        let b = pose(turned, &out.model.clips[0], frame);
        for (from, to, ..) in SEGMENTS {
            let expected =
                half_turn * (position(&a, bone(skin, to)) - position(&a, bone(skin, from)));
            let actual = position(&b, bone(turned, to)) - position(&b, bone(turned, from));
            assert!(degrees(expected, actual) < 0.01, "{from} frame {frame}");
        }
    }
}

#[test]
fn a_smaller_target_scales_hips_and_travel_and_keeps_its_sidecar() {
    let source = source_model();
    let target = target_model(
        camel_style,
        Shape {
            size: 0.5,
            ..T_POSE
        },
        30,
    );
    let out = run(&source, &target).expect("retarget");
    assert!(out.report.contains("scale 0.500"), "{}", out.report);
    let (source_skin, target_skin) = (
        source.skin.as_ref().expect("skin"),
        target.skin.as_ref().expect("skin"),
    );
    let (hips, target_hips) = (bone(source_skin, "pelvis"), bone(target_skin, "Hips"));
    let source_rest = pose(
        source_skin,
        &Clip {
            tracks: vec![],
            ..source.clips[0].clone()
        },
        0,
    );
    let target_rest = pose(
        target_skin,
        &Clip {
            tracks: vec![],
            ..out.model.clips[0].clone()
        },
        0,
    );
    for frame in 0..FRAMES {
        let moved = position(&pose(source_skin, &source.clips[0], frame), hips)
            - position(&source_rest, hips);
        let target_moved = position(&pose(target_skin, &out.model.clips[0], frame), target_hips)
            - position(&target_rest, target_hips);
        assert!(
            target_moved.abs_diff_eq(moved * 0.5, 1e-5),
            "frame {frame}: {target_moved:?} against {moved:?}"
        );
    }
    let markers = &out.model.sidecar.clips["walk"];
    let expected = ClipMarkers {
        root_travel: Some(Vec3::new(0.1, 0.0, -0.5)),
        cycle_speed: Some(1.5),
        contacts: [
            ("LeftFoot".to_owned(), vec![[0.0, 4.0]]),
            ("RightToeBase".to_owned(), vec![[5.0, 10.0]]),
        ]
        .into(),
        ..walk_markers()
    };
    assert!(
        markers
            .root_travel
            .expect("travel")
            .abs_diff_eq(expected.root_travel.expect("travel"), 1e-6)
    );
    assert!((markers.cycle_speed.expect("speed") - 1.5).abs() < 1e-6);
    assert_eq!(
        ClipMarkers {
            root_travel: expected.root_travel,
            cycle_speed: expected.cycle_speed,
            ..markers.clone()
        },
        expected
    );
}

#[test]
fn a_target_without_optional_bones_still_retargets() {
    let source = source_model();
    let target = target_model(plain_style, T_POSE, 30);
    let out = run(&source, &target).expect("retarget");
    for missing in ["shoulder_l", "spine_mid", "neck", "toes_r"] {
        let row = out
            .report
            .lines()
            .find(|line| line.contains(&format!("{missing}: the target has no bone")));
        assert!(row.is_some(), "no note for {missing}:\n{}", out.report);
    }
    // A toe contact lands on the target's foot.
    let contacts = &out.model.sidecar.clips["walk"].contacts;
    assert_eq!(contacts.keys().collect::<Vec<_>>(), ["foot_l", "foot_r"]);
    // With no neck in the target, the head still turns exactly as the source's head does.
    let (source_skin, target_skin) = (
        source.skin.as_ref().expect("skin"),
        target.skin.as_ref().expect("skin"),
    );
    for frame in 0..FRAMES {
        let a = pose(source_skin, &source.clips[0], frame);
        let b = pose(target_skin, &out.model.clips[0], frame);
        let head = |pose: &[Mat4], skin: &Skin| pose[bone(skin, "head") as usize].y_axis.truncate();
        assert!(
            degrees(head(&a, source_skin), head(&b, target_skin)) < 0.01,
            "head frame {frame}"
        );
        for (from, to, target_from, target_to) in [
            ("upperarm_l", "lowerarm_l", "upperarm_l", "forearm_l"),
            ("calf_r", "foot_r", "shin_r", "foot_r"),
        ] {
            let expected =
                position(&a, bone(source_skin, to)) - position(&a, bone(source_skin, from));
            let actual = position(&b, bone(target_skin, target_to))
                - position(&b, bone(target_skin, target_from));
            assert!(degrees(expected, actual) < 0.01, "{from} frame {frame}");
        }
    }
}

/// Like the plain rig, but the hand hangs straight from the upper arm.
fn short_arm_style(role: &str) -> Option<&'static str> {
    match role {
        "lower_arm_l" => None,
        "upper_arm_l" => Some("arm_l"),
        _ => plain_style(role),
    }
}

#[test]
fn a_target_missing_a_required_bone_is_a_clear_error() {
    let source = source_model();
    let target = target_model(short_arm_style, T_POSE, 30);
    let error = run(&source, &target)
        .expect_err("missing arm bone")
        .to_string();
    assert!(
        error.starts_with("target target: rig is missing required bones: upper_arm_l"),
        "{error}"
    );
    assert!(
        error.contains("the chain above hand_l reaches the spine"),
        "{error}"
    );

    let skin = rig(plain_style, T_POSE);
    let profile = ProfileFile::from_json(br#"{"bones": {"head": null}}"#).expect("profile");
    let error = map_rig(&skin, None, Some(&profile), CHECK)
        .expect_err("unmapped head")
        .to_string();
    assert!(error.contains("missing required bones: head"), "{error}");
}

#[test]
fn the_same_inputs_write_the_same_bytes() {
    let source = source_model();
    let target = target_model(
        camel_style,
        Shape {
            arm_drop: 0.6,
            roll: 0.7,
            size: 0.8,
            ..T_POSE
        },
        60,
    );
    let first = run(&source, &target).expect("retarget");
    let second = run(&source, &target).expect("retarget");
    let packing = TexturePacking::default();
    let bytes = write_zpak(&first.model, 1, &packing).expect("pack");
    assert_eq!(bytes, write_zpak(&second.model, 1, &packing).expect("pack"));
    assert_eq!(first.report, second.report);
    assert_eq!(read_zpak(&bytes).expect("read back"), first.model);
}

#[test]
fn automatic_mapping_reads_three_naming_conventions() {
    let expect = |names: Names, pairs: &[(&str, Option<&str>)]| {
        let skin = rig(names, T_POSE);
        let map = auto_map(&skin, None).expect("auto map");
        for (canonical_name, expected) in pairs {
            let index = canonical(canonical_name).expect("canonical");
            let actual = map.bones[index].map(|b| skin.bones[b as usize].name.as_str());
            assert_eq!(actual, *expected, "{canonical_name}: {:?}", map.notes);
        }
    };
    expect(
        engine_style,
        &[
            ("hips", Some("pelvis")),
            ("spine", Some("spine_01")),
            ("spine_mid", Some("spine_02")),
            ("chest", Some("spine_03")),
            ("neck", Some("neck_01")),
            ("shoulder_r", Some("clavicle_r")),
            ("lower_arm_l", Some("lowerarm_l")),
            ("upper_leg_r", Some("thigh_r")),
            ("lower_leg_r", Some("calf_r")),
            ("toes_l", Some("ball_l")),
        ],
    );
    expect(
        camel_style,
        &[
            ("hips", Some("Hips")),
            ("chest", Some("Spine2")),
            ("upper_arm_l", Some("LeftArm")),
            ("lower_arm_l", Some("LeftForeArm")),
            ("upper_leg_l", Some("LeftUpLeg")),
            ("lower_leg_l", Some("LeftLeg")),
            ("toes_r", Some("RightToeBase")),
        ],
    );
    expect(
        plain_style,
        &[
            ("spine", Some("spine")),
            ("spine_mid", None),
            ("chest", Some("chest")),
            ("neck", None),
            ("shoulder_l", None),
            ("lower_arm_r", Some("forearm_r")),
            ("lower_leg_l", Some("shin_l")),
            ("toes_l", None),
        ],
    );
}

/// The engine-style rig with its hands renamed to words automatic mapping does not know.
fn odd_hand_style(role: &str) -> Option<&'static str> {
    match role {
        "hand_l" => Some("manus_l"),
        "hand_r" => Some("manus_r"),
        _ => engine_style(role),
    }
}

#[test]
fn a_profile_overrides_the_automatic_mapping() {
    let skin = rig(odd_hand_style, T_POSE);
    let error = map_rig(&skin, None, None, CHECK)
        .expect_err("no hands")
        .to_string();
    assert!(error.contains("hand_l"), "{error}");
    let profile = ProfileFile::from_json(
        br#"{"bones": {
            "hand_l": "manus_l", "lower_arm_l": "lowerarm_l", "upper_arm_l": "upperarm_l", "shoulder_l": "clavicle_l",
            "hand_r": "manus_r", "lower_arm_r": "lowerarm_r", "upper_arm_r": "upperarm_r",
            "toes_l": null
        }}"#,
    )
    .expect("profile");
    let map = map_rig(&skin, None, Some(&profile), CHECK).expect("mapped by profile");
    let name = |canonical_name: &str| {
        map.bones[canonical(canonical_name).expect("canonical")]
            .map(|bone| skin.bones[bone as usize].name.as_str())
    };
    assert_eq!(name("hand_l"), Some("manus_l"));
    assert_eq!(name("upper_arm_r"), Some("upperarm_r"));
    assert_eq!(name("toes_l"), None);
    assert_eq!(name("toes_r"), Some("ball_r"));

    let unknown = ProfileFile::from_json(br#"{"bones": {"wing_l": "x"}}"#).expect("profile");
    let error = map_rig(&skin, None, Some(&unknown), CHECK)
        .expect_err("unknown")
        .to_string();
    assert!(
        error.contains("unknown canonical bone \"wing_l\""),
        "{error}"
    );
    let absent = ProfileFile::from_json(br#"{"bones": {"hand_l": "paw_l"}}"#).expect("profile");
    let error = map_rig(&skin, None, Some(&absent), CHECK)
        .expect_err("absent")
        .to_string();
    assert!(
        error.contains("\"paw_l\", which the rig does not have"),
        "{error}"
    );
    let crossed = ProfileFile::from_json(
        br#"{"bones": {"hand_l": "manus_l", "lower_arm_l": "lowerarm_r", "upper_arm_l": "upperarm_l",
            "hand_r": "manus_r", "lower_arm_r": "lowerarm_l", "upper_arm_r": "upperarm_r"}}"#,
    )
    .expect("profile");
    let error = map_rig(&skin, None, Some(&crossed), CHECK)
        .expect_err("crossed")
        .to_string();
    assert!(error.contains("is not below"), "{error}");
}

/// Adds a bone at the end of a skin, under the named parent.
fn add_bone(skin: &mut Skin, name: &str, parent: &str, translation: Vec3) -> u32 {
    let parent = bone(skin, parent);
    skin.bones.push(Bone {
        name: name.into(),
        parent: Some(parent),
        rest: Trs {
            translation,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        },
    });
    skin.joints = Skin::inverse_binds_from_bones(&skin.bones);
    (skin.bones.len() - 1) as u32
}

/// A skinned triangle whose vertices all hang from one bone.
fn skinned_to(skin: &Skin, bone: u32) -> amper_assets::Mesh {
    let joint = skin
        .joints
        .iter()
        .position(|joint| joint.bone == bone)
        .expect("joint") as u8;
    let vertex = amper_assets::Vertex::new(
        Vec3::ZERO,
        Vec3::Y,
        amper_client_core::glam::Vec2::ZERO,
        [joint, 0, 0, 0],
        [255, 0, 0, 0],
    );
    amper_assets::Mesh {
        name: "body".into(),
        lod: 0,
        transform: Mat4::IDENTITY,
        skinned: true,
        primitives: vec![amper_assets::Primitive {
            material: None,
            bounds: amper_assets::Bounds {
                min: Vec3::ZERO,
                max: Vec3::ZERO,
            },
            vertices: vec![vertex; 3],
            indices: amper_assets::Indices::U16(vec![0, 1, 2]),
            uv_scale: [1.0; 2],
            uv_offset: [0.0; 2],
            uv1: None,
            colors: Vec::new(),
        }],
    }
}

#[test]
fn two_bones_that_match_one_canonical_bone_are_told_apart_or_refused() {
    // A second left hand beside the first, as an export with both deform and original bones
    // would have; both names reduce to the word "hand" on the left.
    let mut skin = rig(camel_style, T_POSE);
    let reach = skin.bones[bone(&skin, "LeftHand") as usize]
        .rest
        .translation;
    let extra = add_bone(&mut skin, "mixamorig:LeftHand", "LeftForeArm", reach);
    let error = match map_rig(&skin, None, None, CHECK) {
        Ok(map) => panic!("two hands mapped silently: {:?}", map.bones),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("hand_l: LeftHand and mixamorig:LeftHand both match")
            && error.contains("profile"),
        "{error}"
    );
    // The bone that skins vertices is the one to drive, with a note naming both.
    let mut weights = vec![0.0; skin.bones.len()];
    weights[extra as usize] = 3.0;
    let map = map_rig(&skin, Some(&weights), None, CHECK).expect("told apart by skinning");
    assert_eq!(map.bones[canonical("hand_l").expect("hand")], Some(extra));
    assert!(
        map.notes
            .iter()
            .any(|note| note
                == "hand_l: chose mixamorig:LeftHand, which skins vertices, over LeftHand"),
        "{:?}",
        map.notes
    );
    // A profile settles it too.
    let profile = ProfileFile::from_json(br#"{"bones": {"hand_l": "LeftHand"}}"#).expect("profile");
    let map = map_rig(&skin, None, Some(&profile), CHECK).expect("settled by profile");
    assert_eq!(
        map.bones[canonical("hand_l").expect("hand")],
        Some(bone(&skin, "LeftHand"))
    );
    // End to end, the target model's skinned mesh tells them apart.
    let mut target = target_model(camel_style, T_POSE, 30);
    target.meshes = vec![skinned_to(&skin, extra)];
    target.skin = Some(skin);
    let out = run(&source_model(), &target).expect("retarget");
    assert!(
        out.report.contains(
            "target hand_l: chose mixamorig:LeftHand, which skins vertices, over LeftHand"
        ),
        "{}",
        out.report
    );
}

#[test]
fn bone_names_that_are_not_unique_are_never_guessed() {
    // A profile name two bones share.
    let mut skin = rig(camel_style, T_POSE);
    add_bone(
        &mut skin,
        "LeftForeArm",
        "LeftForeArm",
        Vec3::new(0.0, 0.1, 0.0),
    );
    let profile =
        ProfileFile::from_json(br#"{"bones": {"lower_arm_l": "LeftForeArm"}}"#).expect("profile");
    let error = match map_rig(&skin, None, Some(&profile), CHECK) {
        Ok(_) => panic!("a shared name was mapped"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains(
            "profile maps lower_arm_l to \"LeftForeArm\", but 2 rig bones have that name"
        ),
        "{error}"
    );
    // A profile with one key twice.
    let error =
        ProfileFile::from_json(br#"{"bones": {"hand_l": "LeftHand", "hand_l": "RightHand"}}"#)
            .expect_err("a key twice")
            .to_string();
    assert!(error.contains("hand_l appears twice"), "{error}");
    // A contact on a source bone whose name two bones share.
    let mut source = source_model();
    let skin = source.skin.as_mut().expect("skin");
    add_bone(skin, "ball_r", "pelvis", Vec3::new(0.0, -0.1, 0.0));
    let target = target_model(camel_style, T_POSE, 30);
    let error = refused(run(&source, &target), "shared source contact name");
    assert!(
        error.contains("walk: contacts on ball_r: 2 source bones have that name"),
        "{error}"
    );
    // A contact landing on a target bone whose name two bones share.
    let mut target = target_model(camel_style, T_POSE, 30);
    let skin = target.skin.as_mut().expect("skin");
    add_bone(skin, "RightToeBase", "Hips", Vec3::new(0.0, -0.1, 0.0));
    let error = refused(run(&source_model(), &target), "shared target contact name");
    assert!(
        error.contains(
            "walk: contacts on ball_r would land on RightToeBase, but 2 target bones have that name"
        ),
        "{error}"
    );
}

#[test]
fn a_different_target_rate_resamples_clips_and_markers() {
    let source = source_model();
    let mut target = source.clone();
    target.clips.clear();
    target.sidecar.clips.clear();
    target.sidecar.fps = 60;
    let out = run(&source, &target).expect("retarget");
    let clip = &out.model.clips[0];
    assert_eq!((clip.fps, clip.sample_count), (60, 21));
    assert_eq!(clip.duration, source.clips[0].duration);
    let markers = &out.model.sidecar.clips["walk"];
    assert_eq!(markers.frames, 20);
    assert_eq!(markers.strike, Some([4.0, 6.0]));
    assert_eq!(markers.contacts["foot_l"], vec![[0.0, 8.0]]);
    assert_eq!(markers.events[1].frame, 11.0);
    // An odd sample at 60 fps lies halfway between two source samples.
    let skin = source.skin.as_ref().expect("skin");
    let arm = bone(skin, "upperarm_l") as usize;
    let mut expected = super::solve::Local::rest(skin);
    expected.sample(skin, &source.clips[0], super::solve::Position(3, 4, 0.5));
    let mut actual = super::solve::Local::rest(skin);
    actual.sample(skin, clip, super::solve::Position(7, 7, 0.0));
    let (a, b) = (expected.rotations[arm], actual.rotations[arm]);
    assert!(
        a.abs_diff_eq(if a.dot(b) < 0.0 { -b } else { b }, 1e-5),
        "{a:?} {b:?}"
    );
}

#[test]
fn pack_merges_a_clips_file_for_the_same_skeleton_only() {
    let source = source_model();
    let mut target = target_model(camel_style, T_POSE, 30);
    let idle = Clip {
        name: "idle".into(),
        fps: 30,
        duration: 0.0,
        sample_count: 1,
        tracks: Vec::new(),
    };
    target.clips.push(idle);
    target
        .sidecar
        .clips
        .insert("idle".into(), ClipMarkers::default());
    let out = run(&source, &target).expect("retarget");
    let file = write_zpak(&out.model, 1, &TexturePacking::default()).expect("pack");

    let mut merged = target.clone();
    merge_clips(&mut merged, read_zpak(&file).expect("read"), "walk.zpak").expect("merge");
    assert_eq!(
        merged
            .clips
            .iter()
            .map(|clip| clip.name.as_str())
            .collect::<Vec<_>>(),
        ["idle", "walk"]
    );
    assert_eq!(
        merged.sidecar.clips["walk"],
        out.model.sidecar.clips["walk"]
    );
    // The merged model packs and reads back, so the engine loads it like any other.
    let packed = write_zpak(&merged, 1, &TexturePacking::default()).expect("pack merged");
    assert_eq!(read_zpak(&packed).expect("read merged"), merged);

    let again = merge_clips(&mut merged, read_zpak(&file).expect("read"), "walk.zpak");
    assert!(
        again
            .expect_err("duplicate")
            .to_string()
            .contains("already has a clip named walk")
    );

    let mut other = target.clone();
    other.skin.as_mut().expect("skin").bones[3].name = "Spine9".into();
    let error = merge_clips(&mut other, read_zpak(&file).expect("read"), "walk.zpak");
    assert!(
        error
            .expect_err("skeleton")
            .to_string()
            .contains("different skeleton")
    );

    // The same names hung differently: the left hand moved from the forearm to the arm.
    let mut reparented = target.clone();
    let skin = reparented.skin.as_mut().expect("skin");
    let (hand, arm) = (bone(skin, "LeftHand"), bone(skin, "LeftArm"));
    skin.bones[hand as usize].parent = Some(arm);
    let error = merge_clips(
        &mut reparented,
        read_zpak(&file).expect("read"),
        "walk.zpak",
    );
    assert!(
        error
            .expect_err("reparented")
            .to_string()
            .contains("different skeleton (bone LeftHand against LeftHand)")
    );
    // The same hierarchy with one bone 1 cm longer at rest.
    let mut longer = target.clone();
    let skin = longer.skin.as_mut().expect("skin");
    let shin = bone(skin, "LeftLeg");
    skin.bones[shin as usize].rest.translation += Vec3::new(0.0, 0.01, 0.0);
    let error = merge_clips(&mut longer, read_zpak(&file).expect("read"), "walk.zpak");
    assert!(
        error
            .expect_err("rest pose")
            .to_string()
            .contains("different skeleton (the rest pose of LeftLeg)")
    );

    let mut slower = target.clone();
    slower.sidecar.fps = 24;
    let error = merge_clips(&mut slower, read_zpak(&file).expect("read"), "walk.zpak");
    assert!(error.expect_err("rate").to_string().contains("at 30 fps"));
}

/// A GLB holding only a skeleton: one node per bone, every bone a joint.
fn skeleton_glb(skin: &Skin) -> Vec<u8> {
    let nodes: Vec<serde_json::Value> = skin
        .bones
        .iter()
        .enumerate()
        .map(|(index, bone)| {
            let children: Vec<usize> = (0..skin.bones.len())
                .filter(|&child| skin.bones[child].parent == Some(index as u32))
                .collect();
            let mut node = serde_json::json!({
                "name": bone.name,
                "translation": bone.rest.translation.to_array(),
                "rotation": bone.rest.rotation.to_array(),
            });
            if !children.is_empty() {
                node["children"] = serde_json::json!(children);
            }
            node
        })
        .collect();
    let doc = serde_json::json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": nodes,
        "skins": [{"joints": (0..skin.bones.len()).collect::<Vec<_>>()}],
    });
    let mut doc = serde_json::to_vec(&doc).expect("json");
    doc.resize(doc.len().next_multiple_of(4), b' ');
    let mut glb = b"glTF".to_vec();
    for value in [2, 20 + doc.len() as u32, doc.len() as u32] {
        glb.extend(value.to_le_bytes());
    }
    glb.extend(b"JSON");
    glb.extend(doc);
    glb
}

#[test]
fn pack_with_clips_ships_the_retargeted_clips_in_the_unit() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch/tool-tests")
        .join(format!("retarget-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    let unit = dir.join("unit.glb");
    fs::write(&unit, skeleton_glb(&rig(camel_style, T_POSE))).expect("write glb");
    let target = read_model(&DataPath::new(&unit), None).expect("read glb");
    let out = run(&source_model(), &target).expect("retarget");
    let clips = dir.join("unit.shared.zpak");
    fs::write(
        &clips,
        write_zpak(&out.model, 1, &TexturePacking::default()).expect("pack clips"),
    )
    .expect("write clips");

    let packs = dir.join("packs");
    let pack_with = |input: &PathBuf, clips: &PathBuf| {
        let args: [&std::ffi::OsStr; 5] = [
            "--out-dir".as_ref(),
            packs.as_os_str(),
            "--clips".as_ref(),
            clips.as_os_str(),
            input.as_os_str(),
        ];
        crate::pack::run(args.into_iter().map(OsString::from))
    };
    let pack = |input: &PathBuf| pack_with(input, &clips);
    // A clips file that is not a pack is named in the error.
    let broken = dir.join("broken.shared.zpak");
    fs::write(&broken, b"not a pack").expect("write broken clips");
    let error = pack_with(&unit, &broken).expect_err("broken clips file");
    assert!(error.to_string().contains("broken.shared.zpak"), "{error}");
    pack(&unit).expect("pack with clips");
    let packed: Vec<PathBuf> = fs::read_dir(&packs)
        .expect("packs")
        .map(|entry| entry.expect("entry").path())
        .collect();
    assert_eq!(packed.len(), 1, "{packed:?}");
    let model = read_zpak(&fs::read(&packed[0]).expect("read pack")).expect("decode pack");
    assert_eq!(model.clips, out.model.clips);
    assert_eq!(model.sidecar.clips, out.model.sidecar.clips);
    assert_eq!(model.skin, target.skin);

    let error = pack(&dir.join("icon.png")).expect_err("not a GLB");
    assert!(
        error
            .to_string()
            .contains("--clips requires exactly one GLB input"),
        "{error}"
    );
    fs::remove_dir_all(&dir).expect("clean up");
}

/// The worst hand twist the report gives, in degrees.
fn hand_twist(report: &str) -> f32 {
    let line = report
        .lines()
        .find(|line| {
            line.trim_start()
                .starts_with("hand twist (palm direction):")
        })
        .unwrap_or_else(|| panic!("no hand twist line:\n{report}"));
    line.split("worst ")
        .nth(1)
        .and_then(|rest| rest.split('°').next())
        .and_then(|number| number.parse().ok())
        .unwrap_or_else(|| panic!("{line}"))
}

#[test]
fn the_report_shows_hand_twist_where_fingers_show_it() {
    let skin = rig(
        engine_with_fingers,
        Shape {
            roll: 0.4,
            ..T_POSE
        },
    );
    let source = Model {
        clips: vec![source_clip(&skin, "walk")],
        skin: Some(skin),
        ..source_model()
    };
    // The same palms at rest under other bone rolls: no twist between the rigs.
    let same = run(
        &source,
        &target_model(
            camel_with_fingers,
            Shape {
                roll: -1.1,
                ..T_POSE
            },
            30,
        ),
    )
    .expect("retarget");
    let worst = hand_twist(&same.report);
    assert!(worst < 0.01, "{worst}°\n{}", same.report);
    let summary = super::summary(&same);
    assert!(summary.contains(", hand twist 0.00°, "), "{summary}");
    // Palms facing down at rest instead of back: retargeting keeps that difference in every
    // frame, and the report shows it.
    let turned = run(
        &source,
        &target_model(
            camel_with_fingers,
            Shape {
                palm: std::f32::consts::FRAC_PI_2,
                ..T_POSE
            },
            30,
        ),
    )
    .expect("retarget");
    let worst = hand_twist(&turned.report);
    assert!(
        (80.0..100.0).contains(&worst),
        "{worst}°\n{}",
        turned.report
    );
    // Without fingers there is nothing to see twist by, and the report says so.
    let plain = run(&source_model(), &target_model(camel_style, T_POSE, 30)).expect("retarget");
    assert!(
        plain.report.contains(
            "hand twist: not checked (needs the index and the little or ring finger mapped in both rigs)"
        ),
        "{}",
        plain.report
    );
    let summary = super::summary(&plain);
    assert!(summary.contains(", hand twist not checked, "), "{summary}");
}

#[test]
fn a_segment_a_few_millimetres_long_does_not_tilt_its_bone() {
    // The target's spine starts 3 mm to the side of its hips: a direction made of noise.
    let mut target = target_model(camel_style, T_POSE, 30);
    let skin = target.skin.as_mut().expect("skin");
    let spine = bone(skin, "Spine") as usize;
    skin.bones[spine].rest.translation = Vec3::new(0.003, 0.0, 0.0);
    skin.joints = Skin::inverse_binds_from_bones(&skin.bones);
    let out = run(&source_model(), &target).expect("retarget");
    assert!(
        out.report.contains(
            "note: hips: Hips to Spine is 3.0 mm at rest in the target, under 1% of the leg length; it keeps its rest relation to its parent"
        ),
        "{}",
        out.report
    );
    // At the first frame the source stands at rest, so the hips must too.
    let skin = target.skin.as_ref().expect("skin");
    let hips = bone(skin, "Hips");
    let mut local = super::solve::Local::rest(skin);
    local.sample(skin, &out.model.clips[0], super::solve::Position(0, 0, 0.0));
    let angle = turn(
        local.rotations[hips as usize],
        skin.bones[hips as usize].rest.rotation,
    );
    assert!(
        angle < 0.01,
        "hips turned {angle}° from rest at the first frame"
    );
}

#[test]
fn rotation_keys_stay_in_one_hemisphere_from_rest() {
    // The source turns its left forearm almost a full turn about its own axis, so the keys
    // cross into the other hemisphere, and writes every other key with the opposite sign:
    // the same rotations, as a careless exporter might store them.
    let mut source = source_model();
    let skin = source.skin.clone().expect("skin");
    let forearm = bone(&skin, "lowerarm_l");
    let rest = skin.bones[forearm as usize].rest.rotation;
    let keys = (0..FRAMES)
        .map(|frame| {
            let a = frame as f32 / (FRAMES - 1) as f32;
            let key = (rest * Quat::from_rotation_y(1.9 * std::f32::consts::PI * a)).normalize();
            if frame % 2 == 1 { -key } else { key }
        })
        .collect();
    source.clips = vec![Clip {
        name: "spin".into(),
        fps: 30,
        duration: (FRAMES - 1) as f32 / 30.0,
        sample_count: FRAMES as u32,
        tracks: vec![BoneTrack {
            bone: forearm,
            rotation: Some(Track::Samples(keys)),
            translation: None,
        }],
    }];
    source.sidecar.clips.clear();
    let target = target_model(
        camel_style,
        Shape {
            roll: -1.1,
            ..T_POSE
        },
        30,
    );
    let out = run(&source, &target).expect("retarget");
    let skin = target.skin.as_ref().expect("skin");
    let mut checked = Vec::new();
    for track in &out.model.clips[0].tracks {
        let Some(Track::Samples(keys)) = &track.rotation else {
            continue;
        };
        let name = &skin.bones[track.bone as usize].name;
        let rest = skin.bones[track.bone as usize].rest.rotation;
        assert!(rest.dot(keys[0]) >= 0.0, "{name}: first key");
        for (frame, pair) in keys.windows(2).enumerate() {
            assert!(
                pair[0].dot(pair[1]) >= 0.0,
                "{name}: keys {frame} and {}",
                frame + 1
            );
        }
        checked.push(name.as_str());
    }
    assert!(checked.contains(&"LeftForeArm"), "{checked:?}");
    // The turn did go past half a turn.
    let last = &out.model.clips[0]
        .tracks
        .iter()
        .find(|track| skin.bones[track.bone as usize].name == "LeftForeArm")
        .and_then(|track| match &track.rotation {
            Some(Track::Samples(keys)) => keys.last().copied(),
            _ => None,
        })
        .expect("forearm keys");
    assert!(last.dot(skin.bones[bone(skin, "LeftForeArm") as usize].rest.rotation) < 0.0);
}

#[test]
fn a_source_under_a_scaled_z_up_root_gives_the_same_clip() {
    let source = source_model();
    let target = target_model(
        camel_style,
        Shape {
            arm_drop: 0.6,
            roll: -0.7,
            ..T_POSE
        },
        30,
    );
    let plain = run(&source, &target).expect("retarget");

    // The same rig as a Z-up tool exports it in centimetres: a root turned -90° about X at
    // scale 0.01, and every bone below it 100 times longer in its parent's units.
    let up = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    let mut skin = rig(
        engine_style,
        Shape {
            roll: 0.4,
            root: up,
            ..T_POSE
        },
    );
    let root = bone(&skin, "root") as usize;
    skin.bones[root].rest.scale = Vec3::splat(0.01);
    for bone in skin.bones.iter_mut().filter(|bone| bone.parent.is_some()) {
        bone.rest.translation *= 100.0;
    }
    skin.joints = Skin::inverse_binds_from_bones(&skin.bones);
    // The same motion: rotations below the hips are unchanged; the hips' keys are expressed
    // in the turned, scaled root's frame.
    let mut clip = source.clips[0].clone();
    let pelvis = bone(&skin, "pelvis");
    for track in clip.tracks.iter_mut().filter(|track| track.bone == pelvis) {
        if let Some(Track::Samples(keys)) = &mut track.rotation {
            for key in keys {
                *key = (up.conjugate() * *key).normalize();
            }
        }
        if let Some(Track::Samples(keys)) = &mut track.translation {
            for key in keys {
                *key = up.conjugate() * *key * 100.0;
            }
        }
    }
    let scaled = Model {
        clips: vec![clip],
        skin: Some(skin),
        ..source.clone()
    };
    let out = run(&scaled, &target).expect("retarget scaled");
    // Leg lengths, scale and facing; the hips offset is zero up to rounding in both.
    let leg_line = |report: &str| {
        report
            .lines()
            .find(|line| line.starts_with("leg length"))
            .and_then(|line| line.split("; hips").next())
            .map(str::to_owned)
    };
    assert_eq!(leg_line(&out.report), leg_line(&plain.report));
    let (a, b) = (&plain.model.clips[0], &out.model.clips[0]);
    let target_skin = target.skin.as_ref().expect("skin");
    for frame in 0..FRAMES {
        let mut expected = super::solve::Local::rest(target_skin);
        let mut actual = super::solve::Local::rest(target_skin);
        expected.sample(target_skin, a, super::solve::Position(frame, frame, 0.0));
        actual.sample(target_skin, b, super::solve::Position(frame, frame, 0.0));
        for index in 0..target_skin.bones.len() {
            let name = &target_skin.bones[index].name;
            let angle = turn(expected.rotations[index], actual.rotations[index]);
            assert!(angle < 0.01, "{name} frame {frame}: {angle}°");
            let (p, q) = (expected.translations[index], actual.translations[index]);
            assert!(p.abs_diff_eq(q, 1e-5), "{name} frame {frame}: {p:?} {q:?}");
        }
    }
    let travel =
        |out: &super::Retargeted| out.model.sidecar.clips["walk"].root_travel.expect("travel");
    assert!(travel(&plain).abs_diff_eq(travel(&out), 1e-5));
}

#[test]
fn foot_slide_is_measured_against_the_ground_during_contact() {
    // A clip whose hips slide 6 cm sideways over a contact while the legs hold still, so the
    // planted foot slides 6 cm; the source slides the same, so the report shows both.
    let mut source = source_model();
    let skin = source.skin.clone().expect("skin");
    let hips = bone(&skin, "pelvis");
    let rest = skin.bones[hips as usize].rest;
    source.clips = vec![Clip {
        name: "shuffle".into(),
        fps: 30,
        duration: 10.0 / 30.0,
        sample_count: 11,
        tracks: vec![BoneTrack {
            bone: hips,
            rotation: None,
            translation: Some(Track::Samples(
                (0..11)
                    .map(|frame| rest.translation + Vec3::new(0.006 * frame as f32, 0.0, 0.0))
                    .collect(),
            )),
        }],
    }];
    source.sidecar.clips = BTreeMap::from([(
        "shuffle".to_owned(),
        ClipMarkers {
            frames: 10,
            contacts: [("foot_l".to_owned(), vec![[0.0, 10.0]])].into(),
            ..ClipMarkers::default()
        },
    )]);
    let target = target_model(
        camel_style,
        Shape {
            size: 0.5,
            ..T_POSE
        },
        30,
    );
    let out = run(&source, &target).expect("retarget");
    let slide = &out.quality[0].1.slides[0];
    assert_eq!(slide.foot, "LeftFoot");
    assert!((slide.target - 0.03).abs() < 1e-4, "{slide:?}");
    assert!((slide.source - 0.03).abs() < 1e-4, "{slide:?}");
    assert!(
        out.report
            .contains("foot slide LeftFoot: 1 spans, worst 3.0 cm"),
        "{}",
        out.report
    );
    let height = &out.quality[0].1.height;
    assert!(height.worst < 1e-4, "{height:?}");
}

#[test]
fn a_target_with_bent_rest_knees_keeps_its_feet_on_the_ground() {
    // The source stands still in its rest pose with straight legs. The target's rest knees
    // bend, so in the source's straighter shape its legs reach lower than at rest; the hips
    // must rise by the difference or the feet sink into the ground.
    let mut source = source_model();
    source.clips = vec![Clip {
        name: "stand".into(),
        fps: 30,
        duration: 1.0 / 30.0,
        sample_count: 2,
        tracks: Vec::new(),
    }];
    source.sidecar.clips = BTreeMap::from([("stand".to_owned(), ClipMarkers::default())]);
    let target = target_model(
        camel_style,
        Shape {
            knee: 0.15,
            ..T_POSE
        },
        30,
    );
    let out = run(&source, &target).expect("retarget");
    let target_skin = target.skin.as_ref().expect("skin");
    let rest = pose(
        target_skin,
        &Clip {
            tracks: vec![],
            ..out.model.clips[0].clone()
        },
        0,
    );
    let stand = pose(target_skin, &out.model.clips[0], 0);
    for foot in ["LeftFoot", "RightFoot"] {
        let (at_rest, standing) = (
            position(&rest, bone(target_skin, foot)).y,
            position(&stand, bone(target_skin, foot)).y,
        );
        assert!(
            (standing - at_rest).abs() < 1e-4,
            "{foot}: {standing} against rest {at_rest}"
        );
    }
    assert!(out.report.contains("hips raised 6.4 cm"), "{}", out.report);
}

#[test]
fn a_rig_whose_sides_cannot_be_checked_is_flagged_when_it_turns_half_round() {
    // A mirrored rig with no toes and straight knees: nothing in its rest pose shows which way
    // it faces, so it retargets as if turned half round, and walks backward.
    let straight = Shape {
        knee: -0.02,
        ..T_POSE
    };
    let out = run(
        &source_model(),
        &target_model(mirrored_plain_style, straight, 30),
    )
    .expect("a warning, not an error");
    assert!(out.report.contains("facing turn 180°"), "{}", out.report);
    let warning = out
        .report
        .lines()
        .find(|line| {
            line.trim_start()
                .starts_with("warning: left and right could not be checked in the target")
        })
        .unwrap_or_else(|| panic!("no warning:\n{}", out.report));
    assert!(warning.contains("walks backward"), "{warning}");
    let summary = super::summary(&out);
    assert!(
        summary.ends_with(
            "; WARNING: left and right could not be checked and the facing turn is 180° (see the report)"
        ),
        "{summary}"
    );
    // Taken as named, the sides are the person's word: no warning.
    let out = run_sides(
        &source_model(),
        &target_model(mirrored_plain_style, straight, 30),
        None,
        true,
    )
    .expect("sides taken as named");
    assert!(
        !out.report.contains("warning") && out.report.contains("left and right taken as named"),
        "{}",
        out.report
    );
    // The same rig named right and facing the source's way has nothing to warn about.
    let out = run(&source_model(), &target_model(plain_style, straight, 30)).expect("retarget");
    assert!(!out.report.contains("warning"), "{}", out.report);
    assert!(!super::summary(&out).contains("WARNING"));
    // Arms crossed against the legs show without any facing cue.
    let arms = ProfileFile::from_json(
        br#"{"bones": {"upper_arm_l": "upperarm_r", "lower_arm_l": "forearm_r", "hand_l": "hand_r",
            "upper_arm_r": "upperarm_l", "lower_arm_r": "forearm_l", "hand_r": "hand_l"}}"#,
    )
    .expect("profile");
    let error = refused(
        run_with(
            &source_model(),
            &target_model(plain_style, straight, 30),
            Some(&arms),
        ),
        "crossed arms on a rig with straight knees",
    );
    assert!(
        error.contains("left and right are swapped in the arms"),
        "{error}"
    );
}

#[test]
fn a_palm_whose_fingers_share_a_head_is_not_measured() {
    let skin = rig(engine_with_fingers, T_POSE);
    let source = Model {
        clips: vec![source_clip(&skin, "walk")],
        skin: Some(skin),
        ..source_model()
    };
    // Every left finger starts at one point at the end of the hand: no palm to measure by.
    let mut target = target_model(camel_with_fingers, T_POSE, 30);
    let skin = target.skin.as_mut().expect("skin");
    let index = bone(skin, "LeftHandIndex1") as usize;
    let little = bone(skin, "LeftHandPinky1") as usize;
    skin.bones[little].rest.translation = skin.bones[index].rest.translation;
    skin.joints = Skin::inverse_binds_from_bones(&skin.bones);
    let out = run(&source, &target).expect("retarget");
    let line = out
        .report
        .lines()
        .find(|line| line.trim_start().starts_with("hand twist"))
        .unwrap_or_else(|| panic!("no hand twist line:\n{}", out.report));
    assert!(
        line.contains("(hand_r, frame")
            && line.contains(
                "hand_l not checked (the index and little finger heads are in line with the hand at rest in the target"
            ),
        "{line}"
    );
}

#[test]
fn knees_that_bend_back_a_little_do_not_refuse_a_rig() {
    // A correctly named rig with no toes whose knees sit 1 cm behind the line from hip to
    // ankle at rest, as a slightly overstraightened leg would.
    let out = run(
        &source_model(),
        &target_model(
            plain_style,
            Shape {
                knee: -0.03,
                ..T_POSE
            },
            30,
        ),
    )
    .expect("knees 1 cm behind the line");
    assert!(
        out.report.contains("target handedness not checked"),
        "{}",
        out.report
    );
    // Knees bent clearly backward, as a creature's are, are refused, and the error names the
    // option that takes the sides as named.
    let error = refused(
        run(
            &source_model(),
            &target_model(
                plain_style,
                Shape {
                    knee: -0.12,
                    ..T_POSE
                },
                30,
            ),
        ),
        "knees bent backward",
    );
    assert!(error.contains("--target-sides-as-named"), "{error}");
    let creature = target_model(
        plain_style,
        Shape {
            knee: -0.12,
            ..T_POSE
        },
        30,
    );
    let out = run_sides(&source_model(), &creature, None, true).expect("sides taken as named");
    assert!(
        out.report.contains(
            "target left and right taken as named (--target-sides-as-named), though thigh_l \
             (upper_leg_l) is on the rig's right side, judged by the way its knees bend"
        ),
        "{}",
        out.report
    );
    // The arms must still be on the legs' sides.
    let arms = ProfileFile::from_json(
        br#"{"bones": {"upper_arm_l": "upperarm_r", "lower_arm_l": "forearm_r", "hand_l": "hand_r",
            "upper_arm_r": "upperarm_l", "lower_arm_r": "forearm_l", "hand_r": "hand_l"}}"#,
    )
    .expect("profile");
    let error = refused(
        run_sides(&source_model(), &creature, Some(&arms), true),
        "arms crossed, sides taken as named",
    );
    assert!(error.contains("swapped in the arms"), "{error}");
}

/// A skinned mesh with one vertex per (bone, weight out of 255).
fn weighted(skin: &Skin, weights: &[(u32, u8)]) -> amper_assets::Mesh {
    let mut mesh = skinned_to(skin, 0);
    let vertices: Vec<amper_assets::Vertex> = weights
        .iter()
        .map(|&(bone, weight)| {
            let joint = skin
                .joints
                .iter()
                .position(|joint| joint.bone == bone)
                .expect("joint") as u8;
            amper_assets::Vertex::new(
                Vec3::ZERO,
                Vec3::Y,
                amper_client_core::glam::Vec2::ZERO,
                [joint, 0, 0, 0],
                [weight, 0, 0, 0],
            )
        })
        .collect();
    let count = vertices.len().next_multiple_of(3);
    mesh.primitives[0].indices =
        amper_assets::Indices::U16((0..count).map(|i| (i % vertices.len()) as u16).collect());
    mesh.primitives[0].vertices = vertices;
    mesh
}

#[test]
fn a_stray_vertex_does_not_decide_which_bone_skins() {
    let mut skin = rig(camel_style, T_POSE);
    let reach = skin.bones[bone(&skin, "LeftHand") as usize]
        .rest
        .translation;
    let extra = add_bone(&mut skin, "mixamorig:LeftHand", "LeftForeArm", reach);
    let hand = bone(&skin, "LeftHand");
    let mut target = target_model(camel_style, T_POSE, 30);
    target.skin = Some(skin.clone());
    // One vertex at 1/255 on the extra hand and nothing on the other: neither really skins.
    target.meshes = vec![weighted(&skin, &[(extra, 1)])];
    let error = refused(run(&source_model(), &target), "one stray vertex");
    assert!(
        error.contains("hand_l: LeftHand and mixamorig:LeftHand both match"),
        "{error}"
    );
    // The hand skins three vertices fully and the extra bone one at 1/255: the hand wins.
    target.meshes = vec![weighted(
        &skin,
        &[(hand, 255), (hand, 255), (hand, 255), (extra, 1)],
    )];
    let out = run(&source_model(), &target).expect("the hand carries the weight");
    assert!(
        out.report
            .contains("target hand_l: chose LeftHand, which carries"),
        "{}",
        out.report
    );
    // Both carry a fair share: nothing tells them apart.
    target.meshes = vec![weighted(&skin, &[(hand, 255), (hand, 255), (extra, 255)])];
    let error = refused(run(&source_model(), &target), "both skin");
    assert!(error.contains("both skin vertices"), "{error}");
}

/// A scratch folder for tests that write files, removed by the caller.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch/tool-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn map_args(args: &[&std::path::Path]) -> Vec<String> {
    std::iter::once("map".to_owned())
        .chain(args.iter().map(|arg| arg.to_string_lossy().into_owned()))
        .collect()
}

#[test]
fn map_writes_a_profile_to_edit_for_a_rig_it_refuses() {
    let dir = scratch("retarget-map");
    let flag = |text: &'static str| std::path::Path::new(text);
    // A mirrored rig: the written profile holds the automatic mapping, names as found.
    let glb = dir.join("mirrored.glb");
    fs::write(&glb, skeleton_glb(&rig(mirrored_camel_style, T_POSE))).expect("write glb");
    let profile = dir.join("mirrored.bones.json");
    let error = super::run(&map_args(&[&glb, flag("--write-profile"), &profile]))
        .expect_err("mirrored")
        .to_string();
    assert!(error.contains("left and right are swapped"), "{error}");
    let written =
        ProfileFile::from_json(&fs::read(&profile).expect("profile written")).expect("profile");
    assert_eq!(
        written.bones["upper_leg_l"].as_deref(),
        Some("LeftUpLeg"),
        "{written:?}"
    );
    // Mapping every left and right bone the other way round, as the error says, settles it.
    let swapped: BTreeMap<&String, &Option<String>> = written
        .bones
        .keys()
        .map(|canonical| (canonical, &written.bones[&other_side(canonical)]))
        .collect();
    let fixed = dir.join("fixed.bones.json");
    fs::write(
        &fixed,
        serde_json::to_vec(&serde_json::json!({ "bones": swapped })).expect("json"),
    )
    .expect("write profile");
    super::run(&map_args(&[&glb, flag("--profile"), &fixed]))
        .expect("mapped by the swapped profile");
    // A rig named right whose knees bend backward is refused until the sides are taken as
    // named.
    let glb = dir.join("creature.glb");
    let creature = Shape {
        knee: -0.12,
        ..T_POSE
    };
    fs::write(&glb, skeleton_glb(&rig(plain_style, creature))).expect("write glb");
    let error = super::run(&map_args(&[&glb]))
        .expect_err("knees bent backward")
        .to_string();
    assert!(error.contains("pass --sides-as-named"), "{error}");
    super::run(&map_args(&[&glb, flag("--sides-as-named")])).expect("sides taken as named");

    // Two parallel arm chains: the error says to map the whole chain, and a profile that maps
    // only the hand is told the same.
    let mut skin = rig(camel_style, T_POSE);
    let at = |skin: &Skin, name: &str| skin.bones[bone(skin, name) as usize].rest.translation;
    let (arm, forearm, hand) = (
        at(&skin, "LeftArm"),
        at(&skin, "LeftForeArm"),
        at(&skin, "LeftHand"),
    );
    add_bone(&mut skin, "DEF-LeftArm", "LeftShoulder", arm);
    add_bone(&mut skin, "DEF-LeftForeArm", "DEF-LeftArm", forearm);
    add_bone(&mut skin, "DEF-LeftHand", "DEF-LeftForeArm", hand);
    let glb = dir.join("tie.glb");
    fs::write(&glb, skeleton_glb(&skin)).expect("write glb");
    let profile = dir.join("tie.bones.json");
    let error = super::run(&map_args(&[&glb, flag("--write-profile"), &profile]))
        .expect_err("tie")
        .to_string();
    assert!(
        error.contains("hand_l: LeftHand and DEF-LeftHand both match")
            && error.contains("lower_arm_l, upper_arm_l, shoulder_l"),
        "{error}"
    );
    let written =
        ProfileFile::from_json(&fs::read(&profile).expect("profile written")).expect("profile");
    assert_eq!(written.bones["hand_l"].as_deref(), Some("LeftHand"));
    let hand_only =
        ProfileFile::from_json(br#"{"bones": {"hand_l": "DEF-LeftHand"}}"#).expect("profile");
    let error = map_rig(&skin, None, Some(&hand_only), CHECK)
        .expect_err("one bone of the chain")
        .to_string();
    assert!(
        error.contains("is not below") && error.contains("map the whole chain"),
        "{error}"
    );
    let chain = ProfileFile::from_json(
        br#"{"bones": {"hand_l": "DEF-LeftHand", "lower_arm_l": "DEF-LeftForeArm", "upper_arm_l": "DEF-LeftArm"}}"#,
    )
    .expect("profile");
    map_rig(&skin, None, Some(&chain), CHECK).expect("the whole chain mapped");

    // Two bones with one name cannot be told apart by a profile: rename one.
    let mut skin = rig(camel_style, T_POSE);
    let reach = at(&skin, "LeftHand");
    add_bone(&mut skin, "LeftHand", "LeftForeArm", reach);
    let error = map_rig(&skin, None, None, CHECK)
        .expect_err("two bones named LeftHand")
        .to_string();
    assert!(
        error.contains("two bones are named LeftHand") && error.contains("rename"),
        "{error}"
    );
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn load_time_profiles_match_offline_and_cache_by_rig() {
    let source = source_model();
    let target = target_model(
        camel_style,
        Shape {
            arm_drop: 0.7,
            roll: 0.3,
            size: 0.8,
            ..T_POSE
        },
        60,
    );
    let profile = |model: &Model| {
        let skin = model.skin.as_ref().unwrap();
        super::profile::profile_json(skin, &auto_map(skin, None).unwrap()).unwrap()
    };
    let expected = run(&source, &target).unwrap().model;
    let mut set =
        amper_assets::RetargetSet::new(&source, Some(profile(&source).as_bytes())).unwrap();
    let json = profile(&target);
    let bind = |set: &mut amper_assets::RetargetSet, target: &Model| {
        let result = set.bind(target, Some(json.as_bytes())).unwrap();
        assert_eq!(result.clips, expected.clips);
        assert_eq!(result.sidecar, expected.sidecar);
        result.clips.as_ptr()
    };
    assert_eq!(bind(&mut set, &target), bind(&mut set, &target));
    assert!(target.clips.is_empty());
    // The exported map can be edited for names the automatic matcher cannot infer.
    let unusual = target_model(odd_hand_style, T_POSE, 30);
    let mut edited: serde_json::Value = serde_json::from_str(&profile(&source)).unwrap();
    edited["bones"]["hand_l"] = "manus_l".into();
    edited["bones"]["hand_r"] = "manus_r".into();
    let edited = edited.to_string();
    assert!(set.bind(&unusual, None).is_err());
    let parsed = ProfileFile::from_json(edited.as_bytes()).unwrap();
    let offline = run_with(&source, &unusual, Some(&parsed)).unwrap();
    assert_eq!(
        set.bind(&unusual, Some(edited.as_bytes())).unwrap().clips,
        offline.model.clips
    );
    let mut conflict = target.clone();
    conflict.clips.push(expected.clips[0].clone());
    assert!(set.bind(&conflict, None).is_err());
    let error = set
        .bind(&target, Some(br#"{"bones":{"hips":"missing"}}"#))
        .expect_err("a cached target still validates the profile")
        .to_string();
    assert!(
        error.contains("retarget target") && error.contains("hips") && error.contains("missing"),
        "{error}"
    );

    // Change only the rest transform, keeping the joint table and names intact.
    let mut rerolled = target.clone();
    let skin = rerolled.skin.as_mut().unwrap();
    let arm = bone(skin, camel_style("lower_arm_l").unwrap());
    skin.bones[arm as usize].rest.rotation *= Quat::from_rotation_y(0.25);
    let solved = set.bind(&rerolled, None).unwrap();
    assert_ne!(solved.clips, expected.clips);
    assert_eq!(solved.clips, run(&source, &rerolled).unwrap().model.clips);
    let different = target_model(
        camel_style,
        Shape {
            size: 0.6,
            ..T_POSE
        },
        30,
    );
    assert_eq!(
        set.bind(&different, None).unwrap().clips,
        run(&source, &different).unwrap().model.clips
    );
}

#[test]
fn retargeted_asset_survives_sync_without_changing_other_registrations() {
    use amper_anim::Anim;
    use amper_assets::{Assets, RetargetSet};
    use amper_client_core::DataRoot;
    let source = source_model();
    let target = target_model(camel_style, T_POSE, 30);
    let packed = write_zpak(&target, 1, &TexturePacking::default()).unwrap();
    let mut assets = Assets::new(DataRoot::new("."));
    let id = assets
        .request_path(DataPath::from_bytes("target.zpak", packed, 0), None, false)
        .unwrap();
    // wall-clock: hang guard for the asynchronous decoder.
    let start = std::time::Instant::now();
    while !assets.model_complete(id) {
        assets.poll(|_| {});
        assert!(assets.error(id).is_none(), "{:?}", assets.error(id));
        // wall-clock: hang guard for the asynchronous decoder.
        assert!(start.elapsed().as_secs() < 60);
        std::thread::yield_now();
    }
    let mut anim = Anim::with_capacity(1);
    anim.sync_assets(&assets, |_, e| panic!("{e}"));
    assert!(anim.clip(id, "walk").is_none());
    let mut set = RetargetSet::new(&source, None).unwrap();
    anim.register_retargeted(&assets, id, &mut set, None)
        .unwrap();
    anim.sync_assets(&assets, |_, e| panic!("{e}"));
    assert!(anim.clip(id, "walk").is_some());
    assert!(assets.model(id).unwrap().clips.is_empty());
    let mut other = Anim::with_capacity(1);
    other.sync_assets(&assets, |_, e| panic!("{e}"));
    assert!(other.clip(id, "walk").is_none());
}
