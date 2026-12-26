//! A screen saved on disk reloads in a running client, through the asset watcher (`dev`).
#![cfg(all(feature = "dev", not(target_arch = "wasm32")))]

use amper_client::{
    DataPath,
    app::{Game, PresentCx, SimCx, UiCx},
    headless::{Headless, HeadlessConfig},
    ui::ScreenId,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn capture_config() -> HeadlessConfig {
    HeadlessConfig {
        size: [480, 270],
        gpu: if std::env::var_os("AMPER_RELOAD_GPU").is_some() {
            amper_client::headless::Gpu::Any
        } else {
            amper_client::headless::Gpu::None
        },
        ..Default::default()
    }
}

const SCREEN: &str = r#"{"screen":"hud","layer":"hud","root":{"box":{"children":[
    {"button":{"id":"go","style":{"anchor":"top_left","left":100,"top":100,"size":[200,60]}}}
]}}}"#;

/// Records what the UI pass sees: whether the `added` node exists and the reload errors.
struct Hud {
    screen: ScreenId,
    added: bool,
    errors: usize,
}

impl Game for Hud {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, _: &mut PresentCx<'_>) {}
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        self.added = cx.ui.node(self.screen, "added").is_some();
        self.errors = cx.ui.reload_errors().len();
    }
}

struct Clean(PathBuf);

impl Drop for Clean {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Steps the client until the game sees what `done` asks for.
#[allow(
    clippy::disallowed_methods,
    reason = "a hang guard and a poll backoff, never an assertion"
)]
fn until<G: Game>(client: &mut Headless<G>, what: &str, done: impl Fn(&G) -> bool) {
    // wall-clock: hang guard
    let deadline = Instant::now() + Duration::from_secs(60);
    for _ in 0..12_000 {
        client.step(1);
        if done(client.game()) {
            return;
        }
        // wall-clock: hang guard
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        // wall-clock: poll backoff, the file watcher delivers on its own thread
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn a_screen_saved_while_the_client_runs_reloads_and_a_broken_save_waits_for_a_good_one() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("ui-live-reload-{}", std::process::id()));
    let _clean = Clean(dir.clone());
    fs::create_dir_all(dir.join("screens")).unwrap();
    let file = dir.join("screens/hud.json");
    fs::write(&file, SCREEN).unwrap();

    let mut client = Headless::new(capture_config(), |cx| {
        cx.watch_ui(&dir)?;
        let screen = cx.ui.load_screen(&DataPath::new(&file))?;
        cx.ui.push(screen);
        Ok(Hud {
            screen,
            added: false,
            errors: 0,
        })
    })
    .unwrap();
    client.step(2);
    assert!(!client.game().added);
    let green = |pixels: &[u8]| {
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[1] > 200 && p[0] < 50)
            .count()
    };
    let before = client
        .adapter_info()
        .map(|_| green(&client.screenshot().rgba));

    // `fs::write` truncates and then writes: the watcher sees both, the UI reads once.
    let saved = SCREEN.replace(
        r#"{"button""#,
        r#"{"box":{"id":"added","style":{"size":[180,100],"background":[0,1,0,1]}}},{"button""#,
    );
    #[allow(clippy::disallowed_methods, reason = "diagnostic for live reload")]
    // wall-clock: real time from save to client frame.
    let saved_at = Instant::now();
    fs::write(&file, &saved).unwrap();
    until(&mut client, "the saved screen", |hud| hud.added);
    if let Some(before) = before {
        assert!(green(&client.screenshot().rgba) > before + 10);
    }
    eprintln!("UI save to frame {:?}", saved_at.elapsed());
    assert_eq!(client.game().errors, 0);

    fs::write(&file, &saved[..saved.len() / 2]).unwrap();
    until(&mut client, "the reload error", |hud| hud.errors == 1);
    assert!(client.game().added, "the last good tree stays");

    fs::write(&file, SCREEN).unwrap();
    until(&mut client, "the fixed screen", |hud| hud.errors == 0);
    assert!(!client.game().added);
}

#[cfg(debug_assertions)]
#[test]
fn a_screen_saved_while_time_is_paused_reloads() {
    use amper_client::{time_controls::TimeControls, ui::KeyStroke};
    use winit::keyboard::KeyCode;
    let dir = std::env::temp_dir().join(format!("ui-paused-{}", std::process::id()));
    let _clean = Clean(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hud.json");
    fs::write(&file, SCREEN).unwrap();
    let mut client = Headless::new(HeadlessConfig::default(), |cx| {
        cx.time_controls(TimeControls::default());
        cx.watch_ui(&dir)?;
        let screen = cx.ui.load_screen(&DataPath::new(&file))?;
        cx.ui.push(screen);
        Ok(Hud {
            screen,
            added: false,
            errors: 0,
        })
    })
    .unwrap();
    client.step(2);
    client.key(&KeyStroke::text(KeyCode::Space, "", true));
    client.key(&KeyStroke::text(KeyCode::Space, "", false));
    client.step(2);
    fs::write(
        &file,
        SCREEN.replace(r#"{"button""#, r#"{"box":{"id":"added"}},{"button""#),
    )
    .unwrap();
    until(&mut client, "the screen saved in the pause", |hud| {
        hud.added
    });
}

/// Editors save all open files at once. The cue names an effect from a file read after it.
#[cfg(debug_assertions)]
#[test]
fn a_cue_saved_together_with_its_new_effect_loads() {
    struct Cue {
        fired: bool,
    }
    impl Game for Cue {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            let at = amper_client::cues::CueAt {
                point: Some(amper_client::glam::Vec3::ZERO),
                ..Default::default()
            };
            self.fired = cx.cues.fire("hit", at);
        }
        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }
    let dir = std::env::temp_dir().join(format!("cue-batch-{}", std::process::id()));
    let _clean = Clean(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    let (cues, recipes) = (dir.join("cues.json"), dir.join("effects.json"));
    fs::write(&cues, "{}").unwrap();
    fs::write(&recipes, "[]").unwrap();
    let mut client = Headless::new(HeadlessConfig::default(), |cx| {
        cx.watch_assets(&dir)?;
        cx.vfx.load_recipes(&DataPath::new(&recipes))?;
        cx.watch_cues(&cues)?;
        Ok(Cue { fired: false })
    })
    .unwrap();
    client.step(2);
    assert!(!client.game().fired);
    fs::write(
        &cues,
        r#"{"hit":{"variants":[{"effect":"spark","soft_effect":"spark"}]}}"#,
    )
    .unwrap();
    fs::write(&recipes, r#"{"recipe":"spark","anchor":"event","clock":"world","life":1,"priority":"minor","layers":[{"quad":{"shape":"glow"}}]}"#).unwrap();
    // wall-clock: both changes arrive before the next frame, which gets them in one batch
    std::thread::sleep(Duration::from_millis(400));
    until(&mut client, "the new cue", |game| game.fired);
}

#[cfg(debug_assertions)]
#[test]
fn running_client_delivers_debounced_tuning_and_reloads_recipes_and_graphs() {
    use amper_client::{
        Error,
        anim::{GraphId, GraphVars},
    };
    struct Live {
        value: u32,
        attempts: usize,
        graph: GraphId,
        ready: bool,
    }
    impl Game for Live {
        fn reload_data(&mut self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
            assert!(path.ends_with("speed.txt"));
            self.attempts += 1;
            self.value = std::str::from_utf8(bytes)?.parse()?;
            Ok(())
        }
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            self.ready =
                cx.anim.layer(self.graph, "extra").is_some() && cx.vfx.recipe("spark").is_some();
        }
        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }
    let dir = std::env::temp_dir().join(format!("live-data-{}", std::process::id()));
    let _clean = Clean(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    let speed = dir.join("speed.txt");
    let graph = dir.join("actor.json");
    let recipes = dir.join("effects.json");
    let layer =
        r#"{"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}}"#;
    let graph_file = |layers: &str| format!(r#"{{"graph":"actor","layers":[{layers}]}}"#);
    fs::write(&speed, "1").unwrap();
    fs::write(&graph, graph_file(layer)).unwrap();
    fs::write(&recipes, "[]").unwrap();
    let mut client = Headless::new(HeadlessConfig::default(), |cx| {
        cx.watch_assets(&dir)?;
        cx.assets.watch_data(&speed)?;
        cx.vfx.load_recipes(&DataPath::new(&recipes))?;
        let graph = cx
            .anim
            .load_graph(&DataPath::new(&graph), &GraphVars::new())?;
        Ok(Live {
            value: 1,
            attempts: 0,
            graph,
            ready: false,
        })
    })
    .unwrap();
    fs::write(&speed, "bad").unwrap();
    until(&mut client, "failed data parse", |g| g.attempts > 0);
    assert_eq!(client.game().value, 1);
    fs::write(&speed, "").unwrap();
    fs::write(&speed, "7").unwrap();
    fs::write(&recipes,r#"{"recipe":"spark","anchor":"event","clock":"world","life":1,"priority":"minor","layers":[{"quad":{"shape":"glow"}}]}"#).unwrap();
    fs::write(
        &graph,
        graph_file(&format!("{layer},{}", layer.replace("base", "extra"))),
    )
    .unwrap();
    until(&mut client, "all three changes", |g| {
        g.value == 7 && g.ready
    });
    assert_eq!(client.game().attempts, 2);
}

#[cfg(debug_assertions)]
#[test]
fn packed_clip_must_bind_before_the_model_revision_changes() {
    use amper_client::{
        anim::RigConfig,
        assets::{ModelId, RustBlockEncoder, read_model, write_zpak},
        core::RigId,
    };

    struct Actor {
        id: ModelId,
        rig: RigId,
        revision: Option<u64>,
        binding: Option<u64>,
        moved: bool,
        failed: bool,
    }
    impl Game for Actor {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            self.failed = cx.assets.error(self.id).is_some();
            self.revision = cx.assets.revision(self.id);
            self.moved = cx
                .anim
                .pose(self.rig)
                .is_some_and(|p| p.translations.iter().any(|t| (t.x - 7.).abs() < 0.01));
            self.binding = cx.anim.rig_skeleton(self.rig).map(|(_, version)| version);
        }
        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }

    let dir = std::env::temp_dir().join(format!("amper-pack-{}", std::process::id()));
    let _clean = Clean(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("actor.zpak");
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/art/bobbin/export/bobbin.glb");
    let mut model = read_model(&DataPath::new(fixture), None).unwrap();
    let save = |model: &amper_client::assets::Model| {
        let pack = write_zpak(model, 256, &RustBlockEncoder).unwrap();
        fs::write(&file, pack).unwrap();
    };
    save(&model);
    let mut client = Headless::new(HeadlessConfig::default(), |cx| {
        cx.watch_assets(&dir)?;
        let id = cx.assets.reserve_path(DataPath::new(&file), None, false)?;
        cx.assets.load(id)?;
        let graph = cx.anim.single_clip_graph("idle");
        let rig = cx.anim.add_rig(id, graph, &RigConfig::default());
        Ok(Actor {
            id,
            rig,
            revision: None,
            binding: None,
            moved: false,
            failed: false,
        })
    })
    .unwrap();
    until(&mut client, "first binding", |g| g.binding.is_some());
    let revision = client.game().revision;
    let clips = std::mem::take(&mut model.clips);
    let markers = std::mem::take(&mut model.sidecar.clips);
    save(&model);
    until(&mut client, "required clip missing", |g| g.failed);
    assert_eq!(client.game().revision, revision);
    assert_eq!(client.game().binding, Some(0));
    model.clips = clips;
    assert!(!client.game().moved);
    let idle = model.clips.iter_mut().find(|c| c.name == "idle").unwrap();
    for track in &mut idle.tracks {
        track.translation = Some(amper_client::assets::Track::Constant(
            amper_client::glam::Vec3::X * 7.,
        ));
    }
    model.sidecar.clips = markers;
    model.sidecar.clips.get_mut("idle").unwrap().events[0].name = "changed".into();
    #[allow(clippy::disallowed_methods, reason = "diagnostic for live reload")]
    // wall-clock: real time from save to client frame.
    let saved_at = Instant::now();
    save(&model);
    until(&mut client, "clip rebind", |g| {
        g.binding == Some(1) && g.moved
    });
    assert_ne!(client.game().revision, revision);
    eprintln!("clip save to frame {:?}", saved_at.elapsed());
    assert!(!client.game().failed);
}

#[cfg(debug_assertions)]
#[test]
fn audio_save_to_voice_mix() {
    use amper_client::{Error, audio::Emit};
    #[derive(Default)]
    struct Player {
        pending: Option<Vec<u8>>,
        playing: bool,
    }
    impl Game for Player {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn reload_data(&mut self, _: &Path, bytes: &[u8]) -> Result<(), Error> {
            self.pending = Some(bytes.to_owned());
            Ok(())
        }
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            if let Some(bytes) = self.pending.take() {
                let tone = &include_bytes!("../../amper_audio/tests/fixtures/tone.ogg")[..];
                cx.audio
                    .load_bank_with(&DataPath::from_bytes("bank.json", bytes, 1), |_| {
                        Ok(tone.into())
                    })
                    .unwrap();
                let id = cx.audio.sound("ping").unwrap();
                let voice = cx.audio.play(id, Emit::Ui, &Default::default()).unwrap();
                self.playing = cx.audio.voice_mix(voice).is_some_and(|mix| mix.gain > 0.);
            }
        }
        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("audio-{}", std::process::id()));
    let _clean = Clean(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    let capture = std::env::var_os("AMPER_AUDIO_CAPTURE");
    let file = dir.join("bank.json");
    fs::write(&file, "{}").unwrap();
    let mut client = Headless::new(HeadlessConfig::default(), |cx| {
        cx.watch_assets(&dir)?;
        cx.assets.watch_data(&file)?;
        if capture.is_some() {
            cx.audio.enable_output()?;
        }
        cx.audio.load_bank(&DataPath::new(&file))?;
        Ok(Player::default())
    })
    .unwrap();
    client.step(1);
    assert!(!client.game().playing);
    #[allow(clippy::disallowed_methods, reason = "diagnostic for live reload")]
    // wall-clock: real time from save to mixer.
    let start = Instant::now();
    fs::write(
        &file,
        br#"{"ping":{"files":["tone.ogg"],"bus":"sfx","limit":8}}"#,
    )
    .unwrap();
    until(&mut client, "voice mix", |player| player.playing);
    eprintln!("audio save to voice mix {:?}", start.elapsed());
    // An optional ALSA file sink records raw signed or float PCM. Skip
    // silence produced while the watcher settled.
    if let Some(path) = capture {
        use std::io::{Read, Seek, SeekFrom};
        let mut sink = fs::File::open(path).unwrap();
        let mut samples = [0u8; 16384];
        let mut nonzero = 0;
        let end = sink.metadata().unwrap().len();
        sink.seek(SeekFrom::Start(end.saturating_sub(4 * 1024 * 1024)))
            .unwrap();
        for _ in 0..4096 {
            let n = sink.read(&mut samples).unwrap();
            nonzero += samples[..n].iter().filter(|b| **b != 0).count();
            if nonzero > 100 {
                eprintln!("audio save to nonzero PCM {:?}", start.elapsed());
                return;
            }
            if start.elapsed() > Duration::from_secs(5) {
                break;
            }
            if n == 0 {
                client.step(1);
                std::thread::yield_now();
            }
        }
        panic!("timed out waiting for audio output");
    }
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "requires a native GPU adapter"]
#[allow(
    clippy::disallowed_methods,
    reason = "real shader compilation and file watcher timings"
)]
fn shader_save_to_pixels() -> Result<(), amper_client::Error> {
    reload_shader(false)?;
    reload_shader(true)
}

#[cfg(debug_assertions)]
#[allow(
    clippy::disallowed_methods,
    reason = "real shader compilation and file watcher timings"
)]
fn reload_shader(transparent: bool) -> Result<(), amper_client::Error> {
    use amper_client::{
        glam::{Affine3A, Mat4, Vec3},
        headless::Gpu,
        render::{ModelId, Preset, primitives},
    };
    struct Panel;
    impl Game for Panel {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
            cx.scene.mesh(
                ModelId(42),
                Affine3A::from_translation(Vec3::new(0., -0.5, 0.5)),
                &Default::default(),
            );
        }
        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("shader-{}", std::process::id()));
    let _clean = Clean(dir.clone());
    fs::create_dir_all(&dir)?;
    let file = dir.join("paint.wgsl");
    let mut module = primitives::unlit_material([1.; 3]);
    if transparent {
        use amper_client::render::{MaterialPhase, wgpu};
        module.passes.truncate(1);
        let pass = &mut module.passes[0];
        pass.phase = MaterialPhase::Transparent;
        pass.depth_write = false;
        pass.blend = Some(wgpu::BlendState::ALPHA_BLENDING);
    }
    let source = |rgb: &str| {
        module
            .source
            .replace("primitive_look(v, v.payload_a.rgb)", rgb)
    };
    fs::write(&file, source("vec3(1.,0.,0.)"))?;
    let green = source("vec3(0.,1.,0.)");
    let mut client = Headless::new(
        HeadlessConfig {
            size: [96, 96],
            gpu: Gpu::Any,
            ..Default::default()
        },
        |cx| {
            cx.watch_assets(&dir)?;
            cx.render.preset = Preset::Mobile;
            cx.render.register_model(ModelId(42), primitives::cuboid());
            cx.render.set_material_module(ModelId(42), module);
            cx.render.watch_material_shader(ModelId(42), &file)?;
            Ok(Panel)
        },
    )?;
    client.step(3);
    let center = (48 * 96 + 48) * 4;
    let old = client.try_screenshot()?.rgba;
    assert!(old[center] > old[center + 1]);
    let count = client
        .pipeline_stats()
        .unwrap()
        .after_first_present
        .shader_modules;
    fs::write(&file, "invalid WGSL")?;
    // wall-clock: hang guard while a deliberately broken edit reaches the compiler.
    let guard = Instant::now();
    for _ in 0..600 {
        client.try_step()?;
        if client
            .pipeline_stats()
            .unwrap()
            .after_first_present
            .shader_modules
            > count
            || guard.elapsed() > Duration::from_secs(10)
        {
            break;
        }
        // wall-clock: poll backoff while the shader change settles.
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(
        client
            .pipeline_stats()
            .unwrap()
            .after_first_present
            .shader_modules
            > count,
        "invalid shader did not reach compiler"
    );
    client.step(2);
    let retained = client.try_screenshot()?.rgba;
    assert!(retained[center] > retained[center + 1]);
    // wall-clock: real time through first frame with the replacement shader.
    let saved = Instant::now();
    fs::write(&file, green)?;
    for _ in 0..600 {
        // wall-clock: real time for the first draw with a new shader.
        let frame = Instant::now();
        client.try_step()?;
        client.wait_gpu()?;
        let elapsed = frame.elapsed();
        let pixels = client.try_screenshot()?.rgba;
        if pixels[center + 1] > pixels[center] {
            eprintln!(
                "transparent={transparent} shader save to pixels {:?}, first green frame {elapsed:?}",
                saved.elapsed()
            );
            return Ok(());
        }
        assert!(
            pixels[center] > pixels[center + 1],
            "previous shader disappeared"
        );
        if saved.elapsed() > Duration::from_secs(10) {
            break;
        }
        // wall-clock: poll backoff for watcher delivery.
        std::thread::sleep(Duration::from_millis(3));
    }
    Err("shader reload timed out".into())
}

#[cfg(debug_assertions)]
#[test]
fn vfx_save_to_active_effect() {
    struct Effects(bool);
    impl Game for Effects {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            cx.camera.set_matrices(
                amper_client::glam::Mat4::IDENTITY,
                amper_client::glam::Mat4::IDENTITY,
            );
            if let Some(recipe) = cx.vfx.recipe("spark") {
                cx.vfx.spawn(
                    recipe,
                    amper_client::vfx::Anchor::Point(amper_client::glam::Vec3::Z * 0.5),
                    &Default::default(),
                );
                self.0 = cx.vfx.active_count() > 0;
            }
        }
        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("vfx-{}", std::process::id()));
    let _clean = Clean(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("effects.json");
    fs::write(&file, "[]").unwrap();
    let mut client = Headless::new(capture_config(), |cx| {
        cx.watch_assets(&dir)?;
        cx.vfx.load_recipes(&DataPath::new(&file))?;
        Ok(Effects(false))
    })
    .unwrap();
    client.step(1);
    assert!(!client.game().0);
    let old = client.adapter_info().map(|_| client.screenshot().rgba);
    #[allow(clippy::disallowed_methods, reason = "diagnostic for live reload")]
    // wall-clock: real time from save to live effect.
    let start = Instant::now();
    fs::write(&file,r#"{"recipe":"spark","anchor":"event","clock":"world","life":1,"priority":"minor","layers":[{"quad":{"shape":"glow"}}]}"#).unwrap();
    until(&mut client, "active effect", |g| g.0);
    if let Some(old) = old {
        client.step(1);
        let pixels = client.screenshot().rgba;
        assert!(
            pixels
                .iter()
                .zip(old)
                .filter(|(a, b)| a.abs_diff(*b) > 10)
                .count()
                > 50
        );
    }
    eprintln!("VFX save to active effect {:?}", start.elapsed());
}
