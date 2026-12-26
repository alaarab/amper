//! A figure with legs, arms, a tail and fingers, and graphs that use every pass over its pose.

use amper_assets::{
    AnimSidecar, Bone, BoneTrack, Clip, ClipMarkers, Joint, Marker, Model, Skin, Socket, Track, Trs,
};
use glam::{Mat4, Quat, Vec3};

const FINGERS: u32 = 40;

/// Every bone has a socket of its own name and a skin joint. `kink` turns the rest pose a little,
/// so that two figures differ in every transform.
pub fn figure(kink: f32) -> Model {
    let named = [
        ("root", None, Vec3::ZERO),
        ("pelvis", Some(0), Vec3::Y),
        ("spine_01", Some(1), Vec3::Y * 0.2),
        ("spine_02", Some(2), Vec3::Y * 0.2),
        ("neck", Some(3), Vec3::Y * 0.2),
        ("head", Some(4), Vec3::Y * 0.1),
        ("arm_l", Some(3), Vec3::new(0.2, 0.1, 0.0)),
        ("hand_l", Some(6), Vec3::X * 0.5),
        ("arm_r", Some(3), Vec3::new(-0.2, 0.1, 0.0)),
        ("hand_r", Some(8), Vec3::X * -0.5),
        ("thigh_l", Some(1), Vec3::X * 0.1),
        ("calf_l", Some(10), Vec3::Y * -0.45),
        ("foot_l", Some(11), Vec3::Y * -0.45),
        ("ball_l", Some(12), Vec3::Z * 0.15),
        ("thigh_r", Some(1), Vec3::X * -0.1),
        ("calf_r", Some(14), Vec3::Y * -0.45),
        ("foot_r", Some(15), Vec3::Y * -0.45),
        ("ball_r", Some(16), Vec3::Z * 0.15),
        ("tail_01", Some(1), Vec3::Z * -0.2),
        ("tail_02", Some(18), Vec3::Z * -0.2),
    ];
    let bone = |name: String, parent, translation| Bone {
        name,
        parent,
        rest: Trs {
            translation,
            rotation: Quat::from_rotation_x(kink),
            scale: Vec3::ONE,
        },
    };
    let mut bones: Vec<_> = named
        .into_iter()
        .map(|(name, parent, at)| bone(name.into(), parent, at))
        .collect();
    let first = bones.len() as u32;
    for i in 0..FINGERS {
        // Ten fingers of four bones, half of them on each hand.
        let parent = match i % 4 {
            0 => [7, 9][(i / 20) as usize],
            _ => first + i - 1,
        };
        let at = Vec3::new(0.03, 0.01 * (i % 5) as f32, 0.0);
        bones.push(bone(format!("finger_{i}"), Some(parent), at));
    }
    let swing = |bone, x: f32, z: f32| BoneTrack {
        bone,
        translation: None,
        rotation: Some(Track::Samples(
            [0.0, 1.0, 0.0, -1.0, 0.0]
                .map(|at| Quat::from_rotation_x(at * x) * Quat::from_rotation_z(at * z))
                .to_vec(),
        )),
    };
    let clip = |name: &str, tracks| Clip {
        name: name.into(),
        fps: 10,
        duration: 0.4,
        sample_count: 5,
        tracks,
    };
    let mut run = vec![
        swing(10, 0.6, 0.0),
        swing(11, 0.3, 0.0),
        swing(14, -0.6, 0.0),
        swing(15, -0.3, 0.0),
        swing(3, 0.1, 0.2),
        BoneTrack {
            bone: 1,
            translation: Some(Track::Samples(
                [1.0, 0.95, 1.0, 0.95, 1.0].map(|y| Vec3::Y * y).to_vec(),
            )),
            rotation: None,
        },
    ];
    run.extend((first..first + FINGERS).map(|bone| swing(bone, 0.1, 0.3)));
    let wave = vec![swing(6, 0.2, 1.0), swing(7, 0.5, 0.4), swing(2, 0.1, 0.1)];
    let mut sidecar = AnimSidecar {
        fps: 10,
        ..Default::default()
    };
    sidecar.clips.insert(
        "run".into(),
        ClipMarkers {
            frames: 4,
            looped: true,
            cycle_speed: Some(3.0),
            contacts: [
                ("foot_l".into(), vec![[0.0, 2.0]]),
                ("foot_r".into(), vec![[2.0, 4.0]]),
            ]
            .into(),
            events: vec![Marker {
                name: "step".into(),
                frame: 1.0,
            }],
            ..Default::default()
        },
    );
    Model {
        skin: Some(Skin {
            sockets: bones
                .iter()
                .enumerate()
                .map(|(i, bone)| Socket {
                    name: bone.name.clone(),
                    bone: i as u32,
                })
                .collect(),
            joints: (0..bones.len() as u32)
                .map(|bone| Joint {
                    bone,
                    inverse_bind: Mat4::from_rotation_y(bone as f32),
                })
                .collect(),
            bones,
        }),
        sidecar,
        clips: vec![
            clip("stand", vec![swing(3, 0.02, 0.0)]),
            clip("run", run),
            clip("wave", wave),
        ],
        ..Default::default()
    }
}

/// A graph for the figure. It always has the spring preset "tail" and the lean preset "lean".
/// The low bits of `parts` add: a look chain, a look that eases, layers above the first (two driven
/// and two that play a clip mirrored), and the turn of the pelvis against the direction of travel.
/// The fifth takes the feet away.
pub fn graph(parts: u32) -> String {
    let on = |bit: u32| parts & (1 << bit) != 0;
    let look = if on(0) {
        format!(
            r#""look":{{"chain":["spine_02","neck","head"],"shares":[1,1,2],"max_deg":60,"half_life":{}}},"#,
            if on(1) { 0.05 } else { 0.0 }
        )
    } else {
        String::new()
    };
    let layers = if on(2) {
        r#",{"name":"upper","timeline":"rig","mask":"upper","driven":true},
            {"name":"extra","timeline":"rig","driven":true,"additive":true},
            {"name":"other_side","timeline":"rig","mask":"upper","states":{"wave":{"loop":true,
                "variants":{"foot_l":["missing"],"foot_r":"wave"},"pick":"planted_foot"}}},
            {"name":"other_change","timeline":"rig","mask":"upper","additive":true,
             "states":{"run":{"loop":true,
                "variants":{"foot_l":["missing"],"foot_r":"run"},"pick":"planted_foot"}}}"#
    } else {
        ""
    };
    let warp = if on(3) {
        r#","orient_warp":{"param":"move_angle","max_deg":60}"#
    } else {
        ""
    };
    let feet = !on(4);
    format!(
        r#"{{"graph":"figure",
        "params":{{"speed":"f32","accel":"f32","move_angle":"f32","turn_angle":"f32"}},
        "masks":{{"upper":{{"root":"spine_01"}}}},
        "foot_lock":{{"enabled":{feet}}},
        {look}
        "springs":{{"tail":{{"chains":[
            {{"joints":["tail_01","tail_02"],"stiffness":60,"damping":3,"gravity":[0,-9.8,0],"drag":0.5,"bend":40}},
            {{"joints":["neck"],"stiffness":90,"damping":5,"drag":0.5,"bend":20}}]}}}},
        "lean":{{"lean":{{"Bob":0.17,"Sway":0.11,"Chest":21,"StopPitch":18,"StopTime":0.39,
            "StopReach":0.21,"StartReach":0.16}}}},
        "layers":[{{"name":"base","timeline":"world","states":{{
            "idle":{{"clip":"stand","loop":true}},
            "start":{{"fallback":"procedural_start"}},
            "run":{{"clip":"run","loop":true,"speed_warp":true,"terrain":true{warp}}},
            "stop":{{"fallback":"procedural_stop"}},
            "turn":{{"fallback":"procedural_pivot"}}}},
          "transitions":[
            {{"from":"idle","to":"start","when":"speed > 0.5","blend":0.1}},
            {{"from":"start","to":"run","when":"speed > 1.5","blend":0.1}},
            {{"from":"start","to":"idle","when":"speed < 0.2","blend":0.1}},
            {{"from":"run","to":"stop","when":"speed < 0.2","blend":0.1}},
            {{"from":"stop","to":"idle","when":"speed < 0.1","blend":0.2}},
            {{"from":"stop","to":"run","when":"speed > 0.5","blend":0.1}},
            {{"from":"idle","to":"turn","when":"abs(turn_angle) > 30","blend":0.1}},
            {{"from":"turn","to":"idle","when":"abs(turn_angle) < 10","blend":0.1}}]}}{layers}]}}"#
    )
}
