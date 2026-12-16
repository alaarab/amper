//! Single-threaded pose and IK budget workload.
#![allow(clippy::disallowed_methods)]

use std::hint::black_box;
use std::time::Instant;

use amper_anim::{Anim, LayerId, OverlaySample, Play, PoseEdit, PoseHooks, RigConfig, Skeleton};
use amper_assets::{
    AnimSidecar, Bone, BoneTrack, Clip, ClipMarkers, Joint, Model, ModelId, Skin, Track, Trs,
};
use amper_client_core::{AnimEvent, DataPath, Error, FrameTime, PaletteArena, Timelines};
use glam::{Affine3A, Mat4, Quat, Vec3};

const RIGS: usize = 36;
const JOINTS: usize = 59;
const WARMUP: usize = 240;
const FRAMES: usize = 1_200;
const DT: f32 = 1.0 / 60.0;
const FPS: u16 = 30;
const GRAPH: &[u8] = br#"{
  "graph":"anim_bench", "params":{"moving":"bool","speed":"f32","move_angle":"f32"},
  "masks":{"upper":{"root":"spine_02"}},
  "foot_lock":{"enabled":true,"ease":0.065},
  "layers":[
    {"name":"base","timeline":"world",
     "states":{
       "idle":{"clip":"idle","loop":true,"idle":true},
       "locomotion":{"blend1d":{"param":"speed","points":[[1.5,"walk"],[3.5,"run"]]},
                     "loop":true,"contacts":true,"speed_warp":true,
                     "orient_warp":{"param":"move_angle","max_deg":35}}
     },
     "transitions":[
       {"from":"idle","to":"locomotion","when":"moving","blend":0.15},
       {"from":"locomotion","to":"idle","when":"!moving","blend":0.15}]},
    {"name":"upper","timeline":"rig","mask":"upper","driven":true}
  ]
}"#;

fn add_bone(bones: &mut Vec<Bone>, name: String, parent: Option<u32>, translation: Vec3) -> u32 {
    let index = bones.len() as u32;
    bones.push(Bone {
        name,
        parent,
        rest: Trs {
            translation,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        },
    });
    index
}

fn fixture() -> Result<Model, Error> {
    let mut bones = Vec::with_capacity(JOINTS);
    let root = add_bone(&mut bones, "root".into(), None, Vec3::ZERO);
    let mut parent = root;
    for (name, height) in [
        ("pelvis", 0.94),
        ("spine_01", 0.14),
        ("spine_02", 0.14),
        ("chest", 0.14),
        ("neck", 0.14),
        ("head", 0.12),
    ] {
        parent = add_bone(&mut bones, name.into(), Some(parent), Vec3::Y * height);
    }

    for (side, sign) in [("l", -1.0), ("r", 1.0)] {
        for (chain, start) in [
            (
                [
                    ("thigh", Vec3::new(0.12 * sign, 0.0, 0.0)),
                    ("calf", Vec3::new(0.0, -0.44, 0.08)),
                    ("foot", Vec3::new(0.0, -0.44, -0.08)),
                    ("ball", Vec3::new(0.0, -0.06, 0.15)),
                ]
                .as_slice(),
                1,
            ),
            (
                [
                    ("clavicle", Vec3::new(0.08 * sign, 0.09, 0.0)),
                    ("upperarm", Vec3::X * (0.13 * sign)),
                    ("forearm", Vec3::X * (0.29 * sign)),
                    ("hand", Vec3::X * (0.25 * sign)),
                ]
                .as_slice(),
                4,
            ),
        ] {
            let mut parent = start;
            for &(name, offset) in chain {
                parent = add_bone(&mut bones, format!("{name}_{side}"), Some(parent), offset);
            }
        }
        let hand = bones.len() as u32 - 1;
        for finger in 0..5 {
            let mut parent = hand;
            for segment in 0..3 {
                let offset = if segment == 0 {
                    Vec3::new(0.06 * sign, 0.0, 0.02 * (finger as f32 - 2.0))
                } else {
                    Vec3::X * (0.025 * sign)
                };
                parent = add_bone(
                    &mut bones,
                    format!("finger{finger}_{segment}_{side}"),
                    Some(parent),
                    offset,
                );
            }
        }
        for (name, ancestor, offset) in [
            ("thigh_twist", "thigh", Vec3::NEG_Y * 0.22),
            ("arm_twist", "upperarm", Vec3::X * (0.14 * sign)),
            ("forearm_twist", "forearm", Vec3::X * (0.12 * sign)),
        ] {
            let name_to_find = format!("{ancestor}_{side}");
            let index = bones
                .iter()
                .position(|bone| bone.name == name_to_find)
                .unwrap();
            add_bone(
                &mut bones,
                format!("{name}_{side}"),
                Some(index as u32),
                offset,
            );
        }
    }
    assert_eq!(bones.len(), JOINTS);

    let mut skin = Skin {
        bones,
        sockets: vec![],
        joints: vec![],
    };
    let skeleton = Skeleton::from_skin(&skin)?;
    let mut globals = [Mat4::IDENTITY; JOINTS];
    skeleton.globals(
        &amper_anim::Pose::rest(&skeleton),
        Mat4::IDENTITY,
        &mut globals,
    );
    skin.joints = globals
        .iter()
        .enumerate()
        .map(|(bone, global)| Joint {
            bone: bone as u32,
            inverse_bind: global.inverse(),
        })
        .collect();

    let mut sidecar = AnimSidecar {
        fps: FPS,
        ..Default::default()
    };
    let clips = [
        ("idle", 1.4, 0.025, None),
        ("walk", 1.0, 0.32, Some(1.5)),
        ("run", 0.7, 0.56, Some(3.5)),
        ("guard", 1.2, 0.25, None),
    ]
    .into_iter()
    .map(|(name, seconds, amplitude, speed)| {
        let frames = (seconds * f32::from(FPS)).round() as u32;
        let mut metadata = ClipMarkers {
            frames,
            looped: true,
            cycle_speed: speed,
            ..Default::default()
        };
        if speed.is_some() {
            let half = frames as f32 * 0.5;
            metadata.contacts.insert("foot_l".into(), vec![[0.0, half]]);
            metadata
                .contacts
                .insert("foot_r".into(), vec![[half, frames as f32]]);
        }
        sidecar.clips.insert(name.into(), metadata);
        let tracks = skin
            .bones
            .iter()
            .enumerate()
            .skip(1)
            .map(|(bone, joint)| {
                let side = if joint.name.ends_with("_r") {
                    -1.0
                } else {
                    1.0
                };
                let scale = if joint.name.starts_with("thigh_") && !joint.name.contains("twist") {
                    1.0
                } else if joint.name.starts_with("calf_") {
                    -0.65
                } else {
                    0.12 + 0.02 * (bone % 5) as f32
                };
                let phase =
                    |frame: u32| std::f32::consts::TAU * (frame % frames) as f32 / frames as f32;
                BoneTrack {
                    bone: bone as u32,
                    translation: (bone == 1).then(|| {
                        Track::Samples(
                            (0..=frames)
                                .map(|frame| {
                                    joint.rest.translation
                                        + Vec3::Y * (0.03 * amplitude * (2.0 * phase(frame)).cos())
                                })
                                .collect(),
                        )
                    }),
                    rotation: Some(Track::Samples(
                        (0..=frames)
                            .map(|frame| {
                                Quat::from_rotation_x(side * scale * amplitude * phase(frame).sin())
                            })
                            .collect(),
                    )),
                }
            })
            .collect();
        Clip {
            name: name.into(),
            fps: FPS,
            duration: frames as f32 / f32::from(FPS),
            sample_count: frames + 1,
            tracks,
        }
    })
    .collect();
    Ok(Model {
        skin: Some(skin),
        sidecar,
        clips,
        ..Default::default()
    })
}

struct Hooks {
    base: LayerId,
    arm: usize,
    chest: usize,
    transitions: usize,
    blends: usize,
    overlays: usize,
}

impl PoseHooks for Hooks {
    fn sample_overlay(&mut self, sample: &mut OverlaySample<'_>) {
        self.overlays += usize::from(sample.set_time(self.arm, sample.seconds + 0.08));
    }

    fn edit_pose(&mut self, edit: &mut PoseEdit<'_>) {
        let base = edit.layer(self.base).expect("locomotion layer");
        self.transitions += usize::from(base.previous().is_some());
        self.blends += usize::from(base.blend().len() == 2);
        edit.translations_mut()[self.chest].z += 0.012;
    }
}

fn percentile(values: &mut [f64], percent: usize) -> f64 {
    values.sort_unstable_by(f64::total_cmp);
    values[(values.len() * percent).div_ceil(100) - 1]
}

fn report(name: &str, values: &mut [f64]) {
    let p50 = percentile(values, 50);
    let p99 = percentile(values, 99);
    println!("{name}: p50 {p50:.3} ms, p99 {p99:.3} ms");
}

fn main() -> Result<(), Error> {
    let mut profiled = false;
    let mut verify = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--profile" => profiled = true,
            "--verify" => verify = true,
            _ => return Err(format!("unknown option {arg} (use --profile or --verify)").into()),
        }
    }

    let model = fixture()?;
    let model_id = ModelId(0);
    let mut anim = Anim::with_capacity(RIGS);
    anim.register_model(model_id, &model)?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("anim_bench.json", GRAPH, 0),
        &Default::default(),
    )?;
    anim.validate_graph(model_id, graph)?;
    let overlay = anim.layer(graph, "upper").expect("overlay layer");
    let guard = anim.clip(model_id, "guard").expect("overlay clip");
    let speed = anim.param(graph, "speed");
    let moving = anim.param(graph, "moving");
    let angle = anim.param(graph, "move_angle");
    let rigs: [_; RIGS] = std::array::from_fn(|i| {
        let rig = anim.add_rig(model_id, graph, &RigConfig::default());
        anim.rig(rig).play(
            overlay,
            guard,
            &Play {
                blend: 0.15,
                looped: true,
                start: i as f32 * 0.029,
                ..Play::default()
            },
        );
        rig
    });
    let (skeleton, _) = anim.rig_skeleton(rigs[0]).expect("bound skeleton");
    let mut hooks = Hooks {
        base: anim.layer(graph, "base").expect("base layer"),
        arm: skeleton.find("upperarm_r").expect("right arm"),
        chest: skeleton.find("chest").expect("chest"),
        transitions: 0,
        blends: 0,
        overlays: 0,
    };

    let mut positions = [Vec3::ZERO; RIGS];
    let mut timelines = Timelines::new(RIGS);
    let mut palettes = PaletteArena::new(RIGS, JOINTS);
    let mut totals = Vec::with_capacity(FRAMES);
    let mut stages: [Vec<f64>; 3] = std::array::from_fn(|_| Vec::with_capacity(FRAMES));
    let mut contacts = 0;
    let mut fingerprint = 0xcbf2_9ce4_8422_2325_u64;

    for index in 0..WARMUP + FRAMES {
        let frame = FrameTime {
            index: index as u64,
            now: (index + 1) as f64 * f64::from(DT),
            dt: DT,
            real_dt: DT,
            fixed: true,
        };
        timelines.begin(frame);
        for (i, (&rig, position)) in rigs.iter().zip(&mut positions).enumerate() {
            let cycle = (index + 11 * i) % 211;
            let active = cycle < 177;
            let pace = if active {
                1.8 + 0.1 * (i % 14) as f32
            } else {
                0.0
            };
            let heading: f32 = if i % 2 == 0 { 18.0 } else { -18.0 };
            let travel = Quat::from_rotation_y(heading.to_radians()) * Vec3::Z;
            *position += travel * (pace * DT);
            let mut rig = anim.rig(rig);
            rig.set_root(Affine3A::from_translation(
                *position + Vec3::X * i as f32 * 2.0,
            ));
            rig.set_param(moving, f32::from(u8::from(active)));
            rig.set_param(speed, pace);
            rig.set_param(angle, heading);
            rig.set_ground([Some(0.02), Some(0.03)]);
        }

        let elapsed = if profiled {
            let stats = anim.update_profiled(frame, &timelines, &mut palettes, Some(&mut hooks));
            assert_eq!(stats.rigs, RIGS);
            if index >= WARMUP {
                for (stage, ms) in
                    stages
                        .iter_mut()
                        .zip([stats.sample_ms, stats.blend_ms, stats.ik_ms])
                {
                    stage.push(ms);
                }
            }
            stats.total_ms
        } else {
            let started = Instant::now();
            anim.update_with_hooks(frame, &timelines, &mut palettes, Some(&mut hooks));
            started.elapsed().as_secs_f64() * 1_000.0
        };
        black_box(palettes.matrices());
        timelines.end_frame();
        if index >= WARMUP {
            totals.push(elapsed);
            contacts += anim
                .events()
                .iter()
                .filter(|event| matches!(event, AnimEvent::FootContact { .. }))
                .count();
        }
        if verify {
            for matrix in palettes.matrices() {
                for value in matrix.to_cols_array() {
                    fingerprint =
                        (fingerprint ^ u64::from(value.to_bits())).wrapping_mul(0x100_0000_01b3);
                }
            }
        }
    }

    assert!(rigs.iter().all(|&rig| palettes.base(rig).is_some()));
    assert_eq!(hooks.overlays, RIGS * (WARMUP + FRAMES));
    assert!(hooks.transitions > 0 && hooks.blends > 0 && contacts > 0);
    println!("{RIGS} rigs × {JOINTS} joints, {FRAMES} frames after {WARMUP} warm-up frames");
    report("update", &mut totals);
    if profiled {
        for (name, values) in ["sample", "blend", "IK"].into_iter().zip(&mut stages) {
            report(name, values);
        }
    }
    println!("{contacts} measured foot contacts");
    if verify {
        println!("palette fingerprint {fingerprint:016x}");
    }
    Ok(())
}
