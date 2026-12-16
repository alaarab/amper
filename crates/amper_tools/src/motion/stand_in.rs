//! The unit the engine's own motion gate measures. It is built in code, so the gate runs with no game export.

use amper_assets::{
    AnimSidecar, Bone, BoneTrack, Clip, ClipMarkers, Joint, Model, Skin, Track, Trs,
};
use amper_client_core::glam::{Mat4, Quat, Vec3};

pub(super) const UNIT: &str = "dummy";
pub(super) const UPPER_CLIP: &str = "wave_{unit}";
pub(super) const GRAPH: &[u8] = include_bytes!("../../../../tests/motion/stand-in.json");
pub(super) const GATES: &str = include_str!("../../../../tests/motion/stand-in-gates.json");

/// A body with two feet and two toes, an idle, a stride with a 3 m/s cycle and an upper-body clip.
pub(super) fn model() -> Model {
    let bone = |name: &str, parent, translation| Bone {
        name: name.into(),
        parent,
        rest: Trs {
            translation,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        },
    };
    let clip = |name: &str, magnitude| Clip {
        name: name.into(),
        fps: 10,
        duration: 0.2,
        sample_count: 3,
        tracks: vec![BoneTrack {
            bone: 1,
            rotation: None,
            translation: Some(Track::Samples(vec![
                Vec3::X,
                Vec3::X + Vec3::Y * magnitude,
                Vec3::X,
            ])),
        }],
    };
    Model {
        skin: Some(Skin {
            bones: vec![
                bone("body", None, Vec3::ZERO),
                bone("left", Some(0), Vec3::X),
                bone("right", Some(0), Vec3::NEG_X),
                bone("left_tip", Some(1), Vec3::Z),
                bone("right_tip", Some(2), Vec3::Z),
            ],
            joints: vec![Joint {
                bone: 0,
                inverse_bind: Mat4::IDENTITY,
            }],
            sockets: vec![],
        }),
        sidecar: AnimSidecar {
            feet: Some(["left".into(), "right".into()]),
            toes: Some(["left_tip".into(), "right_tip".into()]),
            clips: [(
                "stride".into(),
                ClipMarkers {
                    looped: true,
                    cycle_speed: Some(3.0),
                    ..ClipMarkers::default()
                },
            )]
            .into(),
            ..AnimSidecar::default()
        },
        clips: vec![
            clip("breathe", 0.0),
            clip("stride", 0.1),
            clip("wave_dummy", 0.2),
        ],
        ..Model::default()
    }
}
