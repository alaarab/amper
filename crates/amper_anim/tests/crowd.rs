//! What a crowd costs: shared pose rigs, update rates and unseen rigs.

use amper_anim::{Anim, AnimFrameStats, ClipId, GraphId, LayerId, PosePool, RigConfig, UpdateRate};
use amper_assets::{Bone, BoneTrack, Clip, Joint, Model, ModelId, Skin, Track, Trs};
use amper_client_core::{
    DataPath, Error, FrameTime, PaletteArena, PaletteSpace, RigId, Sockets, Timelines,
};
use glam::{Affine3A, Mat4, Quat, Vec3};

const MODEL: ModelId = ModelId(0);
const STEP: f32 = 1.0 / 64.0;
const GRAPH: &[u8] = br#"{
  "graph":"crowd",
  "layers":[
    {"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}},
    {"name":"act","timeline":"world","driven":true}
  ]
}"#;

/// A root and an arm that carries the one skin joint. `wave` swings the arm from 0 to 4 m
/// up and back over a second (8 m a second), so the joint's height says where in the clip a rig is.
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
    let clip = |name: &str, tracks| Clip {
        name: name.into(),
        fps: 8,
        duration: 1.0,
        sample_count: 9,
        tracks,
    };
    let wave = (0..9).map(|i| Vec3::Y * (4.0 - (i as f32 - 4.0).abs()));
    Model {
        skin: Some(Skin {
            bones: vec![bone("root", None), bone("arm", Some(0))],
            sockets: vec![],
            joints: vec![Joint {
                bone: 1,
                inverse_bind: Mat4::IDENTITY,
            }],
        }),
        clips: vec![
            clip("idle", vec![]),
            clip(
                "wave",
                vec![BoneTrack {
                    bone: 1,
                    rotation: None,
                    translation: Some(Track::Samples(wave.collect())),
                }],
            ),
        ],
        ..Default::default()
    }
}

struct Crowd {
    anim: Anim,
    graph: GraphId,
    act: LayerId,
    wave: ClipId,
    clocks: Timelines,
    palettes: PaletteArena,
    frame: u64,
}

impl Crowd {
    fn new(rigs: usize) -> Result<Self, Error> {
        let mut anim = Anim::with_capacity(rigs);
        anim.register_model(MODEL, &model())?;
        let graph = anim.load_graph(
            &DataPath::from_bytes("crowd.json", GRAPH, 0),
            &Default::default(),
        )?;
        Ok(Self {
            act: anim.layer(graph, "act").expect("the driven layer"),
            wave: anim.clip(MODEL, "wave").expect("the wave clip"),
            anim,
            graph,
            clocks: Timelines::new(rigs),
            palettes: PaletteArena::new(rigs, 1),
            frame: 0,
        })
    }

    /// One frame of a 64 Hz clock.
    fn step(&mut self) -> AnimFrameStats {
        let frame = FrameTime {
            index: self.frame,
            now: self.frame as f64 * f64::from(STEP),
            dt: STEP,
            real_dt: STEP,
            fixed: true,
        };
        self.clocks.begin(frame);
        let stats = self
            .anim
            .update_profiled(frame, &self.clocks, &mut self.palettes, None);
        self.clocks.end_frame();
        self.frame += 1;
        stats
    }

    /// Where the rig's published joint is, and in which space.
    fn joint(&self, rig: RigId) -> Option<(Vec3, PaletteSpace)> {
        let (base, space) = self.palettes.published(rig)?;
        Some((self.palettes.matrices()[base].w_axis.truncate(), space))
    }

    /// A rig of its own in the world, waving on a loop.
    fn waver(&mut self) -> RigId {
        let rig = self.anim.add_rig(MODEL, self.graph, &RigConfig::default());
        let play = amper_anim::Play {
            looped: true,
            ..Default::default()
        };
        self.anim.rig(rig).play(self.act, self.wave, &play);
        rig
    }
}

#[test]
fn six_hundred_units_over_twelve_poses_cost_twelve_rig_updates() -> Result<(), Error> {
    const UNITS: u32 = 600;
    const POSES: u32 = 12;
    let mut crowd = Crowd::new(16)?;
    let mut pool = PosePool::new(crowd.graph, crowd.act);
    pool.set_idle_frames(3);
    let mut rigs = Vec::new();
    for frame in 0..24 {
        rigs.clear();
        for unit in 0..UNITS {
            let rig = pool.looped(&mut crowd.anim, MODEL, crowd.wave, unit, POSES);
            // Its own root would place it: `scene.skinned_at(model, lod, rig, root, ..)`.
            rigs.push(rig);
        }
        pool.end_frame(&mut crowd.anim);
        let stats = crowd.step();
        assert_eq!(
            (stats.rigs, stats.held, stats.unseen),
            (POSES as usize, 0, 0),
            "frame {frame}"
        );
    }
    assert_eq!(pool.len(), POSES as usize);
    assert_eq!(crowd.anim.rig_count().0, POSES as usize);
    // Units in one bucket share a rig; every rig publishes relative to its own root.
    assert_eq!(rigs[5], rigs[5 + POSES as usize]);
    let heights: Vec<f32> = rigs[..POSES as usize]
        .iter()
        .map(|&rig| {
            let (joint, space) = crowd.joint(rig).expect("a published pose");
            assert_eq!(space, PaletteSpace::Model);
            joint.y
        })
        .collect();
    // The buckets are spread through the cycle, a twelfth of it apart: no two wave together.
    for (index, a) in heights.iter().enumerate() {
        for b in &heights[index + 1..] {
            assert!((a - b).abs() > 0.05, "{heights:?}");
        }
    }

    // Half the poses fall out of use: they stop costing updates at once, and give their
    // rigs back after the idle frames.
    for frame in 0..5 {
        for unit in 0..UNITS {
            pool.looped(&mut crowd.anim, MODEL, crowd.wave, unit % 6, POSES);
        }
        pool.end_frame(&mut crowd.anim);
        let stats = crowd.step();
        let unseen = if frame < 3 { 6 } else { 0 };
        assert_eq!((stats.rigs, stats.unseen), (6, unseen), "frame {frame}");
    }
    assert_eq!((pool.len(), crowd.anim.rig_count().0), (6, 6));
    assert_eq!(crowd.joint(rigs[11]), None);
    Ok(())
}

#[test]
fn a_rig_is_evaluated_at_its_rate_and_keeps_time_and_place_between() -> Result<(), Error> {
    let mut crowd = Crowd::new(8)?;
    let every = crowd.waver();
    let half = crowd.waver();
    let quarter = crowd.waver();
    crowd.anim.rig(half).set_update_rate(UpdateRate::Half);
    crowd.anim.rig(quarter).set_update_rate(UpdateRate::Quarter);

    let mut evaluated = Vec::new();
    for frame in 0..33_u32 {
        // Each walks along X at its own distance down Z.
        for (lane, rig) in [every, half, quarter].into_iter().enumerate() {
            let at = Vec3::new(frame as f32 * 0.5, 0.0, lane as f32 * 10.0);
            crowd.anim.rig(rig).set_root(Affine3A::from_translation(at));
        }
        let stats = crowd.step();
        evaluated.push(stats.rigs);
        assert_eq!(stats.rigs + stats.held, 3);
        let [a, b, c] = [every, half, quarter].map(|rig| crowd.joint(rig).unwrap().0);
        // A held rig still stands where its root is this frame.
        assert_eq!([a.x, b.x, c.x], [frame as f32 * 0.5; 3], "frame {frame}");
        assert_eq!([a.z, b.z, c.z], [0.0, 10.0, 20.0]);
        assert_eq!(
            crowd.anim.root(quarter).unwrap().translation.x,
            frame as f32 * 0.5
        );
        // On a frame a slower rig is evaluated it has caught up: it waves with the others
        // (once the clip has blended in, which is eased a step at a time).
        let due =
            |rig: RigId, interval: u32| frame >= 16 && (frame + rig.0).is_multiple_of(interval);
        if due(half, 2) {
            assert!((a.y - b.y).abs() < 1e-3, "frame {frame}: {} {}", a.y, b.y);
        }
        if due(quarter, 4) {
            assert!((a.y - c.y).abs() < 1e-3, "frame {frame}: {} {}", a.y, c.y);
        }
    }
    // Every rig on its first frame, then by frame index and rig ID alone: the same in any run.
    assert_eq!(evaluated[..9], [3, 2, 2, 2, 1, 2, 2, 2, 1]);
    assert_eq!(evaluated.iter().sum::<usize>(), 33 + 16 + 1 + 8 + 1);
    Ok(())
}

#[test]
fn an_unseen_rig_costs_nothing_and_carries_on_where_it_stopped() -> Result<(), Error> {
    let mut crowd = Crowd::new(8)?;
    let seen = crowd.waver();
    let hidden = crowd.waver();
    for _ in 0..8 {
        crowd.step();
    }
    let before = crowd.joint(hidden).unwrap().0.y;
    assert!((before - crowd.joint(seen).unwrap().0.y).abs() < 1e-4);

    crowd.anim.rig(hidden).set_seen(false);
    for _ in 0..16 {
        let stats = crowd.step();
        assert_eq!((stats.rigs, stats.unseen), (1, 1));
        assert_eq!(crowd.joint(hidden), None, "no palette to draw from");
    }
    // Back in sight, far from where it was left: it picks its clip up where it stopped,
    // one step on, and the move is not read as speed.
    let mut rig = crowd.anim.rig(hidden);
    rig.set_root(Affine3A::from_translation(Vec3::X * 500.0));
    rig.set_seen(true);
    let stats = crowd.step();
    assert_eq!((stats.rigs, stats.unseen), (2, 0));
    let after = crowd.joint(hidden).unwrap().0;
    assert_eq!(after.x, 500.0);
    assert!(
        (after.y - (before + 8.0 * STEP)).abs() < 1e-3,
        "{before} then {}",
        after.y
    );
    Ok(())
}

#[test]
fn a_full_rig_pool_is_reported_with_the_capacity_to_raise() -> Result<(), Error> {
    let mut crowd = Crowd::new(2)?;
    let mut reports = Vec::new();
    let rigs: Vec<_> = (0..5).map(|_| crowd.waver()).collect();
    assert_eq!(rigs[2..], [RigId(u32::MAX); 3]);
    assert_eq!(
        (crowd.anim.refused_rigs(), crowd.anim.rig_count()),
        (3, (2, 2))
    );
    for _ in 0..3 {
        crowd.step();
        crowd
            .anim
            .report_refused_rigs(|error| reports.push(error.to_string()));
    }
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(
        reports[0].contains("3 add_rig calls refused at 2 rigs")
            && reports[0].contains("Capacities::rigs"),
        "{reports:?}"
    );
    // Room again, and a later overflow is a new report.
    crowd.anim.remove_rig(rigs[0]);
    assert_ne!(crowd.waver(), RigId(u32::MAX));
    crowd.waver();
    crowd
        .anim
        .report_refused_rigs(|error| reports.push(error.to_string()));
    assert_eq!(reports.len(), 2);
    Ok(())
}
