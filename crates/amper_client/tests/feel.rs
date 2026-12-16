use amper_client::{
    DataPath, Error,
    anim::{RigConfig, RigId},
    app::{AfterAnimCx, Game, InitCx, PresentCx, SimCx, UiCx},
    audio::AudioCall,
    camera::CameraCall,
    core::{PresentationLayer, TimelineId},
    feel::Impact,
    glam::{Mat4, Vec2, Vec3},
    headless::{Headless, HeadlessConfig, ScriptAction, ScriptFrame},
    input::ActionId,
    render::ModelId,
    testing::{Call, RecordedCall},
    vfx::{Anchor, VfxCall},
};

const PRESETS: &[u8] = include_bytes!("../examples/feature_tour/feel.json");

#[derive(Default)]
struct Probe {
    rigs: [RigId; 3],
    elapsed: [f32; 3],
    cue: bool,
    impacts: Vec<Impact<'static>>,
    hits: Vec<(f32, f32)>,
    ticks: Vec<u32>,
    animation: f32,
    views: Vec<Mat4>,
}

impl Game for Probe {
    fn simulate(&mut self, cx: &mut SimCx<'_>) {
        self.ticks
            .push(cx.input.tick_latch().consume().get(ActionId(0)).pressed);
    }

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
        self.views.push(cx.camera.view_projection());
        if self.cue {
            cx.cues.fire(
                "tap",
                amper_client::cues::CueAt {
                    point: Some(Vec3::X),
                    ..Default::default()
                },
            );
        }
        for impact in self.impacts.drain(..) {
            cx.feel.impact(impact);
        }
        for (x, weight) in self.hits.drain(..) {
            cx.feel.impact(Impact {
                kind: "structure_break",
                at: Vec3::X * x,
                source: None,
                target: None,
                weight,
            });
        }
    }

    fn after_anim(&mut self, cx: &mut AfterAnimCx<'_>) {
        let dt = |layer| cx.timelines.layer_dt(layer, TimelineId::World);
        for (elapsed, rig) in self.elapsed.iter_mut().zip(self.rigs) {
            *elapsed += cx
                .timelines
                .layer_dt(PresentationLayer::Animation, TimelineId::Rig(rig));
        }
        self.animation += dt(PresentationLayer::Animation);
        assert_eq!(dt(PresentationLayer::Simulation), cx.time.dt);
        assert_eq!(dt(PresentationLayer::Vfx), cx.time.dt);
    }

    fn ui(&mut self, _: &mut UiCx<'_>) {}
}

fn client(init: impl FnOnce(&mut InitCx<'_>) -> Result<(), Error>) -> Headless<Probe> {
    let client = Headless::new(
        HeadlessConfig {
            record: true,
            step_seconds: 0.01,
            ..Default::default()
        },
        |cx| {
            cx.vfx.load_recipes(&DataPath::from_bytes(
                "impact.json",
                &include_bytes!("../examples/feature_tour/impact.json")[..],
                0,
            ))?;
            let bank = &br#"{"ping":{"files":["tone.ogg"],"bus":"sfx","limit":8}}"#[..];
            let tone = &include_bytes!("../../amper_audio/tests/fixtures/tone.ogg")[..];
            cx.audio
                .load_bank_with(&DataPath::from_bytes("bank.json", bank, 0), |_| {
                    Ok(tone.into())
                })?;
            cx.load_feel(PRESETS)?;
            init(cx)?;
            let graph = cx.anim.single_clip_graph("idle");
            let rigs =
                std::array::from_fn(|_| cx.anim.add_rig(ModelId(1), graph, &RigConfig::default()));
            Ok(Probe {
                rigs,
                ..Default::default()
            })
        },
    )
    .unwrap();
    // Only record playback, excluding the three rig registrations.
    client.recorder().unwrap().clear();
    client
}

#[derive(PartialEq, Debug)]
struct Sample {
    calls: Vec<RecordedCall>,
    animation: f32,
    views: Vec<Mat4>,
}

fn sample(weight: f32, shake: f32, reduced: bool) -> Sample {
    let mut c = client(|cx| {
        cx.settings.accessibility.screen_shake = shake.into();
        cx.settings.accessibility.reduce_motion = reduced;
        Ok(())
    });
    c.game().hits.push((0., weight));
    c.step(16);
    let calls = c.recorder().unwrap().calls().to_vec();
    Sample {
        calls,
        animation: c.game().animation,
        views: c.game().views.clone(),
    }
}

#[test]
fn rig_and_layer_holds_follow_reduced_motion() {
    for reduced in [false, true] {
        for (kind, duration, layer) in [("heavy", 0.08, false), ("structure_break", 0.12, true)] {
            let mut c = client(|cx| {
                cx.settings.accessibility.reduce_motion = reduced;
                Ok(())
            });
            let [source, target, _] = c.game().rigs;
            c.game().impacts.push(Impact {
                kind,
                weight: 1.,
                at: Vec3::ZERO,
                source: Some(source),
                target: Some(target),
            });
            c.step(16);
            let held = 0.15 - duration * if reduced { 0.25 } else { 1. };
            let [a, b, other] = c.game().elapsed;
            assert!((a - held).abs() < 1e-6 && (b - held).abs() < 1e-6);
            assert!((other - if layer { held } else { 0.15 }).abs() < 1e-6);
        }
    }
}

#[test]
fn active_rig_stop_does_not_extend_or_block_a_new_target() {
    let mut c = client(|_| Ok(()));
    let [source, target, _] = c.game().rigs;
    let first = Impact {
        kind: "heavy",
        weight: 0.5,
        at: Vec3::ZERO,
        source: Some(source),
        target: None,
    };
    c.game().impacts.push(first);
    c.step(2);
    c.game().impacts.push(Impact {
        weight: 1.,
        at: Vec3::X,
        target: Some(target),
        ..first
    });
    c.step(14);
    let [a, b, _] = c.game().elapsed;
    assert!((a - 0.11).abs() < 1e-6);
    assert!((b - 0.07).abs() < 1e-6);
}

#[test]
fn weight_scales_all_four_outputs() {
    for weight in [0.25, 0.5, 1.] {
        let s = sample(weight, 1., false);
        assert!((s.animation - (0.15 - 0.12 * weight)).abs() < 1e-6);
        let calls: Vec<_> = s.calls.iter().map(|c| c.call).collect();
        assert!(
            matches!(calls.as_slice(), [
            Call::Vfx(VfxCall::Spawn(_, _, p, _)),
            Call::Audio(AudioCall::Play(_, _, a, _)),
            Call::Camera(CameraCall::Kick(k))
        ] if p.size == 1.6 * weight && a.volume == weight && *k == weight),
            "{calls:?}"
        );
    }
}

#[test]
fn repeatable_for_identical_frames() {
    assert_eq!(sample(0.75, 1., false), sample(0.75, 1., false));
}

#[test]
fn shake_levels_and_reduced_motion() {
    let full = sample(1., 1., false);
    let low = sample(1., 0.5, false);
    let off = sample(1., 0., false);
    let reduced = sample(1., 1., true);
    assert!(off.views.iter().all(|v| *v == Mat4::IDENTITY));
    assert_eq!(off.views, reduced.views);
    assert_ne!(full.views[2], Mat4::IDENTITY);
    assert_eq!(low.views[2].w_axis.x, full.views[2].w_axis.x * 0.5);
    assert_eq!(off.animation, full.animation);
    assert!((reduced.animation - 0.12).abs() < 1e-6);
    let recipe = |s: &Sample| match s.calls[0].call {
        Call::Vfx(VfxCall::Spawn(id, ..)) => id,
        _ => panic!("expected effect"),
    };
    assert_eq!(recipe(&full), recipe(&off));
    assert_ne!(recipe(&full), recipe(&reduced));
}

fn locations(c: &Headless<Probe>) -> Vec<f32> {
    c.recorder()
        .unwrap()
        .calls()
        .iter()
        .filter_map(|entry| match entry.call {
            Call::Vfx(VfxCall::Spawn(_, Anchor::Point(p), ..)) => Some(p.x),
            _ => None,
        })
        .collect()
}

#[test]
fn light_hits_leave_room_for_an_accent_in_the_next_frame() {
    let mut c = client(|_| Ok(()));
    c.game().hits.extend((1..=50).map(|i| (i as f32, 0.74)));
    c.step(1);
    assert_eq!(locations(&c), [1., 2., 3.]);
    c.game().impacts.push(Impact {
        kind: "accent",
        weight: 0.9,
        at: Vec3::X * 4.,
        source: None,
        target: None,
    });
    c.step(1);
    c.game().hits.push((5., 1.));
    c.step(1);
    assert_eq!(locations(&c), [1., 2., 3., 4.]);
}

#[test]
fn a_budget_without_a_threshold_accepts_light_hits_in_every_slot() {
    let mut c = client(|cx| {
        let mut file: serde_json::Value = serde_json::from_slice(PRESETS)?;
        file["budget"] = serde_json::json!({"limit": 1});
        cx.load_feel(&serde_json::to_vec(&file)?)
    });
    c.game().hits.push((0., 0.1));
    c.step(1);
    assert_eq!(locations(&c), [0.]);
}

#[test]
fn budget_overrides_control_distance_capacity_and_expiry() {
    let mut c = client(|cx| {
        let mut file: serde_json::Value = serde_json::from_slice(PRESETS)?;
        file["budget"] = serde_json::json!({"limit": 2, "window": 0.025, "radius": 1.5});
        cx.load_feel(&serde_json::to_vec(&file)?)
    });
    c.game()
        .hits
        .extend([(0., 0.75), (1., 0.6), (2., 0.5), (4., 0.4)]);
    c.step(1);
    assert_eq!(locations(&c), [0., 2.]);
    c.game().hits.push((6., 1.));
    c.step(2);
    assert_eq!(locations(&c), [0., 2.]);
    c.game().hits.push((0., 0.75));
    c.step(1);
    assert_eq!(locations(&c), [0., 2., 0.]);
}

#[test]
fn fifty_hits_share_a_rolling_budget_and_one_kick() {
    let mut c = client(|_| Ok(()));
    c.game()
        .hits
        .extend((1..=50).map(|i| (i as f32, i as f32 / 50.)));
    c.step(1);
    assert_eq!(locations(&c), [50., 49., 48., 47.]);
    assert_eq!(c.recorder().unwrap().calls().len(), 9);
    c.game().hits.push((70., 1.));
    c.step(15);
    assert_eq!(locations(&c).len(), 4);
    c.game().hits.push((70., 1.));
    c.step(1);
    assert_eq!(locations(&c).len(), 5);
}

#[test]
fn nearby_hits_merge_and_a_second_stop_cannot_extend_the_first() {
    let mut c = client(|_| Ok(()));
    c.game().hits.extend([(0., 0.1), (0.3, 0.5), (0.4, 0.5)]);
    c.step(2);
    c.game().hits.extend([(0., 1.), (2., 1.)]);
    c.step(14);
    assert_eq!(locations(&c), [0.3, 2.]);
    assert!((c.game().animation - 0.09).abs() < 1e-6);
}

#[test]
fn tick_receives_press_during_animation_stop() {
    let mut c = client(|_| Ok(()));
    c.input().set_frame(
        1,
        ScriptFrame {
            actions: vec![ScriptAction {
                action: ActionId(0),
                held: true,
                axis: Vec2::ZERO,
            }],
            cursor_ground: None,
        },
    );
    c.game().hits.push((0., 1.));
    c.step(3);
    assert_eq!(c.game().animation, 0.);
    assert_eq!(c.game().ticks, [0, 1, 0]);
}

#[test]
fn invalid_reload_keeps_previous_bank_and_bad_hits_cost_nothing() {
    let mut c = client(|cx| {
        let mut file: serde_json::Value = serde_json::from_slice(PRESETS)?;
        for budget in [
            serde_json::json!({"limit": 0}),
            serde_json::json!({"window": 0.0}),
            serde_json::json!({"radius": -1.0}),
            serde_json::json!({"reserve_at": 1.1}),
            serde_json::json!({"reserve_at": -0.01}),
        ] {
            file["budget"] = budget;
            assert!(cx.load_feel(&serde_json::to_vec(&file)?).is_err());
        }
        let invalid = std::str::from_utf8(PRESETS)?.replace("ping", "missing");
        assert!(cx.load_feel(invalid.as_bytes()).is_err());
        Ok(())
    });
    c.game()
        .hits
        .extend([(0., f32::NAN), (1., 0.), (2., 2.), (3., 1.)]);
    c.step(1);
    assert_eq!(locations(&c), [3.]);
}

#[cfg(all(feature = "dev", debug_assertions, not(target_arch = "wasm32")))]
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "watcher poll backoff and hang guard"
)]
fn saved_presets_change_the_next_impact() -> Result<(), Error> {
    use std::{
        fs,
        time::{Duration, Instant},
    };
    let dir = std::env::temp_dir().join(format!("amper-feel-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    let path = dir.join("feel.json");
    fs::write(&path, PRESETS)?;
    let mut c = client(|cx| {
        cx.watch_assets(&dir)?;
        cx.watch_feel(&path)
    });
    c.step(1);
    fs::write(&path, std::str::from_utf8(PRESETS)?.replace("1.6,", "2.5,"))?;
    // wall-clock: hang guard for the native file watcher
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        c.game().hits.push((0., 1.));
        c.step(17);
        if c.recorder().unwrap().calls().iter().any(
            |entry| matches!(entry.call, Call::Vfx(VfxCall::Spawn(_, _, p, _)) if p.size == 2.5),
        ) {
            break;
        }
        c.recorder().unwrap().clear();
        // wall-clock: hang guard
        assert!(Instant::now() < deadline);
        // wall-clock: poll backoff for asynchronous filesystem notifications
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(c);
    fs::remove_file(path)?;
    fs::remove_dir(dir)?;
    Ok(())
}

#[test]
fn cue_uses_soft_recipe_for_either_accessibility_setting() {
    for (reduced, flash, expected) in [
        (false, 1., "pulse"),
        (true, 1., "ripple"),
        (false, 0.5, "ripple"),
    ] {
        let mut recipe = None;
        let mut c = client(|cx| {
            cx.settings.accessibility.reduce_motion = reduced;
            cx.settings.accessibility.flash_intensity = flash;
            recipe = cx.vfx.recipe(expected);
            cx.load_cues(br#"{"tap":{"variants":[{"effect":"pulse","soft_effect":"ripple"}]}}"#)
        });
        c.game().cue = true;
        c.step(1);
        assert!(c.recorder().unwrap().calls().iter().any(|entry|matches!(entry.call,Call::Vfx(VfxCall::Spawn(id,Anchor::Point(p),_,_)) if Some(id)==recipe && p==Vec3::X)));
    }
}

#[cfg(all(feature = "dev", debug_assertions, not(target_arch = "wasm32")))]
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "watcher poll backoff and hang guard"
)]
fn watched_cues_replace_playback() -> Result<(), Error> {
    use std::{
        fs,
        time::{Duration, Instant},
    };
    let dir = std::env::temp_dir().join(format!("amper-cues-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    let path = dir.join("cues.json");
    fs::write(&path, b"{}")?;
    let mut c = client(|cx| {
        cx.watch_assets(&dir)?;
        cx.watch_cues(&path)
    });
    c.game().cue = true;
    c.step(1);
    assert!(locations(&c).is_empty());
    fs::write(&path, br#"{"tap":{"variants":[{"effect":"pulse"}]}}"#)?;
    // wall-clock: hang guard for the native file watcher
    let deadline = Instant::now() + Duration::from_secs(60);
    while locations(&c).is_empty() {
        // wall-clock: hang guard
        assert!(Instant::now() < deadline);
        // wall-clock: poll backoff for asynchronous filesystem notifications
        std::thread::sleep(Duration::from_millis(10));
        c.step(1);
    }
    assert_eq!(locations(&c), [1.]);
    drop(c);
    fs::remove_file(path)?;
    fs::remove_dir(dir)?;
    Ok(())
}
