//! Transforms, sockets and palettes always follow from the pose a rig ends a frame with, whatever
//! wrote to it. With AMPER_POSE_RECORD set to a file, the test also writes one number for each run
//! there, or compares with the numbers if the file exists: run it on two versions of the engine to
//! see whether they pose alike to the last bit.
#![allow(clippy::disallowed_methods)]

mod figure;

use amper_anim::{
    Anim, GraphId, Play, Pose, PoseEdit, PoseHooks, RigConfig, RigId, Skeleton, UpdateRate,
};
use amper_assets::ModelId;
use amper_client_core::{DataPath, Error, FrameTime, PaletteArena, Sockets, Timelines};
use glam::{Affine3A, Mat4, Quat, Vec3};

const MODEL: ModelId = ModelId(0);
const RIGS: usize = 6;

/// Small numbers that look random and are the same on every machine.
struct Dice(u32);

impl Dice {
    fn roll(&mut self, sides: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % sides
    }
    fn number(&mut self) -> f32 {
        self.roll(2001) as f32 / 1000.0 - 1.0
    }
    fn vector(&mut self) -> Vec3 {
        Vec3::new(self.number(), self.number(), self.number())
    }
}

/// Edits some poses in each of the ways a game can, and gives some feet a floor.
struct Game {
    dice: Dice,
}

impl PoseHooks for Game {
    fn ground_height(&mut self, _: RigId, ball: Vec3) -> Option<f32> {
        (self.dice.roll(4) > 0).then(|| 0.05 * (ball.x + ball.z).sin())
    }
    fn edit_pose(&mut self, edit: &mut PoseEdit<'_>) {
        let bone = self.dice.roll(edit.skeleton.bone_count() as u32) as usize;
        let turn = Quat::from_scaled_axis(self.dice.vector() * 0.3);
        match self.dice.roll(5) {
            0 => edit.rotations_mut()[bone] = turn,
            1 => edit.translations_mut()[bone] += self.dice.vector() * 0.05,
            2 => edit.pose_mut().rotations[bone] = turn,
            _ => {}
        }
    }
}

struct Unit {
    rig: RigId,
    root: Affine3A,
    evaluated: Affine3A,
    model_space: bool,
    every_frame: bool,
}

fn bits(matrix: Mat4) -> [u32; 16] {
    matrix.to_cols_array().map(f32::to_bits)
}

fn whole(skeleton: &Skeleton, pose: &Pose, root: Affine3A) -> Vec<Mat4> {
    let mut out = vec![Mat4::IDENTITY; skeleton.bone_count()];
    skeleton.globals(pose, Mat4::from(root), &mut out);
    out
}

/// Demands that sockets stand where the pose puts their bones. Takes every fifth, others each frame.
fn assert_sockets(anim: &Anim, unit: &Unit, asset: &amper_assets::Model, frame: u64) {
    let (skeleton, _) = anim.rig_skeleton(unit.rig).expect("a bound rig");
    let pose = anim.pose(unit.rig).expect("a bound rig");
    let globals = whole(skeleton, pose, unit.evaluated);
    // Between evaluations the pose moves with its root.
    let carry = (!unit.model_space && unit.root != unit.evaluated)
        .then(|| Mat4::from(unit.root * unit.evaluated.inverse()));
    let bones = &asset.skin.as_ref().expect("a skin").bones;
    for (bone, global) in bones
        .iter()
        .zip(globals)
        .skip(frame as usize % 5)
        .step_by(5)
    {
        let socket = anim.socket_id(&bone.name).expect("a socket per bone");
        let found = anim.socket(unit.rig, socket).expect("a socket");
        let wanted = Affine3A::from_mat4(carry.map_or(global, |carry| carry * global));
        assert_eq!(
            bits(Mat4::from(found)),
            bits(Mat4::from(wanted)),
            "{} of {:?}",
            bone.name,
            unit.rig
        );
    }
}

fn mix(digest: &mut u64, word: u32) {
    *digest = (*digest ^ u64::from(word)).wrapping_mul(0x100_0000_01b3);
}

fn load(anim: &mut Anim, parts: u32) -> Result<GraphId, Error> {
    anim.load_graph(
        &DataPath::from_bytes("figure.json", figure::graph(parts).into_bytes(), 0),
        &Default::default(),
    )
}

fn play(seed: u32) -> Result<u64, Error> {
    let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9) | 1);
    let parts = seed % 32;
    let reloads = seed >= 32;
    let mut asset = figure::figure(0.0);
    let bones = asset.skin.as_ref().expect("a skin").bones.len();
    let mut anim = Anim::with_capacity(RIGS);
    anim.register_model(MODEL, &asset)?;
    let graph = load(&mut anim, parts)?;
    let mut units: Vec<Unit> = (0..RIGS)
        .map(|i| {
            let model_space = i == RIGS - 1;
            let rig = anim.add_rig(
                MODEL,
                graph,
                &RigConfig {
                    springs: (dice.roll(2) > 0).then(|| "tail".into()),
                    lean: (dice.roll(3) > 0).then(|| "lean".into()),
                    look: dice.roll(4) > 0,
                    model_space,
                    ..Default::default()
                },
            );
            let every_frame = i != 1;
            if !every_frame {
                anim.rig(rig).set_update_rate(UpdateRate::Quarter);
            }
            Unit {
                rig,
                root: Affine3A::IDENTITY,
                evaluated: Affine3A::IDENTITY,
                model_space,
                every_frame,
            }
        })
        .collect();
    assert_eq!(anim.binding_error(MODEL, graph), None);
    let params = ["speed", "accel", "move_angle", "turn_angle"].map(|name| anim.param(graph, name));
    let layers = ["upper", "extra"].map(|name| anim.layer(graph, name));
    let mut game = Game {
        dice: Dice(seed | 0x8000_0000),
    };
    let mut clocks = Timelines::new(RIGS);
    let mut palettes = PaletteArena::new(RIGS, bones);
    let mut digest = 0xcbf2_9ce4_8422_2325;
    let mut speed = 0.0;
    for frame in 0..90_u64 {
        if frame == 60 && reloads {
            // A reload in the middle: every rig gets a new pose of another figure.
            asset = figure::figure(0.1);
            anim.register_model(MODEL, &asset)?;
        }
        if frame % 15 == 0 {
            speed = [0.0, 0.0, 1.0, 3.0, 5.0][dice.roll(5) as usize];
            for unit in &units {
                let values = [speed, 0.0, dice.number() * 90.0, dice.number() * 90.0];
                for (param, value) in params.into_iter().zip(values) {
                    anim.rig(unit.rig).set_param(param, value);
                }
                let target = (dice.roll(3) > 0).then(|| dice.vector() * 5.0);
                anim.rig(unit.rig).look_at(target, dice.number().abs());
                anim.rig(unit.rig)
                    .set_ground([(dice.roll(3) == 0).then(|| 0.1 * dice.number()), None]);
                for layer in layers.into_iter().flatten() {
                    let clip = anim.clip(MODEL, ["wave", "run"][dice.roll(2) as usize]);
                    match dice.roll(3) {
                        0 => anim.rig(unit.rig).stop(layer, 0.1),
                        _ => anim.rig(unit.rig).play(
                            layer,
                            clip.expect("a clip"),
                            &Play {
                                looped: true,
                                ..Default::default()
                            },
                        ),
                    }
                }
            }
        }
        for (i, unit) in units.iter_mut().enumerate() {
            anim.rig(unit.rig).set_param(params[1], speed - 2.0);
            // Larger, mirrored and stretched figures stand beside the plain ones.
            let scale = [
                Vec3::ONE,
                Vec3::ONE,
                Vec3::splat(1.7),
                Vec3::new(-1.0, 1.0, 1.0),
            ]
            .get(i)
            .copied()
            .unwrap_or(Vec3::new(1.0, 1.2, 0.9));
            unit.root = Affine3A::from_scale_rotation_translation(
                scale,
                Quat::from_rotation_y(i as f32 + frame as f32 * 0.02),
                Vec3::new(i as f32 * 3.0, 0.0, speed * frame as f32 / 60.0),
            );
            anim.rig(unit.rig).set_root(unit.root);
            // Asked before this frame's update, a socket has last frame's pose at the new root.
            // Rigs that were just bound again have no place yet.
            if unit.every_frame && !(frame == 0 || frame == 60 && reloads) {
                assert_sockets(&anim, unit, &asset, frame);
            }
        }
        let time = FrameTime {
            index: frame,
            now: frame as f64 / 60.0,
            dt: 1.0 / 60.0,
            real_dt: 1.0 / 60.0,
            fixed: true,
        };
        clocks.begin(time);
        let hooks = (!seed.is_multiple_of(3)).then_some(&mut game as &mut dyn PoseHooks);
        anim.update_with_hooks(time, &clocks, &mut palettes, hooks);
        clocks.end_frame();
        for unit in &mut units {
            if unit.every_frame {
                unit.evaluated = if unit.model_space {
                    Affine3A::IDENTITY
                } else {
                    unit.root
                };
                assert_sockets(&anim, unit, &asset, frame);
                let (skeleton, _) = anim.rig_skeleton(unit.rig).expect("a bound rig");
                let pose = anim.pose(unit.rig).expect("a bound rig");
                let (_, joints, _) = palettes.published_joints(unit.rig).expect("a palette");
                let globals = whole(skeleton, pose, unit.evaluated);
                for (joint, (found, global)) in skeleton
                    .skin()
                    .joints
                    .iter()
                    .zip(joints.iter().zip(&globals))
                {
                    assert_eq!(bits(*found), bits(*global * joint.inverse_bind));
                }
            }
            let pose = anim.pose(unit.rig).expect("a bound rig");
            for value in pose.translations.iter().flat_map(|t| t.to_array()) {
                mix(&mut digest, value.to_bits());
            }
            for value in pose.rotations.iter().flat_map(|r| r.to_array()) {
                mix(&mut digest, value.to_bits());
            }
            let (_, joints, _) = palettes.published_joints(unit.rig).expect("a palette");
            for value in joints.iter().flat_map(|joint| joint.to_cols_array()) {
                mix(&mut digest, value.to_bits());
            }
            let motion = anim.motion(unit.rig).expect("a bound rig");
            for byte in format!("{motion:?}").bytes() {
                mix(&mut digest, byte.into());
            }
        }
        for byte in format!("{:?}", anim.events()).bytes() {
            mix(&mut digest, byte.into());
        }
    }
    Ok(digest)
}

#[test]
fn every_transform_follows_from_the_pose_over_random_graphs() -> Result<(), Error> {
    let mut record = String::new();
    for seed in 0..64 {
        record += &format!("{seed} {:016x}\n", play(seed)?);
    }
    if let Some(path) = std::env::var_os("AMPER_POSE_RECORD") {
        match std::fs::read_to_string(&path) {
            Ok(before) => {
                let differ: Vec<_> = before
                    .lines()
                    .zip(record.lines())
                    .filter(|(a, b)| a != b)
                    .collect();
                assert!(
                    before.len() == record.len() && differ.is_empty(),
                    "{differ:?}"
                );
            }
            Err(_) => std::fs::write(&path, &record)?,
        }
    }
    Ok(())
}
