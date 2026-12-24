//! Animation graphs on a generic character: the book's worked example, empty states, a
//! direction-by-speed blend and binding errors. The figure has the five bones of the book's
//! skinned character (hips, spine, head and two arms) and a few clips whose tracks are constant,
//! so a blended pose can be checked against exact numbers.
#![allow(unsafe_code)]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use amper_anim::{Anim, GraphId, LayerId, Play, RigConfig, RigId};
use amper_assets::{
    AnimSidecar, Bone, BoneTrack, Clip, ClipMarkers, Marker, Model, ModelId, Skin, Track, Trs,
};
use amper_client_core::{DataPath, Error, FrameTime, PaletteArena, Timelines};
use glam::{Quat, Vec3};
use serde_json::Value;

const FIGURE: ModelId = ModelId(0);
const HIPS: usize = 0;
const HEAD: usize = 2;
const ARM_L: usize = 3;
const BOOK: &str = "../../book/src/animated-characters.md";
const REFERENCE: &str = "../../docs/specs/anim-graph.md";

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: every call is forwarded to System with the caller's layout; the counter is a
// const-initialised thread local, which needs no allocation.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        unsafe { System.alloc(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

/// The five-bone figure. Each clip holds the hips (and for `wave`, the left arm) at one place
/// for its whole length: idle, walk and run stand the hips lower and further forward,
/// `walk_left` and `walk_right` move them sideways. `wave` raises the left arm and also moves
/// the hips, which a mask rooted at the spine must leave out. It carries a `release` marker
/// 0.6 s in. `raise` lifts the left arm steadily over its second and `nod` the head, so a
/// pose taken from them changes every update. No clip is marked as looping, so a graph state
/// that loops says so itself.
fn figure() -> Model {
    let bone = |name: &str, parent, translation| Bone {
        name: name.into(),
        parent,
        rest: Trs {
            translation,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        },
    };
    let hold = |bone, at: Vec3| BoneTrack {
        bone,
        rotation: None,
        translation: Some(Track::Constant(at)),
    };
    let ramp = |bone, from: Vec3, to: Vec3| BoneTrack {
        bone,
        rotation: None,
        translation: Some(Track::Samples(
            (0..11).map(|i| from.lerp(to, i as f32 / 10.0)).collect(),
        )),
    };
    let clip = |name: &str, tracks| Clip {
        name: name.into(),
        fps: 10,
        duration: 1.0,
        sample_count: 11,
        tracks,
    };
    let mut sidecar = AnimSidecar {
        fps: 10,
        ..AnimSidecar::default()
    };
    sidecar.clips.insert(
        "wave".into(),
        ClipMarkers {
            frames: 10,
            events: vec![Marker {
                name: "release".into(),
                frame: 6.0,
            }],
            ..ClipMarkers::default()
        },
    );
    let bones = vec![
        bone("hips", None, Vec3::new(0.0, 0.50, 0.0)),
        bone("spine", Some(0), Vec3::new(0.0, 0.50, 0.0)),
        bone("head", Some(1), Vec3::new(0.0, 0.62, 0.0)),
        bone("arm_l", Some(1), Vec3::new(0.32, 0.48, 0.0)),
        bone("arm_r", Some(1), Vec3::new(-0.32, 0.48, 0.0)),
    ];
    Model {
        skin: Some(Skin {
            joints: Skin::inverse_binds_from_bones(&bones),
            bones,
            sockets: Vec::new(),
        }),
        clips: vec![
            clip("idle", vec![hold(0, Vec3::new(0.0, 0.50, 0.0))]),
            clip("walk", vec![hold(0, Vec3::new(0.0, 0.46, 0.10))]),
            clip("run", vec![hold(0, Vec3::new(0.0, 0.42, 0.30))]),
            clip("walk_left", vec![hold(0, Vec3::new(-0.20, 0.46, 0.0))]),
            clip("walk_right", vec![hold(0, Vec3::new(0.20, 0.46, 0.0))]),
            clip(
                "wave",
                vec![
                    hold(0, Vec3::new(0.0, 0.90, 0.0)),
                    hold(3, Vec3::new(0.32, 0.90, 0.0)),
                ],
            ),
            clip(
                "raise",
                vec![ramp(
                    3,
                    Vec3::new(0.32, 0.48, 0.0),
                    Vec3::new(0.32, 0.98, 0.0),
                )],
            ),
            clip(
                "nod",
                vec![ramp(
                    2,
                    Vec3::new(0.0, 0.62, 0.0),
                    Vec3::new(0.0, 0.62, 0.20),
                )],
            ),
        ],
        sidecar,
        ..Model::default()
    }
}

/// The figure with two legs under the hips (`thigh_l`, `calf_l`, `foot_l`, `ball_l` and the same
/// on the right), so a foot placement preset can bind to it.
fn legged() -> Model {
    let mut model = figure();
    let skin = model.skin.as_mut().expect("the figure has a skin");
    for (side, x) in [("l", 0.1), ("r", -0.1)] {
        let thigh = skin.bones.len() as u32;
        let bones = [
            ("thigh", 0, Vec3::new(x, -0.05, 0.0)),
            ("calf", thigh, Vec3::new(0.0, -0.2, 0.0)),
            ("foot", thigh + 1, Vec3::new(0.0, -0.2, 0.0)),
            ("ball", thigh + 2, Vec3::new(0.0, -0.05, 0.08)),
        ];
        for (name, parent, translation) in bones {
            skin.bones.push(Bone {
                name: format!("{name}_{side}"),
                parent: Some(parent),
                rest: Trs {
                    translation,
                    rotation: Quat::IDENTITY,
                    scale: Vec3::ONE,
                },
            });
        }
    }
    skin.joints = Skin::inverse_binds_from_bones(&skin.bones);
    model
}

/// Loads `json` and adds one rig on `model` with `config`, after loading the foot placement
/// file `feet` if given, and returns the binding error if there is one.
fn bind_rig(
    json: &str,
    model: &Model,
    config: &RigConfig,
    feet: Option<&str>,
) -> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    if let Some(feet) = feet {
        anim.load_foot_placement_presets(&DataPath::from_bytes(
            "feet.json",
            feet.as_bytes().to_vec(),
            0,
        ))?;
    }
    anim.register_model(FIGURE, model)?;
    let graph = load(&mut anim, "figure.json", json)?;
    anim.add_rig(FIGURE, graph, config);
    match anim.binding_error(FIGURE, graph) {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

/// The ```json blocks of a markdown file, in order.
fn json_blocks(path: &str) -> Vec<String> {
    let text = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path))
        .unwrap_or_else(|error| panic!("{path}: {error}"));
    let mut blocks = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.trim() == "```json" {
            let block: Vec<_> = lines
                .by_ref()
                .take_while(|line| line.trim() != "```")
                .collect();
            blocks.push(block.join("\n"));
        }
    }
    blocks
}

/// The book's worked example: the graph named `figure`.
fn worked_example() -> String {
    json_blocks(BOOK)
        .into_iter()
        .find(|block| {
            serde_json::from_str::<Value>(block).is_ok_and(|json| json["graph"] == "figure")
        })
        .expect("the book has the worked example graph")
}

fn load(anim: &mut Anim, name: &str, json: &str) -> Result<GraphId, Error> {
    anim.load_graph(
        &DataPath::from_bytes(name, json.as_bytes().to_vec(), 0),
        &Default::default(),
    )
}

/// One rig on the figure, stepped at 60 Hz.
struct Run {
    anim: Anim,
    graph: GraphId,
    rig: RigId,
    clocks: Timelines,
    palettes: PaletteArena,
    frame: u64,
}

impl Run {
    fn new(json: &str) -> Result<Self, Error> {
        Self::with_model(json, &figure(), 1)
    }

    fn with_model(json: &str, model: &Model, capacity: usize) -> Result<Self, Error> {
        let mut anim = Anim::with_capacity(capacity);
        anim.register_model(FIGURE, model)?;
        let graph = load(&mut anim, "figure.json", json)?;
        let rig = anim.add_rig(FIGURE, graph, &RigConfig::default());
        if let Some(error) = anim.binding_error(FIGURE, graph) {
            return Err(error.into());
        }
        Ok(Self {
            anim,
            graph,
            rig,
            clocks: Timelines::new(1),
            palettes: PaletteArena::new(1, 8),
            frame: 0,
        })
    }

    fn now(&self) -> f64 {
        self.frame as f64 / 60.0
    }

    fn step(&mut self) {
        self.step_by(if self.frame == 0 { 0.0 } else { 1.0 / 60.0 });
    }

    fn step_by(&mut self, dt: f32) {
        let time = FrameTime {
            index: self.frame,
            now: self.now(),
            dt,
            real_dt: 1.0 / 60.0,
            fixed: true,
        };
        self.clocks.begin(time);
        self.anim.update(time, &self.clocks, &mut self.palettes);
        self.clocks.end_frame();
        self.frame += 1;
    }

    fn set(&mut self, name: &str, value: f32) {
        let param = self.anim.param(self.graph, name);
        self.anim.rig(self.rig).set_param(param, value);
    }

    fn layer(&self, name: &str) -> LayerId {
        self.anim.layer(self.graph, name).expect("layer")
    }

    fn state(&self, layer: &str) -> Option<String> {
        let view = self.anim.layer_view(self.rig, self.layer(layer))?;
        view.state_name().map(str::to_owned)
    }

    fn weight(&self, layer: &str) -> f32 {
        self.anim
            .layer_view(self.rig, self.layer(layer))
            .map_or(0.0, |view| view.weight())
    }

    fn blend(&self, layer: &str) -> Vec<(String, f32)> {
        let view = self
            .anim
            .layer_view(self.rig, self.layer(layer))
            .expect("view");
        view.blend()
            .iter()
            .map(|&(clip, weight)| {
                let name = self.anim.clip_name(FIGURE, clip).expect("clip name");
                (name.to_owned(), weight)
            })
            .collect()
    }

    fn translation(&self, bone: usize) -> Vec3 {
        self.anim.pose(self.rig).expect("pose").translations[bone]
    }
}

fn near(a: Vec3, b: Vec3) -> bool {
    a.abs_diff_eq(b, 1e-5)
}

/// Steps the worked example through a short script and records each layer's state changes.
fn run_worked_example(run: &mut Run, mut check: impl FnMut(&Run)) -> Vec<(f64, String, String)> {
    let mut changes = Vec::new();
    let mut seen = [None, None];
    while run.now() < 3.5 {
        let now = run.now();
        // The script: walk slowly, wave once, run, stand still.
        if (now - 0.5).abs() < 1e-9 {
            run.set("speed", 0.75);
        }
        if (now - 1.0).abs() < 1e-9 {
            run.set("wave", 1.0);
        }
        if (now - 1.1).abs() < 1e-9 {
            run.set("wave", 0.0);
        }
        if (now - 2.0).abs() < 1e-9 {
            run.set("speed", 3.0);
        }
        if (now - 2.5).abs() < 1e-9 {
            run.set("speed", 0.0);
        }
        run.step();
        for (index, layer) in ["base", "upper"].into_iter().enumerate() {
            let state = run.state(layer);
            if state != seen[index] {
                changes.push((now, layer.to_owned(), state.clone().unwrap_or_default()));
                seen[index] = state;
            }
        }
        check(run);
    }
    changes
}

#[test]
fn the_worked_example_runs_its_states_and_blends_its_poses() -> Result<(), Error> {
    let mut run = Run::new(&worked_example())?;
    let mut checked = 0;
    let changes = run_worked_example(&mut run, |run| {
        let now = run.now() - 1.0 / 60.0;
        // Walking at 0.75 m/s, halfway from idle to walk, once the transition has settled.
        if (now - 0.9).abs() < 1e-9 {
            assert_eq!(
                run.blend("base"),
                [("idle".to_owned(), 0.5), ("walk".to_owned(), 0.5)]
            );
            assert!(near(run.translation(HIPS), Vec3::new(0.0, 0.48, 0.05)));
            assert_eq!(run.weight("upper"), 0.0);
            assert!(near(run.translation(ARM_L), Vec3::new(0.32, 0.48, 0.0)));
            checked += 1;
        }
        // The wave holds the arm up at full weight; the mask keeps its hips out.
        if (now - 1.4).abs() < 1e-9 {
            assert_eq!(run.weight("upper"), 1.0);
            assert!(near(run.translation(ARM_L), Vec3::new(0.32, 0.90, 0.0)));
            assert!(near(run.translation(HIPS), Vec3::new(0.0, 0.48, 0.05)));
            checked += 1;
        }
        // Past the release marker the upper layer has faded out and the arm is back.
        if (now - 1.9).abs() < 1e-9 {
            assert_eq!(run.weight("upper"), 0.0);
            assert!(near(run.translation(ARM_L), Vec3::new(0.32, 0.48, 0.0)));
            checked += 1;
        }
        // Running at 3 m/s: 40% walk, 60% run.
        if (now - 2.4).abs() < 1e-9 {
            let blend = run.blend("base");
            assert_eq!(blend.len(), 2);
            assert_eq!((blend[0].0.as_str(), blend[1].0.as_str()), ("walk", "run"));
            assert!((blend[0].1 - 0.4).abs() < 1e-6 && (blend[1].1 - 0.6).abs() < 1e-6);
            assert!(near(run.translation(HIPS), Vec3::new(0.0, 0.436, 0.22)));
            checked += 1;
        }
    });
    assert_eq!(checked, 4);
    let sequence: Vec<_> = changes
        .iter()
        .map(|(_, layer, state)| format!("{layer} {state}"))
        .collect();
    assert_eq!(
        sequence,
        [
            "base idle",
            "upper none",
            "base move",
            "upper wave",
            "upper none",
            "base idle"
        ]
    );
    // The wave leaves at its marker, 0.6 s into the clip, not at the clip's end.
    let (left, ..) = changes[4];
    assert!((1.6..1.7).contains(&left), "the wave ended at {left}");
    Ok(())
}

#[test]
fn the_worked_example_is_deterministic_and_allocation_free_once_warm() -> Result<(), Error> {
    let pose = |run: &Run| {
        let pose = run.anim.pose(run.rig).expect("pose");
        (pose.translations.clone(), pose.rotations.clone())
    };
    let mut first = Run::new(&worked_example())?;
    let mut poses = Vec::new();
    run_worked_example(&mut first, |run| poses.push(pose(run)));
    let mut second = Run::new(&worked_example())?;
    let mut index = 0;
    run_worked_example(&mut second, |run| {
        assert!(pose(run) == poses[index], "frame {index} differs");
        index += 1;
    });

    // The same pattern twice: the first pass warms every buffer, the second is counted.
    // Each pass walks, runs, stands, and waves twice, entering and leaving the empty state.
    let mut counted = 0;
    for pass in 0..2 {
        for frame in 0..240 {
            second.set("speed", [0.0, 0.75, 3.0, 0.0][frame / 60]);
            second.set("wave", if frame % 120 == 10 { 1.0 } else { 0.0 });
            let before = allocations();
            second.step();
            if pass == 1 {
                counted += allocations() - before;
            }
        }
    }
    assert_eq!(counted, 0);
    Ok(())
}

/// A game plays most clips for the first time in the middle of play.
#[test]
fn a_clip_played_for_the_first_time_allocates_nothing_once_the_rig_is_warm() -> Result<(), Error> {
    let json = r#"{"graph":"first","params":{"go":"f32"},"layers":[{"name":"base","timeline":"world",
      "states":{"idle":{"clip":"idle","loop":true},"walk":{"clip":"walk","loop":true},
                "run":{"clip":"run","loop":true}},
      "transitions":[{"from":"idle","to":"walk","when":"go == 1","blend":0.1},
                     {"from":"walk","to":"idle","when":"go == 0","blend":0.1},
                     {"from":"idle","to":"run","when":"go == 2","blend":0.1}]}]}"#;
    let mut run = Run::with_model(json, &legged(), 1)?;
    run.palettes = PaletteArena::new(1, 32);
    for go in [0.0, 1.0, 0.0] {
        run.set("go", go);
        for _ in 0..20 {
            run.step();
        }
    }
    assert_eq!(run.state("base").as_deref(), Some("idle"));
    let before = allocations();
    run.set("go", 2.0);
    for _ in 0..20 {
        run.step();
    }
    assert_eq!(allocations(), before);
    assert_eq!(run.state("base").as_deref(), Some("run"));
    Ok(())
}

#[test]
fn every_graph_in_the_docs_loads_and_binds_to_the_figure() -> Result<(), Error> {
    let names = |json: &Value| -> Vec<String> {
        json.as_object()
            .map_or_else(Vec::new, |object| object.keys().cloned().collect())
    };
    let mut count = 0;
    let mut presets = 0;
    for path in [BOOK, REFERENCE] {
        for (index, block) in json_blocks(path).iter().enumerate() {
            let json: Value = serde_json::from_str(block)
                .unwrap_or_else(|error| panic!("{path} block {index}: {error}\n{block}"));
            let at = |error: Error| format!("{path} block {index}: {error}");
            if json.get("FootPlacement").is_some() {
                // Each unit, and a name the table lacks, which takes its Default.
                let standing = r#"{"graph":"standing","layers":[{"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}}]}"#;
                let mut units = names(&json["FootPlacement"]["Units"]);
                units.push("unlisted".into());
                for unit in units {
                    let config = RigConfig {
                        foot_placement: Some(unit),
                        ..RigConfig::default()
                    };
                    bind_rig(standing, &legged(), &config, Some(block)).map_err(at)?;
                    presets += 1;
                }
                continue;
            }
            if json.get("graph").is_none() {
                continue;
            }
            Run::new(block).map_err(at)?;
            count += 1;
            for lean in names(&json["lean"]) {
                let config = RigConfig {
                    lean: Some(lean),
                    ..RigConfig::default()
                };
                bind_rig(block, &figure(), &config, None).map_err(at)?;
                presets += 1;
            }
            for springs in names(&json["springs"]) {
                let config = RigConfig {
                    springs: Some(springs),
                    ..RigConfig::default()
                };
                bind_rig(block, &figure(), &config, None).map_err(at)?;
                presets += 1;
            }
        }
    }
    assert!(count >= 3, "only {count} complete graphs in the docs");
    assert!(
        presets >= 4,
        "only {presets} rig presets bound from the docs"
    );
    Ok(())
}

#[test]
fn stopping_the_only_layer_clears_its_strike_after_fade_out() -> Result<(), Error> {
    let mut model = figure();
    model.sidecar.clips.get_mut("wave").unwrap().strike = Some([2., 8.]);
    let graph = r#"{"graph":"strike","layers":[{"name":"base","timeline":"world","driven":true}]}"#;
    let mut run = Run::with_model(graph, &model, 1)?;
    let base = run.layer("base");
    let wave = run.anim.clip(FIGURE, "wave").unwrap();
    run.anim.rig(run.rig).play(base, wave, &Play::default());
    run.step();
    run.step_by(0.3);
    assert!(run.anim.motion(run.rig).unwrap().strike);

    run.anim.rig(run.rig).stop(base, 0.1);
    run.step_by(0.1);
    run.step();
    assert_eq!(run.weight("base"), 0.0);
    assert!(!run.anim.motion(run.rig).unwrap().strike);
    Ok(())
}

#[test]
fn a_layer_told_to_stop_every_frame_fades_out() -> Result<(), Error> {
    let graph = r#"{"graph":"stop","layers":[{"name":"base","timeline":"world","driven":true}]}"#;
    let mut run = Run::with_model(graph, &figure(), 1)?;
    let base = run.layer("base");
    let wave = run.anim.clip(FIGURE, "wave").unwrap();
    run.anim.rig(run.rig).play(base, wave, &Play::default());
    run.step();
    run.step_by(0.3);
    // A step shows the fade as the steps before it left it.
    run.step();
    let full = run.weight("base");
    assert!(full > 0.0);
    for _ in 0..3 {
        run.anim.rig(run.rig).stop(base, 0.1);
        run.step_by(0.02);
    }
    assert!(run.weight("base") > 0.0 && run.weight("base") < full);
    for _ in 0..6 {
        run.anim.rig(run.rig).stop(base, 0.1);
        run.step_by(0.02);
    }
    assert_eq!(run.weight("base"), 0.0);
    Ok(())
}

#[test]
fn an_empty_state_returns_its_layer_after_a_play_or_a_stop() -> Result<(), Error> {
    let mut run = Run::new(&worked_example())?;
    let upper = run.layer("upper");
    let wave = run.anim.clip(FIGURE, "wave").expect("wave");
    run.step();
    assert_eq!(run.weight("upper"), 0.0);
    assert_eq!(run.state("upper").as_deref(), Some("none"));

    // A game's own play overrides the empty state and hands the layer back when it ends.
    run.anim.rig(run.rig).play(upper, wave, &Play::default());
    for _ in 0..30 {
        run.step();
    }
    assert_eq!(run.weight("upper"), 1.0);
    assert!(near(run.translation(ARM_L), Vec3::new(0.32, 0.90, 0.0)));
    for _ in 0..60 {
        run.step();
    }
    assert_eq!(run.state("upper").as_deref(), Some("none"));
    assert_eq!(run.weight("upper"), 0.0);
    assert!(near(run.translation(ARM_L), Vec3::new(0.32, 0.48, 0.0)));

    // Stopping a layer returns it to its initial state, which is empty here: it fades out.
    run.set("wave", 1.0);
    for _ in 0..20 {
        run.step();
    }
    run.set("wave", 0.0);
    assert_eq!(run.state("upper").as_deref(), Some("wave"));
    assert_eq!(run.weight("upper"), 1.0);
    run.anim.rig(run.rig).stop(upper, 0.1);
    for _ in 0..10 {
        run.step();
    }
    assert_eq!(run.state("upper").as_deref(), Some("none"));
    assert_eq!(run.weight("upper"), 0.0);
    assert!(near(run.translation(ARM_L), Vec3::new(0.32, 0.48, 0.0)));
    Ok(())
}

#[test]
fn an_empty_state_cannot_be_on_the_locomotion_layer_or_play_a_clip() {
    let mut anim = Anim::with_capacity(1);
    let cases = [
        // The layer named base is the locomotion layer, wherever it is.
        (
            r#"{"graph":"g","layers":[
                {"name":"upper","timeline":"world","states":{"idle":{"clip":"idle"}}},
                {"name":"base","timeline":"world","states":{"none":{"empty":true},"idle":{"clip":"idle"}},
                 "transitions":[{"from":"none","to":"idle","when":"true","blend":0.1}]}]}"#,
            "state base.none: an empty state cannot be on the locomotion layer",
        ),
        // Without a layer named base, the first layer is.
        (
            r#"{"graph":"g","layers":[
                {"name":"body","timeline":"world","states":{"none":{"empty":true},"idle":{"clip":"idle"}},
                 "transitions":[{"from":"none","to":"idle","when":"true","blend":0.1}]},
                {"name":"upper","timeline":"world","states":{"idle":{"clip":"idle"}}}]}"#,
            "state body.none: an empty state cannot be on the locomotion layer",
        ),
        (
            r#"{"graph":"g","layers":[
                {"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}},
                {"name":"upper","timeline":"world","states":{"none":{"empty":true,"clip":"wave"}}}]}"#,
            r#"state upper.none: an empty state cannot set "clip""#,
        ),
        (
            r#"{"graph":"g","layers":[
                {"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}},
                {"name":"upper","timeline":"world","states":{"none":{"empty":true,"exits":[{"to":"none"}]}}}]}"#,
            r#"state upper.none: an empty state cannot set "exits""#,
        ),
    ];
    for (json, expected) in cases {
        let error = load(&mut anim, "empty.json", json).unwrap_err().to_string();
        assert!(
            error.contains(expected),
            "{expected:?} is missing from: {error}"
        );
    }
    // The same empty state is fine on a layer that does not drive locomotion.
    let upper = r#"{"graph":"g","layers":[
        {"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}},
        {"name":"upper","timeline":"world","states":{"none":{"empty":true,"min_seconds":0.5}}}]}"#;
    load(&mut anim, "upper.json", upper).expect("an empty state on an upper layer");
}

/// A graph for the empty-state guards: `raise` lifts the arm on a masked layer and `nod`
/// adds a head movement on an additive layer. Each layer leaves its clip for an empty state
/// when its parameter clears, so the test can watch the layer fade out over 0.3 s.
const GUARDS: &str = r#"{
  "graph": "guards",
  "params": { "raise": "bool", "nod": "bool" },
  "masks": { "upper": { "root": "spine" } },
  "layers": [
    { "name": "base", "timeline": "world", "states": { "idle": { "clip": "idle", "loop": true } } },
    { "name": "upper", "timeline": "world", "mask": "upper",
      "states": { "none": { "empty": true }, "raise": { "clip": "raise", "loop": true } },
      "transitions": [
        { "from": "none", "to": "raise", "when": "raise", "blend": 0.3 },
        { "from": "raise", "to": "none", "when": "!raise", "blend": 0.3 }
      ] },
    { "name": "breath", "timeline": "world", "additive": true,
      "states": { "none": { "empty": true }, "nod": { "clip": "nod", "loop": true } },
      "transitions": [
        { "from": "none", "to": "nod", "when": "nod", "blend": 0.3 },
        { "from": "nod", "to": "none", "when": "!nod", "blend": 0.3 }
      ] }
  ]
}"#;

/// What the layer itself holds for one bone, worked back from the rig's pose: the base layer
/// leaves the bone at `under`, and a layer at weight `w` mixes (or, additive, adds) over it.
fn layer_bone(run: &Run, layer: &str, bone: usize, under: Vec3, additive: bool) -> Vec3 {
    let weight = run.weight(layer);
    let delta = (run.translation(bone) - under) / weight;
    if additive { delta } else { under + delta }
}

/// Steps until `layer` has faded out, checking on every update in between that the layer
/// still shows `held`, the pose it showed when it began to fade. The fade starts from the
/// layer's weight on the update that changed state, so that update still shows it in full.
fn assert_holds_while_fading(
    run: &mut Run,
    layer: &str,
    bone: usize,
    under: Vec3,
    held: Vec3,
    additive: bool,
) {
    let mut fading = 0;
    for _ in 0..40 {
        run.step();
        let weight = run.weight(layer);
        if weight == 0.0 {
            break;
        }
        let shown = layer_bone(run, layer, bone, under, additive);
        assert!(
            shown.abs_diff_eq(held, 1e-4),
            "{layer} shows {shown} at weight {weight}, not {held}"
        );
        fading += 1;
    }
    assert!(fading > 10, "{layer} faded out in {fading} updates");
    assert_eq!(run.weight(layer), 0.0);
}

#[test]
fn a_layer_fading_into_an_empty_state_holds_the_pose_it_showed() -> Result<(), Error> {
    let rest_arm = Vec3::new(0.32, 0.48, 0.0);
    let mut run = Run::new(GUARDS)?;
    run.step();
    run.set("raise", 1.0);
    for _ in 0..30 {
        run.step();
    }
    // Half a second into `raise`, fully faded in: the arm is moving up every update.
    assert_eq!(run.weight("upper"), 1.0);
    let held = run.translation(ARM_L);
    assert!(held.y > rest_arm.y + 0.1, "{held}");
    run.set("raise", 0.0);
    assert_holds_while_fading(&mut run, "upper", ARM_L, rest_arm, held, false);
    assert_eq!(run.state("upper").as_deref(), Some("none"));
    assert!(near(run.translation(ARM_L), rest_arm));
    Ok(())
}

#[test]
fn an_additive_layer_fading_into_an_empty_state_holds_its_difference() -> Result<(), Error> {
    let rest_head = Vec3::new(0.0, 0.62, 0.0);
    let mut run = Run::new(GUARDS)?;
    run.step();
    run.set("nod", 1.0);
    for _ in 0..30 {
        run.step();
    }
    assert_eq!(run.weight("breath"), 1.0);
    // An additive layer adds the clip's difference from its first frame.
    let held = run.translation(HEAD) - rest_head;
    assert!(held.z > 0.05, "{held}");
    run.set("nod", 0.0);
    assert_holds_while_fading(&mut run, "breath", HEAD, rest_head, held, true);
    assert!(near(run.translation(HEAD), rest_head));
    Ok(())
}

#[test]
fn entering_an_empty_state_mid_transition_drops_the_transition() -> Result<(), Error> {
    let rest_arm = Vec3::new(0.32, 0.48, 0.0);
    let mut run = Run::new(GUARDS)?;
    let upper = run.layer("upper");
    let settling = |run: &Run| {
        let view = run.anim.layer_view(run.rig, upper).expect("view");
        view.previous()
            .map(|previous| previous.state_name().to_owned())
    };
    run.step();
    run.set("raise", 1.0);
    for _ in 0..30 {
        run.step();
    }
    // Out to the empty state and back in while the layer still shows: the clip starts again
    // from the arm's lowest point, and an inertial blend eases the arm down from where it was.
    run.set("raise", 0.0);
    for _ in 0..12 {
        run.step();
    }
    let weight = run.weight("upper");
    assert!(weight > 0.0 && weight < 1.0, "{weight}");
    run.set("raise", 1.0);
    for _ in 0..3 {
        run.step();
    }
    assert_eq!(run.state("upper").as_deref(), Some("raise"));
    assert_eq!(settling(&run).as_deref(), Some("none"));
    // Leave again before that blend settles. The fade is the only change: no state is
    // reported settling, and the pose the layer shows stays put while it fades.
    run.set("raise", 0.0);
    run.step();
    assert_eq!(run.state("upper").as_deref(), Some("none"));
    assert_eq!(settling(&run), None);
    let held = layer_bone(&run, "upper", ARM_L, rest_arm, false);
    assert_holds_while_fading(&mut run, "upper", ARM_L, rest_arm, held, false);
    Ok(())
}

#[test]
fn immediate_transitions_cut_through_a_chain_once_per_update() -> Result<(), Error> {
    let mut run = Run::new(
        r#"{"graph":"cut","params":{"go":"bool"},"layers":[{"name":"base","timeline":"world",
            "states":{"idle":{"clip":"idle","loop":true},"walk":{"clip":"walk","loop":true},
                "run":{"clip":"run","loop":true}},
            "transitions":[
                {"from":"idle","to":"walk","when":"go","immediate":true},
                {"from":"walk","to":"run","when":"go","immediate":true},
                {"from":"run","to":"idle","when":"go","immediate":true},
                {"from":"run","to":"walk","when":"!go","blend":0.2}]}]}"#,
    )?;
    run.step();
    run.step();
    assert_eq!(run.state("base").as_deref(), Some("idle"));
    run.set("go", 1.0);
    // The pose is the last state's at once, with nothing left of `idle`.
    run.step();
    assert_eq!(run.state("base").as_deref(), Some("run"));
    assert!(near(run.translation(HIPS), Vec3::new(0.0, 0.42, 0.30)));
    // All three conditions hold in a ring. An update enters no state twice and ends.
    run.step();
    assert_eq!(run.state("base").as_deref(), Some("walk"));
    run.step();
    assert_eq!(run.state("base").as_deref(), Some("idle"));
    run.step();
    assert_eq!(run.state("base").as_deref(), Some("run"));
    // An ordinary transition out of the same state still blends.
    run.set("go", 0.0);
    run.step();
    assert_eq!(run.state("base").as_deref(), Some("walk"));
    assert!(near(run.translation(HIPS), Vec3::new(0.0, 0.42, 0.30)));
    Ok(())
}

#[test]
fn a_blend_after_a_cut_starts_from_the_cut_pose() -> Result<(), Error> {
    let mut run = Run::new(
        r#"{"graph":"cut","params":{"go":"bool"},"layers":[{"name":"base","timeline":"world",
            "states":{"idle":{"clip":"idle","loop":true},"walk":{"clip":"walk","loop":true},
                "run":{"clip":"run","loop":true}},
            "transitions":[
                {"from":"idle","to":"walk","when":"go","immediate":true},
                {"from":"walk","to":"run","when":"go","blend":0.2}]}]}"#,
    )?;
    run.step();
    run.step();
    run.set("go", 1.0);
    for state in ["walk", "run"] {
        run.step();
        assert_eq!(run.state("base").as_deref(), Some(state));
        assert!(near(run.translation(HIPS), Vec3::new(0.0, 0.46, 0.10)));
    }
    Ok(())
}

#[test]
fn travel_walks_the_shortest_way_and_ignores_conditions() -> Result<(), Error> {
    let mut run = Run::new(
        r#"{"graph":"way","params":{"back":"bool"},"layers":[{"name":"base","timeline":"world",
            "states":{"idle":{"clip":"idle","loop":true},
                "walk":{"clip":"walk","loop":true,"min_seconds":0.5},
                "wave":{"clip":"wave","loop":true},"run":{"clip":"run","loop":true}},
            "transitions":[
                {"from":"idle","to":"wave","when":"false","blend":0.1},
                {"from":"wave","to":"walk","when":"false","blend":0.1},
                {"from":"idle","to":"walk","when":"false","blend":0.1},
                {"from":"walk","to":"run","when":"false","blend":0.1},
                {"from":"walk","to":"idle","when":"back","blend":0.1},
                {"from":"run","to":"walk","when":"back","blend":0.1}]}]}"#,
    )?;
    let base = run.layer("base");
    run.step();
    run.set("back", 1.0);
    assert!(!run.anim.rig(run.rig).travel(base, "sit"));
    assert!(run.anim.rig(run.rig).travel(base, "run"));
    let mut seen = Vec::new();
    for _ in 0..240 {
        run.step();
        let state = run.state("base").unwrap();
        if seen.last().is_none_or(|(last, _)| *last != state) {
            seen.push((state, 0));
        }
        seen.last_mut().unwrap().1 += 1;
        let view = run.anim.layer_view(run.rig, base).unwrap();
        if view.destination().is_none() {
            break;
        }
        assert_eq!(view.destination(), Some("run"));
    }
    let names: Vec<_> = seen.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["walk", "run"]);
    assert!((30..=32).contains(&seen[0].1), "{seen:?}");
    // The graph's own conditions count again.
    run.step();
    assert_eq!(run.state("base").as_deref(), Some("walk"));
    Ok(())
}

#[test]
fn an_empty_state_keeps_its_clock_for_min_seconds() -> Result<(), Error> {
    let graph = GUARDS.replace(
        r#""none": { "empty": true }, "raise""#,
        r#""none": { "empty": true, "min_seconds": 0.5 }, "raise""#,
    );
    let mut run = Run::new(&graph)?;
    // Count the updates the layer stays in `none` while `raise` is set.
    let wait = |run: &mut Run| {
        run.set("raise", 1.0);
        let mut updates = 0;
        while run.state("upper").as_deref() == Some("none") {
            run.step();
            updates += 1;
            assert!(updates < 120, "the layer never left the empty state");
        }
        updates
    };
    run.step();
    // From the start: half a second in `none` (30 updates at 60 Hz, give or take the
    // rounding of the clock), then into `raise`.
    let half_a_second = 30..=32;
    let updates = wait(&mut run);
    assert!(half_a_second.contains(&updates), "{updates}");
    for _ in 0..30 {
        run.step();
    }
    // Back to `none` and asked straight away to leave: it waits half a second again, long
    // after the layer has faded out.
    run.set("raise", 0.0);
    run.step();
    assert_eq!(run.state("upper").as_deref(), Some("none"));
    let updates = wait(&mut run);
    assert!(half_a_second.contains(&updates), "{updates}");
    Ok(())
}

#[test]
fn nested_blends_make_a_direction_by_speed_grid() -> Result<(), Error> {
    let mut run = Run::new(
        r#"{
          "graph": "strafe",
          "params": { "angle": "f32", "speed": "f32" },
          "blends": {
            "left": { "param": "speed", "points": [[0.0, "idle"], [2.0, "walk_left"]] },
            "forward": { "param": "speed", "points": [[0.0, "idle"], [2.0, "walk"]] },
            "right": { "param": "speed", "points": [[0.0, "idle"], [2.0, "walk_right"]] }
          },
          "layers": [{ "name": "base", "timeline": "world", "states": {
            "move": { "loop": true, "blend1d": { "param": "angle", "points": [
              [-90.0, { "blend": "left" }], [0.0, { "blend": "forward" }], [90.0, { "blend": "right" }]
            ] } }
          } }]
        }"#,
    )?;
    run.set("angle", 45.0);
    run.set("speed", 1.0);
    run.step();
    // Bilinear weights: half of each direction, and half of each of those is idle.
    assert_eq!(
        run.blend("base"),
        [
            ("idle".to_owned(), 0.25),
            ("walk".to_owned(), 0.25),
            ("idle".to_owned(), 0.25),
            ("walk_right".to_owned(), 0.25)
        ]
    );
    assert!(near(run.translation(HIPS), Vec3::new(0.05, 0.48, 0.025)));
    run.set("angle", -90.0);
    run.set("speed", 2.0);
    run.step();
    assert_eq!(run.blend("base"), [("walk_left".to_owned(), 1.0)]);
    Ok(())
}

/// A graph that binds, with one part replaced by `broken`, and the names its error must carry.
fn binding_error(broken: &str) -> String {
    let mut anim = Anim::with_capacity(1);
    anim.register_model(FIGURE, &figure()).expect("figure");
    let graph = load(&mut anim, "broken.json", broken).expect("the graph is valid");
    let validated = anim.validate_graph(FIGURE, graph).unwrap_err().to_string();
    anim.add_rig(FIGURE, graph, &RigConfig::default());
    let stored = anim.binding_error(FIGURE, graph).expect("binding error");
    assert_eq!(validated, stored);
    stored.to_owned()
}

#[test]
fn binding_errors_name_the_graph_layer_state_and_missing_clip_or_bone() {
    let base = |states: &str| {
        format!(
            r#"{{"graph":"broken","params":{{"speed":"f32"}},
                 "layers":[{{"name":"base","timeline":"world","states":{states}}}]}}"#
        )
    };
    let cases = [
        (
            base(r#"{"idle":{"clip":"sleep","loop":true}}"#),
            vec!["graph \"broken\"", "base.idle", "\"sleep\""],
        ),
        (
            base(r#"{"idle":{"clip":["sleep","nap"],"loop":true}}"#),
            vec!["base.idle", "\"sleep\"", "\"nap\""],
        ),
        (
            base(
                r#"{"move":{"loop":true,"blend1d":{"param":"speed","points":[[0,"idle"],[1,{"clip":"jog"}]]}}}"#,
            ),
            vec!["base.move", "\"jog\""],
        ),
        (
            base(
                r#"{"move":{"loop":true,"blend1d":{"param":"speed","points":[[0,"idle"],[1,"jog"]]}}}"#,
            ),
            vec!["base.move", "\"jog\""],
        ),
        (
            base(r#"{"idle":{"fallback":"rest","fallback_clip":"nap","loop":true}}"#),
            vec!["base.idle", "\"nap\""],
        ),
        (
            r#"{"graph":"broken","params":{"speed":"f32"},"layers":[{"name":"base","timeline":"world",
                "states":{"idle":{"clip":"idle","loop":true},
                          "wave":{"clip":"wave","exit":{"marker":"impact","to":"idle"}}},
                "transitions":[{"from":"idle","to":"wave","when":"speed > 1","blend":0.1}]}]}"#
                .to_owned(),
            vec!["base.wave", "\"impact\"", "\"wave\""],
        ),
        (
            r#"{"graph":"broken","masks":{"upper":{"root":"chest"}},"layers":[
                {"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}},
                {"name":"upper","timeline":"world","mask":"upper","driven":true}]}"#
                .to_owned(),
            vec!["graph \"broken\"", "mask \"upper\"", "upper", "\"chest\""],
        ),
        (
            r#"{"graph":"broken","look":{"chain":["spine","neck"],"max_deg":40},"layers":[
                {"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}}]}"#
                .to_owned(),
            vec!["graph \"broken\"", "look", "\"neck\""],
        ),
    ];
    for (graph, names) in cases {
        let error = binding_error(&graph);
        for name in names {
            assert!(error.contains(name), "{name} is missing from: {error}");
        }
    }
}

/// A graph whose one base layer has these states and transitions, with three parameters.
fn base_layer(states: &str, transitions: &str) -> String {
    format!(
        r#"{{"graph":"bad","params":{{"speed":"f32","alive":"bool","lead":"foot"}},
            "layers":[{{"name":"base","timeline":"world","states":{states},"transitions":{transitions}}}]}}"#
    )
}

/// A graph with a base layer that loads, these top-level fields, and these extra layers.
fn with(fields: &str, layers: &str) -> String {
    format!(
        r#"{{"graph":"bad","params":{{"speed":"f32","alive":"bool"}},"masks":{{"upper":{{"root":"spine"}}}},
            {fields}"layers":[{{"name":"base","timeline":"world","states":{{"idle":{{"clip":"idle","loop":true}}}}}}{layers}]}}"#
    )
}

/// A transition from idle to walk with this condition, or a state named `wave` with this exit.
fn when(condition: &str) -> String {
    base_layer(
        r#"{"idle":{"clip":"idle","loop":true},"walk":{"clip":"walk","loop":true}}"#,
        &format!(r#"[{{"from":"idle","to":"walk","when":"{condition}","blend":0.2}}]"#),
    )
}

fn exit(exit: &str) -> String {
    base_layer(
        &format!(
            r#"{{"idle":{{"clip":"idle","loop":true}},"wave":{{"clip":"wave","exits":[{exit}]}}}}"#
        ),
        r#"[{"from":"idle","to":"wave","when":"alive","blend":0.2}]"#,
    )
}

fn state(fields: &str) -> String {
    base_layer(&format!(r#"{{"idle":{{{fields}}}}}"#), "[]")
}

#[test]
fn every_load_error_names_the_graph_the_place_and_the_rule() {
    let idle = r#""clip":"idle","loop":true"#;
    let cases: Vec<(String, &str, &str)> = vec![
        (r#"{"graph":"","layers":[]}"#.into(), "", r#""graph" is empty"#),
        (r#"{"graph":"bad","layers":[]}"#.into(), "", r#""layers" is empty"#),
        // Look-at.
        (with(r#""look":{"chain":[],"max_deg":40},"#, ""), "look", r#""chain" is empty"#),
        (with(r#""look":{"chain":["head"],"max_deg":-1},"#, ""), "look", r#""max_deg" must be a finite number of degrees"#),
        (with(r#""look":{"chain":["spine","head"],"shares":[1],"max_deg":40},"#, ""), "look", "one number for each bone"),
        (with(r#""look":{"chain":["head"],"shares":[-1],"max_deg":40},"#, ""), "look", "0 or more"),
        (with(r#""look":{"chain":["head"],"shares":[0],"max_deg":40},"#, ""), "look", "must not all be 0"),
        // Named blends.
        (with(r#""blends":{"gait":{"param":"spd","points":[[0,"idle"]]}},"#, ""), r#"blend "gait""#, r#"parameter "spd" is not in "params""#),
        (with(r#""blends":{"gait":{"param":"alive","points":[[0,"idle"]]}},"#, ""), r#"blend "gait""#, r#"declared "bool", but this needs "f32""#),
        (with(r#""blends":{"gait":{"param":"speed","points":[]}},"#, ""), r#"blend "gait""#, r#""points" is empty"#),
        (with(r#""blends":{"gait":{"param":"speed","points":[[1,"idle"],[0,"walk"]]}},"#, ""), r#"blend "gait": points[1]"#, "point values must increase"),
        (with(r#""blends":{"gait":{"param":"speed","points":[[0,{"clip":"walk","cycle_offset":2}]]}},"#, ""), r#"blend "gait": points[0]"#, r#""cycle_offset" must be between 0 and 1"#),
        (with(r#""blends":{"gait":{"param":"speed","points":[[0,{"clip":"walk","playback_scale":0}]]}},"#, ""), r#"blend "gait": points[0]"#, r#""playback_scale" must be a finite number above 0"#),
        (with(r#""blends":{"gait":{"param":"speed","points":[[0,{"blend":"trot"}]]}},"#, ""), r#"blend "gait": points[0]"#, r#"blend "trot" is not in "blends""#),
        (with(r#""blends":{"gait":{"param":"speed","points":[[0,{"blend":"gait"}]]}},"#, ""), r#"blend "gait""#, "refer back to themselves"),
        // Layers.
        (with("", r#",{"name":"","timeline":"world","driven":true}"#), "layers[1]", r#""name" is empty"#),
        (with("", r#",{"name":"base","timeline":"world","driven":true}"#), r#"layer "base""#, r#"another layer is also named "base""#),
        (with("", r#",{"name":"upper","timeline":"world","driven":true,"states":{"idle":{"clip":"idle"}}}"#), r#"layer "upper""#, "a driven layer cannot have states"),
        (with("", r#",{"name":"upper","timeline":"world"}"#), r#"layer "upper""#, r#"it has no states; give it one, or set "driven": true"#),
        (with("", r#",{"name":"upper","timeline":"world","driven":true,"transitions":[{"from":"*","to":"a","when":"true","blend":0.1}]}"#), r#"layer "upper""#, "a driven layer cannot have transitions"),
        (r#"{"graph":"bad","layers":[{"name":"base","timeline":"rig","states":{"idle":{"clip":"idle"}}}]}"#.into(), r#"layer "base""#, r#"must use the "world" timeline"#),
        (with("", r#",{"name":"upper","timeline":"world","driven":true,"mask":"legs"}"#), r#"layer "upper""#, r#"mask "legs" is not in "masks""#),
        (with("", r#",{"name":"upper","timeline":"world","initial":"wave","states":{"none":{"empty":true}}}"#), r#"layer "upper""#, r#"initial state "wave" is not one of its states"#),
        (base_layer(&format!(r#"{{"idle":{{{idle}}},"walk":{{"clip":"walk"}}}}"#), "[]"), r#"layer "base""#, r#"state "walk" cannot be reached from the initial state "idle""#),
        // Transitions and their conditions.
        (when("alive").replace("0.2}", "0.05}"), "transition base.idle -> walk", "the shortest blend is 0.1"),
        (when("alive").replace(r#","blend":0.2"#, ""), "transition base.idle -> walk", r#"give it "blend" in seconds, or "immediate": true"#),
        (when("alive").replace("0.2}", r#"0.2,"immediate":true}"#), "transition base.idle -> walk", r#"an "immediate" transition takes no "blend""#),
        (when("alive").replace(r#""from":"idle""#, r#""from":"sit""#), "transition base.sit -> walk", r#""from": state "sit" is not in layer base"#),
        (when("alive").replace(r#""to":"walk""#, r#""to":"run""#), "transition base.idle -> run", r#""to": state "run" is not in layer base"#),
        (when("sped > 1"), r#"transition base.idle -> walk: condition "sped > 1""#, r#""sped" is not a parameter, a number, true or false"#),
        (when("speed >"), r#"transition base.idle -> walk: condition "speed >""#, "expected a parameter, a number, true or false at the end"),
        (when("speed && alive"), r#"transition base.idle -> walk: condition "speed && alive""#, r#""&&" needs true or false on each side"#),
        (when("alive > 1"), r#"transition base.idle -> walk: condition "alive > 1""#, r#"">" needs a number on each side"#),
        (when("speed == alive"), r#"transition base.idle -> walk: condition "speed == alive""#, r#""==" needs the same kind on each side"#),
        (when("speed"), r#"transition base.idle -> walk: condition "speed""#, "it gives a number, not true or false"),
        (when("alive alive"), r#"transition base.idle -> walk: condition "alive alive""#, r#"unexpected "alive" after the condition"#),
        (when("(alive"), r#"transition base.idle -> walk: condition "(alive""#, r#"a "(" has no closing ")""#),
        (when("!speed"), r#"transition base.idle -> walk: condition "!speed""#, r#""!" needs true or false"#),
        (when("-alive"), r#"transition base.idle -> walk: condition "-alive""#, r#""-" needs a number"#),
        (when("abs(alive) > 1"), r#"transition base.idle -> walk: condition "abs(alive) > 1""#, "abs(...) needs a number"),
        (when(&format!("{}alive{}", "(".repeat(40), ")".repeat(40))), "transition base.idle -> walk: condition", "nests more than 32 levels deep"),
        (when(&["alive"; 33].join(" && ")), "transition base.idle -> walk: condition", "more than 64 operations"),
        // Exits.
        (exit(r#"{"to":"rest"}"#), r#"state base.wave: exits[0] (to "rest")"#, r#"state "rest" is not in layer base"#),
        (exit(r#"{"to":"idle","when":"sped"}"#), r#"state base.wave: exits[0] (to "idle"): condition "sped""#, "is not a parameter"),
        (exit(r#"{"to":"idle","sync":"marker"}"#), r#"state base.wave: exits[0] (to "idle")"#, r#"sync "marker" needs a "marker""#),
        // States.
        (state(r#""clip":"idle","blend1d":{"param":"speed","points":[[0,"idle"]]}"#), "state base.idle", r#"more than one of "clip", "variants" and "blend1d""#),
        (state(r#""loop":true"#), "state base.idle", "it plays nothing"),
        (state(r#""variants":{"foot_l":"walk","foot_r":"walk"}"#), "state base.idle", r#""variants" needs "pick""#),
        (state(r#""clip":"idle","pick":"planted_foot""#), "state base.idle", r#""pick" needs "variants""#),
        (state(r#""clip":"idle","pick_param":"lead""#), "state base.idle", r#""pick_param" needs "pick""#),
        (state(r#""variants":{"foot_l":"walk","foot_r":"walk"},"pick":"planted_foot","pick_param":"speed""#), "state base.idle", r#""pick_param": parameter "speed" is declared "f32", but this needs "foot""#),
        (state(r#""clip":"idle","exit":{"to":"idle"},"exits":[{"to":"idle"}]"#), "state base.idle", r#"both "exit" and "exits""#),
        (state(r#""clip":"idle","min_seconds":-1"#), "state base.idle", r#""min_seconds" must be a finite number, 0 or more"#),
        (state(r#""clip":"idle","rate":0"#), "state base.idle", r#""rate" must be a finite number above 0"#),
        (state(r#""clip":"idle","max_cycle_hz":0"#), "state base.idle", r#""max_cycle_hz" must be a finite number above 0"#),
        (state(r#""clip":"idle","fallback_clip":"walk""#), "state base.idle", r#""fallback_clip" needs "fallback""#),
        (state(r#""blend1d":{"param":"speed","points":[]}"#), "state base.idle: blend1d", r#""points" is empty"#),
        (state(r#""clip":"idle","orient_warp":{"param":"turn","max_deg":30}"#), "state base.idle: orient_warp", r#""param": parameter "turn" is not in "params""#),
        (state(r#""clip":"idle","orient_warp":{"param":"speed","max_deg":90}"#), "state base.idle: orient_warp", r#""max_deg" must be between 0 and 60"#),
        // Empty states.
        (with("", r#",{"name":"upper","timeline":"world","states":{"none":{"empty":true,"min_seconds":-1}}}"#), "state upper.none", r#""min_seconds" must be a finite number, 0 or more"#),
    ];
    let mut anim = Anim::with_capacity(1);
    for (json, place, rule) in &cases {
        let error = load(&mut anim, "bad.json", json)
            .err()
            .unwrap_or_else(|| panic!("this graph loads:\n{json}"))
            .to_string();
        assert!(error.starts_with("bad.json: "), "{error}");
        if !json.contains(r#""graph":"""#) {
            assert!(error.starts_with(r#"bad.json: graph "bad": "#), "{error}");
        }
        assert!(error.contains(place), "{place:?} is missing from: {error}");
        assert!(error.contains(rule), "{rule:?} is missing from: {error}");
    }
}

#[test]
fn foot_placement_errors_name_the_preset_and_the_rule() {
    let standing = r#"{"graph":"standing","layers":[{"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}}]}"#;
    let ogre = RigConfig {
        foot_placement: Some("ogre".into()),
        ..RigConfig::default()
    };
    let table = |default: &str, ogre: &str| {
        format!(
            r#"{{"FootPlacement":{{"Default":{{"Pelvis":"hips","Torso":"spine"{default}}},"Units":{{"ogre":{{{ogre}}}}}}}}}"#
        )
    };
    let cases = [
        (
            table(r#","MaxYaw":90"#, ""),
            r#"feet.json: FootPlacement Default: "MaxYaw" must be from 0 to 60 degrees"#,
        ),
        (
            table("", r#""MinStride":2"#),
            r#"feet.json: FootPlacement Units "ogre": "MinStride" must be above 0 and at most 1"#,
        ),
        (
            table("", r#""MaxStride":0.5"#),
            r#"FootPlacement Units "ogre": "MaxStride" must be a finite number, 1 or more"#,
        ),
        (
            table("", r#""MaxPelvisDrop":-1"#),
            r#"FootPlacement Units "ogre": "MaxPelvisDrop" must be a finite number of metres, 0 or more"#,
        ),
        (
            table("", r#""Reach":0"#),
            r#"FootPlacement Units "ogre": "Reach" must be above 0 and at most 1"#,
        ),
        (
            table("", r#""ReleaseSeconds":0"#),
            r#"FootPlacement Units "ogre": "ReleaseSeconds" must be a finite number above 0"#,
        ),
        (
            table("", r#""Pelvis":"tail""#),
            r#"graph "standing": foot placement preset "ogre": no bone named "tail" in the model"#,
        ),
        (
            table("", r#""Torso":"hips""#),
            r#"foot placement preset "ogre": Torso "hips" is not below the pelvis, "hips""#,
        ),
        (
            table("", r#""Left":{"Knee":"foot_l"}"#),
            r#"foot placement preset "ogre": Left: Knee "foot_l" is not a child of the hip, "thigh_l""#,
        ),
        (
            table("", r#""Right":{"Ankle":"ball_r"}"#),
            r#"foot placement preset "ogre": Right: Ankle "ball_r" is not a child of the knee, "calf_r""#,
        ),
        (
            table("", r#""Left":{"Toe":"calf_l"}"#),
            r#"foot placement preset "ogre": Left: Toe "calf_l" is not below the ankle, "foot_l""#,
        ),
        (
            table("", r#""Pelvis":"spine","Torso":"head""#),
            r#"foot placement preset "ogre": Left: Hip "thigh_l" is not below the pelvis, "spine""#,
        ),
    ];
    for (feet, expected) in &cases {
        let error = bind_rig(standing, &legged(), &ogre, Some(feet))
            .expect_err(expected)
            .to_string();
        assert!(
            error.contains(expected),
            "{expected:?} is missing from: {error}"
        );
    }
    // The same table without the mistakes binds.
    bind_rig(standing, &legged(), &ogre, Some(&table("", ""))).expect("a sound table binds");
}

#[test]
fn overflowing_blend_advance_keeps_the_last_phase() {
    let mut model = figure();
    let raise = model.clips.iter_mut().find(|c| c.name == "raise").unwrap();
    raise.duration = 0.1;
    raise.fps = 100;
    let mut markers = model.sidecar.clips["wave"].clone();
    markers.frames = 1;
    markers.events[0].frame = 0.5;
    model.sidecar.clips.insert("raise".into(), markers);
    let json = state(
        r#""loop":true,"rate":1e38,"blend1d":{"param":"speed","points":[[0,{"clip":"raise","cycle_offset":0.25}]]}"#,
    );
    let mut run = Run::with_model(&json, &model, 1).unwrap();
    run.step();
    for _ in 0..3 {
        run.step_by(1.);
        assert!(run.anim.events().is_empty());
        assert_eq!(
            run.anim
                .layer_view(run.rig, run.layer("base"))
                .unwrap()
                .phase(),
            0.25
        );
        assert!(near(run.translation(ARM_L), Vec3::new(0.32, 0.605, 0.)));
    }
}

#[test]
fn overflowing_play_samples_the_start_then_advances_from_it() {
    let mut run = Run::new(&state(r#""clip":"idle""#)).unwrap();
    let layer = run.layer("base");
    let raise = run.anim.clip(FIGURE, "raise").unwrap();
    run.anim.rig(run.rig).play(
        layer,
        raise,
        &Play {
            start: 0.2,
            speed: 3e38,
            ..Play::default()
        },
    );
    run.step_by(2.);
    assert_eq!(run.anim.layer_view(run.rig, layer).unwrap().phase(), 0.2);
    assert!(near(run.translation(ARM_L), Vec3::new(0.32, 0.58, 0.)));
    assert!(run.anim.events().is_empty());
    // Start a fresh timeline so adding this tiny interval to 2.0 doesn't round it away.
    run.clocks = Timelines::new(1);
    run.step_by(1e-39);
    assert!(near(run.translation(ARM_L), Vec3::new(0.32, 0.73, 0.)));
}

#[test]
fn reverse_blend_entry_can_exceed_the_f32_cycle_range() {
    let json = state(
        r#""reverse":true,"loop":false,"blend1d":{"param":"speed","points":[[0,{"clip":"raise","playback_scale":1e-39}]]}"#,
    );
    let mut run = Run::new(&json).unwrap();
    run.step();
    assert!(near(run.translation(ARM_L), Vec3::new(0.32, 0.98, 0.)));
}

#[test]
fn overflowing_time_sum_holds_the_clip() {
    for source in [
        r#""clip":"wave""#,
        r#""blend1d":{"param":"speed","points":[[0,"wave"]]}"#,
    ] {
        let mut model = figure();
        model
            .clips
            .iter_mut()
            .find(|c| c.name == "wave")
            .unwrap()
            .duration = 3e38;
        let json = state(&format!(r#""loop":true,"rate":2e38,{source}"#));
        let mut run = Run::with_model(&json, &model, 1).unwrap();
        run.step();
        run.step_by(1.);
        let layer = run.layer("base");
        let phase = run.anim.layer_view(run.rig, layer).unwrap().phase();
        assert!((phase - 2. / 3.).abs() < 1e-6);
        run.step_by(1.);
        assert_eq!(run.anim.layer_view(run.rig, layer).unwrap().phase(), phase);
        assert!(run.anim.events().is_empty());
    }
}

#[test]
fn finite_marker_crossings_follow_playback_order() {
    let edges = &[("A", 0.), ("C", 5.), ("D", 5.), ("B", 10.)][..];
    let middle = &[("E", 1.), ("M", 6.), ("L", 9.)][..];
    // Marker frames are tenths. Bursts can exceed the initial 32 events per rig slot.
    // Each string gives the exact stream, including ties and both sides of a wrap.
    #[rustfmt::skip]
    let cases = [
        (edges, 1., 0., 1., 0.5, false, true, 1, "CD".into()),
        (edges, 1., 0., 1., 1., false, false, 1, "CDB".into()),
        (edges, 1., 0., 1., 1., true, false, 1, "DCA".into()),
        (edges, 1., 0., 1., 1., false, true, 1, "CDBA".into()),
        (edges, 1., 0., 1., 1., true, true, 1, "DCAB".into()),
        (edges, 1., 0., 1., 3.5, false, true, 1, "CDBACDBACDBACD".into()),
        (edges, 1., 0., 1., 3.5, true, true, 1, "DCABDCABDCABDC".into()),
        (edges, 1., 0., 1., 40., false, true, 5, "CDBA".repeat(40)),
        (edges, 1., 0., 1., 40., true, true, 1, "DCAB".repeat(40)),
        // Cycle 4097 is outside the span despite accumulated f32 rounding.
        (&[("A", 0.)], 1. + 1. / 16384., 0.99, 1., 4096.2, false, true, 129, "A".repeat(4096)),
        (middle, 1., 0., 300045., 1./60., false, true, 1, "EML".repeat(5000) + "EM"),
        (middle, 1., 0., 300045., 1./60., true, true, 1, "LME".repeat(5000) + "LM"),
        (&[("A", 0.), ("B", 10.), ("C", 5.)], 1., 0., 1., 5000., true, true, 1, "CAB".repeat(5000)),
    ];
    for (markers, duration, from, rate, dt, reverse, looped, slots, expected) in cases {
        let mut model = figure();
        model
            .clips
            .iter_mut()
            .find(|c| c.name == "wave")
            .unwrap()
            .duration = duration;
        model.sidecar.clips.get_mut("wave").unwrap().events = markers
            .iter()
            .map(|&(name, frame)| Marker {
                name: name.into(),
                frame,
            })
            .collect();
        let json = state(&format!(
            r#""clip":"wave","loop":{looped},"reverse":{reverse},"rate":{rate}"#
        ));
        let mut run = Run::with_model(&json, &model, slots).unwrap();
        run.step();
        if from > 0. {
            run.step_by(from);
        }
        run.step_by(dt);
        let actual: String = run
            .anim
            .events()
            .iter()
            .map(|event| {
                let amper_client_core::AnimEvent::Marker { name, .. } = event else {
                    panic!("{event:?}")
                };
                markers
                    .iter()
                    .find(|(key, _)| run.anim.marker(key) == Some(*name))
                    .unwrap()
                    .0
            })
            .collect();
        assert_eq!(actual.len(), expected.len(), "dt={dt} reverse={reverse}");
        assert_eq!(actual, expected, "dt={dt} reverse={reverse}");
    }
}

#[test]
fn blend_limit_counts_repeated_subtrees_before_binding() {
    // 256 references plus 256 copies of 255 points hit the limit exactly.
    let graph = |width| {
        let points = |n, leaf: &str| {
            (0..n)
                .map(|i| format!("[{i},{leaf}]"))
                .collect::<Vec<_>>()
                .join(",")
        };
        let root = points(256, r#"{"blend":"gait"}"#);
        let leaves = points(width, r#""walk""#);
        state(&format!(
            r#""blend1d":{{"param":"speed","points":[{root}]}}"#
        ))
        .replace(
            r#""layers""#,
            &format!(r#""blends":{{"gait":{{"param":"speed","points":[{leaves}]}}}},"layers""#),
        )
    };
    let mut anim = Anim::with_capacity(1);
    load(&mut anim, "limit.json", &graph(255)).unwrap();
    let error = load(&mut anim, "limit.json", &graph(256))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            r#"graph "bad": state base.idle: blend1d: expands to more than 65,536 points"#
        ),
        "{error}"
    );
}

#[test]
fn overflowing_graph_numbers_fail_in_the_json_reader() {
    for fields in [
        r#""foot_lock":{"ease":1e39},"#,
        r#""blends":{"gait":{"param":"speed","points":[[1e39,"idle"]]}},"#,
    ] {
        let error = load(&mut Anim::with_capacity(1), "bad.json", &with(fields, ""))
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("bad.json: number out of range"),
            "{error}"
        );
    }
}

fn travelling() -> Model {
    let mut model = figure();
    let track = &mut model.clips[1].tracks[0];
    track.translation = Some(Track::Samples(
        (0..=10)
            .map(|i| Vec3::new(0., 0.5, i as f32 * 0.2))
            .collect(),
    ));
    track.rotation = Some(Track::Samples(
        (0..=10)
            .map(|i| Quat::from_rotation_y(i as f32 * 0.1))
            .collect(),
    ));
    model
}

#[test]
fn root_motion_wraps_and_leaves_default_pose_alone() {
    let json = r#"{"graph":"travel","layers":[{"name":"base","timeline":"world","states":{"go":{"clip":"walk","loop":true,"root_motion":true}}}]}"#;
    for enabled in [false, true] {
        let mut run = Run::with_model(
            &json.replace("true}", &format!("{enabled}}}")),
            &travelling(),
            1,
        )
        .unwrap();
        run.step();
        run.step_by(0.75);
        run.step_by(1.5);
        let motion = run
            .anim
            .layer_view(run.rig, run.layer("base"))
            .unwrap()
            .root_motion();
        let factor = if enabled { 1. } else { 0. };
        assert!((motion.translation.z - 3. * factor).abs() < 1e-5);
        assert!((motion.yaw - 1.5 * factor).abs() < 1e-5);
        assert!((run.translation(HIPS).z - 0.5 * (1. - factor)).abs() < 1e-5);
        let layer = run.layer("base");
        let world = run.anim.rig(run.rig).apply_root_motion(layer).unwrap();
        assert!(world.translation.is_finite());
        assert!(run.anim.rig(run.rig).apply_root_motion(layer).is_none());
    }
}

#[test]
fn root_motion_blends_velocity_and_reverses() {
    let json = r#"{"graph":"mix","params":{"mix":"f32","back":"bool"},"layers":[{"name":"base","timeline":"world","states":{
      "move":{"root_motion":true,"loop":true,"blend1d":{"param":"mix","points":[[0,"idle"],[1,"walk"]]}},
      "back":{"clip":"walk","reverse":true,"loop":true,"root_motion":true}},
      "transitions":[{"from":"move","to":"back","when":"back","blend":0.2}]}]}"#;
    let mut run = Run::with_model(json, &travelling(), 1).unwrap();
    run.set("mix", 0.5);
    run.step();
    let check = |run: &Run, expected: f32| {
        let delta = run
            .anim
            .layer_view(run.rig, run.layer("base"))
            .unwrap()
            .root_motion();
        assert!((delta.translation.z - expected).abs() < 1e-5, "{delta:?}");
        assert!((delta.yaw - expected * 0.5).abs() < 1e-5);
        assert!(run.anim.pose(run.rig).unwrap().rotations[0].abs_diff_eq(Quat::IDENTITY, 1e-5));
    };
    let before = allocations();
    for _ in 0..16 {
        run.step_by(0.25);
        check(&run, 0.25);
    }
    assert_eq!(allocations(), before);
    run.set("back", 1.);
    for expected in [0.1, -0.05, -0.2] {
        run.step_by(0.1);
        check(&run, expected);
    }
}

#[test]
fn direction_grid_keeps_phase_across_different_stride_lengths() -> Result<(), Error> {
    let grid = json_blocks(REFERENCE)
        .into_iter()
        .find(|block| block.contains("\"strafe\""))
        .expect("spec grid");
    let mut model = figure();
    // A head track on every leaf measures phase independently of the hip weights.
    for clip in &mut model.clips {
        if clip.name == "walk_right" {
            clip.duration = 2.;
            clip.fps = 5;
        }
        if clip.name != "nod" {
            clip.tracks.push(BoneTrack {
                bone: HEAD as u32,
                rotation: None,
                translation: Some(Track::Samples(
                    (0..=10).map(|i| Vec3::Z * (i as f32 / 10.)).collect(),
                )),
            });
        }
    }
    let mut run = Run::with_model(&grid, &model, 1)?;
    run.set("speed", 1.5);
    run.set("angle", 22.5);
    run.step();
    run.step_by(0.25);
    let weights: Vec<_> = run.blend("base").into_iter().map(|(_, w)| w).collect();
    assert_eq!(weights, [0.1875, 0.5625, 0.0625, 0.1875]);
    assert!(near(run.translation(HEAD), Vec3::Z * 0.25));
    run.set("angle", 67.5);
    run.step_by(0.5);
    assert!(near(run.translation(HEAD), Vec3::Z * 0.5));
    run.set("angle", 120.);
    run.set("speed", 3.);
    run.step_by(1.5);
    let mut single = Run::with_model(
        r#"{"graph":"single","layers":[{"name":"base","timeline":"world","states":{"right":{"clip":"walk_right","loop":true}}}]}"#,
        &model,
        1,
    )?;
    single.step();
    single.step_by(0.5);
    let pose = run.anim.pose(run.rig).unwrap();
    let direct = single.anim.pose(single.rig).unwrap();
    assert_eq!(pose.translations, direct.translations);
    assert_eq!(pose.rotations, direct.rotations);
    Ok(())
}

#[test]
fn humanoid_actions_from_the_book() -> Result<(), Error> {
    let graph = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/motion/humanoid.graph.json"
    ))
    .expect("book graph");
    let mut model = legged();
    let mut walk = travelling().clips.remove(1);
    walk.tracks[0].rotation = None;
    model.clips[1] = walk.clone();
    walk.name = "run".into();
    walk.tracks[0].translation = Some(Track::Samples(
        (0..=10)
            .map(|i| Vec3::new(0., 0.5, i as f32 * 0.4))
            .collect(),
    ));
    model.clips[2] = walk;
    for (name, bone, turn) in [
        ("attack", ARM_L, 1.2),
        ("hit", 1, -0.5),
        ("death", HIPS, 1.5),
    ] {
        model.clips.push(Clip {
            name: name.into(),
            fps: 10,
            duration: 1.,
            sample_count: 11,
            tracks: vec![BoneTrack {
                bone: bone as u32,
                translation: None,
                rotation: Some(Track::Samples(
                    (0..=10)
                        .map(|i| Quat::from_rotation_x(turn * i as f32 / 10.))
                        .collect(),
                )),
            }],
        });
    }
    model.sidecar.clips.insert(
        "attack".into(),
        ClipMarkers {
            frames: 11,
            strike: Some([3., 5.]),
            ..Default::default()
        },
    );
    let mut run = Run::with_model(&graph, &model, 1)?;
    run.palettes = PaletteArena::new(1, 32);
    run.step();
    assert_eq!(run.state("base").as_deref(), Some("idle"));
    let mut old = Run::with_model(&worked_example(), &model, 1)?;
    old.palettes = PaletteArena::new(1, 32);
    old.step();
    assert_eq!(
        run.anim.pose(run.rig).unwrap().translations,
        old.anim.pose(old.rig).unwrap().translations
    );
    run.set("speed", 3.);
    run.step_by(0.1);
    run.step_by(0.2);
    assert_eq!(run.state("base").as_deref(), Some("move"));
    assert_eq!(
        run.blend("base"),
        [("walk".into(), 0.5), ("run".into(), 0.5)]
    );
    let travel = run
        .anim
        .layer_view(run.rig, run.layer("base"))
        .unwrap()
        .root_motion();
    assert!(near(travel.translation, Vec3::Z * 0.6));
    run.anim
        .rig(run.rig)
        .set_root(glam::Affine3A::from_translation(travel.translation));
    run.set("attack", 1.);
    run.step_by(0.1);
    run.set("attack", 0.);
    assert_eq!(run.state("base").as_deref(), Some("attack"));
    assert!(!run.anim.motion(run.rig).unwrap().strike);
    run.step_by(0.4);
    assert!(run.anim.motion(run.rig).unwrap().strike);
    run.step_by(0.2);
    assert!(!run.anim.motion(run.rig).unwrap().strike);
    run.step_by(0.41);
    run.step_by(0.1);
    assert_eq!(run.state("base").as_deref(), Some("move"));
    run.set("hit", 1.);
    run.step_by(0.1);
    run.set("hit", 0.);
    run.step_by(0.4);
    assert_eq!(run.state("reaction").as_deref(), Some("hit"));
    assert_eq!(run.state("base").as_deref(), Some("move"));
    assert!(
        run.anim.pose(run.rig).unwrap().rotations[1].abs_diff_eq(Quat::from_rotation_x(-0.2), 1e-5)
    );
    run.set("dead", 1.);
    for _ in 0..15 {
        run.step_by(0.1);
    }
    assert_eq!(run.state("base").as_deref(), Some("death"));
    assert_eq!(run.weight("reaction"), 0.);
    assert!(
        run.anim.pose(run.rig).unwrap().rotations[HIPS]
            .abs_diff_eq(Quat::from_rotation_x(1.5), 1e-5)
    );
    Ok(())
}

#[test]
fn extracted_blend_seek_repositions_the_shared_clock() {
    let mut model = travelling();
    // Nonlinear displacement distinguishes the interval after the seek.
    model.clips[1].tracks[0].translation = Some(Track::Samples(
        (0..=10).map(|i| Vec3::Z * (i * i) as f32).collect(),
    ));
    let json = r#"{"graph":"seek","params":{"mix":"f32"},"layers":[{"name":"base","timeline":"world","states":{
      "move":{"root_motion":true,"loop":true,"blend1d":{"param":"mix","points":[[0,{"clip":"walk","cycle_offset":0.2,"playback_scale":2}]]}}
    }}]}"#;
    let mut run = Run::with_model(json, &model, 1).unwrap();
    run.step();
    let layer = run.layer("base");
    run.anim.rig(run.rig).set_time(0.7);
    run.step_by(0.1);
    let view = run.anim.layer_view(run.rig, layer).unwrap();
    assert_eq!(view.root_motion(), Default::default());
    assert!((view.phase() - 0.7).abs() < 1e-5);
    run.step_by(0.05);
    let view = run.anim.layer_view(run.rig, layer).unwrap();
    assert!((view.phase() - 0.8).abs() < 1e-5);
    assert!((view.root_motion().translation.z - 15.).abs() < 1e-4);
}

#[test]
fn reverse_wrap_fades_into_unextracted_pose_and_seek_clears_velocity() {
    let json = r#"{"graph":"reverse","params":{"off":"bool"},"layers":[{"name":"base","timeline":"world","states":{
      "back":{"clip":"walk","reverse":true,"loop":true,"root_motion":true},
      "plain":{"clip":"walk","loop":true}},
      "transitions":[{"from":"back","to":"plain","when":"off","blend":0.4}]}]}"#;
    let mut run = Run::with_model(json, &travelling(), 1).unwrap();
    let layer = run.layer("base");
    run.step();
    run.step_by(2.25);
    let motion = |run: &Run| run.anim.layer_view(run.rig, layer).unwrap().root_motion();
    assert!((motion(&run).translation.z + 4.5).abs() < 1e-5);
    assert!((motion(&run).yaw + 2.25).abs() < 1e-5);
    run.set("off", 1.);
    run.step_by(0.1);
    assert!((motion(&run).translation.z + 0.2).abs() < 1e-5);
    run.anim.rig(run.rig).set_time(0.5);
    for _ in 0..6 {
        run.step_by(0.1);
        assert_eq!(motion(&run), Default::default());
    }
    run.step_by(0.25);
    assert!((run.translation(HIPS).z - 0.5).abs() < 1e-4);
}

#[test]
fn eight_direction_strafe_interpolates_across_the_back_seam() {
    use serde_json::json;
    let mut model = figure();
    let mut rows = json!({});
    let mut points = Vec::new();
    for i in 0..8 {
        for speed in ["walk", "run"] {
            let mut clip = model.clips[1].clone();
            clip.name = format!("{speed}{i}");
            model.clips.push(clip);
        }
        let row = format!("row{i}");
        rows[&row] =
            json!({"param":"speed","points":[[2,format!("walk{i}")],[4,format!("run{i}")]]});
        points.push(json!([i * 45 - 180, {"blend":row}]));
    }
    points.push(json!([180, {"blend":"row0"}]));
    let graph = json!({"graph":"circle","params":{"angle":"f32","speed":"f32"},"blends":rows,
    "layers":[{"name":"base","timeline":"world","states":{"move":{
        "loop":true,"blend1d":{"param":"angle","points":points}
    }}}]});
    let mut run = Run::with_model(&graph.to_string(), &model, 1).unwrap();
    run.set("speed", 3.);
    for i in 0..8 {
        run.set("angle", i as f32 * 45. - 157.5);
        run.step();
        let expected: Vec<_> = [i, (i + 1) % 8]
            .into_iter()
            .flat_map(|j| ["walk", "run"].map(|speed| (format!("{speed}{j}"), 0.25)))
            .collect();
        assert_eq!(run.blend("base"), expected);
    }
    let seam = [-180., 180.].map(|angle| {
        run.set("angle", angle);
        run.step_by(0.);
        run.blend("base")
    });
    assert_eq!(seam[0], seam[1]);
}

#[test]
fn fractional_cycle_boundaries_count_each_wrap_once() {
    let mut model = travelling();
    model.clips[1].duration = 0.1;
    model.clips[1].fps = 100;
    for reverse in [false, true] {
        let json = r#"{"graph":"short","layers":[{"name":"base","timeline":"world","states":{
            "move":{"clip":"walk","loop":true,"root_motion":true,"reverse":BACK}
        }}]}"#
            .replace("BACK", &reverse.to_string());
        let mut run = Run::with_model(&json, &model, 1).unwrap();
        run.step();
        run.step_by(0.7);
        let delta = run
            .anim
            .layer_view(run.rig, run.layer("base"))
            .unwrap()
            .root_motion();
        let cycles = if reverse { -7. } else { 7. };
        assert!(
            (delta.translation.z - 2. * cycles).abs() < 1e-4,
            "{delta:?}"
        );
        assert!((delta.yaw - cycles).abs() < 1e-4);
    }
}

#[test]
fn root_motion_preserves_a_full_turn_in_one_update_in_both_directions() {
    use std::f32::consts::TAU;
    let mut model = travelling();
    model.clips[1].tracks[0].rotation = Some(Track::Samples(
        (0..=10)
            .map(|i| Quat::from_rotation_y(TAU * i as f32 / 10.))
            .collect(),
    ));
    for (reverse, expected) in [(false, TAU), (true, -TAU)] {
        let json = r#"{"graph":"turn","layers":[{"name":"base","timeline":"world","states":{
            "turn":{"clip":"walk","loop":true,"root_motion":true,"reverse":BACK}
        }}]}"#
            .replace("BACK", &reverse.to_string());
        let mut run = Run::with_model(&json, &model, 1).unwrap();
        run.step();
        run.step_by(1.);
        let delta = run
            .anim
            .layer_view(run.rig, run.layer("base"))
            .unwrap()
            .root_motion();
        assert!((delta.yaw - expected).abs() < 1e-5, "{delta:?}");
    }
}

#[test]
fn rules_and_layer_agree_at_fixed_rates() {
    let mut model = figure();
    model.sidecar.clips.get_mut("wave").unwrap().events[0].frame = 7.;
    for (hz, speed) in [(60, 1.), (60, 1.5), (30, 0.5), (90, 1.25), (60, 0.7)] {
        let tick = model.sidecar.clip_events("wave", hz, speed).unwrap()[0].tick;
        let mut run = Run::with_model(
            &state(&format!(r#""clip":"wave","rate":{speed}"#)),
            &model,
            1,
        )
        .unwrap();
        run.step();
        for i in 1..=tick + 2 {
            run.step_by(1.0 / hz as f32);
            let view = run.anim.layer_view(run.rig, run.layer("base")).unwrap();
            assert_eq!(view.events(), run.anim.events());
            assert_eq!(
                view.events().len(),
                usize::from(i == tick),
                "{hz} {speed} tick {i}"
            );
        }
    }
}

#[test]
fn blended_events_use_current_weights_and_shared_clock() {
    let json = state(
        r#""loop":true,"blend1d":{"param":"speed","points":[[0,{"clip":"idle"}],[1,{"clip":"wave","playback_scale":2,"cycle_offset":0.1}]]}"#,
    );
    let mut run = Run::new(&json).unwrap();
    run.step();
    run.step_by(0.24);
    run.set("speed", 0.5);
    run.step_by(0.02);
    assert_eq!(run.anim.events().len(), 1);
    run.set("speed", 0.4);
    run.step_by(0.5);
    assert!(run.anim.events().is_empty());
    run.set("speed", 0.9);
    run.step_by(0.01);
    assert!(run.anim.events().is_empty());
    run.step_by(1.);
    assert_eq!(run.anim.events().len(), 2);
}

#[test]
fn transitions_fire_entry_once_and_stop_the_outgoing_clock() {
    let mut model = figure();
    let mut markers = model.sidecar.clips["wave"].clone();
    markers.events[0] = Marker {
        name: "hit".into(),
        frame: 0.,
    };
    model.sidecar.clips.insert("idle".into(), markers);
    let json = base_layer(
        r#"{"idle":{"clip":"wave"},"next":{"clip":"idle","loop":true}}"#,
        r#"[{"from":"idle","to":"next","when":"speed > 0","blend":0.2}]"#,
    );
    let mut run = Run::with_model(&json, &model, 1).unwrap();
    run.step();
    run.step_by(0.55);
    run.set("speed", 1.);
    run.step_by(0.1);
    assert!(
        matches!(run.anim.events(), [amper_client_core::AnimEvent::Marker{name,..}] if Some(*name) == run.anim.marker("hit"))
    );
    run.step_by(0.1);
    assert!(run.anim.events().is_empty());
}

#[test]
fn held_frames_clear_both_lists_and_catch_up_once() {
    let mut run = Run::new(&state(r#""clip":"wave","loop":true"#)).unwrap();
    run.anim
        .rig(run.rig)
        .set_update_rate(amper_anim::UpdateRate::Quarter);
    run.step();
    for count in [0, 0, 0, 2, 0, 0, 0, 2] {
        run.step_by(0.5);
        assert_eq!(run.anim.events().len(), count);
        assert_eq!(
            run.anim
                .layer_view(run.rig, run.layer("base"))
                .unwrap()
                .events(),
            run.anim.events()
        );
    }
}

#[test]
fn marker_only_reload_rebinds_existing_rig() {
    let mut run = Run::new(&state(r#""clip":"wave""#)).unwrap();
    run.step();
    let mut model = figure();
    model.sidecar.clips.get_mut("wave").unwrap().events[0] = Marker {
        name: "flash".into(),
        frame: 2.,
    };
    let clip = run.anim.clip(FIGURE, "wave").unwrap();
    assert_eq!(
        run.anim.clip_events(FIGURE, clip, 60, 1.).unwrap()[0].tick,
        36
    );
    run.anim.register_model(FIGURE, &model).unwrap();
    let updated = run.anim.clip_events(FIGURE, clip, 60, 1.).unwrap();
    assert_eq!((updated[0].name, updated[0].tick), ("flash", 12));
    run.step();
    run.step_by(0.25);
    assert!(
        matches!(run.anim.events(), [amper_client_core::AnimEvent::Marker{name,..}] if Some(*name) == run.anim.marker("flash"))
    );
    run.step_by(0.5);
    assert!(run.anim.events().is_empty());
}

#[test]
fn a_speed_change_advances_from_the_previous_sample() {
    let mut model = figure();
    model.sidecar.clips.get_mut("wave").unwrap().cycle_speed = Some(1.);
    let mut run = Run::with_model(
        &state(r#""clip":"wave","loop":true,"speed_warp":true"#),
        &model,
        1,
    )
    .unwrap();
    run.set("speed", 0.8);
    run.step();
    run.step_by(0.5);
    assert!(run.anim.events().is_empty());
    run.set("speed", 1.25);
    run.step_by(0.17);
    assert_eq!(run.anim.events().len(), 1);
    run.step_by(0.17);
    assert!(run.anim.events().is_empty());
}

#[test]
fn starting_on_a_marker_does_not_repeat_it_after_rounding() {
    let mut model = figure();
    model.sidecar.clips.get_mut("wave").unwrap().events[0].frame = 7.;
    let mut run = Run::with_model(&state(r#""clip":"idle","loop":true"#), &model, 1).unwrap();
    let layer = run.layer("base");
    let wave = run.anim.clip(FIGURE, "wave").unwrap();
    run.anim.rig(run.rig).play(
        layer,
        wave,
        &Play {
            start: 0.7,
            ..Play::default()
        },
    );
    run.step();
    assert_eq!(run.anim.events().len(), 1);
    run.step();
    assert!(run.anim.events().is_empty());
    run.anim.rig(run.rig).set_time(0.7);
    run.step();
    run.step();
    assert!(run.anim.events().is_empty());
}

#[test]
fn both_loop_endpoints_fire_once_at_each_fixed_boundary() {
    let mut model = figure();
    model.sidecar.clips.get_mut("wave").unwrap().events = vec![
        Marker {
            name: "entry".into(),
            frame: 0.,
        },
        Marker {
            name: "end".into(),
            frame: 10.,
        },
    ];
    for reverse in [false, true] {
        let mut run = Run::with_model(
            &state(&format!(r#""clip":"wave","loop":true,"reverse":{reverse}"#)),
            &model,
            1,
        )
        .unwrap();
        run.step();
        assert_eq!(run.anim.events().len(), 1);
        for tick in 1..=91 {
            run.step_by(1. / 30.);
            let expected = if tick % 30 == 0 { 2 } else { 0 };
            assert_eq!(
                run.anim.events().len(),
                expected,
                "tick {tick} reverse {reverse}"
            );
        }
    }
}

#[test]
fn pose_hook_reads_only_this_updates_layer_markers() {
    #[derive(Default)]
    struct Hook(usize);
    impl amper_anim::PoseHooks for Hook {
        fn edit_pose(&mut self, edit: &mut amper_anim::PoseEdit<'_>) {
            self.0 = edit.layer(LayerId(0)).unwrap().events().len();
        }
    }
    let mut run = Run::new(&state(r#""clip":"wave","loop":true"#)).unwrap();
    run.step();
    let mut hook = Hook::default();
    for (index, dt, count) in [(1, 0.625, 1), (2, 0.125, 0)] {
        let time = FrameTime {
            index,
            dt,
            real_dt: dt,
            now: index as f64,
            fixed: true,
        };
        run.clocks.begin(time);
        run.anim
            .update_with_hooks(time, &run.clocks, &mut run.palettes, Some(&mut hook));
        run.clocks.end_frame();
        assert_eq!(hook.0, count);
        assert_eq!(run.anim.events().len(), count);
    }
}

#[test]
fn blend_seek_to_marker_excludes_departure_in_both_directions() {
    for (reverse, frame) in [(false, 7.), (true, 6.)] {
        let mut model = figure();
        model.sidecar.clips.get_mut("wave").unwrap().events[0].frame = frame;
        let json = state(&format!(
            r#""loop":true,"reverse":{reverse},"blend1d":{{"param":"speed","points":[[0,{{"clip":"wave"}}],[1,{{"clip":"idle"}}]]}}"#
        ));
        let mut run = Run::with_model(&json, &model, 1).unwrap();
        run.step();
        run.anim.rig(run.rig).set_time(frame / 10.);
        run.step();
        assert!(run.anim.events().is_empty());
        run.step_by(0.125);
        assert!(run.anim.events().is_empty(), "reverse={reverse}");
        run.step_by(0.875);
        assert_eq!(run.anim.events().len(), 1);
    }
}

#[test]
fn reverse_one_shot_fades_at_zero_unless_held() {
    for hold in [false, true] {
        let json = format!(
            r#"{{"graph":"back","layers":[
            {{"name":"base","timeline":"world","states":{{"idle":{{"clip":"idle","loop":true}}}}}},
            {{"name":"upper","timeline":"world","states":{{"gesture":{{
                "clip":"wave","reverse":true,"loop":false,"hold_last":{hold}
            }}}}}}
        ]}}"#
        );
        let mut run = Run::new(&json).unwrap();
        run.step();
        run.step_by(0.5);
        assert_eq!(run.weight("upper"), 1.);
        run.step_by(0.5);
        run.step_by(0.25);
        run.step();
        assert_eq!(run.weight("upper"), if hold { 1. } else { 0. });
    }
}

#[test]
fn blend_offset_marker_fires_once_on_entry_and_once_per_lap() {
    let mut model = figure();
    model.sidecar.clips.get_mut("wave").unwrap().events[0].frame = 7.;
    let json = state(
        r#""loop":true,"blend1d":{"param":"speed","points":[[0,{"clip":"wave","cycle_offset":0.7}]]}"#,
    );
    let mut run = Run::with_model(&json, &model, 1).unwrap();
    run.step();
    assert_eq!(run.anim.events().len(), 1);
    run.step_by(0.125);
    assert!(run.anim.events().is_empty());
    run.step_by(2.875);
    assert_eq!(run.anim.events().len(), 3);
}

#[test]
fn blend_entry_matches_marker_phase_on_a_short_clip() {
    let mut model = figure();
    model
        .clips
        .iter_mut()
        .find(|c| c.name == "wave")
        .unwrap()
        .duration = 0.3;
    let metadata = model.sidecar.clips.get_mut("wave").unwrap();
    metadata.frames = 3;
    metadata.events[0].frame = 1.;
    let json = state(
        r#""loop":true,"blend1d":{"param":"speed","points":[[0,{"clip":"wave","cycle_offset":0.33333334}]]}"#,
    );
    let mut run = Run::with_model(&json, &model, 1).unwrap();
    run.step();
    assert_eq!(run.anim.events().len(), 1);
    run.step_by(0.125);
    assert!(run.anim.events().is_empty());
}

#[test]
fn wrapped_seek_does_not_replay_the_departure_marker() {
    for source in [
        r#""clip":"wave""#,
        r#""blend1d":{"param":"speed","points":[[0,"wave"]]}"#,
    ] {
        for (reverse, frame, seek) in [(false, 3., 1.3), (true, 2., 1.2)] {
            let mut model = figure();
            model.sidecar.clips.get_mut("wave").unwrap().events[0].frame = frame;
            let json = state(&format!(r#""loop":true,"reverse":{reverse},{source}"#));
            let mut run = Run::with_model(&json, &model, 1).unwrap();
            run.step();
            run.anim.rig(run.rig).set_time(seek);
            run.step();
            assert!(run.anim.events().is_empty());
            run.step_by(0.125);
            assert!(run.anim.events().is_empty(), "{source} reverse={reverse}");
            run.step_by(0.875);
            assert_eq!(run.anim.events().len(), 1);
        }
    }
}

#[test]
fn adding_an_offset_marker_does_not_shift_blend_phase() {
    let json = state(
        r#""loop":true,"blend1d":{"param":"speed","points":[[0,{"clip":"wave","cycle_offset":0.7}]]}"#,
    );
    let phase = |frame| {
        let mut model = figure();
        model.sidecar.clips.get_mut("wave").unwrap().events[0].frame = frame;
        let mut run = Run::with_model(&json, &model, 1).unwrap();
        run.step();
        run.step_by(1. / 11.);
        run.anim
            .layer_view(run.rig, run.layer("base"))
            .unwrap()
            .phase()
    };
    assert_eq!(phase(6.), phase(7.));
}

#[test]
fn turning_root_is_independent_of_update_rate() {
    for reverse in [false, true] {
        let apply = |steps: usize| {
            let json=r#"{"graph":"travel","layers":[{"name":"base","timeline":"world","states":{"go":{"clip":"walk","loop":true,"root_motion":true,"reverse":RATE}}}]}"#.replace("RATE",&reverse.to_string());
            let mut run = Run::with_model(&json, &travelling(), 1).unwrap();
            run.step();
            let layer = run.layer("base");
            let mut root = glam::Affine3A::IDENTITY;
            for _ in 0..steps {
                run.step_by(2. / steps as f32);
                root = run.anim.rig(run.rig).apply_root_motion(layer).unwrap();
            }
            root
        };
        let one = apply(1);
        assert!(one.translation.length() > 2.);
        assert!(one.abs_diff_eq(apply(8), 0.0001));
    }
}
