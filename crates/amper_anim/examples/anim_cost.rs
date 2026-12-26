//! What 200 figures of 60 bones cost per frame, without a GPU. `scripts/anim-cost.sh` runs this
//! file on two versions of the engine and compares them.
#![allow(clippy::disallowed_methods, unsafe_code)]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    f32::consts::TAU,
    hint::black_box,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Instant,
};

use amper_anim::{Anim, Play, PoseEdit, PoseHooks, RigConfig, RigId};
use amper_assets::{
    AnimSidecar, Bone, BoneTrack, Clip, ClipMarkers, Joint, Model, ModelId, Skin, Track, Trs,
};
use amper_client_core::{AnimEvent, DataPath, Error, FrameTime, PaletteArena, Timelines};
use glam::{Affine3A, Mat4, Quat, Vec3};

const MODEL: ModelId = ModelId(0);
const RIGS: usize = 200;
const BONES: usize = 60;
/// Every figure starts within the first 40 frames, so that their steps spread over the time.
const WARMUP: usize = 180;
const FRAMES: usize = 600;
const DT: f32 = 1.0 / 60.0;
const FPS: u16 = 30;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static ALLOCATED: AtomicU64 = AtomicU64::new(0);

struct Counting;

fn count(bytes: usize) {
    ALLOCATIONS.fetch_add(1, Relaxed);
    ALLOCATED.fetch_add(bytes as u64, Relaxed);
}

// SAFETY: every call is forwarded to System as it came, and the counters do not allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size);
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[derive(Clone, Copy, PartialEq)]
enum Case {
    /// One looped clip.
    Clip,
    /// The clip, and feet that lock to the ground.
    Feet,
    /// Feet on ground the game gives, lean, an edit by the game, springs and a look target.
    All,
    /// The clip, an upper-body layer above it and another one that plays its clip mirrored.
    Layers,
}

impl Case {
    fn name(self) -> &'static str {
        match self {
            Self::Clip => "clip",
            Self::Feet => "feet",
            Self::All => "all",
            Self::Layers => "layers",
        }
    }

    fn graph(self) -> String {
        let feet = matches!(self, Self::Feet | Self::All);
        let terrain = self == Self::All;
        let more = if terrain {
            r#""look":{"chain":["spine_02","neck","head"],"shares":[1,1,2],"max_deg":60,"half_life":0.05},
            "springs":{"tail":{"chains":[
                {"joints":["tail_01","tail_02"],"stiffness":60,"damping":3,"gravity":[0,-9.8,0],"drag":0.5,"bend":40}]}},
            "lean":{"lean":{"Bob":0.17,"Sway":0.11,"Chest":21,"StopPitch":18,"StopTime":0.39,
                "StopReach":0.21,"StartReach":0.16}},"#
        } else {
            ""
        };
        let layers = if self == Self::Layers {
            r#",{"name":"upper","timeline":"rig","mask":"upper","driven":true},
                {"name":"other_side","timeline":"rig","mask":"upper","states":{"guard":{"loop":true,
                    "variants":{"foot_l":["missing"],"foot_r":"guard"},
                    "pick":"planted_foot","pick_param":"lead"}}}"#
        } else {
            ""
        };
        format!(
            r#"{{"graph":"anim_cost","params":{{"speed":"f32","lead":"foot"}},
            "masks":{{"upper":{{"root":"spine_01"}}}},"foot_lock":{{"enabled":{feet}}},{more}
            "layers":[{{"name":"base","timeline":"world",
                "states":{{"run":{{"clip":"run","loop":true,"terrain":{terrain}}}}}}}{layers}]}}"#
        )
    }
}

/// Every bone but the root turns in every clip, as in exported ones.
fn figure() -> Model {
    let named = [
        ("root", None, Vec3::ZERO),
        ("pelvis", Some(0), Vec3::Y * 0.94),
        ("spine_01", Some(1), Vec3::Y * 0.2),
        ("spine_02", Some(2), Vec3::Y * 0.2),
        ("neck", Some(3), Vec3::Y * 0.2),
        ("head", Some(4), Vec3::Y * 0.1),
        ("arm_l", Some(3), Vec3::new(0.2, 0.1, 0.0)),
        ("hand_l", Some(6), Vec3::X * 0.5),
        ("arm_r", Some(3), Vec3::new(-0.2, 0.1, 0.0)),
        ("hand_r", Some(8), Vec3::X * -0.5),
        ("thigh_l", Some(1), Vec3::X * 0.12),
        ("calf_l", Some(10), Vec3::new(0.0, -0.44, 0.08)),
        ("foot_l", Some(11), Vec3::new(0.0, -0.44, -0.08)),
        ("ball_l", Some(12), Vec3::new(0.0, -0.06, 0.15)),
        ("thigh_r", Some(1), Vec3::X * -0.12),
        ("calf_r", Some(14), Vec3::new(0.0, -0.44, 0.08)),
        ("foot_r", Some(15), Vec3::new(0.0, -0.44, -0.08)),
        ("ball_r", Some(16), Vec3::new(0.0, -0.06, 0.15)),
        ("tail_01", Some(1), Vec3::Z * -0.2),
        ("tail_02", Some(18), Vec3::Z * -0.2),
    ];
    let bone = |name: String, parent, translation| Bone {
        name,
        parent,
        rest: Trs {
            translation,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        },
    };
    let mut bones: Vec<Bone> = named
        .into_iter()
        .map(|(name, parent, at)| bone(name.into(), parent, at))
        .collect();
    let first = bones.len() as u32;
    for i in 0..BONES as u32 - first {
        // Ten fingers of four bones, half of them on each hand.
        let parent = match i % 4 {
            0 => [7, 9][(i / 20) as usize],
            _ => first + i - 1,
        };
        let side = if i < 20 { "l" } else { "r" };
        let x = if i < 20 { 0.03 } else { -0.03 };
        let name = format!("finger_{}_{side}", i % 20);
        bones.push(bone(name, Some(parent), Vec3::X * x));
    }

    let mut sidecar = AnimSidecar {
        fps: FPS,
        ..Default::default()
    };
    let clips = [("run", 21_u32, 0.56), ("guard", 36, 0.25)]
        .into_iter()
        .map(|(name, frames, amplitude)| {
            let end = frames as f32;
            sidecar.clips.insert(
                name.into(),
                ClipMarkers {
                    frames,
                    looped: true,
                    cycle_speed: (name == "run").then_some(3.0),
                    contacts: [
                        ("foot_l".into(), vec![[0.0, end * 0.5]]),
                        ("foot_r".into(), vec![[end * 0.5, end]]),
                    ]
                    .into(),
                    ..Default::default()
                },
            );
            let phase = |frame: u32| TAU * (frame % frames) as f32 / end;
            let tracks = (1..BONES as u32)
                .map(|index| {
                    let bone = &bones[index as usize];
                    let side = if bone.name.ends_with("_r") { -1.0 } else { 1.0 };
                    let scale = match bone.name.as_str() {
                        "thigh_l" | "thigh_r" => 1.0,
                        "calf_l" | "calf_r" => -0.65,
                        _ => 0.12 + 0.02 * (index % 5) as f32,
                    };
                    let turn = |frame| {
                        Quat::from_rotation_x(side * scale * amplitude * phase(frame).sin())
                    };
                    let bob = |frame| {
                        bone.rest.translation
                            + Vec3::Y * (0.03 * amplitude * (2.0 * phase(frame)).cos())
                    };
                    BoneTrack {
                        bone: index,
                        translation: (index == 1)
                            .then(|| Track::Samples((0..=frames).map(bob).collect())),
                        rotation: Some(Track::Samples((0..=frames).map(turn).collect())),
                    }
                })
                .collect();
            Clip {
                name: name.into(),
                fps: FPS,
                duration: end / f32::from(FPS),
                sample_count: frames + 1,
                tracks,
            }
        })
        .collect();

    let mut places: Vec<Vec3> = Vec::with_capacity(BONES);
    for bone in &bones {
        let parent = bone.parent.map_or(Vec3::ZERO, |i| places[i as usize]);
        places.push(parent + bone.rest.translation);
    }
    let joints = places
        .iter()
        .zip(0..)
        .map(|(&place, bone)| Joint {
            bone,
            inverse_bind: Mat4::from_translation(-place),
        })
        .collect();
    Model {
        skin: Some(Skin {
            bones,
            joints,
            sockets: Vec::new(),
        }),
        sidecar,
        clips,
        ..Default::default()
    }
}

/// A game that knows its ground and moves one bone of every figure.
struct Game {
    chest: usize,
}

impl PoseHooks for Game {
    fn ground_height(&mut self, _: RigId, ball: Vec3) -> Option<f32> {
        Some(0.05 * (ball.x + ball.z).sin())
    }

    fn edit_pose(&mut self, edit: &mut PoseEdit<'_>) {
        edit.translations_mut()[self.chest].z += 0.012;
    }
}

struct Unit {
    rig: RigId,
    position: Vec3,
}

/// Runs one case and prints one line of CSV.
fn measure(case: Case, model: &Model) -> Result<(), Error> {
    let mut anim = Anim::with_capacity(RIGS);
    anim.register_model(MODEL, model)?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("anim_cost.json", case.graph().into_bytes(), 0),
        &Default::default(),
    )?;
    anim.validate_graph(MODEL, graph)?;
    let speed = anim.param(graph, "speed");
    let upper = anim.layer(graph, "upper");
    let guard = anim.clip(MODEL, "guard").ok_or("no guard clip")?;
    let all = case == Case::All;
    let config = RigConfig {
        springs: all.then(|| "tail".into()),
        lean: all.then(|| "lean".into()),
        look: all,
        ..Default::default()
    };
    let mut game = Game { chest: 3 };
    let mut units: Vec<Unit> = Vec::with_capacity(RIGS);
    let mut timelines = Timelines::new(RIGS);
    let mut palettes = PaletteArena::new(RIGS, BONES);
    let mut times = Vec::with_capacity(FRAMES);
    let (mut allocations, mut most, mut bytes, mut contacts) = (0, 0, 0, 0);

    for index in 0..WARMUP + FRAMES {
        for _ in 0..5 {
            if units.len() == RIGS {
                break;
            }
            let rig = anim.add_rig(MODEL, graph, &config);
            if let Some(upper) = upper {
                let play = Play {
                    looped: true,
                    ..Play::default()
                };
                anim.rig(rig).play(upper, guard, &play);
            }
            let position = Vec3::X * units.len() as f32 * 2.0;
            units.push(Unit { rig, position });
        }
        let frame = FrameTime {
            index: index as u64,
            now: (index + 1) as f64 * f64::from(DT),
            dt: DT,
            real_dt: DT,
            fixed: true,
        };
        timelines.begin(frame);
        for (i, unit) in units.iter_mut().enumerate() {
            // The pace changes all the time, so lean and springs never rest.
            let phase = index as f32 * 0.05 + i as f32;
            let pace = 3.0 + 0.5 * phase.sin();
            unit.position.z += pace * DT;
            let mut rig = anim.rig(unit.rig);
            rig.set_root(Affine3A::from_translation(unit.position));
            rig.set_param(speed, pace);
            rig.set_ground([Some(0.02), Some(0.03)]);
            if all {
                let target = unit.position + Vec3::new(2.0 * phase.cos(), 1.5, 3.0);
                rig.look_at(Some(target), 1.0);
            }
        }

        let hooks = all.then_some(&mut game as &mut dyn PoseHooks);
        let before = [&ALLOCATIONS, &ALLOCATED].map(|count| count.load(Relaxed));
        let started = Instant::now();
        anim.update_with_hooks(frame, &timelines, &mut palettes, hooks);
        let elapsed = started.elapsed();
        let after = [&ALLOCATIONS, &ALLOCATED].map(|count| count.load(Relaxed));
        black_box(palettes.matrices());
        timelines.end_frame();
        if index >= WARMUP {
            times.push(elapsed.as_secs_f64() * 1_000_000.0);
            allocations += after[0] - before[0];
            most = most.max(after[0] - before[0]);
            bytes += after[1] - before[1];
            contacts += anim
                .events()
                .iter()
                .filter(|event| matches!(event, AnimEvent::FootContact { .. }))
                .count();
        }
    }

    if let Some(error) = anim.binding_error(MODEL, graph) {
        return Err(error.to_owned().into());
    }
    if units
        .iter()
        .any(|unit| palettes.published_joints(unit.rig).is_none())
    {
        return Err(format!("{}: a figure has no pose", case.name()).into());
    }
    times.sort_unstable_by(f64::total_cmp);
    let percentile = |percent: usize| times[(FRAMES * percent).div_ceil(100) - 1];
    // One number for the last pose of all figures, to see whether two versions pose alike.
    let poses = palettes
        .matrices()
        .iter()
        .flat_map(|matrix| matrix.to_cols_array())
        .fold(0xcbf2_9ce4_8422_2325_u64, |digest, value| {
            (digest ^ u64::from(value.to_bits())).wrapping_mul(0x100_0000_01b3)
        });
    let frames = FRAMES as f64;
    println!(
        "{},{:.1},{:.1},{:.2},{most},{:.0},{contacts},{poses:016x}",
        case.name(),
        percentile(50),
        percentile(99),
        allocations as f64 / frames,
        bytes as f64 / frames,
    );
    Ok(())
}

fn main() -> Result<(), Error> {
    let model = figure();
    for case in [Case::Clip, Case::Feet, Case::All, Case::Layers] {
        measure(case, &model)?;
    }
    Ok(())
}
