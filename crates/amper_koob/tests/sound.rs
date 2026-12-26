//! Both languages use the same host and a device-free mixer.
#![cfg(feature = "live")]
#![allow(clippy::disallowed_methods, reason = "tests write their own rules")]
use amper_client::{
    anim::{Anim, AnimCall, ClipId, LayerId, RigId},
    audio::{Audio, AudioCall, Emit, PlayParams, SoundId},
    core::Observer,
};
use amper_edit::{Entity, JsonScene};
use amper_koob::{Effect, Rules};
use amper_script::{Runtime, client::Bindings};
use glam::Vec3;
use std::{cell::Cell, rc::Rc};

#[derive(Default)]
struct Output {
    calls: Vec<AudioCall>,
    unknown: Vec<(String, Effect)>,
    scenes: Vec<Effect>,
    clips: usize,
    audio: Audio,
}

fn run(koob: &str, rhai: &str, fails: bool, removed: bool, check: impl Fn(Output)) {
    let folder = tempfile::tempdir().unwrap();
    let source = format!(
        r#"
interface World {{ scene: Scene, out: Command[] }}
function start(): World {{ return {{ scene: Amper.scene(), out: [] }} }}
function update(world: World, actions: Actions, seconds: number): World {{
    {koob}
    return world
}}"#
    );
    std::fs::write(folder.path().join("rules.koob"), source).unwrap();
    let mut rules = Rules::open(folder.path()).unwrap();
    let mut runtime = Runtime::default();
    runtime
        .reload(&format!("fn process(dt) {{ {rhai} }}"))
        .unwrap();
    for from_rules in [true, false] {
        let mut bindings = Bindings::default();
        bindings.sounds.insert("bell".into(), SoundId(7));
        bindings
            .animations
            .entry("object".into())
            .or_default()
            .insert("move".into(), (RigId(3), LayerId(1), ClipId(9)));
        let mut actor = Entity::default();
        runtime.program().attach(&mut actor);
        let mut scene = JsonScene::new("scene.json".into(), [("object".into(), actor)].into());
        let failed = if from_rules {
            rules.tick(&mut scene, bindings.host()).is_err()
        } else {
            runtime.tick(&mut scene, bindings.host()).is_err()
        };
        assert_eq!(failed, fails, "Koob = {from_rules}");
        assert_eq!(scene.entities.is_empty(), removed);
        let mut out = Output {
            audio: Audio::null(8, 32),
            ..Output::default()
        };
        bindings.dispatch(|_, effect| out.scenes.push(effect.clone()));
        let count = Rc::new(Cell::new(0));
        let clips = count.clone();
        let mut anim = Anim::default();
        anim.observer = Observer::new(move |call| {
            if let AnimCall::Play(rig, layer, clip, _) = call {
                assert_eq!((rig, layer, clip), (RigId(3), LayerId(1), ClipId(9)));
                clips.set(clips.get() + 1);
            }
        });
        for _ in 0..2 {
            bindings.present_to(&mut out.audio, &mut anim, |id, effect| {
                out.unknown.push((id.into(), effect.clone()));
            });
        }
        out.clips = count.get();
        out.calls = out.audio.drain_calls().collect();
        check(out);
    }
}

#[test]
fn last_step_keeps_its_voice_and_clip() {
    run(
        r#"
        world.out.push(Amper.play(0, "move"))
        world.out.push(Amper.stop(0, "bell"))
        world.out.push(Amper.audio(0, "bell"))
        world.out.push(Amper.stop(0, "bell"))
        world.out.push(Amper.spatial(0, "bell", { x: 1, y: 0, z: 0 }))
        world.out.push(Amper.level("next"))
        world.scene = Amper.remove(world.scene, 0)"#,
        r#"play("move"); stop("bell"); audio("bell"); stop("bell");
        spatial("bell", Vec3(1.0, 0.0, 0.0)); scene("next"); despawn(actor);"#,
        false,
        true,
        |out| {
            assert_eq!(
                out.unknown,
                [("object".into(), Effect::Stop("bell".into()))]
            );
            assert_eq!(out.clips, 1);
            assert_eq!(out.scenes, [Effect::Scene("next".into())]);
            let [
                AudioCall::Play(SoundId(7), Emit::Ui, params, Some(first)),
                AudioCall::Stop(stopped, 0.0),
                AudioCall::Play(SoundId(7), Emit::World(at), spatial, Some(last)),
            ] = out.calls[..]
            else {
                panic!("{:?}", out.calls)
            };
            assert_eq!(params, PlayParams::default());
            assert_eq!(params, spatial);
            assert_eq!(first, stopped);
            assert!(out.audio.voice_mix(first).is_none());
            assert_eq!(at, Vec3::X);
            let mix = out.audio.voice_mix(last).unwrap();
            assert_eq!((mix.gain, mix.pan), (1., 1.));
        },
    );
}

#[test]
fn missing_names_never_reach_the_mixer() {
    run(
        r#"
        world.out.push(Amper.play(0, "bell"))
        world.out.push(Amper.audio(0, "move"))
        world.out.push(Amper.spatial(0, "missing", { x: 0, y: 0, z: 0 }))
        world.out.push(Amper.stop(0, "missing"))"#,
        r#"play("bell"); audio("move"); spatial("missing", Vec3(0.0, 0.0, 0.0)); stop("missing");"#,
        false,
        false,
        |out| {
            assert!(out.calls.is_empty());
            assert_eq!(out.clips, 0);
            assert_eq!(
                out.unknown,
                [
                    Effect::Animate("bell".into()),
                    Effect::Audio("move".into()),
                    Effect::Spatial("missing".into(), Vec3::ZERO),
                    Effect::Stop("missing".into())
                ]
                .map(|effect| ("object".into(), effect))
            );
        },
    );
}

#[test]
fn extreme_positions_are_silent() {
    run(
        r#"
        world.out.push(Amper.spatial(0, "bell", { x: 0 / 0, y: 0, z: 0 }))
        world.out.push(Amper.spatial(0, "bell", { x: 1e30, y: 0, z: 0 }))"#,
        r#"spatial("bell", Vec3(0.0 / 0.0, 0.0, 0.0)); spatial("bell", Vec3(1.0e30, 0.0, 0.0));"#,
        false,
        false,
        |out| {
            assert_eq!(out.calls.len(), 2);
            for (i, call) in out.calls.iter().enumerate() {
                let AudioCall::Play(SoundId(7), Emit::World(at), _, Some(voice)) = *call else {
                    panic!("{call:?}")
                };
                assert!(if i == 0 { at.x.is_nan() } else { at.x == 1e30 });
                let mix = out.audio.voice_mix(voice).unwrap();
                assert_eq!(mix.gain, 0.);
                assert!(mix.pan.is_finite());
            }
        },
    );
}

#[test]
fn failed_step_is_silent() {
    run(
        r#"
        world.out.push(Amper.audio(0, "bell"))
        world.scene.seed = [1][world.scene.tick + 1]"#,
        r#"audio("bell"); throw "failed";"#,
        true,
        false,
        |out| {
            assert!(out.calls.is_empty() && out.unknown.is_empty());
        },
    );
}

#[test]
fn mixer_bounds_volume() {
    // Neither scripting API takes a gain. Test the override at its owner.
    let mut audio = Audio::null(2, 2);
    for (volume, expected) in [(f32::NAN, 0.), (f32::MAX, 1.)] {
        let params = PlayParams {
            volume,
            ..PlayParams::default()
        };
        let voice = audio.play(SoundId(7), Emit::Ui, &params).unwrap();
        assert_eq!(audio.voice_mix(voice).unwrap().gain, expected);
    }
}

#[test]
fn a_vacant_slot_cannot_start_a_voice() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("rules.koob"),
        r#"
interface World { scene: Scene, out: Command[] }
function start(): World { return { scene: Amper.scene(), out: [] } }
function update(world: World, actions: Actions, seconds: number): World {
    if (world.scene.tick == 0) world.scene = Amper.remove(world.scene, 0)
    else world.out.push(Amper.audio(0, "bell"))
    return world
}"#,
    )
    .unwrap();
    let mut rules = Rules::open(dir.path()).unwrap();
    let mut scene = JsonScene::new(
        "scene.json".into(),
        [("object".into(), Entity::default())].into(),
    );
    let mut bindings = Bindings::default();
    bindings.sounds.insert("bell".into(), SoundId(7));
    rules.tick(&mut scene, bindings.host()).unwrap();
    assert!(scene.entities.is_empty());
    rules.tick(&mut scene, bindings.host()).unwrap();
    let mut audio = Audio::null(2, 2);
    let mut unknown = vec![];
    bindings.present_to(&mut audio, &mut Anim::default(), |id, effect| {
        unknown.push((id.to_owned(), effect.clone()));
    });
    assert_eq!(audio.drain_calls().count(), 0);
    assert_eq!(unknown, [(String::new(), Effect::Audio("bell".into()))]);
}

fn two_steps(first: &str, then: &str) -> (Audio, Vec<(String, Effect)>) {
    let dir = tempfile::tempdir().unwrap();
    let source = format!(
        r#"
interface World {{ scene: Scene, out: Command[] }}
function start(): World {{ return {{ scene: Amper.scene(), out: [] }} }}
function update(world: World, actions: Actions, seconds: number): World {{
    if (world.scene.tick == 0) {{ {first} }} else {{ {then} }}
    return world
}}"#
    );
    std::fs::write(dir.path().join("rules.koob"), source).unwrap();
    let mut rules = Rules::open(dir.path()).unwrap();
    let object = [("object".into(), Entity::default())];
    let mut scene = JsonScene::new("scene.json".into(), object.into());
    let mut bindings = Bindings::default();
    bindings.sounds.insert("bell".into(), SoundId(7));
    let (mut audio, mut unknown) = (Audio::null(4, 16), vec![]);
    for _ in 0..2 {
        rules.tick(&mut scene, bindings.host()).unwrap();
        bindings.present_to(&mut audio, &mut Anim::default(), |id, effect| {
            unknown.push((id.to_owned(), effect.clone()));
        });
    }
    (audio, unknown)
}

#[test]
fn a_sound_needs_no_object() {
    let (mut audio, unknown) = two_steps(
        r#"world.out.push(Amper.audio(-1, "bell"))"#,
        r#"world.out.push(Amper.stop(-1, "bell"))
        world.out.push(Amper.spatial(-1, "bell", { x: 1, y: 0, z: 0 }))"#,
    );
    let calls: Vec<_> = audio.drain_calls().collect();
    let [
        AudioCall::Play(_, Emit::Ui, _, Some(first)),
        AudioCall::Stop(stopped, 0.0),
        AudioCall::Play(_, Emit::World(Vec3::X), _, Some(_)),
    ] = calls[..]
    else {
        panic!("{calls:?}")
    };
    assert_eq!(first, stopped);
    assert_eq!(unknown, []);
}

#[test]
fn a_vacant_slot_stops_no_other_sound() {
    let (mut audio, unknown) = two_steps(
        r#"world.scene = Amper.remove(world.scene, 0)
        world.out.push(Amper.audio(-1, "bell"))"#,
        r#"world.out.push(Amper.stop(0, "bell"))"#,
    );
    assert_eq!(audio.drain_calls().count(), 1);
    assert_eq!(unknown, [(String::new(), Effect::Stop("bell".into()))]);
}
