use amper_anim::{
    Anim, ClipId, LayerId, MarkerId, OverlaySample, Play, PoseEdit, PoseHooks, RigConfig, RigId,
};
use amper_assets::{
    AnimSidecar, Assets, Bone, BoneTrack, Clip, ClipMarkers, Joint, Marker, Model, ModelId, Skin,
    Socket, Track, Trs,
};
use amper_client_core::{
    AnimEvent, DataPath, Error, FrameTime, HitStop, PaletteArena, Sockets, TimelineId, Timelines,
};
use glam::{Affine3A, Mat4, Quat, Vec3};

const MODEL: ModelId = ModelId(0);
const GRAPH: &[u8] = br#"{
  "graph":"unit", "params":{"moving":"bool","speed":"f32"},
  "masks":{"upper":{"root":"arm"}},
  "layers":[
    {"name":"base","timeline":"world",
     "states":{"idle":{"clip":["idle_{unit}","idle"]},"run":{"clip":"run","loop":true}},
     "transitions":[
       {"from":"idle","to":"run","when":"moving && abs(speed) > 0.3","blend":0.1},
       {"from":"run","to":"idle","when":"!moving","blend":0.1}]},
    {"name":"upper","timeline":"rig","mask":"upper","driven":true},
    {"name":"additive","timeline":"rig","mask":"upper","driven":true,"additive":true}
  ]
}"#;

fn model() -> Model {
    let rest = Trs {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };
    let bone = |name: &str, parent| Bone {
        name: name.into(),
        parent,
        rest,
    };
    let track = |bone, axis, magnitude: f32| BoneTrack {
        bone,
        rotation: None,
        translation: Some(Track::Samples(vec![
            Vec3::ZERO,
            axis * magnitude,
            Vec3::ZERO,
        ])),
    };
    let clip = |name: &str, tracks| Clip {
        name: name.into(),
        fps: 10,
        duration: 0.2,
        sample_count: 3,
        tracks,
    };
    let mut sidecar = AnimSidecar {
        fps: 10,
        ..Default::default()
    };
    sidecar.clips.insert(
        "hit".into(),
        ClipMarkers {
            frames: 2,
            events: vec![Marker {
                name: "release".into(),
                frame: 1.0,
            }],
            ..Default::default()
        },
    );
    Model {
        skin: Some(Skin {
            bones: vec![
                bone("root", None),
                bone("arm", Some(0)),
                bone("socket_hand", Some(1)),
                bone("leg", Some(0)),
            ],
            sockets: vec![Socket {
                name: "socket_hand".into(),
                bone: 2,
            }],
            joints: vec![Joint {
                bone: 2,
                inverse_bind: Mat4::IDENTITY,
            }],
        }),
        sidecar,
        clips: vec![
            clip("idle", vec![]),
            clip("run", vec![track(3, Vec3::X, 1.0)]),
            clip("hit", vec![track(1, Vec3::Y, 1.0), track(3, Vec3::Y, 2.0)]),
        ],
        ..Default::default()
    }
}

struct Stepper {
    frame: u64,
    time: f64,
    clocks: Timelines,
    palette: PaletteArena,
}

impl Stepper {
    fn one() -> Self {
        Self {
            frame: 0,
            time: 0.0,
            clocks: Timelines::new(1),
            palette: PaletteArena::new(1, 2),
        }
    }

    fn frame(&mut self, anim: &mut Anim, seconds: f32, hold: Option<RigId>) {
        self.frame_with_hooks(anim, seconds, hold, None);
    }

    fn frame_with_hooks(
        &mut self,
        anim: &mut Anim,
        seconds: f32,
        hold: Option<RigId>,
        hooks: Option<&mut dyn PoseHooks>,
    ) {
        self.time += f64::from(seconds);
        let frame = FrameTime {
            index: self.frame,
            now: self.time,
            dt: seconds,
            real_dt: seconds,
            fixed: true,
        };
        self.clocks.begin(frame);
        if let Some(rig) = hold {
            assert!(self.clocks.hold(
                TimelineId::Rig(rig),
                HitStop {
                    seconds: 0.08,
                    scale: 0.0
                }
            ));
        }
        anim.update_with_hooks(frame, &self.clocks, &mut self.palette, hooks);
        self.clocks.end_frame();
        self.frame += 1;
    }
}

#[test]
fn overlay_resampling_keeps_the_marker_clock_and_pose_edits_reach_socket_and_skin()
-> Result<(), Error> {
    struct Edits {
        rig: RigId,
        layer: LayerId,
        clip: ClipId,
        release: MarkerId,
        warp: bool,
        seconds: f32,
    }

    impl PoseHooks for Edits {
        fn sample_overlay(&mut self, sample: &mut OverlaySample<'_>) {
            assert_eq!(
                (sample.rig, sample.layer, sample.clip),
                (self.rig, self.layer, self.clip)
            );
            self.seconds = sample.seconds;
            let mark = sample
                .marker_seconds(self.release)
                .expect("authored release");
            if self.warp {
                let at = if sample.seconds < mark {
                    mark
                } else {
                    sample.duration()
                };
                assert!(sample.set_time(sample.skeleton().find("arm").unwrap(), at));
                assert!(sample.set_time(sample.skeleton().find("leg").unwrap(), mark));
            }
        }

        fn edit_pose(&mut self, edit: &mut PoseEdit<'_>) {
            assert_eq!(edit.rig, self.rig);
            assert_eq!(edit.rig_dt, edit.world_dt);
            let hand = edit.skeleton.find("socket_hand").unwrap();
            edit.translations_mut()[hand] = Vec3::Z * 2.0;
        }
    }

    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &model())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let layer = anim.layer(graph, "upper").unwrap();
    let clip = anim.clip(MODEL, "hit").unwrap();
    let release = anim.marker("release").unwrap();
    let hand = anim.socket_id("socket_hand").unwrap();
    let mut edits = Edits {
        rig,
        layer,
        clip,
        release,
        warp: true,
        seconds: 0.0,
    };
    let root = Affine3A::from_translation(Vec3::X);
    anim.rig(rig).set_root(root);
    anim.rig(rig).play(layer, clip, &Play::default());
    let mut step = Stepper::one();
    for _ in 0..3 {
        step.frame_with_hooks(&mut anim, 0.025, None, Some(&mut edits));
        assert!(anim.events().is_empty());
    }
    assert_eq!(edits.seconds, 0.05);
    let pose = anim.pose(rig).unwrap();
    assert!((pose.translations[1].y - 0.5).abs() < 1e-6);
    assert_eq!(pose.translations[3], Vec3::ZERO);
    let socket = anim.socket(rig, hand).unwrap();
    assert_eq!(Vec3::from(socket.translation), Vec3::new(1.0, 0.5, 2.0));
    assert_eq!(
        step.palette.matrices()[step.palette.base(rig).unwrap()],
        Mat4::from(socket)
    );

    step.frame_with_hooks(&mut anim, 0.025, None, Some(&mut edits));
    assert!(anim.events().is_empty());
    step.frame_with_hooks(&mut anim, 0.025, None, Some(&mut edits));
    assert_eq!(
        anim.events(),
        &[AnimEvent::Marker {
            rig,
            layer,
            name: release
        }]
    );
    assert_eq!(anim.pose(rig).unwrap().translations[1], Vec3::ZERO);

    edits.warp = false;
    step.frame_with_hooks(&mut anim, 0.025, None, Some(&mut edits));
    assert!(anim.events().is_empty());
    assert!((anim.pose(rig).unwrap().translations[1].y - 0.75).abs() < 1e-6);
    Ok(())
}

#[test]
fn held_upper_leaves_world_locomotion_running_and_delivers_the_marker_after_release()
-> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    anim.register_model(MODEL, &model())?;
    let moving = anim.param(graph, "moving");
    let speed = anim.param(graph, "speed");
    let upper = anim.layer(graph, "upper").expect("upper layer");
    let hit = anim.clip(MODEL, "hit").expect("hit clip");
    let release = anim.marker("release").expect("release marker");
    let hand = anim.socket_id("socket_hand").expect("socket");
    let mut step = Stepper::one();
    step.frame(&mut anim, 0.01, None);
    {
        let mut rig = anim.rig(rig);
        rig.set_param(moving, 1.0);
        rig.set_param(speed, 1.0);
        rig.play(
            upper,
            hit,
            &Play {
                blend: 0.001,
                ..Play::default()
            },
        );
    }
    step.frame(&mut anim, 0.01, Some(rig));
    for i in 1..=6 {
        let position = Vec3::Z * (i as f32 * 0.04);
        let root = Affine3A::from_translation(position);
        anim.rig(rig).set_root(root);
        step.frame(&mut anim, 0.01, None);
        assert_eq!(
            anim.socket(rig, hand).expect("socket").translation,
            root.translation
        );
        assert!(anim.events().is_empty());
    }
    let pose = anim.pose(rig).expect("pose");
    assert!(pose.translations[3].x > 0.2);
    assert_eq!(pose.translations[3].y, 0.0);

    let mut markers = 0;
    for _ in 0..20 {
        step.frame(&mut anim, 0.01, None);
        markers += anim
            .events()
            .iter()
            .filter(|&&event| {
                event
                    == AnimEvent::Marker {
                        rig,
                        layer: upper,
                        name: release,
                    }
            })
            .count();
        let socket = anim.socket(rig, hand).expect("socket");
        assert_eq!(
            step.palette.matrices()[step.palette.base(rig).expect("palette")],
            Mat4::from(socket)
        );
        assert_eq!(anim.pose(rig).expect("pose").translations[3].y, 0.0);
    }
    assert_eq!(markers, 1);

    anim.remove_rig(rig);
    let successor = anim.add_rig(MODEL, graph, &RigConfig::default());
    step.frame(&mut anim, 0.01, None);
    assert_ne!(successor, rig);
    assert_eq!(step.palette.base(rig), None);
    assert_eq!(step.palette.base(successor), Some(0));
    Ok(())
}

#[test]
fn additive_flinch_reaches_full_weight_at_fifty_ms_in_motion_and_a_hundred_ms_in_idle()
-> Result<(), Error> {
    let mut anim = Anim::with_capacity(2);
    anim.register_model(MODEL, &model())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    let idle = anim.add_rig(MODEL, graph, &RigConfig::default());
    let moving = anim.add_rig(MODEL, graph, &RigConfig::default());
    let layer = anim.layer(graph, "additive").expect("additive layer");
    let hit = anim.clip(MODEL, "hit").expect("hit clip");
    let moving_param = anim.param(graph, "moving");
    let speed = anim.param(graph, "speed");
    anim.rig(moving).set_param(moving_param, 1.0);
    anim.rig(moving).set_param(speed, 1.0);
    let mut step = Stepper::one();
    step.frame(&mut anim, 0.01, None);
    let opts = Play {
        blend: 0.001,
        start: 0.1,
        speed: 0.01,
        ..Play::default()
    };
    for rig in [idle, moving] {
        anim.rig(rig).play(layer, hit, &opts);
    }
    step.frame(&mut anim, 0.01, None);
    assert_eq!(
        anim.pose(moving).expect("moving pose").translations[1].y,
        0.0
    );
    for _ in 0..5 {
        step.frame(&mut anim, 0.01, None);
    }
    let arm = |anim: &Anim, rig| anim.pose(rig).expect("pose").translations[1].y;
    assert!((arm(&anim, moving) - 1.0).abs() < 0.02);
    assert!((arm(&anim, idle) - 0.5).abs() < 0.02);
    for _ in 0..5 {
        step.frame(&mut anim, 0.01, None);
    }
    assert!((arm(&anim, idle) - 1.0).abs() < 0.02);
    Ok(())
}

#[test]
fn short_final_sample_and_antipodal_quaternions_preserve_pose_continuity() -> Result<(), Error> {
    let asset = model();
    let skeleton = amper_anim::Skeleton::from_skin(asset.skin.as_ref().expect("test skin"))?;
    let mut pose = amper_anim::Pose::rest(&skeleton);
    let rotation = Quat::from_rotation_y(0.7);
    let clip = Clip {
        name: "short".into(),
        duration: 0.15,
        fps: 10,
        sample_count: 3,
        tracks: vec![BoneTrack {
            bone: 1,
            rotation: Some(Track::Samples(vec![Quat::IDENTITY, rotation, -rotation])),
            translation: Some(Track::Samples(vec![Vec3::ZERO, Vec3::Y, 2.0 * Vec3::Y])),
        }],
    };
    skeleton.sample(&clip, 0.125, false, &mut pose);
    assert!(pose.translations[1].abs_diff_eq(1.5 * Vec3::Y, 1e-6));
    assert!(pose.rotations[1].dot(rotation).abs() > 0.99999);
    skeleton.sample(&clip, 0.15, false, &mut pose);
    assert!(pose.translations[1].abs_diff_eq(2.0 * Vec3::Y, 1e-6));
    Ok(())
}

#[test]
fn nested_blends_use_each_clips_clock_and_mask_includes_rig_ancestors() -> Result<(), Error> {
    let mut asset = model();
    asset
        .clips
        .iter_mut()
        .find(|clip| clip.name == "hit")
        .unwrap()
        .tracks
        .push(BoneTrack {
            bone: 0,
            rotation: None,
            translation: Some(Track::Constant(Vec3::Z)),
        });
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &asset)?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("nested.json", &br#"{
            "graph":"nested", "params":{"outer":"f32","inner":"f32"},
            "masks":{"lower":{"exclude":["arm"]}},
            "blends":{"gait":{"param":"inner","points":[[0,"idle"],[1,{"clip":"hit","cycle_offset":0.25,"playback_scale":2}]]}},
            "layers":[{"name":"base","timeline":"world","mask":"lower","states":{
                "gait":{"blend1d":{"param":"outer","points":[[0,"idle"],[1,{"blend":"gait"}]]},"loop":true}
            }}]
        }"#[..], 0),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let inner = anim.param(graph, "inner");
    let outer = anim.param(graph, "outer");
    anim.rig(rig).set_param(inner, 0.5);
    anim.rig(rig).set_param(outer, 0.5);
    let mut step = Stepper::one();
    step.frame(&mut anim, 0.0, None);
    let pose = anim.pose(rig).expect("pose");
    assert!(pose.translations[0].abs_diff_eq(Vec3::Z * 0.25, 1e-6));
    assert_eq!(pose.translations[1], Vec3::ZERO);
    assert!(pose.translations[3].abs_diff_eq(Vec3::Y * 0.25, 1e-6));

    step.frame(&mut anim, 0.025, None);
    let pose = anim.pose(rig).expect("pose");
    assert!(pose.translations[3].abs_diff_eq(Vec3::Y * 0.5, 1e-6));
    Ok(())
}

#[test]
fn typed_dash_lead_chooses_take_and_exits_at_the_matching_marker_or_clip_end() -> Result<(), Error>
{
    let mut asset = model();
    let mut left = asset.clips[2].clone();
    let mut right = left.clone();
    left.name = "left".into();
    right.name = "right".into();
    asset.clips.extend([left, right]);
    asset.sidecar.clips.insert(
        "left".into(),
        ClipMarkers {
            frames: 2,
            events: vec![Marker {
                name: "idle_match".into(),
                frame: 1.0,
            }],
            ..Default::default()
        },
    );
    asset.sidecar.clips.insert(
        "right".into(),
        ClipMarkers {
            frames: 2,
            events: vec![Marker {
                name: "run_phase".into(),
                frame: 1.0,
            }],
            run_phase: Some(0.75),
            ..Default::default()
        },
    );
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &asset)?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("exits.json", &br#"{
            "graph":"exits","params":{"moving":"bool","lead":"foot"},
            "layers":[{"name":"base","timeline":"world","states":{
                "dash_exit":{"variants":{"foot_l":"left","foot_r":"right"},"pick":"planted_foot","pick_param":"lead",
                    "exits":[
                        {"when":"moving","marker":"run_phase","to":"run","sync":"phase"},
                        {"when":"!moving","marker":"idle_match","to":"idle","sync":"marker"},
                        {"when":"moving","to":"run"},
                        {"to":"idle"}
                    ]},
                "run":{"clip":"run","loop":true},"idle":{"clip":"idle","loop":true}
            }}]
        }"#[..], 0),
        &Default::default(),
    )?;
    let lead = anim.param(graph, "lead");
    let moving = anim.param(graph, "moving");
    for (foot, is_moving, clip, delay, dest, phase) in [
        (amper_anim::Foot::Right, true, "right", 0.10, "run", 0.15),
        (amper_anim::Foot::Left, false, "left", 0.10, "idle", 0.0),
        (amper_anim::Foot::Right, false, "right", 0.20, "idle", 0.0),
    ] {
        let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
        anim.rig(rig).set_foot_param(lead, foot);
        anim.rig(rig)
            .set_param(moving, f32::from(u8::from(is_moving)));
        let mut step = Stepper::one();
        step.frame(&mut anim, 0.0, None);
        let take = anim.clip(MODEL, clip);
        assert_eq!(anim.motion(rig).expect("motion").clip, take);
        step.frame(&mut anim, delay, None);
        assert_eq!(anim.motion(rig).expect("motion").clip, take);
        step.frame(&mut anim, 0.005, None);
        let row = anim.motion(rig).expect("motion");
        assert_eq!(
            row.clip.and_then(|clip| anim.clip_name(MODEL, clip)),
            Some(dest)
        );
        assert!((row.clip_seconds - phase).abs() < 1e-6);
        anim.remove_rig(rig);
    }
    Ok(())
}

#[test]
fn one_shot_returns_to_the_current_state() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &model())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    let id = anim.add_rig(MODEL, graph, &RigConfig::default());
    let moving = anim.param(graph, "moving");
    let speed = anim.param(graph, "speed");
    let base = anim.layer(graph, "base").unwrap();
    let hit = anim.clip(MODEL, "hit").unwrap();
    let mut step = Stepper::one();
    anim.rig(id).set_param(moving, 1.0);
    anim.rig(id).set_param(speed, 1.0);
    for _ in 0..20 {
        step.frame(&mut anim, 0.01, None);
    }
    anim.rig(id).play(base, hit, &Play::default());
    for _ in 0..10 {
        step.frame(&mut anim, 0.01, None);
    }
    assert!(anim.pose(id).unwrap().translations[1].y > 0.2);
    let mut resumed = false;
    for _ in 0..60 {
        step.frame(&mut anim, 0.01, None);
        resumed |= anim.pose(id).unwrap().translations[3].x > 0.5;
    }
    assert!(resumed);
    assert_eq!(anim.pose(id).unwrap().translations[1].y, 0.0);
    Ok(())
}

#[test]
fn overlay_resampling_runs_for_a_fallback_take() -> Result<(), Error> {
    struct Warp {
        release: MarkerId,
        arm: usize,
        called: bool,
    }

    impl PoseHooks for Warp {
        fn sample_overlay(&mut self, sample: &mut OverlaySample<'_>) {
            self.called = true;
            let at = sample
                .marker_seconds(self.release)
                .expect("authored release");
            assert!(sample.set_time(self.arm, at));
        }
    }

    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &model())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "fallback-overlay.json",
            &br#"{"graph":"fallback-overlay","layers":[
                {"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}},
                {"name":"upper","timeline":"rig","states":{"idle":{"fallback":"rest","fallback_clip":"hit"}}}
            ]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let mut warp = Warp {
        release: anim.marker("release").unwrap(),
        arm: anim.rig_skeleton(rig).unwrap().0.find("arm").unwrap(),
        called: false,
    };
    let mut step = Stepper::one();
    step.frame_with_hooks(&mut anim, 0.025, None, Some(&mut warp));
    assert!(warp.called);
    assert!((anim.pose(rig).unwrap().translations[1].y - 1.0).abs() < 1e-6);
    Ok(())
}

#[test]
fn mirrored_overlay_times_are_stored_per_output_bone() -> Result<(), Error> {
    struct Warp {
        first: usize,
        second: usize,
        called: bool,
    }

    impl PoseHooks for Warp {
        fn sample_overlay(&mut self, sample: &mut OverlaySample<'_>) {
            assert!(sample.mirrored());
            self.called = true;
            assert!(sample.set_time(self.first, 0.1));
            assert!(sample.set_time(self.second, 0.0));
        }
    }

    let rest = Trs {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };
    let bone = |name: &str, parent| Bone {
        name: name.into(),
        parent,
        rest,
    };
    let asset = Model {
        skin: Some(Skin {
            // Two outputs share the same mirror source: both `tip_r` bones resolve to `tip_l`.
            bones: vec![
                bone("root", None),
                bone("tip_r", Some(0)),
                bone("tip_r", Some(0)),
                bone("tip_l", Some(0)),
            ],
            sockets: vec![],
            joints: vec![],
        }),
        clips: vec![
            Clip {
                name: "idle".into(),
                fps: 10,
                duration: 0.2,
                sample_count: 3,
                tracks: vec![],
            },
            Clip {
                name: "warp".into(),
                fps: 10,
                duration: 0.2,
                sample_count: 3,
                tracks: vec![BoneTrack {
                    bone: 3,
                    rotation: None,
                    translation: Some(Track::Samples(vec![Vec3::ZERO, Vec3::X, Vec3::ZERO])),
                }],
            },
        ],
        sidecar: AnimSidecar {
            fps: 10,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &asset)?;
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "mirrored-overlay.json",
            &br#"{"graph":"mirrored-overlay","params":{"lead":"foot"},"layers":[
                {"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}},
                {"name":"upper","timeline":"rig","states":{"warp":{
                    "variants":{"foot_l":"warp","foot_r":["missing"]},
                    "pick":"planted_foot","pick_param":"lead","loop":true}}}
            ]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let lead = anim.param(graph, "lead");
    anim.rig(rig).set_foot_param(lead, amper_anim::Foot::Right);
    let mut warp = Warp {
        first: 1,
        second: 2,
        called: false,
    };
    let mut step = Stepper::one();
    step.frame_with_hooks(&mut anim, 0.025, None, Some(&mut warp));
    assert!(warp.called);
    let pose = anim.pose(rig).unwrap();
    assert!((pose.translations[1].x + 1.0).abs() < 1e-6);
    assert_eq!(pose.translations[2], Vec3::ZERO);
    Ok(())
}

#[test]
fn pose_edit_runs_after_lean_and_before_springs() -> Result<(), Error> {
    struct Edit {
        target: RigId,
        arm: usize,
        pelvis: usize,
        pelvis_rest: Vec3,
        rotation: Quat,
        observed_lean: bool,
    }

    impl PoseHooks for Edit {
        fn edit_pose(&mut self, edit: &mut PoseEdit<'_>) {
            if edit.rig != self.target {
                return;
            }
            let pelvis = edit.pose().translations[self.pelvis];
            self.observed_lean |= (pelvis - self.pelvis_rest).length_squared() > 1e-8;
            edit.rotations_mut()[self.arm] = self.rotation;
        }
    }

    let rest = Trs {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };
    let bone = |name: &str, parent, translation| Bone {
        name: name.into(),
        parent,
        rest: Trs {
            translation,
            ..rest
        },
    };
    let hip = Vec3::new(0.1, 0.0, 0.0);
    let knee = Vec3::new(0.0, -0.4, 0.0);
    let foot = Vec3::new(0.0, -0.4, 0.0);
    let ball = Vec3::new(0.0, 0.0, 0.15);
    let asset = Model {
        skin: Some(Skin {
            bones: vec![
                bone("root", None, Vec3::ZERO),
                bone("pelvis", Some(0), Vec3::Y),
                bone("spine_01", Some(1), Vec3::Y * 0.2),
                bone("arm", Some(2), Vec3::Y * 0.3),
                bone("hand", Some(3), Vec3::X * 0.5),
                bone("thigh_l", Some(1), hip),
                bone("calf_l", Some(5), knee),
                bone("foot_l", Some(6), foot),
                bone("ball_l", Some(7), ball),
                bone("thigh_r", Some(1), Vec3::new(-hip.x, hip.y, hip.z)),
                bone("calf_r", Some(9), knee),
                bone("foot_r", Some(10), foot),
                bone("ball_r", Some(11), ball),
            ],
            sockets: vec![Socket {
                name: "hand".into(),
                bone: 4,
            }],
            joints: vec![],
        }),
        clips: vec![Clip {
            name: "idle".into(),
            fps: 10,
            duration: 0.2,
            sample_count: 3,
            tracks: vec![],
        }],
        sidecar: AnimSidecar {
            fps: 10,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut anim = Anim::with_capacity(2);
    anim.register_model(MODEL, &asset)?;
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "lean-edit.json",
            &br#"{"graph":"lean-edit","params":{"speed":"f32"},
                "lean_fallback":{"stride":{"Bob":0.174,"Sway":0.11,"Chest":21.0,
                    "StopPitch":18.0,"StopTime":0.39,"StopReach":0.21,"StartReach":0.16}},
                "springs":{"tail":{"chains":[{"joints":["arm"],"stiffness":30.0,"damping":1.0,
                    "gravity":[0.0,0.0,-9.8],"drag":0.0,"bend":30.0}]}},
                "layers":[{"name":"base","timeline":"world","states":{
                    "idle":{"clip":"idle","loop":true}}}]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let config = RigConfig {
        springs: Some("tail".into()),
        lean: Some("stride".into()),
        ..Default::default()
    };
    let baseline = anim.add_rig(MODEL, graph, &config);
    let edited = anim.add_rig(MODEL, graph, &config);
    let speed = anim.param(graph, "speed");
    for rig in [baseline, edited] {
        anim.rig(rig).set_param(speed, 4.3);
    }
    let (skeleton, _) = anim.rig_skeleton(edited).expect("skeleton");
    let arm = skeleton.find("arm").expect("arm");
    let hand = skeleton.find("hand").expect("hand");
    let pelvis = skeleton.find("pelvis").expect("pelvis");
    let socket = anim.socket_id("hand").expect("hand socket");
    let rotation = Quat::from_rotation_z(0.4);
    let mut edit = Edit {
        target: edited,
        arm,
        pelvis,
        pelvis_rest: Vec3::Y,
        rotation,
        observed_lean: false,
    };
    let mut step = Stepper::one();
    for _ in 0..4 {
        step.frame_with_hooks(&mut anim, 0.01, None, Some(&mut edit));
    }
    assert!(
        edit.observed_lean,
        "hook did not observe the lean adjustment"
    );

    let (skeleton, _) = anim.rig_skeleton(edited).expect("skeleton");
    let baseline = anim.pose(baseline).expect("baseline pose");
    let actual = anim.pose(edited).expect("edited pose");
    let mut before = baseline.clone();
    before.rotations[arm] = (rotation * baseline.rotations[arm]).normalize();
    let mut after = baseline.clone();
    after.rotations[arm] = rotation;
    let globals = |pose: &amper_anim::Pose| {
        let mut out = vec![Mat4::IDENTITY; skeleton.bone_count()];
        skeleton.globals(pose, Mat4::IDENTITY, &mut out);
        out
    };
    let (actual, before, after) = (globals(actual), globals(&before), globals(&after));
    let close = |a: Mat4, b: Mat4| {
        (a - b)
            .to_cols_array()
            .iter()
            .all(|value| value.abs() < 1e-5)
    };
    assert!(close(actual[hand], before[hand]));
    assert!(!close(actual[hand], after[hand]));
    assert!(close(
        Mat4::from(anim.socket(edited, socket).expect("socket")),
        actual[hand]
    ));
    Ok(())
}

/// A pelvis on two straight legs, with a socket on each ball joint.
fn legs() -> Model {
    let rest = Trs {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };
    let bone = |name: &str, parent, translation| Bone {
        name: name.into(),
        parent,
        rest: Trs {
            translation,
            ..rest
        },
    };
    let hip = Vec3::new(0.1, 0.0, 0.0);
    let knee = Vec3::new(0.0, -0.4, 0.0);
    let foot = Vec3::new(0.0, -0.4, 0.0);
    let ball = Vec3::new(0.0, 0.0, 0.15);
    Model {
        skin: Some(Skin {
            bones: vec![
                bone("root", None, Vec3::ZERO),
                bone("pelvis", Some(0), Vec3::Y),
                bone("spine_01", Some(1), Vec3::Y * 0.2),
                bone("thigh_l", Some(1), hip),
                bone("calf_l", Some(3), knee),
                bone("foot_l", Some(4), foot),
                bone("ball_l", Some(5), ball),
                bone("thigh_r", Some(1), Vec3::new(-hip.x, hip.y, hip.z)),
                bone("calf_r", Some(7), knee),
                bone("foot_r", Some(8), foot),
                bone("ball_r", Some(9), ball),
            ],
            sockets: vec![
                Socket {
                    name: "socket_ball_l".into(),
                    bone: 6,
                },
                Socket {
                    name: "socket_ball_r".into(),
                    bone: 10,
                },
            ],
            joints: vec![],
        }),
        clips: vec![Clip {
            name: "run".into(),
            fps: 10,
            duration: 0.2,
            sample_count: 3,
            tracks: vec![],
        }],
        sidecar: AnimSidecar {
            fps: 10,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// `set_ground` is how a game puts feet on uneven terrain. No shipped game calls it yet,
/// so this is its only proof.
#[test]
fn a_ground_height_lifts_that_foot_onto_the_terrain() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(2);
    anim.register_model(MODEL, &legs())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "stand.json",
            &br#"{"graph":"stand","params":{"speed":"f32"},
                "layers":[{"name":"base","timeline":"world",
                    "states":{"stand":{"clip":"run","loop":true}}}]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let flat = anim.add_rig(MODEL, graph, &RigConfig::default());
    let stepped = anim.add_rig(MODEL, graph, &RigConfig::default());
    let balls = ["socket_ball_l", "socket_ball_r"].map(|name| anim.socket_id(name).unwrap());
    let mut step = Stepper::one();
    for _ in 0..60 {
        // The left foot stands on a 10 cm step. The right one keeps the clip's floor.
        anim.rig(stepped).set_ground([Some(0.3), None]);
        step.frame(&mut anim, 0.02, None);
    }
    let height = |rig, side: usize| anim.socket(rig, balls[side]).expect("ball").translation.y;
    assert!((height(flat, 0) - 0.2).abs() < 1e-3, "{}", height(flat, 0));
    assert!((height(flat, 1) - 0.2).abs() < 1e-3, "{}", height(flat, 1));
    assert!(
        (height(stepped, 0) - 0.3).abs() < 0.01,
        "left ball at {}",
        height(stepped, 0)
    );
    assert!(
        (height(stepped, 1) - 0.2).abs() < 0.01,
        "right ball at {}",
        height(stepped, 1)
    );
    Ok(())
}

#[test]
fn unit_foot_placement_preset_caps_the_orientation_warp() -> Result<(), Error> {
    let asset = legs();
    let mut anim = Anim::with_capacity(3);
    anim.load_foot_placement_presets(&DataPath::from_bytes(
        "procedural-motion.json",
        &br#"{"FootPlacement":{"Default":{},"Units":{"heavy":{"MaxYaw":45}}}}"#[..],
        0,
    ))?;
    anim.register_model(MODEL, &asset)?;
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "yaw.json",
            &br#"{"graph":"yaw","params":{"speed":"f32","move_angle":"f32"},
                "layers":[{"name":"base","timeline":"world","states":{"run":{"clip":"run",
                    "loop":true,"orient_warp":{"param":"move_angle","max_deg":60}}}}]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let rig = |anim: &mut Anim, preset: Option<&str>| {
        anim.add_rig(
            MODEL,
            graph,
            &RigConfig {
                foot_placement: preset.map(str::to_owned),
                ..Default::default()
            },
        )
    };
    // "light" has no entry of its own, so it binds the Default preset (60 degrees).
    let rigs = [
        (rig(&mut anim, Some("heavy")), 45.0_f32),
        (rig(&mut anim, Some("light")), 60.0),
        (rig(&mut anim, None), 60.0),
    ];
    let speed = anim.param(graph, "speed");
    let move_angle = anim.param(graph, "move_angle");
    for (rig, _) in rigs {
        anim.rig(rig).set_param(speed, 3.0);
        anim.rig(rig).set_param(move_angle, 60.0);
    }
    let mut step = Stepper::one();
    for _ in 0..50 {
        step.frame(&mut anim, 0.01, None);
    }
    let (skeleton, _) = anim.rig_skeleton(rigs[0].0).expect("skeleton");
    let pelvis = skeleton.find("pelvis").expect("pelvis");
    for (rig, expected) in rigs {
        let turn = anim.pose(rig).expect("pose").rotations[pelvis].to_scaled_axis();
        assert!(
            (turn.y.to_degrees() - expected).abs() < 0.1 && turn.x.abs() + turn.z.abs() < 1e-4,
            "pelvis turned {turn:?} (degrees about Y: {}), expected {expected}",
            turn.y.to_degrees()
        );
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
struct LayerSnapshot {
    state: Option<String>,
    elapsed: f32,
    duration: Option<f32>,
    weight: f32,
    phase: f32,
    cadence: f32,
    speed: f32,
    blend: Vec<(ClipId, f32)>,
    previous: Option<(String, f32)>,
}

impl LayerSnapshot {
    fn read(view: amper_anim::LayerView<'_>) -> Self {
        Self {
            state: view.state_name().map(str::to_owned),
            elapsed: view.elapsed(),
            duration: view.duration(),
            weight: view.weight(),
            phase: view.phase(),
            cadence: view.cadence(),
            speed: view.speed(),
            blend: view.blend().to_vec(),
            previous: view
                .previous()
                .map(|previous| (previous.state_name().to_owned(), previous.age())),
        }
    }
}

#[test]
fn pose_edit_reads_the_layer_state_used_for_the_frame() -> Result<(), Error> {
    struct Recorder {
        rig: RigId,
        layer: LayerId,
        snaps: Vec<LayerSnapshot>,
    }

    impl PoseHooks for Recorder {
        fn edit_pose(&mut self, edit: &mut PoseEdit<'_>) {
            if edit.rig == self.rig {
                self.snaps.push(LayerSnapshot::read(
                    edit.layer(self.layer).expect("base layer"),
                ));
            }
        }
    }

    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &model())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "pose-view.json",
            &br#"{"graph":"pose-view","params":{"speed":"f32"},"layers":[
                {"name":"base","timeline":"world","initial":"idle","states":{
                    "idle":{"clip":"idle","loop":true},
                    "start":{"clip":"idle","loop":false},
                    "locomotion":{"blend1d":{"param":"speed","points":[[0,"idle"],[1,"run"]]},"loop":true},
                    "stop":{"clip":"idle","loop":false,"hold_last":true,"rate":2.0}},
                 "transitions":[
                    {"from":"idle","to":"start","when":"speed > 0.1","blend":0.1},
                    {"from":"start","to":"locomotion","when":"speed > 0.2","blend":0.1},
                    {"from":"locomotion","to":"stop","when":"speed < 0.05","blend":0.1}]}
            ]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let speed = anim.param(graph, "speed");
    let base = anim.layer(graph, "base").unwrap();
    let idle = anim.clip(MODEL, "idle").unwrap();
    let run = anim.clip(MODEL, "run").unwrap();
    let mut step = Stepper::one();
    let mut recorder = Recorder {
        rig,
        layer: base,
        snaps: Vec::new(),
    };

    // Initialize at rest, then cross idle -> start -> locomotion.
    step.frame_with_hooks(&mut anim, 0.0, None, Some(&mut recorder));
    assert_eq!(
        recorder.snaps.last().unwrap().state.as_deref(),
        Some("idle")
    );
    anim.rig(rig).set_param(speed, 0.5);
    step.frame_with_hooks(&mut anim, 0.02, None, Some(&mut recorder));
    let start = recorder.snaps.last().unwrap();
    assert_eq!(start.state.as_deref(), Some("start"));
    assert!((start.elapsed - 0.02).abs() < 1e-6);
    step.frame_with_hooks(&mut anim, 0.02, None, Some(&mut recorder));
    let entered = recorder.snaps.last().unwrap();
    assert_eq!(entered.state.as_deref(), Some("locomotion"));
    assert!(
        (entered.elapsed - 0.02).abs() < 1e-6,
        "elapsed resets on entry"
    );
    assert_eq!(entered.duration, None, "a blend has no fixed duration");
    assert_eq!(
        entered.previous.as_ref().map(|(name, _)| name.as_str()),
        Some("start")
    );
    let entered_age = entered.previous.as_ref().unwrap().1;
    assert_eq!(entered_age, 0.0, "entry pose uses inertial age zero");

    // Previous age is the age the pose actually used, and it clears on the first
    // frame that applies no outgoing offset.
    let mut settling = Vec::new();
    let mut cleared = false;
    for _ in 0..6 {
        step.frame_with_hooks(&mut anim, 0.02, None, Some(&mut recorder));
        match recorder.snaps.last().unwrap().previous.as_ref() {
            Some((name, age)) => {
                assert_eq!(name, "start");
                settling.push(*age);
            }
            None => {
                cleared = true;
                break;
            }
        }
    }
    assert!(settling.len() >= 4);
    for (index, age) in settling.iter().enumerate() {
        assert!((*age - 0.02 * (index + 1) as f32).abs() < 1e-6);
        assert!(*age < 0.1, "an offset was applied at this age");
    }
    assert!(cleared);
    assert!(recorder.snaps.last().unwrap().previous.is_none());
    let before = recorder.snaps.last().unwrap().clone();
    step.frame_with_hooks(&mut anim, 0.02, None, Some(&mut recorder));
    let after = recorder.snaps.last().unwrap().clone();
    let advanced = (after.phase - before.phase).rem_euclid(1.0);
    assert!(
        (advanced - after.cadence * 0.02).abs() < 1e-4,
        "phase {advanced} vs cadence {}",
        after.cadence
    );
    let blend_sum: f32 = after.blend.iter().map(|(_, weight)| weight).sum();
    assert!((blend_sum - 1.0).abs() < 1e-6);
    let run_weight = |snap: &LayerSnapshot| {
        snap.blend
            .iter()
            .find(|(clip, _)| *clip == run)
            .map_or(0.0, |(_, weight)| *weight)
    };
    assert!((run_weight(&after) - 0.5).abs() < 1e-6);
    assert_eq!(
        after
            .blend
            .iter()
            .find(|(clip, _)| *clip == idle)
            .map(|(_, w)| *w),
        Some(0.5)
    );

    anim.rig(rig).set_param(speed, 0.9);
    step.frame_with_hooks(&mut anim, 0.02, None, Some(&mut recorder));
    let faster = recorder.snaps.last().unwrap().clone();
    assert!((run_weight(&faster) - 0.9).abs() < 1e-6);
    assert!(run_weight(&faster) > run_weight(&after));

    // Locomotion -> stop: the stop state carries its clip duration and reports the
    // state it left while inertialization settles.
    anim.rig(rig).set_param(speed, 0.0);
    step.frame_with_hooks(&mut anim, 0.02, None, Some(&mut recorder));
    let stopping = recorder.snaps.last().unwrap().clone();
    assert_eq!(stopping.state.as_deref(), Some("stop"));
    assert_eq!(
        stopping.duration,
        Some(0.1),
        "0.2 s clip at rate 2 takes 0.1 layer seconds"
    );
    assert!(stopping.blend.is_empty());
    assert!((stopping.elapsed - 0.02).abs() < 1e-6);
    let (previous, age) = stopping
        .previous
        .as_ref()
        .expect("transition from locomotion");
    assert_eq!(previous, "locomotion");
    assert_eq!(*age, 0.0, "entry pose uses inertial age zero");

    step.frame_with_hooks(&mut anim, 0.02, None, Some(&mut recorder));
    let stopped = recorder.snaps.last().unwrap();
    assert_eq!(stopped.state.as_deref(), Some("stop"));
    assert!((stopped.elapsed - stopping.elapsed - 0.02).abs() < 1e-6);
    assert!(
        stopped.previous.as_ref().unwrap().1 > stopping.previous.as_ref().unwrap().1,
        "previous age increases while settling"
    );

    // The hook snapshot and the Anim accessor report the same frame.
    let view = anim.layer_view(rig, base).expect("base view");
    assert_eq!(*stopped, LayerSnapshot::read(view));

    // A held non-looping clip stops advancing phase at its endpoint.
    for _ in 0..6 {
        step.frame(&mut anim, 0.02, None);
    }
    let held = anim.layer_view(rig, base).expect("held view");
    assert!((held.phase() - 1.0).abs() < 1e-6);
    assert_eq!(held.cadence(), 0.0);

    // A command override has no graph-state identity, and stopping it does not
    // report the suspended graph state as the transition source.
    anim.rig(rig).play(
        base,
        run,
        &Play {
            looped: true,
            ..Play::default()
        },
    );
    step.frame_with_hooks(&mut anim, 0.02, None, Some(&mut recorder));
    let overridden = anim.layer_view(rig, base).expect("override view");
    assert_eq!(overridden.state(), None);
    assert_eq!(overridden.state_name(), None);
    let leaving = overridden.previous().expect("leaving stop into override");
    assert_eq!(leaving.state_name(), "stop");
    assert_eq!(leaving.age(), 0.0);
    anim.rig(rig).stop(base, 0.1);
    step.frame_with_hooks(&mut anim, 0.02, None, Some(&mut recorder));
    let resumed = anim.layer_view(rig, base).expect("resumed view");
    assert_eq!(resumed.state_name(), Some("idle"));
    assert!(resumed.previous().is_none());

    // A playback that starts partway through the clip reports only the
    // remaining layer seconds at its effective rate.
    anim.rig(rig).play(
        base,
        run,
        &Play {
            speed: 2.0,
            start: 0.1,
            ..Play::default()
        },
    );
    step.frame_with_hooks(&mut anim, 0.02, None, Some(&mut recorder));
    let partial = anim.layer_view(rig, base).expect("partial view");
    assert_eq!(partial.duration(), Some(0.05));
    Ok(())
}

#[test]
fn cadence_is_signed_and_tracks_blend_scale_and_cycle_caps() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(5);
    anim.register_model(MODEL, &model())?;
    let mut step = Stepper::one();

    // A non-unit playback scale on the phase-driving blend leaf doubles cadence.
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "cadence-scale.json",
            &br#"{"graph":"cadence-scale","params":{"mix":"f32"},"layers":[
                {"name":"base","timeline":"world","initial":"gait","states":{"gait":{
                    "blend1d":{"param":"mix","points":[
                        [0,{"clip":"idle","playback_scale":2.0}],
                        [1,{"clip":"run","playback_scale":1.0}]]},"loop":true}}}
            ]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let base = anim.layer(graph, "base").unwrap();
    step.frame(&mut anim, 0.02, None);
    let scaled = anim.layer_view(rig, base).expect("scaled view");
    assert!((scaled.cadence() - 10.0).abs() < 1e-6);

    // An active max_cycle_hz cap limits the rate used by cadence.
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "cadence-cap.json",
            &br#"{"graph":"cadence-cap","layers":[
                {"name":"base","timeline":"world","initial":"gait","states":{"gait":{
                    "clip":"run","loop":true,"max_cycle_hz":2.0}}}
            ]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let base = anim.layer(graph, "base").unwrap();
    step.frame(&mut anim, 0.02, None);
    let capped = anim.layer_view(rig, base).expect("capped view");
    assert!((capped.cadence() - 2.0).abs() < 1e-6);

    // Reverse playback makes phase advance backward.
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "cadence-reverse.json",
            &br#"{"graph":"cadence-reverse","layers":[
                {"name":"base","timeline":"world","initial":"gait","states":{"gait":{
                    "clip":"idle","loop":true,"reverse":true}}}
            ]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let base = anim.layer(graph, "base").unwrap();
    step.frame(&mut anim, 0.02, None);
    let reversed = anim.layer_view(rig, base).expect("reversed view");
    assert!((reversed.cadence() + 5.0).abs() < 1e-6);

    // A reverse non-looping blend can leave the new dominant leaf's raw phase
    // above one while its reported phase stays clamped. Cadence must stay zero
    // until the raw phase re-enters the playable interval.
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "cadence-reverse-blend.json",
            &br#"{"graph":"cadence-reverse-blend","params":{"mix":"f32"},"layers":[
                {"name":"base","timeline":"world","initial":"gait","states":{"gait":{
                    "blend1d":{"param":"mix","points":[
                        [0,{"clip":"idle","playback_scale":1.0}],
                        [1,{"clip":"run","playback_scale":3.0}]]},
                    "loop":false,"reverse":true,"hold_last":true}}}
            ]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let base = anim.layer(graph, "base").unwrap();
    let mix = anim.param(graph, "mix");
    step.frame(&mut anim, 0.02, None);
    assert!(anim.layer_view(rig, base).expect("reverse entry").cadence() < 0.0);
    anim.rig(rig).set_param(mix, 1.0);
    for _ in 0..2 {
        step.frame(&mut anim, 0.02, None);
        let clipped = anim.layer_view(rig, base).expect("clipped view");
        assert!((clipped.phase() - 1.0).abs() < 1e-6);
        assert_eq!(clipped.cadence(), 0.0);
    }

    // Entry uses the intended phase, so a scaled/offset reverse blend that
    // reconstructs slightly above one still reports backward cadence.
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "cadence-reverse-offset.json",
            &br#"{"graph":"cadence-reverse-offset","params":{"mix":"f32"},"layers":[
                {"name":"base","timeline":"world","initial":"gait","states":{"gait":{
                    "blend1d":{"param":"mix","points":[
                        [0,{"clip":"idle","playback_scale":0.8,"cycle_offset":0.16}],
                        [1,{"clip":"run","playback_scale":0.8,"cycle_offset":0.16}]]},
                    "loop":false,"reverse":true,"hold_last":true}}}
            ]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let base = anim.layer(graph, "base").unwrap();
    step.frame(&mut anim, 0.02, None);
    let offset_entry = anim.layer_view(rig, base).expect("offset entry view");
    assert!((offset_entry.phase() - 1.0).abs() < 1e-6);
    assert!(offset_entry.cadence() < 0.0);
    Ok(())
}

#[test]
fn inactive_layer_reports_zero_elapsed() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &model())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes(
            "inactive.json",
            &br#"{"graph":"inactive","layers":[
                {"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}},
                {"name":"upper","timeline":"rig","initial":"strike","states":{"strike":{"clip":"hit"}}}
            ]}"#[..],
            0,
        ),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let upper = anim.layer(graph, "upper").unwrap();
    let mut step = Stepper::one();
    for _ in 0..5 {
        step.frame(&mut anim, 0.02, None);
    }
    let active = anim.layer_view(rig, upper).expect("active view");
    assert!(active.elapsed() > 0.0);
    for _ in 0..15 {
        step.frame(&mut anim, 0.02, None);
    }
    let inactive = anim.layer_view(rig, upper).expect("inactive view");
    assert_eq!(inactive.weight(), 0.0);
    assert_eq!(inactive.state_name(), None);
    assert_eq!(inactive.elapsed(), 0.0);
    Ok(())
}

#[test]
fn sync_reports_deferred_binding_failures_once_per_model_and_graph() -> Result<(), Error> {
    let mut assets = Assets::default();
    let first = assets.reserve_terrain()?;
    let second = assets.reserve_terrain()?;
    let mut anim = Anim::with_capacity(6);
    let wave = anim.single_clip_graph("wave");
    let jump = anim.single_clip_graph("jump");
    let idle = anim.single_clip_graph("idle");
    for (id, graph) in [(first, wave), (first, wave), (first, jump), (second, wave)] {
        assert_ne!(
            anim.add_rig(id, graph, &RigConfig::default()),
            RigId(u32::MAX)
        );
    }
    let bad_config = RigConfig {
        springs: Some("missing_springs".into()),
        ..Default::default()
    };
    let unbound = anim.add_rig(first, idle, &bad_config);
    let ready = anim.add_rig(first, idle, &RigConfig::default());
    assets.publish_terrain(first, model());
    anim.register_model(second, &model())?;
    let mut errors = Vec::new();
    anim.sync_assets(&assets, |id, error| errors.push((id, error.to_string())));
    assert!(anim.pose(unbound).is_none());
    assert!(anim.pose(ready).is_some());
    assert_eq!(errors.len(), 4);
    for (id, graph, missing) in [
        (first, wave, "wave"),
        (first, jump, "jump"),
        (first, idle, "missing_springs"),
        (second, wave, "wave"),
    ] {
        let reason = anim.binding_error(id, graph).unwrap();
        assert!(reason.contains(missing));
        assert!(
            errors
                .iter()
                .any(|(model, message)| *model == id && message == reason)
        );
    }
    anim.sync_assets(&assets, |_, error| panic!("{error}"));

    let mut fixed = model();
    fixed.clips[1].name = "wave".into();
    assets.publish_terrain(first, fixed);
    anim.sync_assets(&assets, |_, error| panic!("{error}"));
    assert_eq!(anim.binding_error(first, wave), None);
    assert!(anim.binding_error(first, jump).is_some());
    Ok(())
}

#[test]
fn layer_view_requires_an_evaluated_frame() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    let asset = model();
    anim.register_model(MODEL, &asset)?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let base = anim.layer(graph, "base").unwrap();
    assert!(anim.layer_view(rig, base).is_none());

    let mut step = Stepper::one();
    step.frame(&mut anim, 0.02, None);
    assert!(anim.layer_view(rig, base).is_some());

    let mut edited = asset.clone();
    edited.clips[0].duration *= 0.5;
    anim.register_model(MODEL, &edited)?;
    assert!(
        anim.layer_view(rig, base).is_none(),
        "a rebind returns to the rest pose before its first update"
    );
    step.frame(&mut anim, 0.02, None);
    assert!(anim.layer_view(rig, base).is_some());
    Ok(())
}

#[test]
fn unseen_socket_follows_the_world_root_immediately_after_model_reload() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    let mut asset = model();
    asset.skin.as_mut().unwrap().bones[2].rest.translation = Vec3::Y;
    anim.register_model(MODEL, &asset)?;
    let graph = anim.single_clip_graph("idle");
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let hand = anim.socket_id("socket_hand").unwrap();
    let root = Affine3A::from_translation(Vec3::X * 20.0);
    let offset = Affine3A::from_translation(Vec3::Y);
    anim.rig(rig).set_root(root);
    let mut step = Stepper::one();
    step.frame(&mut anim, 0.02, None);
    assert_eq!(anim.socket(rig, hand), Some(root * offset));

    anim.rig(rig).set_seen(false);
    asset.sidecar.clips.get_mut("hit").unwrap().events[0].name = "strike".into();
    anim.register_model(MODEL, &asset)?;
    assert!(anim.marker("strike").is_some());
    assert_eq!(anim.socket(rig, hand), Some(root * offset));
    let moved = Affine3A::from_translation(Vec3::Z * 5.0);
    anim.rig(rig).set_root(moved);
    step.frame(&mut anim, 0.02, None);
    assert_eq!(anim.socket(rig, hand), Some(moved * offset));
    Ok(())
}

/// The renderer reloads a model to get back texture pixels it released. That reload carries
/// the same skeleton and clips, so nothing that is playing may restart.
#[test]
fn reloading_an_unchanged_model_keeps_every_rig_as_it_is() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    let asset = model();
    anim.register_model(MODEL, &asset)?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let base = anim.layer(graph, "base").unwrap();
    let moving = anim.param(graph, "moving");
    let speed = anim.param(graph, "speed");
    anim.rig(rig).set_param(moving, 1.0);
    anim.rig(rig).set_param(speed, 1.0);
    let mut step = Stepper::one();
    for _ in 0..12 {
        step.frame(&mut anim, 0.02, None);
    }
    let (state, elapsed) = {
        let view = anim.layer_view(rig, base).expect("evaluated layer");
        (view.state_name().map(str::to_owned), view.elapsed())
    };
    assert_eq!(state.as_deref(), Some("run"));
    assert!(elapsed > 0.0);
    let pose = anim.pose(rig).expect("pose").translations.clone();
    let (_, binding) = anim.rig_skeleton(rig).expect("skeleton");

    // Only the render data differs, as after a pixel reload.
    let mut reloaded = asset.clone();
    reloaded.warnings.push("texture pixels restored".into());
    anim.register_model(MODEL, &reloaded)?;

    let view = anim.layer_view(rig, base).expect("the rig was not rebuilt");
    assert_eq!(view.state_name(), state.as_deref());
    assert_eq!(view.elapsed(), elapsed);
    assert_eq!(anim.pose(rig).expect("pose").translations, pose);
    assert_eq!(anim.rig_skeleton(rig).expect("skeleton").1, binding);
    Ok(())
}

#[test]
fn rejects_a_terminal_non_looped_base_state() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &model())?;
    let graph = br#"{
        "graph":"terminal",
        "layers":[{"name":"base","timeline":"world","states":{"strike":{"clip":"hit"}}}]
    }"#;
    let graph = anim.load_graph(
        &DataPath::from_bytes("terminal.json", graph.as_slice(), 0),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let mut step = Stepper::one();
    step.frame(&mut anim, 0.01, None);
    assert!(anim.pose(rig).is_none());
    Ok(())
}

#[test]
fn a_rig_publishes_its_skin_joints_and_a_skin_past_the_limit_is_reported_once() -> Result<(), Error>
{
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &model())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    anim.add_rig(MODEL, graph, &RigConfig::default());
    let mut step = Stepper::one();
    // Room for 255 joints a rig; the skin has one.
    step.palette = PaletteArena::new(1, 255);
    step.frame(&mut anim, 0.01, None);
    let published: usize = step
        .palette
        .published_ranges()
        .map(|(_, joints)| joints.len())
        .sum();
    assert_eq!(published, 1, "only the skin's joints are published");
    assert_eq!(anim.clipped_joints(), 0);
    anim.report_clipped_skins(|id, error| panic!("model {}: {error}", id.0));

    // Four joints against the stepper's two a rig.
    let mut wide = model();
    wide.skin.as_mut().unwrap().joints = (0..4)
        .map(|bone| Joint {
            bone,
            inverse_bind: Mat4::IDENTITY,
        })
        .collect();
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &wide)?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    anim.add_rig(MODEL, graph, &RigConfig::default());
    let mut step = Stepper::one();
    let mut reports = Vec::new();
    for frame in 1..=3 {
        step.frame(&mut anim, 0.01, None);
        assert_eq!(anim.clipped_joints(), 2 * frame);
        anim.report_clipped_skins(|id, error| reports.push((id, error.to_string())));
    }
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].0, MODEL);
    assert!(
        reports[0].1.contains("4 joints") && reports[0].1.contains("at most 2"),
        "{reports:?}"
    );
    Ok(())
}

#[test]
fn a_zero_speed_play_holds_its_start_pose_against_a_seeked_play() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(2);
    anim.register_model(MODEL, &model())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    let held = anim.add_rig(MODEL, graph, &RigConfig::default());
    let played = anim.add_rig(MODEL, graph, &RigConfig::default());
    let upper = anim.layer(graph, "upper").expect("upper layer");
    let hit = anim.clip(MODEL, "hit").expect("hit clip");
    let mut step = Stepper::one();
    step.frame(&mut anim, 0.02, None);
    anim.rig(held).play(
        upper,
        hit,
        &Play {
            blend: 0.001,
            start: 0.1,
            speed: 0.0,
            ..Play::default()
        },
    );
    anim.rig(played).play(
        upper,
        hit,
        &Play {
            blend: 0.001,
            looped: true,
            ..Play::default()
        },
    );
    for _ in 0..12 {
        step.frame(&mut anim, 0.02, None);
    }
    let pose = anim.pose(held).expect("held pose").translations.clone();
    assert!((pose[1].y - 1.0).abs() < 1e-6, "{pose:?}");
    let view = anim.layer_view(held, upper).expect("held view");
    assert_eq!(view.cadence(), 0.0);
    assert_eq!(
        view.duration(),
        None,
        "a hold never reports a remaining time"
    );

    for _ in 0..20 {
        step.frame(&mut anim, 0.02, None);
    }
    assert_eq!(
        anim.pose(held).expect("held pose").translations,
        pose,
        "the held pose does not drift"
    );

    // A normal play seeked to the held time shows the same pose.
    anim.rig(played).set_time(0.1);
    step.frame(&mut anim, 0.02, None);
    assert_eq!(
        anim.pose(played).expect("seeked pose").translations,
        pose,
        "a hold shows the pose a normal play samples at start"
    );
    Ok(())
}

#[test]
fn a_held_non_looped_clip_never_finishes() -> Result<(), Error> {
    let mut asset = model();
    let hit = asset
        .clips
        .iter_mut()
        .find(|clip| clip.name == "hit")
        .expect("hit clip");
    hit.tracks[0].translation = Some(Track::Samples(vec![Vec3::ZERO, Vec3::Y, 2.0 * Vec3::Y]));

    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &asset)?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let upper = anim.layer(graph, "upper").expect("upper layer");
    let hit = anim.clip(MODEL, "hit").expect("hit clip");
    let mut step = Stepper::one();
    step.frame(&mut anim, 0.02, None);
    // Start past the clip end, so the hold sits on the last sample.
    anim.rig(rig).play(
        upper,
        hit,
        &Play {
            blend: 0.001,
            start: 5.0,
            speed: 0.0,
            ..Play::default()
        },
    );
    let mut markers = 0;
    for _ in 0..30 {
        step.frame(&mut anim, 0.02, None);
        markers += anim.events().len();
    }
    let view = anim.layer_view(rig, upper).expect("held view");
    assert_eq!(view.weight(), 1.0, "a hold keeps its layer weight");
    assert_eq!(view.duration(), None);
    assert_eq!(view.cadence(), 0.0);
    assert_eq!(markers, 0, "a hold emits no marker past start");
    assert!(
        (anim.pose(rig).expect("held pose").translations[1].y - 2.0).abs() < 1e-6,
        "a hold stays on the last sample"
    );
    Ok(())
}

#[test]
fn a_normal_play_after_a_hold_resumes_motion() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &model())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let upper = anim.layer(graph, "upper").expect("upper layer");
    let hit = anim.clip(MODEL, "hit").expect("hit clip");
    let mut step = Stepper::one();
    step.frame(&mut anim, 0.02, None);
    anim.rig(rig).play(
        upper,
        hit,
        &Play {
            blend: 0.001,
            start: 0.1,
            speed: 0.0,
            ..Play::default()
        },
    );
    for _ in 0..12 {
        step.frame(&mut anim, 0.02, None);
    }
    let held = anim.pose(rig).expect("held pose").translations.clone();
    assert!((held[1].y - 1.0).abs() < 1e-6, "{held:?}");
    for _ in 0..5 {
        step.frame(&mut anim, 0.02, None);
    }
    assert_eq!(anim.pose(rig).expect("held pose").translations, held);

    anim.rig(rig).play(
        upper,
        hit,
        &Play {
            blend: 0.001,
            looped: true,
            ..Play::default()
        },
    );
    // The blend out of the held pose settles within the 0.1 s blend floor.
    for _ in 0..8 {
        step.frame(&mut anim, 0.02, None);
    }
    let resumed = anim.pose(rig).expect("resumed pose").translations.clone();
    assert_ne!(resumed, held, "a normal play leaves the held pose");
    step.frame(&mut anim, 0.02, None);
    assert_ne!(
        anim.pose(rig).expect("resumed pose").translations,
        resumed,
        "a normal play keeps advancing"
    );
    Ok(())
}

#[test]
fn a_mid_clip_hold_including_negative_zero_keeps_the_pose_at_start() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &model())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let upper = anim.layer(graph, "upper").expect("upper layer");
    let hit = anim.clip(MODEL, "hit").expect("hit clip");
    let mut step = Stepper::one();
    step.frame(&mut anim, 0.02, None);
    anim.rig(rig).play(
        upper,
        hit,
        &Play {
            blend: 0.001,
            start: 0.15,
            speed: -0.0,
            ..Play::default()
        },
    );
    for _ in 0..12 {
        step.frame(&mut anim, 0.02, None);
    }
    let pose = anim.pose(rig).expect("held pose").translations.clone();
    assert!((pose[1].y - 0.5).abs() < 1e-6, "{pose:?}");
    assert_eq!(
        anim.layer_view(rig, upper).expect("held view").cadence(),
        0.0
    );
    for _ in 0..10 {
        step.frame(&mut anim, 0.02, None);
    }
    assert_eq!(anim.pose(rig).expect("held pose").translations, pose);
    Ok(())
}

#[test]
fn negative_and_non_finite_speeds_keep_playing() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &model())?;
    let graph = anim.load_graph(
        &DataPath::from_bytes("unit.json", GRAPH, 0),
        &Default::default(),
    )?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let upper = anim.layer(graph, "upper").expect("upper layer");
    let hit = anim.clip(MODEL, "hit").expect("hit clip");
    let mut step = Stepper::one();
    step.frame(&mut anim, 0.02, None);
    for speed in [-1.0, f32::NEG_INFINITY, f32::INFINITY, f32::NAN] {
        anim.rig(rig).play(
            upper,
            hit,
            &Play {
                blend: 0.001,
                looped: true,
                speed,
                ..Play::default()
            },
        );
        for _ in 0..5 {
            step.frame(&mut anim, 0.02, None);
        }
        let cadence = anim.layer_view(rig, upper).expect("playing view").cadence();
        assert!(
            (cadence - 5.0).abs() < 1e-4,
            "speed {speed} cadence {cadence}"
        );
        let pose = anim.pose(rig).expect("playing pose").translations.clone();
        step.frame(&mut anim, 0.02, None);
        assert_ne!(
            anim.pose(rig).expect("playing pose").translations,
            pose,
            "speed {speed} keeps advancing"
        );
    }
    Ok(())
}

#[test]
fn terrain_states_sample_a_slope_and_step_and_release() -> Result<(), Error> {
    struct Ground {
        step: bool,
        slope: f32,
        queries: usize,
    }
    impl PoseHooks for Ground {
        fn ground_height(&mut self, _rig: RigId, ball: Vec3) -> Option<f32> {
            self.queries += 1;
            Some(if self.step {
                if ball.x > 0. { 0.3 } else { 0.2 }
            } else {
                0.2 + ball.x * self.slope
            })
        }
    }
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &legs())?;
    let graph=anim.load_graph(&DataPath::from_bytes("terrain.json",&br#"{"graph":"terrain","params":{"active":"bool"},
 "layers":[{"name":"base","timeline":"world","states":{"flat":{"clip":"run","loop":true},"walk":{"clip":"run","loop":true,"idle":true,"terrain":true}},
 "transitions":[{"from":"flat","to":"walk","when":"active","blend":0.1},{"from":"walk","to":"flat","when":"!active","blend":0.1}]}]}"#[..],0),&Default::default())?;
    let active = anim.param(graph, "active");
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    let balls = ["socket_ball_l", "socket_ball_r"].map(|n| anim.socket_id(n).unwrap());
    let heights = |anim: &Anim| balls.map(|id| anim.socket(rig, id).unwrap().translation.y);
    let mut clock = Stepper::one();
    let mut ground = Ground {
        step: false,
        slope: 0.4,
        queries: 0,
    };
    for _ in 0..30 {
        clock.frame(&mut anim, 0.01, None);
    }
    let baseline = heights(&anim);
    let mut tick = |anim: &mut Anim, g: &mut Ground, n| {
        for _ in 0..n {
            clock.frame_with_hooks(anim, 0.01, None, Some(g));
        }
    };
    tick(&mut anim, &mut ground, 30);
    assert_eq!(ground.queries, 0);
    let flat = heights(&anim);
    assert_eq!(baseline, flat);
    anim.rig(rig).set_param(active, 1.);
    tick(&mut anim, &mut ground, 1);
    assert!(heights(&anim)[0] < 0.23);
    tick(&mut anim, &mut ground, 60);
    let [l, r] = heights(&anim);
    assert!(
        (l - 0.24).abs() < 0.01 && (r - 0.16).abs() < 0.01,
        "{l} {r}"
    );
    ground.slope = f32::NAN;
    tick(&mut anim, &mut ground, 90);
    for (a, b) in heights(&anim).into_iter().zip(flat) {
        assert!((a - b).abs() < 0.001, "{a} {b}");
    }
    ground.slope = -0.4;
    tick(&mut anim, &mut ground, 60);
    let [l, r] = heights(&anim);
    assert!(
        (l - 0.16).abs() < 0.01 && (r - 0.24).abs() < 0.01,
        "{l} {r}"
    );
    ground.step = true;
    tick(&mut anim, &mut ground, 60);
    let [l, r] = heights(&anim);
    assert!((l - 0.3).abs() < 0.01 && (r - 0.2).abs() < 0.01, "{l} {r}");
    anim.rig(rig).set_param(active, 0.);
    tick(&mut anim, &mut ground, 1);
    assert!(heights(&anim)[0] > 0.25);
    tick(&mut anim, &mut ground, 90);
    for (a, b) in heights(&anim).into_iter().zip(flat) {
        assert!((a - b).abs() < 0.001);
    }
    Ok(())
}

#[test]
fn look_chain_limits_smooths_and_releases_world_aim() -> Result<(), Error> {
    let mut anim = Anim::with_capacity(1);
    let mut asset = model();
    let bones = &mut asset.skin.as_mut().unwrap().bones;
    bones[1].name = "spine".into();
    bones[2].name = "head".into();
    anim.register_model(MODEL, &asset)?;
    let graph_for = |anim: &mut Anim, half: f32| {
        let json=r#"{"graph":"look","look":{"chain":["spine","head"],"shares":[1,3],"max_deg":40,"half_life":HALF},"layers":[{"name":"base","timeline":"world","states":{"idle":{"clip":"idle"}}}]}"#.replace("HALF",&half.to_string());
        anim.load_graph(
            &DataPath::from_bytes("look.json", json.into_bytes(), 0),
            &Default::default(),
        )
    };
    assert!(graph_for(&mut anim, -1.).is_err());
    let graph = graph_for(&mut anim, 0.05)?;
    let rig = anim.add_rig(
        MODEL,
        graph,
        &RigConfig {
            look: true,
            ..Default::default()
        },
    );
    let origin = Vec3::new(4., 3., 10.);
    anim.rig(rig).set_root(Affine3A::from_translation(origin));
    let target = Some(origin + Vec3::X);
    anim.rig(rig).look_at(target, 1.);
    let angles = |anim: &Anim| {
        [1, 2].map(|i| {
            anim.pose(rig).unwrap().rotations[i]
                .to_scaled_axis()
                .y
                .to_degrees()
        })
    };
    let mut clock = Stepper::one();
    clock.frame(&mut anim, 0.05, None);
    let [a, b] = angles(&anim);
    assert!((a - 5.).abs() < 0.01 && (b - 15.).abs() < 0.01, "{a} {b}");
    for _ in 0..16 {
        clock.frame(&mut anim, 0.05, None);
    }
    assert!((angles(&anim).iter().sum::<f32>() - 40.).abs() < 0.01);
    anim.rig(rig).look_at(None, 0.);
    clock.frame(&mut anim, 0.05, None);
    assert!((angles(&anim).iter().sum::<f32>() - 20.).abs() < 0.01);
    let mut instant = Anim::with_capacity(1);
    instant.register_model(MODEL, &asset)?;
    let graph = graph_for(&mut instant, 0.)?;
    let id = instant.add_rig(
        MODEL,
        graph,
        &RigConfig {
            look: true,
            ..Default::default()
        },
    );
    let mut clock = Stepper::one();
    for (target, weight, degrees) in [
        (Vec3::X, 1., 30.),
        (-Vec3::X, 2., -30.),
        (-Vec3::X, 0.5, -15.),
        (Vec3::X, -1., 0.),
        (Vec3::NAN, 1., 0.),
    ] {
        instant.rig(id).look_at(Some(target), weight);
        clock.frame(&mut instant, 0.01, None);
        let head = instant.pose(id).unwrap().rotations[2];
        assert!((head.to_scaled_axis().y.to_degrees() - degrees).abs() < 0.01);
    }
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &asset)?;
    let graph = graph_for(&mut anim, 0.05)?;
    let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
    anim.rig(rig).look_at(target, 1.);
    Stepper::one().frame(&mut anim, 0.05, None);
    assert_eq!(angles(&anim), [0., 0.]);
    Ok(())
}

#[cfg(all(feature = "dev", debug_assertions, not(target_arch = "wasm32")))]
#[test]
fn rejected_graph_edits_keep_the_rig_running_until_a_valid_save() -> Result<(), Error> {
    use std::fs;
    let path = std::env::temp_dir().join(format!("amper-graph-{}.json", std::process::id()));
    let graph = r#"{"graph":"actor","layers":[{"name":"base","timeline":"world",
        "states":{"rest":{"clip":"idle","loop":true}}}]}"#;
    fs::write(&path, graph)?;
    let mut anim = Anim::with_capacity(1);
    anim.register_model(MODEL, &model())?;
    let id = anim.load_graph(&DataPath::new(&path), &Default::default())?;
    let base = anim.layer(id, "base").unwrap();
    let rig = anim.add_rig(MODEL, id, &RigConfig::default());
    let root = Affine3A::from_translation(Vec3::X * 20.0);
    anim.rig(rig).set_root(root);
    let mut step = Stepper::one();
    step.frame(&mut anim, 0.01, None);
    for edit in [
        "{".to_owned(),
        graph.replace("base", "renamed"),
        graph.replace("idle", "missing"),
    ] {
        let elapsed = anim.layer_view(rig, base).unwrap().elapsed();
        fs::write(&path, edit)?;
        assert!(anim.reload_graphs(&path).is_err());
        step.frame(&mut anim, 0.01, None);
        let view = anim.layer_view(rig, base).unwrap();
        assert_eq!(view.state_name(), Some("rest"));
        assert!(view.elapsed() > elapsed);
    }
    fs::write(&path, graph.replace("rest", "ready"))?;
    anim.reload_graphs(&path)?;
    fs::remove_file(path)?;
    let hand = anim.socket_id("socket_hand").unwrap();
    assert_eq!(anim.socket(rig, hand), Some(root));
    step.frame(&mut anim, 0.01, None);
    assert_eq!(
        anim.layer_view(rig, base).unwrap().state_name(),
        Some("ready")
    );
    Ok(())
}
