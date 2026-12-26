//! Foot placement on shared poses, after jumps, under full-body clips and at other sizes.
#![allow(clippy::disallowed_methods)]

use amper_anim::{Anim, GraphId, LayerId, Play, PoseHooks, RigConfig, RigId, UpdateRate};
use amper_assets::{
    AnimSidecar, Bone, BoneTrack, Clip, ClipMarkers, Model, ModelId, Skin, Socket, Track, Trs,
};
use amper_client_core::{DataPath, Error, FrameTime, PaletteArena, Sockets, Timelines};
use glam::{Affine3A, Quat, Vec3};

const MODEL: ModelId = ModelId(0);
const STEP: f32 = 1.0 / 60.0;
const PELVIS: usize = 1;
const SPINE: usize = 2;
const GRAPH: &[u8] = br#"{
  "graph":"feet","params":{"speed":"f32"},
  "layers":[
    {"name":"base","timeline":"world","states":{"idle":{"clip":"stand","loop":true}}},
    {"name":"act","timeline":"world","driven":true}
  ]
}"#;

/// The speed is measured, and the base state is not an idle one.
const RUN: &[u8] = br#"{
  "graph":"run",
  "layers":[
    {"name":"base","timeline":"world","states":{"run":{"clip":"stand","loop":true}}},
    {"name":"act","timeline":"world","driven":true}
  ]
}"#;

/// A pelvis 1 m up on two straight legs of 0.8 m, with a socket on each ball joint.
fn legs() -> Model {
    let bone = |name: &str, parent, translation| Bone {
        name: name.into(),
        parent,
        rest: Trs {
            translation,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        },
    };
    let down = Vec3::Y * -0.4;
    let ball = Vec3::Z * 0.15;
    let still = |bone, translation| BoneTrack {
        bone,
        translation: Some(Track::Constant(translation)),
        rotation: None,
    };
    // Up and down again 30 cm to the left.
    let path = |bone, from: Vec3, height: f32| BoneTrack {
        bone,
        translation: Some(Track::Samples(vec![
            from,
            from + Vec3::new(0.15, height, 0.0),
            from + Vec3::X * 0.3,
        ])),
        rotation: None,
    };
    let swing = |bone, angle: f32| BoneTrack {
        bone,
        translation: None,
        rotation: Some(Track::Samples(
            [angle, -angle, angle].map(Quat::from_rotation_x).to_vec(),
        )),
    };
    let clip = |name: &str, tracks| Clip {
        name: name.into(),
        fps: 5,
        duration: 0.4,
        sample_count: 3,
        tracks,
    };
    let shifted = |x: f32| {
        vec![
            still(3, Vec3::X * (0.1 + x)),
            still(7, Vec3::X * (-0.1 + x)),
        ]
    };
    // One mark has a gap of a single frame at 60 Hz.
    let gap = vec![[0.0, 1.02], [1.15, 2.0]];
    let mut sidecar = AnimSidecar {
        fps: 5,
        ..Default::default()
    };
    sidecar.clips.insert(
        "marked".into(),
        ClipMarkers {
            frames: 2,
            looped: true,
            contacts: [("foot_r".to_owned(), vec![[0.0, 2.0]])].into(),
            ..Default::default()
        },
    );
    for (name, spans) in [("guard", vec![[0.0, 2.0]]), ("tap", gap)] {
        sidecar.clips.insert(
            name.into(),
            ClipMarkers {
                frames: 2,
                looped: true,
                contacts: ["foot_l", "foot_r"]
                    .map(|foot| (foot.to_owned(), spans.clone()))
                    .into(),
                ..Default::default()
            },
        );
    }
    Model {
        skin: Some(Skin {
            bones: vec![
                bone("root", None, Vec3::ZERO),
                bone("pelvis", Some(0), Vec3::Y),
                bone("spine_01", Some(1), Vec3::Y * 0.2),
                bone("thigh_l", Some(1), Vec3::X * 0.1),
                bone("calf_l", Some(3), down),
                bone("foot_l", Some(4), down),
                bone("ball_l", Some(5), ball),
                bone("thigh_r", Some(1), Vec3::X * -0.1),
                bone("calf_r", Some(7), down),
                bone("foot_r", Some(8), down),
                bone("ball_r", Some(9), ball),
            ],
            sockets: [("socket_ball_l", 6), ("socket_ball_r", 10)]
                .map(|(name, bone)| Socket {
                    name: name.into(),
                    bone,
                })
                .to_vec(),
            joints: vec![],
        }),
        clips: vec![
            clip("stand", vec![]),
            clip("walk", vec![swing(3, 0.4), swing(7, -0.4)]),
            clip("hop", vec![still(1, Vec3::Y * 1.5)]),
            clip("slide", shifted(0.03)),
            clip("leap", vec![path(1, Vec3::Y, 0.3)]),
            clip("step", vec![path(3, Vec3::X * 0.1, 0.2)]),
            clip("marked", shifted(0.1)),
            clip("guard", vec![]),
            clip("tap", vec![]),
            clip(
                "crouch",
                vec![BoneTrack {
                    bone: 1,
                    translation: Some(Track::Samples([1.0, 0.4, 0.4].map(|y| Vec3::Y * y).into())),
                    rotation: None,
                }],
            ),
        ],
        sidecar,
        ..Default::default()
    }
}

/// The left foot stands 11 cm lower than the root and the right foot.
struct Stair;

impl PoseHooks for Stair {
    fn ground_height(&mut self, _: RigId, ball: Vec3) -> Option<f32> {
        Some(if ball.x > 0.0 { 0.09 } else { 0.2 })
    }
}

struct Stage {
    anim: Anim,
    graph: GraphId,
    act: LayerId,
    clocks: Timelines,
    palettes: PaletteArena,
    frame: u64,
}

impl Stage {
    fn new(graph: &'static [u8]) -> Result<Self, Error> {
        let mut anim = Anim::with_capacity(8);
        anim.register_model(MODEL, &legs())?;
        let graph = anim.load_graph(
            &DataPath::from_bytes("feet.json", graph, 0),
            &Default::default(),
        )?;
        Ok(Self {
            act: anim.layer(graph, "act").expect("the driven layer"),
            anim,
            graph,
            clocks: Timelines::new(8),
            palettes: PaletteArena::new(8, 1),
            frame: 0,
        })
    }

    fn add(&mut self, config: RigConfig) -> RigId {
        let rig = self.anim.add_rig(MODEL, self.graph, &config);
        assert_eq!(self.anim.binding_error(MODEL, self.graph), None);
        rig
    }

    /// Only states with `terrain` ask for the height of the stair.
    fn step(&mut self, frames: usize) {
        for _ in 0..frames {
            let time = FrameTime {
                index: self.frame,
                now: self.frame as f64 * f64::from(STEP),
                dt: STEP,
                real_dt: STEP,
                fixed: true,
            };
            self.clocks.begin(time);
            self.anim
                .update_with_hooks(time, &self.clocks, &mut self.palettes, Some(&mut Stair));
            self.clocks.end_frame();
            self.frame += 1;
        }
    }

    fn place(&mut self, rig: RigId, at: Vec3) {
        self.anim.rig(rig).set_root(Affine3A::from_translation(at));
    }

    fn play(&mut self, rig: RigId, clip: &str) {
        let clip = self.anim.clip(MODEL, clip).expect("clip");
        let play = Play {
            looped: true,
            ..Default::default()
        };
        self.anim.rig(rig).play(self.act, clip, &play);
    }

    /// Plays a clip once. The layer then shows its last frame until it is stopped.
    fn play_once(&mut self, rig: RigId, clip: &str) {
        let clip = self.anim.clip(MODEL, clip).expect("clip");
        self.anim.rig(rig).play(self.act, clip, &Default::default());
    }

    fn stop(&mut self, rig: RigId) {
        self.anim.rig(rig).stop(self.act, 0.2);
    }

    /// The left and right ball joints.
    fn balls(&self, rig: RigId) -> [Vec3; 2] {
        ["socket_ball_l", "socket_ball_r"].map(|name| {
            let socket = self.anim.socket_id(name).expect("socket");
            self.anim
                .socket(rig, socket)
                .expect("ball")
                .translation
                .into()
        })
    }

    /// Demands that `rig` stands as `like` does, `offset` away from it.
    fn assert_stands_like(&self, rig: RigId, like: RigId, offset: Vec3) {
        for (ball, like) in self.balls(rig).into_iter().zip(self.balls(like)) {
            assert!(
                (ball - offset).abs_diff_eq(like, 2e-3),
                "{ball} is not {offset} from {like}"
            );
        }
        let height = |rig| self.anim.pose(rig).expect("pose").translations[PELVIS].y;
        assert!((height(rig) - height(like)).abs() < 2e-3);
    }
}

#[test]
fn a_shared_pose_walks_as_its_clip_does() -> Result<(), Error> {
    let mut stage = Stage::new(GRAPH)?;
    let config = RigConfig {
        model_space: true,
        ..Default::default()
    };
    let [shared, plain] = [stage.add(config.clone()), stage.add(config)];
    stage.anim.rig(plain).set_foot_placement_enabled(false);
    for rig in [shared, plain] {
        stage.play(rig, "walk");
    }
    let mut span = [f32::INFINITY, f32::NEG_INFINITY];
    for _ in 0..60 {
        stage.step(1);
        assert_eq!(stage.balls(shared), stage.balls(plain));
        let z = stage.balls(shared)[0].z;
        span = [span[0].min(z), span[1].max(z)];
    }
    assert!(span[1] - span[0] > 0.5, "the foot swings: {span:?}");
    Ok(())
}

#[test]
fn a_rig_put_somewhere_else_takes_its_feet_along() -> Result<(), Error> {
    let far = Vec3::new(20.0, 3.0, -7.0);
    let mut stage = Stage::new(GRAPH)?;
    let [still, moved, hidden] = std::array::from_fn(|_| stage.add(RigConfig::default()));
    stage.step(30);
    stage.place(moved, far);
    stage.anim.rig(hidden).set_seen(false);
    stage.step(1);
    assert!(stage.anim.events().is_empty(), "nobody took a step");
    stage.assert_stands_like(moved, still, far);

    stage.place(hidden, far);
    stage.anim.rig(hidden).set_seen(true);
    for _ in 0..30 {
        stage.step(1);
        assert!(stage.anim.events().is_empty(), "nobody took a step");
        stage.assert_stands_like(moved, still, far);
        stage.assert_stands_like(hidden, still, far);
    }
    Ok(())
}

#[test]
fn a_fast_dash_keeps_a_planted_foot_where_it_is() -> Result<(), Error> {
    let mut stage = Stage::new(GRAPH)?;
    let rig = stage.add(RigConfig::default());
    stage.step(30);
    let before = stage.balls(rig)[0];
    // One frame at 15 m/s, as a dash or root motion may start.
    stage.place(rig, Vec3::Z * 0.25);
    stage.step(10);
    let after = stage.balls(rig)[0];
    assert!(before.distance(after) < 0.05, "{before} then {after}");
    Ok(())
}

#[test]
fn a_full_body_clip_lifts_both_feet_and_they_stand_again() -> Result<(), Error> {
    let mut stage = Stage::new(GRAPH)?;
    let [still, hopping] = std::array::from_fn(|_| stage.add(RigConfig::default()));
    stage.step(30);
    stage.play(hopping, "hop");
    stage.step(60);
    for (up, down) in stage.balls(hopping).into_iter().zip(stage.balls(still)) {
        assert!(
            (up - down).abs_diff_eq(Vec3::Y * 0.5, 0.01),
            "{up} over {down}"
        );
    }
    let act = stage.act;
    stage.anim.rig(hopping).stop(act, 0.1);
    stage.step(60);
    for (landed, still) in stage.balls(hopping).into_iter().zip(stage.balls(still)) {
        assert!(landed.abs_diff_eq(still, 0.01), "{landed} beside {still}");
    }
    Ok(())
}

#[test]
fn a_standing_action_still_hides_a_small_slide() -> Result<(), Error> {
    let mut stage = Stage::new(GRAPH)?;
    let [still, same, sliding] = std::array::from_fn(|_| stage.add(RigConfig::default()));
    stage.step(30);
    stage.play(same, "stand");
    stage.play(sliding, "slide");
    for _ in 0..60 {
        stage.step(1);
        stage.assert_stands_like(same, still, Vec3::ZERO);
        // The left foot carries the weight here. The clip moves it by 3 cm.
        let [slid, stood] = [sliding, still].map(|rig| stage.balls(rig)[0]);
        assert!(slid.distance(stood) < 0.005, "{slid} beside {stood}");
    }
    Ok(())
}

#[test]
fn feet_return_from_the_place_where_a_full_body_clip_ended() -> Result<(), Error> {
    let mut stage = Stage::new(GRAPH)?;
    let [still, once, chained] = std::array::from_fn(|_| stage.add(RigConfig::default()));
    stage.step(30);
    for rig in [once, chained] {
        stage.play_once(rig, "leap");
    }
    stage.step(12);
    // The next action begins while both feet are still in the air.
    stage.play(chained, "slide");
    stage.step(48);
    for (aside, home) in stage.balls(once).into_iter().zip(stage.balls(still)) {
        assert!(
            (aside - home).abs_diff_eq(Vec3::X * 0.3, 0.04),
            "{aside} beside {home}"
        );
    }
    for rig in [once, chained] {
        stage.stop(rig);
    }
    stage.step(60);
    for rig in [once, chained] {
        stage.assert_stands_like(rig, still, Vec3::ZERO);
    }
    Ok(())
}

#[test]
fn a_step_in_an_action_after_a_run_is_taken_back() -> Result<(), Error> {
    let mut stage = Stage::new(RUN)?;
    let [still, rig] = std::array::from_fn(|_| stage.add(RigConfig::default()));
    let mut at = Vec3::ZERO;
    for _ in 0..30 {
        at.z += STEP;
        stage.place(rig, at);
        stage.step(1);
    }
    // Both feet stay where they are when the run stops.
    stage.step(20);
    let home = stage.balls(still).map(|ball| ball + at);
    stage.play_once(rig, "step");
    stage.step(60);
    let left = stage.balls(rig)[0];
    assert!(left.x - home[0].x > 0.25, "{left} beside {}", home[0]);
    stage.stop(rig);
    stage.step(60);
    for (ball, home) in stage.balls(rig).into_iter().zip(home) {
        assert!(ball.abs_diff_eq(home, 0.03), "{ball} beside {home}");
    }
    Ok(())
}

#[test]
fn a_standing_action_leaves_the_lower_foot_on_a_stair() -> Result<(), Error> {
    let mut stage = Stage::new(
        br#"{"graph":"stair","layers":[
            {"name":"base","timeline":"world",
                "states":{"idle":{"clip":"stand","loop":true,"terrain":true}}},
            {"name":"act","timeline":"world","driven":true}]}"#,
    )?;
    let [still, acting, leaping] = std::array::from_fn(|_| stage.add(RigConfig::default()));
    stage.step(60);
    let low = stage.balls(still)[0].y;
    assert!((low - 0.09).abs() < 0.02, "the lower foot is at {low}");
    stage.play(acting, "stand");
    stage.play_once(leaping, "leap");
    for frame in 0..120 {
        if frame == 60 {
            stage.stop(acting);
            stage.stop(leaping);
        }
        stage.step(1);
        stage.assert_stands_like(acting, still, Vec3::ZERO);
        // The leap is over after 24 frames. Its way back stays on the stair.
        let landed = stage.balls(leaping)[0].y;
        assert!(
            frame < 40 || (landed - low).abs() < 0.04,
            "frame {frame}: {landed} instead of {low}"
        );
    }
    Ok(())
}

#[test]
fn contact_marks_of_a_full_body_clip_choose_the_standing_foot() -> Result<(), Error> {
    let mut stage = Stage::new(GRAPH)?;
    let rig = stage.add(RigConfig::default());
    stage.step(30);
    let before = stage.balls(rig);
    stage.play(rig, "marked");
    stage.step(60);
    let after = stage.balls(rig);
    // The clip moves both feet by 10 cm and marks the right one, which is held once the clip
    // shows more than the base layer does.
    let [left, right] = [0, 1].map(|side| after[side].x - before[side].x);
    assert!(left > 0.09, "the left foot goes along: {left}");
    assert!(right < 0.08, "the right foot stands: {right}");
    Ok(())
}

#[test]
fn marked_feet_let_go_when_the_body_moves_away() -> Result<(), Error> {
    let mut stage = Stage::new(RUN)?;
    let [still, pushed] = std::array::from_fn(|_| stage.add(RigConfig::default()));
    for rig in [still, pushed] {
        stage.play(rig, "guard");
    }
    stage.step(30);
    let mut at = Vec3::ZERO;
    for _ in 0..30 {
        at.x += 1.0 / 30.0;
        stage.place(pushed, at);
        stage.step(1);
    }
    for (ball, home) in stage.balls(pushed).into_iter().zip(stage.balls(still)) {
        assert!(
            ball.distance(home + at) < 0.1,
            "{ball} is left behind {home}"
        );
    }
    stage.step(60);
    stage.assert_stands_like(pushed, still, at);
    Ok(())
}

#[test]
fn a_mark_that_begins_again_at_once_does_not_pull_the_foot() -> Result<(), Error> {
    let mut stage = Stage::new(RUN)?;
    let [still, rig] = std::array::from_fn(|_| stage.add(RigConfig::default()));
    stage.step(30);
    stage.play_once(rig, "tap");
    let mut at = Vec3::ZERO;
    let mut last = 0.0;
    let mut most = 0.0_f32;
    // The clip lasts 24 frames. Its marks pause after 12.
    for frame in 0..20 {
        at.x += 1.5 * STEP;
        stage.place(rig, at);
        stage.step(1);
        // How far the left foot stays behind the body.
        let behind = (stage.balls(still)[0] + at - stage.balls(rig)[0]).x;
        most = most.max(behind);
        assert!(
            last - behind < 0.15,
            "frame {frame}: from {last} to {behind}"
        );
        last = behind;
    }
    assert!(most > 0.12, "the mark holds the foot: {most}");
    Ok(())
}

#[test]
fn a_marked_clip_that_replaces_a_leap_waits_for_the_ground() -> Result<(), Error> {
    let mut stage = Stage::new(GRAPH)?;
    let [still, rig] = std::array::from_fn(|_| stage.add(RigConfig::default()));
    stage.step(30);
    stage.play_once(rig, "leap");
    stage.step(12);
    assert!(stage.balls(rig)[0].y > 0.4, "both feet are in the air");
    stage.play(rig, "guard");
    stage.step(48);
    for (ball, home) in stage.balls(rig).into_iter().zip(stage.balls(still)) {
        assert!((ball.y - home.y).abs() < 0.02, "{ball} beside {home}");
    }
    stage.stop(rig);
    stage.step(60);
    stage.assert_stands_like(rig, still, Vec3::ZERO);
    Ok(())
}

#[test]
fn a_rig_without_a_size_for_a_frame_gets_its_legs_back() -> Result<(), Error> {
    let at = Vec3::new(4.0, 0.0, 9.0);
    let none = Affine3A::from_scale_rotation_translation(Vec3::ZERO, Quat::IDENTITY, at);
    let mut stage = Stage::new(GRAPH)?;
    let [still, every, quarter] = std::array::from_fn(|_| stage.add(RigConfig::default()));
    stage.anim.rig(quarter).set_update_rate(UpdateRate::Quarter);
    // Growing in, and later for a moment, on frames that evaluate the slow rig and that do not.
    for frame in 0..40 {
        let gone = frame == 0 || (20..24).contains(&frame);
        for rig in [every, quarter] {
            if gone {
                stage.anim.rig(rig).set_root(none);
            } else {
                stage.place(rig, at);
            }
        }
        stage.step(1);
        for rig in [every, quarter] {
            if gone {
                assert!(
                    stage
                        .balls(rig)
                        .iter()
                        .all(|ball| ball.abs_diff_eq(at, 1e-4))
                );
            } else if !(1..5).contains(&frame) {
                stage.assert_stands_like(rig, still, at);
            }
        }
    }
    Ok(())
}

#[test]
fn a_runner_that_comes_back_into_sight_does_not_lean() -> Result<(), Error> {
    let mut stage = Stage::new(
        br#"{"graph":"lean",
            "lean":{"chest":{"Bob":0,"Sway":0,"Chest":20,"StopPitch":0,"StopTime":0.4,
                "StopReach":0,"StartReach":0}},
            "layers":[
                {"name":"base","timeline":"world","states":{"run":{"clip":"stand","loop":true}}},
                {"name":"act","timeline":"world","driven":true}]}"#,
    )?;
    let rig = stage.add(RigConfig {
        lean: Some("chest".into()),
        ..Default::default()
    });
    let mut speed = 4.0;
    let mut z = 0.0;
    let mut most = |stage: &mut Stage, speed: f32, frames: usize| {
        let mut most = 0.0_f32;
        for _ in 0..frames {
            z += speed * STEP;
            stage.place(rig, Vec3::Z * z);
            stage.step(1);
            let chest = stage.anim.pose(rig).expect("pose").rotations[SPINE];
            most = most.max(chest.to_scaled_axis().length());
        }
        most
    };
    // Its first frames count too: nobody saw it start.
    assert!(most(&mut stage, speed, 10) < 0.02);
    stage.anim.rig(rig).set_seen(false);
    most(&mut stage, speed, 10);
    stage.anim.rig(rig).set_seen(true);
    assert!(most(&mut stage, speed, 10) < 0.02);
    // A change of speed that was seen still leans the chest.
    speed += 0.5;
    assert!(most(&mut stage, speed, 1) > 0.2);
    Ok(())
}

#[test]
fn a_giant_crouches_as_fast_as_its_clip_does_at_any_size() -> Result<(), Error> {
    let mut stage = Stage::new(
        br#"{"graph":"crouch","layers":[
            {"name":"base","timeline":"world","states":{"idle":{"clip":"crouch"}}},
            {"name":"act","timeline":"world","driven":true}]}"#,
    )?;
    let rigs = [1.0, 4.0, 0.25].map(|scale| {
        let rig = stage.add(RigConfig::default());
        let root = Affine3A::from_scale(Vec3::splat(scale));
        stage.anim.rig(rig).set_root(root);
        rig
    });
    for frame in 0..40 {
        stage.step(1);
        let [plain, giant, small] =
            rigs.map(|rig| stage.anim.pose(rig).expect("pose").translations[PELVIS].y);
        assert!(
            (giant - plain).abs() < 0.02 && (small - plain).abs() < 0.02,
            "frame {frame}: {plain}, {giant}, {small}"
        );
    }
    Ok(())
}
