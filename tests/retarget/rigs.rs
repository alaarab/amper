// Shared synthetic humanoids for the CLI, runtime loader and playback proof.
/// Roles in parent-before-child order, with the role each hangs from.
const ROLES: &[(&str, Option<&str>)] = &[
    ("root", None),
    ("hips", Some("root")),
    ("spine", Some("hips")),
    ("spine_mid", Some("spine")),
    ("chest", Some("spine_mid")),
    ("neck", Some("chest")),
    ("head", Some("neck")),
    ("shoulder_l", Some("chest")),
    ("upper_arm_l", Some("shoulder_l")),
    ("lower_arm_l", Some("upper_arm_l")),
    ("twist_l", Some("lower_arm_l")),
    ("hand_l", Some("lower_arm_l")),
    ("index_l", Some("hand_l")),
    ("little_l", Some("hand_l")),
    ("shoulder_r", Some("chest")),
    ("upper_arm_r", Some("shoulder_r")),
    ("lower_arm_r", Some("upper_arm_r")),
    ("twist_r", Some("lower_arm_r")),
    ("hand_r", Some("lower_arm_r")),
    ("index_r", Some("hand_r")),
    ("little_r", Some("hand_r")),
    ("upper_leg_l", Some("hips")),
    ("lower_leg_l", Some("upper_leg_l")),
    ("foot_l", Some("lower_leg_l")),
    ("toes_l", Some("foot_l")),
    ("upper_leg_r", Some("hips")),
    ("lower_leg_r", Some("upper_leg_r")),
    ("foot_r", Some("lower_leg_r")),
    ("toes_r", Some("foot_r")),
];

/// A rig's bone names by role; `None` leaves the bone out.
type Names = fn(&str) -> Option<&'static str>;

fn engine_style(role: &str) -> Option<&'static str> {
    Some(match role {
        "root" => "root",
        "hips" => "pelvis",
        "spine" => "spine_01",
        "spine_mid" => "spine_02",
        "chest" => "spine_03",
        "neck" => "neck_01",
        "head" => "head",
        "shoulder_l" => "clavicle_l",
        "upper_arm_l" => "upperarm_l",
        "lower_arm_l" => "lowerarm_l",
        "twist_l" => "lowerarm_twist_01_l",
        "hand_l" => "hand_l",
        "shoulder_r" => "clavicle_r",
        "upper_arm_r" => "upperarm_r",
        "lower_arm_r" => "lowerarm_r",
        "twist_r" => "lowerarm_twist_01_r",
        "hand_r" => "hand_r",
        "upper_leg_l" => "thigh_l",
        "lower_leg_l" => "calf_l",
        "foot_l" => "foot_l",
        "toes_l" => "ball_l",
        "upper_leg_r" => "thigh_r",
        "lower_leg_r" => "calf_r",
        "foot_r" => "foot_r",
        "toes_r" => "ball_r",
        _ => return None,
    })
}

fn camel_style(role: &str) -> Option<&'static str> {
    Some(match role {
        "root" => "Armature",
        "hips" => "Hips",
        "spine" => "Spine",
        "spine_mid" => "Spine1",
        "chest" => "Spine2",
        "neck" => "Neck",
        "head" => "Head",
        "shoulder_l" => "LeftShoulder",
        "upper_arm_l" => "LeftArm",
        "lower_arm_l" => "LeftForeArm",
        "twist_l" => "LeftForeArmTwist",
        "hand_l" => "LeftHand",
        "shoulder_r" => "RightShoulder",
        "upper_arm_r" => "RightArm",
        "lower_arm_r" => "RightForeArm",
        "twist_r" => "RightForeArmTwist",
        "hand_r" => "RightHand",
        "upper_leg_l" => "LeftUpLeg",
        "lower_leg_l" => "LeftLeg",
        "foot_l" => "LeftFoot",
        "toes_l" => "LeftToeBase",
        "upper_leg_r" => "RightUpLeg",
        "lower_leg_r" => "RightLeg",
        "foot_r" => "RightFoot",
        "toes_r" => "RightToeBase",
        _ => return None,
    })
}

/// No shoulders, no middle spine bone, no neck, no toes and no twist bones.
fn plain_style(role: &str) -> Option<&'static str> {
    Some(match role {
        "root" => "root",
        "hips" => "hips",
        "spine" => "spine",
        "chest" => "chest",
        "head" => "head",
        "upper_arm_l" => "upperarm_l",
        "lower_arm_l" => "forearm_l",
        "hand_l" => "hand_l",
        "upper_arm_r" => "upperarm_r",
        "lower_arm_r" => "forearm_r",
        "hand_r" => "hand_r",
        "upper_leg_l" => "thigh_l",
        "lower_leg_l" => "shin_l",
        "foot_l" => "foot_l",
        "upper_leg_r" => "thigh_r",
        "lower_leg_r" => "shin_r",
        "foot_r" => "foot_r",
        _ => return None,
    })
}

/// Engine-style names with an index and a little finger on each hand.
fn engine_with_fingers(role: &str) -> Option<&'static str> {
    match role {
        "index_l" => Some("index_01_l"),
        "little_l" => Some("pinky_01_l"),
        "index_r" => Some("index_01_r"),
        "little_r" => Some("pinky_01_r"),
        _ => engine_style(role),
    }
}

fn camel_with_fingers(role: &str) -> Option<&'static str> {
    match role {
        "index_l" => Some("LeftHandIndex1"),
        "little_l" => Some("LeftHandPinky1"),
        "index_r" => Some("RightHandIndex1"),
        "little_r" => Some("RightHandPinky1"),
        _ => camel_style(role),
    }
}

/// `role`'s other side: `hand_l` for `hand_r`.
fn other_side(role: &str) -> String {
    if let Some(stem) = role.strip_suffix("_l") {
        format!("{stem}_r")
    } else if let Some(stem) = role.strip_suffix("_r") {
        format!("{stem}_l")
    } else {
        role.to_owned()
    }
}

/// Engine-style names with left and right swapped, as a viewer-side naming would have them.
fn mirrored_engine_style(role: &str) -> Option<&'static str> {
    engine_style(&other_side(role))
}

fn mirrored_camel_style(role: &str) -> Option<&'static str> {
    camel_style(&other_side(role))
}

fn mirrored_plain_style(role: &str) -> Option<&'static str> {
    plain_style(&other_side(role))
}

#[derive(Clone, Copy)]
struct Shape {
    /// The arms' angle below horizontal at rest: 0 is a T-pose, 45° an A-pose.
    arm_drop: f32,
    size: f32,
    /// Each bone's roll about its own axis is this times a per-bone factor.
    roll: f32,
    /// The whole rig turned about +Y.
    facing: f32,
    /// How far forward the knees sit at rest; a bent-knee rest pose has its feet higher.
    knee: f32,
    /// The root bone's rest rotation; a Z-up export's root is -90° about X.
    root: Quat,
    /// How far the fingers are turned about the arm's axis at rest: 0 has the palms facing
    /// back, a quarter turn has them facing down.
    palm: f32,
}

const T_POSE: Shape = Shape {
    arm_drop: 0.0,
    size: 1.0,
    roll: 0.0,
    facing: 0.0,
    knee: 0.0,
    root: Quat::IDENTITY,
    palm: 0.0,
};

fn head(role: &str, shape: Shape) -> Vec3 {
    let (cos, sin) = (shape.arm_drop.cos(), shape.arm_drop.sin());
    let arm =
        |side: f32, reach: f32| Vec3::new(side * (0.18 + reach * cos), 1.5 - reach * sin, 0.0);
    let leg = |side: f32, y: f32, z: f32| Vec3::new(side * 0.1, y, z);
    // A finger head beside the hand's axis, turned about the arm by the palm angle.
    let finger = |side: f32, reach: f32, z: f32| {
        let along = Vec3::new(side * cos, -sin, 0.0);
        arm(side, reach) + Quat::from_axis_angle(along, shape.palm) * Vec3::new(0.0, 0.0, z)
    };
    // The rigs face -Z (toes and knees forward), so their left side is at -X.
    let side = if role.ends_with("_l") { -1.0 } else { 1.0 };
    let base = match role.trim_end_matches("_l").trim_end_matches("_r") {
        "root" => Vec3::ZERO,
        "hips" => Vec3::new(0.0, 1.0, 0.0),
        "spine" => Vec3::new(0.0, 1.1, 0.01),
        "spine_mid" => Vec3::new(0.0, 1.25, 0.0),
        "chest" => Vec3::new(0.0, 1.4, -0.01),
        "neck" => Vec3::new(0.0, 1.55, 0.0),
        "head" => Vec3::new(0.0, 1.65, 0.02),
        "shoulder" => Vec3::new(side * 0.05, 1.5, 0.0),
        "upper_arm" => arm(side, 0.0),
        "lower_arm" => arm(side, 0.28),
        "twist" => arm(side, 0.4),
        "hand" => arm(side, 0.53),
        "index" => finger(side, 0.61, -0.03),
        "little" => finger(side, 0.60, 0.03),
        "upper_leg" => leg(side, 0.95, 0.0),
        "lower_leg" => leg(side, 0.52, -0.02 - shape.knee),
        "foot" => leg(side, 0.1, 0.0),
        "toes" => leg(side, 0.02, -0.12),
        other => panic!("unknown role {other}"),
    };
    Quat::from_rotation_y(shape.facing) * (base * shape.size)
}

/// The roles a bone's direction points at, first present wins.
fn aims(role: &str) -> &'static [&'static str] {
    match role {
        "hips" => &["spine"],
        "spine" => &["spine_mid", "chest", "neck", "head"],
        "spine_mid" => &["chest", "neck", "head"],
        "chest" => &["neck", "head"],
        "neck" => &["head"],
        "shoulder_l" => &["upper_arm_l"],
        "upper_arm_l" => &["lower_arm_l"],
        "lower_arm_l" => &["hand_l"],
        "shoulder_r" => &["upper_arm_r"],
        "upper_arm_r" => &["lower_arm_r"],
        "lower_arm_r" => &["hand_r"],
        "upper_leg_l" => &["lower_leg_l"],
        "lower_leg_l" => &["foot_l"],
        "foot_l" => &["toes_l"],
        "upper_leg_r" => &["lower_leg_r"],
        "lower_leg_r" => &["foot_r"],
        "foot_r" => &["toes_r"],
        _ => &[],
    }
}

/// Builds a skin whose bones point along their local +Y, as Blender exports them, each
/// rolled about that axis by its own amount.
fn rig(names: Names, shape: Shape) -> Skin {
    let present: Vec<&str> = ROLES
        .iter()
        .map(|(role, _)| *role)
        .filter(|role| names(role).is_some())
        .collect();
    let mut bones: Vec<Bone> = Vec::new();
    let mut globals: Vec<(Quat, Vec3)> = Vec::new();
    for (index, role) in present.iter().enumerate() {
        let mut parent = ROLES.iter().find(|(r, _)| r == role).expect("role").1;
        while let Some(p) = parent
            && names(p).is_none()
        {
            parent = ROLES.iter().find(|(r, _)| *r == p).expect("role").1;
        }
        let position = head(role, shape);
        let direction = aims(role)
            .iter()
            .find(|aim| names(aim).is_some())
            .map(|aim| head(aim, shape) - position)
            .unwrap_or_else(|| {
                let side = if role.ends_with("_r") { "_r" } else { "_l" };
                match role.trim_end_matches(side) {
                    "hand" | "twist" => {
                        head(&format!("hand{side}"), shape)
                            - head(&format!("lower_arm{side}"), shape)
                    }
                    "toes" => Quat::from_rotation_y(shape.facing) * Vec3::NEG_Z,
                    _ => Vec3::Y,
                }
            })
            .normalize();
        let roll = shape.roll * (0.2 + 0.37 * index as f32);
        let rotation = if *role == "root" {
            shape.root
        } else {
            Quat::from_rotation_arc(Vec3::Y, direction) * Quat::from_rotation_y(roll)
        };
        let parent_index = parent.map(|p| present.iter().position(|r| *r == p).expect("parent"));
        let (local_rotation, local_translation) = match parent_index {
            Some(p) => {
                let (parent_rotation, parent_position) = globals[p];
                (
                    (parent_rotation.conjugate() * rotation).normalize(),
                    parent_rotation.conjugate() * (position - parent_position),
                )
            }
            None => (rotation, position),
        };
        globals.push((rotation, position));
        bones.push(Bone {
            name: names(role).expect("present").to_owned(),
            parent: parent_index.map(|p| p as u32),
            rest: Trs {
                translation: local_translation,
                rotation: local_rotation,
                scale: Vec3::ONE,
            },
        });
    }
    let joints = Skin::inverse_binds_from_bones(&bones);
    Skin {
        bones,
        joints,
        sockets: Vec::new(),
    }
}

fn bone(skin: &Skin, name: &str) -> u32 {
    skin.bones
        .iter()
        .position(|bone| bone.name == name)
        .unwrap_or_else(|| panic!("no bone {name}")) as u32
}

const FRAMES: usize = 11;

/// A clip on an engine-style rig that moves every limb, the spine, the head and the hips,
/// and turns a twist bone the targets do not map.
fn source_clip(skin: &Skin, name: &str) -> Clip {
    let motion: &[(&str, [f32; 3])] = &[
        ("pelvis", [0.2, 0.15, -0.1]),
        ("spine_01", [0.3, 0.2, -0.1]),
        ("spine_02", [-0.2, 0.1, 0.2]),
        ("spine_03", [0.15, -0.25, 0.1]),
        ("neck_01", [0.1, 0.3, 0.0]),
        ("head", [0.4, -0.3, 0.1]),
        ("clavicle_l", [0.0, 0.1, 0.2]),
        ("upperarm_l", [0.8, 0.4, -1.0]),
        ("lowerarm_l", [1.2, 0.1, 0.0]),
        ("lowerarm_twist_01_l", [0.0, 0.7, 0.0]),
        ("hand_l", [0.3, 0.6, -0.2]),
        ("upperarm_r", [-0.5, 0.2, 0.7]),
        ("lowerarm_r", [0.9, 0.0, 0.1]),
        ("hand_r", [-0.2, 0.4, 0.3]),
        ("thigh_l", [0.6, -0.1, 0.1]),
        ("calf_l", [-0.7, 0.0, 0.0]),
        ("foot_l", [0.3, 0.1, 0.0]),
        ("thigh_r", [-0.9, 0.1, 0.2]),
        ("calf_r", [1.1, 0.0, 0.05]),
        ("foot_r", [-0.4, 0.0, 0.1]),
        ("ball_r", [0.5, 0.0, 0.0]),
    ];
    let mut tracks: Vec<BoneTrack> = motion
        .iter()
        .map(|(name, angles)| {
            let index = bone(skin, name);
            let rest = skin.bones[index as usize].rest;
            let samples = (0..FRAMES)
                .map(|frame| {
                    let a = frame as f32 / (FRAMES - 1) as f32;
                    let delta = Quat::from_euler(
                        EulerRot::XYZ,
                        angles[0] * a,
                        angles[1] * a,
                        angles[2] * a,
                    );
                    (rest.rotation * delta).normalize()
                })
                .collect();
            let translation = (*name == "pelvis").then(|| {
                Track::Samples(
                    (0..FRAMES)
                        .map(|frame| {
                            let a = frame as f32 / (FRAMES - 1) as f32;
                            rest.translation + Vec3::new(0.06 * a, -0.05 * a, 0.03 * a)
                        })
                        .collect(),
                )
            });
            BoneTrack {
                bone: index,
                rotation: Some(Track::Samples(samples)),
                translation,
            }
        })
        .collect();
    tracks.sort_by_key(|track| track.bone);
    Clip {
        name: name.to_owned(),
        fps: 30,
        duration: (FRAMES - 1) as f32 / 30.0,
        sample_count: FRAMES as u32,
        tracks,
    }
}

fn walk_markers() -> ClipMarkers {
    ClipMarkers {
        tracks: Vec::new(),
        frames: (FRAMES - 1) as u32,
        looped: true,
        root_travel: Some(Vec3::new(0.2, 0.0, -1.0)),
        cycle_speed: Some(3.0),
        contacts: [
            ("foot_l".to_owned(), vec![[0.0, 4.0]]),
            ("ball_r".to_owned(), vec![[5.0, 10.0]]),
        ]
        .into(),
        events: vec![
            Marker {
                name: "footstep_l".into(),
                frame: 0.0,
            },
            Marker {
                name: "footstep_r".into(),
                frame: 5.5,
            },
        ],
        strike: Some([2.0, 3.0]),
        run_phase: Some(0.25),
    }
}

fn source_model() -> Model {
    let skin = rig(
        engine_style,
        Shape {
            roll: 0.4,
            ..T_POSE
        },
    );
    Model {
        clips: vec![source_clip(&skin, "walk")],
        sidecar: AnimSidecar {
            feet: Some(["foot_l".into(), "foot_r".into()]),
            toes: Some(["ball_l".into(), "ball_r".into()]),
            clips: [("walk".to_owned(), walk_markers())].into(),
            ..AnimSidecar::default()
        },
        skin: Some(skin),
        ..Model::default()
    }
}

fn target_model(names: Names, shape: Shape, fps: u16) -> Model {
    Model {
        skin: Some(rig(names, shape)),
        sidecar: AnimSidecar {
            fps,
            ..AnimSidecar::default()
        },
        ..Model::default()
    }
}
