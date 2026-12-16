#[allow(dead_code)]
mod fixtures {
    use amper_assets::{
        AnimSidecar, Bone, BoneTrack, Clip, ClipMarkers, Marker, Model, Skin, Track, Trs,
    };
    use glam::{EulerRot, Quat, Vec3};
    include!("rigs.rs");

    pub(super) fn models() -> (Model, [(Model, Names, f32); 2]) {
        let mut source = source_model();
        let skin = source.skin.as_ref().unwrap();
        // The solver stress fixture moves both feet throughout its contact markers.
        // Give this in-place example alternating support and a stationary pelvis.
        let walk = &mut source.clips[0];
        walk.tracks
            .retain(|track| skin.bones[track.bone as usize].name != "pelvis");
        let markers = source.sidecar.clips.get_mut("walk").unwrap();
        markers.root_travel = None;
        markers.cycle_speed = None;
        for track in &mut walk.tracks {
            let bone = &skin.bones[track.bone as usize];
            if ["thigh", "calf", "foot", "ball"]
                .iter()
                .any(|part| bone.name.starts_with(part))
                && let Some(Track::Samples(keys)) = &mut track.rotation
            {
                let peak = keys[FRAMES - 1];
                for (frame, key) in keys.iter_mut().enumerate() {
                    let t = if bone.name.ends_with("_l") {
                        (frame as f32 - 4.) / 6.
                    } else {
                        frame as f32 / 5.
                    }
                    .clamp(0., 1.);
                    *key = bone.rest.rotation.slerp(peak, 4. * t * (1. - t));
                }
            }
        }
        let mut reach = source_clip(skin, "reach");
        reach.tracks.retain(|track| {
            let name = &skin.bones[track.bone as usize].name;
            name.contains("arm") || name.starts_with("spine") || name == "head"
        });
        // Start with a raised hand and unwind the upper-body gesture.
        for track in &mut reach.tracks {
            if let Some(Track::Samples(keys)) = &mut track.rotation {
                keys.reverse();
            }
        }
        source.clips.push(reach);
        (
            source,
            [
                (
                    target_model(
                        camel_style,
                        Shape {
                            roll: 0.25,
                            arm_drop: 0.65,
                            ..T_POSE
                        },
                        30,
                    ),
                    camel_style,
                    1.,
                ),
                (
                    target_model(
                        plain_style,
                        Shape {
                            roll: -0.3,
                            size: 0.8,
                            arm_drop: 0.35,
                            ..T_POSE
                        },
                        60,
                    ),
                    plain_style,
                    0.8,
                ),
            ],
        )
    }
}

fn profile(model: &amper_assets::Model) -> String {
    let skin = model.skin.as_ref().unwrap();
    profile_json(skin, &auto_map(skin, None).unwrap()).unwrap()
}

fn parts(
    size: f32,
    row: usize,
    rest: impl Fn(&str) -> Vec3,
    mut part: impl FnMut(&str, &str, Vec3, Vec3, f32, Vec3),
) {
    let accent = if row == 0 {
        Vec3::new(72., 221., 211.)
    } else {
        Vec3::new(255., 166., 81.)
    };
    let pale = Vec3::new(220., 231., 244.);
    let dark = Vec3::new(102., 129., 160.);
    let up = Vec3::Y * size;
    part(
        "hips",
        "chest",
        rest("hips") - up * 0.09,
        rest("chest") + up * 0.16,
        0.17,
        accent,
    );
    part(
        "hips",
        "hips",
        rest("hips") - up * 0.14,
        rest("hips") + up * 0.12,
        0.157,
        dark,
    );
    part(
        "chest",
        "head",
        rest("chest"),
        rest("head") + up * 0.045,
        0.065,
        dark,
    );
    part(
        "head",
        "head",
        rest("head") - up * 0.055,
        rest("head") + up * 0.195,
        0.105,
        pale,
    );
    for side in ["l", "r"] {
        let role = |name| format!("{name}_{side}");
        let shoulder = role("upper_arm");
        part(
            "chest",
            "chest",
            rest("chest") + up * 0.03,
            rest(&shoulder) + up * 0.015,
            0.074,
            accent,
        );
        for (from, to, radius, color) in [
            ("upper_arm", "lower_arm", 0.065, accent),
            ("lower_arm", "hand", 0.05, pale),
            ("upper_leg", "lower_leg", 0.084, dark),
            ("lower_leg", "foot", 0.061, pale),
        ] {
            let joint = role(from);
            let a = rest(&joint);
            let b = rest(&role(to));
            let extension = (b - a).normalize() * size * 0.045;
            part(&joint, &joint, a - extension, b + extension, radius, color);
        }
        let hand = role("hand");
        part(
            &hand,
            &hand,
            rest(&hand) - up * 0.06,
            rest(&hand) + up * 0.06,
            0.054,
            accent,
        );
        let foot = role("foot");
        part(
            &foot,
            &foot,
            rest(&foot) + Vec3::Z * size * 0.055,
            rest(&foot) - size * Vec3::new(0., 0.06, 0.18),
            0.064,
            accent,
        );
    }
}
