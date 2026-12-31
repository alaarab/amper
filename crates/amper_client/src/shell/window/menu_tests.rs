//! Linux surface tests. Run with a Wayland display and Vulkan (e.g. headless Weston).
use super::*;
use crate::{
    app::{PresentCx, SimCx, UiCx},
    render::wgpu::CurrentSurfaceTexture,
    shell::startup::StartupStage,
};
use std::{
    cell::Cell,
    time::{Duration, Instant as NativeInstant},
};
use winit::platform::wayland::EventLoopBuilderExtWayland;

#[derive(Clone, Copy, PartialEq)]
enum Case {
    LiveLights,
    VideoRollback,
    VideoFifoKeep,
    Deadline,
    VfxDeadline,
    VfxClose,
    WarmPreset,
    FifoPreset,
    EncodeDeadline,
    EncodeLoss,
    FifoResize,
    FifoMiss,
    FifoHide,
    CloseA,
    CloseB,
    WorkerError,
    Resize,
    PendingRecovery,
    ResidentReload,
    ResidentReloadSuccess,
    HiddenFxc,
    Minimize,
    SuspendSave,
    FailStart,
    SuspendStart,
    SuspendFocus,
    Fallback,
    OtherCopy,
}

thread_local! {
    pub(in crate::shell) static ACQUIRE: Cell<Option<CurrentSurfaceTexture>> = const { Cell::new(None) };
    pub(super) static NOW: Cell<Option<NativeInstant>> = const { Cell::new(None) };
    static CASE: Cell<Option<Case>> = const { Cell::new(None) };
    pub(super) static CACHE_EXPORTS: Cell<usize> = const { Cell::new(0) };
    static CLOSE: Cell<usize> = const { Cell::new(0) };
    static FAILED: RefCell<Option<String>> = const { RefCell::new(None) };
    static EXERCISED: Cell<bool> = const { Cell::new(false) };
    static STARTED: Cell<bool> = const { Cell::new(false) };
    static REQUESTED: Cell<Option<crate::settings::QualityPreset>> = const { Cell::new(None) };
    static HELD_SUBMISSION: RefCell<Option<Arc<std::sync::OnceLock<()>>>> = const { RefCell::new(None) };
    static HEALTH: RefCell<Option<crate::shell::gpu::DeviceHealth>> = const { RefCell::new(None) };
    static HANDOFF_FRAMES: Cell<usize> = const { Cell::new(0) };
    static REQUESTS: Cell<usize> = const { Cell::new(0) };
    static WARMING: Cell<bool> = const { Cell::new(false) };
    static SAVE: Cell<bool> = const { Cell::new(false) };
    static SUSPENDS: Cell<u64> = const { Cell::new(0) };
    static RESUMES: Cell<u64> = const { Cell::new(0) };
    static TOLD: Cell<Option<bool>> = const { Cell::new(None) };
}

pub(super) fn hidden_until_present() -> bool {
    CASE.get() == Some(Case::HiddenFxc) && !STARTED.get()
}

/// Whether the case acts before the game is live.
pub(super) fn starting() -> bool {
    matches!(CASE.get(), Some(Case::SuspendStart | Case::FailStart))
}

// Acquire after the callback so it can inject Outdated on exactly the first
// Warm frame, even when the compositor normally uses deferred acquisition.
pub(super) fn acquire_in_frame() -> bool {
    matches!(CASE.get(), Some(Case::WarmPreset))
}

struct Probe(crate::render::ModelId);
impl Game for Probe {
    fn migrate_settings(_: &serde_json::Value, _: &mut Settings) {
        if CASE.get() == Some(Case::OtherCopy) {
            // Another copy saves while this one reads its settings.
            let mut other = Settings::default();
            other
                .display
                .set_preset(crate::settings::QualityPreset::Medium);
            other.save("amper_menu_surface_test").unwrap();
        }
    }
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        if CASE.get() == Some(Case::LiveLights) {
            for x in [-0.25, 0.25] {
                cx.scene.light(crate::render::PointLight {
                    position: glam::Vec3::new(x, 0., 0.),
                    color: [1.; 3],
                    intensity: 1.,
                    radius: 1.,
                });
            }
        }
        if !cx.render.pipelines_warm() {
            cx.shell.prewarm_models.push(self.0);
        } else if CASE.get() == Some(Case::ResidentReloadSuccess) {
            assert_eq!(cx.assets.revision(self.0), Some(2));
            cx.scene.mesh(
                self.0,
                glam::Affine3A::IDENTITY,
                &crate::render::Look::default(),
            );
        } else {
            assert!(cx.assets.model(self.0).is_none());
        }
    }
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        if matches!(CASE.get(), Some(Case::VideoRollback | Case::VideoFifoKeep)) {
            assert!(cx.video_bloom);
            if !cx.video_caps.starting && REQUESTS.get() == 1 && !STARTED.replace(true) {
                use crate::settings::QualityPreset::{High, Low};
                let mut draft = cx.settings.display.clone();
                draft.set_preset(if draft.preset == Low { High } else { Low });
                draft.render_scale = Some(1.25);
                draft.quality.scale_range = [0.5, 1.5];
                REQUESTED.set(Some(draft.preset));
                *cx.video_pending = Some(draft.clone());
                *cx.video_live = Some(draft);
            }
        }
        if CASE.get() == Some(Case::WarmPreset)
            && cx.render.pipelines_warm()
            && !STARTED.replace(true)
        {
            use crate::settings::QualityPreset::{High, Low};
            let display = &mut cx.settings.display;
            display.set_preset(if display.preset == Low { High } else { Low });
            REQUESTED.set(Some(display.preset));
            ACQUIRE.set(Some(CurrentSurfaceTexture::Outdated));
        }
    }
    fn shell_event(&mut self, event: &ShellEvent, cx: &mut crate::app::ShellCx<'_>) {
        if matches!(event, ShellEvent::CloseRequested) && CASE.get() == Some(Case::SuspendStart) {
            REQUESTS.set(REQUESTS.get() + 1);
            cx.shell.save_settings = true;
            cx.settings.game.insert("closing".into(), true.into());
        }
        if let ShellEvent::Focused(focused) = event {
            TOLD.set(Some(*focused));
        }
        if matches!(
            CASE.get(),
            Some(Case::FifoPreset | Case::EncodeDeadline | Case::EncodeLoss)
        ) && REQUESTS.get() == 1
            && matches!(event, ShellEvent::Focused(false))
        {
            cx.settings.display.frame_cap = Some(73);
            cx.shell.confirm_display = true;
            REQUESTS.set(2);
        }
    }
    fn suspended(&mut self, cx: &mut crate::app::ShellCx<'_>) {
        if matches!(CASE.get(), Some(Case::SuspendSave | Case::SuspendStart)) {
            SUSPENDS.set(SUSPENDS.get() + 1);
            cx.settings
                .game
                .insert("suspends".into(), SUSPENDS.get().into());
            cx.shell.save_settings = SAVE.get();
        }
    }
    fn resumed(&mut self, _: &mut crate::app::ShellCx<'_>) {
        RESUMES.set(RESUMES.get() + 1);
    }
    fn allow_close(&mut self) -> bool {
        CLOSE.set(CLOSE.get() + 1);
        CLOSE.get() == 2
    }
    fn shell_failed(&mut self, error: &Error) {
        if CASE.get() == Some(Case::FailStart) {
            REQUESTS.set(REQUESTS.get() + 1);
        }
        FAILED.set(Some(error.to_string()));
    }
}

pub(super) fn after_encode() {
    if matches!(CASE.get(), Some(Case::EncodeDeadline | Case::EncodeLoss)) {
        assert_eq!(REQUESTS.get(), 2);
        assert!(!EXERCISED.replace(true));
        // The deadline below fails the same frame.
        if let Some(health) = HEALTH.take() {
            health.lose_context();
        }
        advance(1);
    }
}

fn advance(seconds: u64) {
    NOW.set(Some(NOW.get().unwrap() + Duration::from_secs(seconds)));
}

pub(super) fn drive<G: Game, F: FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static>(
    app: &mut App<G, F>,
    events: &ActiveEventLoop,
) {
    let Some(case) = CASE.get() else { return };
    let window = app.window.clone().unwrap();
    let event = |app: &mut App<G, F>, e| app.window_event(events, window.id(), e);
    if case == Case::FailStart {
        if app.started.is_some() {
            app.fail(events, "startup failure".into());
            app.fail(events, "duplicate failure".into());
            assert_eq!(REQUESTS.get(), 1);
            EXERCISED.set(true);
        }
        return;
    }
    if case == Case::SuspendStart {
        let silent = |app: &mut App<G, F>| {
            let started = app.started.as_mut().expect("the renderer still builds");
            started.runtime.audio_mut().is_suspended()
        };
        if app.started.is_none() {
            assert!(app.live.is_none(), "the game was live before the suspend");
            return;
        }
        assert!(!silent(app));
        event(app, WindowEvent::CloseRequested);
        assert_eq!(
            (REQUESTS.get(), CLOSE.get(), events.exiting()),
            (1, 1, false)
        );
        let saved = Settings::load("amper_menu_surface_test").unwrap();
        assert_eq!(saved.game["closing"], true);
        SAVE.set(true);
        app.suspended(events);
        app.suspended(events);
        assert!(silent(app), "music from init plays on in the background");
        // Android has no window here, and can say so before the next one comes.
        let held = app.window.take();
        event(app, WindowEvent::Focused(false));
        assert!(!app.focused);
        event(app, WindowEvent::Focused(true));
        assert!(app.focused);
        app.window = held;
        assert_eq!((SUSPENDS.get(), RESUMES.get()), (1, 0));
        let saved = crate::settings::Settings::load("amper_menu_surface_test").unwrap();
        assert_eq!(saved.game["suspends"], 1);
        app.resumed(events);
        app.resumed(events);
        assert!(!silent(app));
        assert_eq!((SUSPENDS.get(), RESUMES.get()), (1, 1));

        // Lose focus while the renderer is still warming, without an intro.
        let started = app.started.as_mut().unwrap();
        assert!(!started.surface.playing());
        started.runtime.settings_mut().audio.mute_unfocused = true;
        started.runtime.apply_audio_focus(true);
        app.suspended(events);
        let held = app.window.take();
        event(app, WindowEvent::Focused(false));
        app.window = held;
        assert!(!app.focused);
        app.resumed(events);
        assert!(!silent(app));
        assert!(!app.started.as_ref().unwrap().runtime.audio_focused);
        EXERCISED.set(true);
        events.exit();
        return;
    }
    if case == Case::SuspendFocus {
        let touches = |app: &mut App<G, F>, id| {
            let input = &mut app.live.as_mut().unwrap().runtime.input;
            input.queue_touch(id, crate::input::TouchPhase::Started, glam::Vec2::splat(9.));
            input.touches().count()
        };
        let heard = |app: &App<G, F>| app.live.as_ref().unwrap().runtime.audio_focused;
        event(app, WindowEvent::Focused(false));
        // As the next frame does.
        let live = app.live.as_mut().unwrap();
        live.runtime.apply_audio_focus(false);
        app.suspended(events);
        let held = app.window.take();
        event(app, WindowEvent::Focused(true));
        app.window = held;
        app.resumed(events);
        assert!(heard(app), "the sound waits for a frame");
        assert!(app.focused, "input and sound stay off");
        assert_eq!(TOLD.get(), Some(true));
        assert_eq!(touches(app, 1), 1);

        app.suspended(events);
        event(app, WindowEvent::Focused(false));
        app.resumed(events);
        assert!(!app.focused);
        assert!(!heard(app), "sound without the focus");
        assert_eq!(TOLD.get(), Some(false));
        assert_eq!(touches(app, 2), 0, "input without the focus");
        EXERCISED.set(true);
        events.exit();
        return;
    }
    let stage = app.live.as_ref().unwrap().startup.stage();
    if case == Case::LiveLights {
        let live = app.live.as_mut().unwrap();
        if !live.first_scene_marked || live.window_size.waiting() || live.notify_applied {
            return;
        }
        let stats = live.runtime.last_render();
        if stats.draws == 0 {
            return;
        }
        if !STARTED.replace(true) {
            assert_eq!(stats.local_lights(), 2);
            // A rebuild would also give the right light count, but recreate the post pipelines.
            let post = live.renderer.pipeline_counts_for_test().post;
            assert!(post > 0);
            let dragged = [500, 300];
            live.window_size.resized(dragged);
            live.runtime.settings_mut().display.quality.point_lights = 1;
            live.apply_requests(
                &window,
                &mut app.traces.borrow_mut(),
                app.config.settings_key,
            );
            assert_eq!(live.confirm.applied().quality.point_lights, 1);
            assert_eq!(live.renderer.pipeline_counts_for_test().post, post);
            assert!(!live.window_size.waiting(), "the edit requested a resize");
            assert_eq!(
                live.window_size.scale_changed(false, menu_now()),
                Some(dragged)
            );
            assert_eq!(live.window_size.refused(dragged, 1., menu_now()), None);
            return;
        }
        assert_eq!(stats.local_lights(), 1);
        EXERCISED.set(true);
        events.exit();
        return;
    }
    if matches!(case, Case::VideoRollback | Case::VideoFifoKeep) {
        let live = app.live.as_mut().unwrap();
        app.limiter = Default::default();
        if !STARTED.get() {
            // Wait for Wayland to assign the output needed for exact rollback.
            if window.current_monitor().is_some() {
                REQUESTS.set(1);
            }
            return;
        }
        assert!(live.surface.waits_for_display());
        let confirmed = live.confirm.confirmed().clone();
        assert_eq!(live.runtime.settings_mut().display, confirmed);
        assert!(live.first_scene_marked);
        assert!(live.runtime.menu_display.is_none());
        if REQUESTS.get() == 1 {
            assert_eq!(Some(live.confirm.applied().preset), REQUESTED.get());
            assert!(live.runtime.video_owned());
            live.runtime.settings_mut().save("direct").unwrap();
            assert_eq!(
                crate::settings::Settings::load("direct").unwrap().display,
                confirmed
            );
            live.runtime.video_requests.confirm_display = case == Case::VideoFifoKeep;
            live.runtime.video_requests.revert_display = case == Case::VideoRollback;
            REQUESTS.set(2);
            return;
        }
        if live.runtime.video_owned() {
            return;
        }
        assert_eq!(live.confirm.applied(), &confirmed);
        assert_eq!(
            Some(confirmed.preset) == REQUESTED.get(),
            case == Case::VideoFifoKeep
        );
        if case == Case::VideoFifoKeep {
            assert_eq!(
                crate::settings::Settings::load("amper_menu_surface_test")
                    .unwrap()
                    .display,
                confirmed
            );
        }
        assert!(live.rollback.is_none());
        assert!(live.confirm.remaining(menu_now()).is_none());
        EXERCISED.set(true);
        events.exit();
        return;
    }
    if matches!(
        case,
        Case::FifoPreset | Case::EncodeDeadline | Case::EncodeLoss
    ) {
        let live = app.live.as_mut().unwrap();
        assert!(live.surface.waits_for_display());
        if stage == StartupStage::A {
            return;
        }
        if REQUESTS.get() == 0 {
            assert_eq!(
                Some(live.runtime.settings_mut().display.preset),
                REQUESTED.get()
            );
            assert_ne!(Some(live.confirm.applied().preset), REQUESTED.get());
            REQUESTS.set(1);
            event(app, WindowEvent::Focused(false));
            assert_eq!(REQUESTS.get(), 2);
            if case != Case::FifoPreset {
                let live = app.live.as_mut().unwrap();
                if case == Case::EncodeLoss {
                    HEALTH.set(Some(live.surface.gpu.health.clone()));
                }
                assert_eq!(
                    Some(live.runtime.menu_display.as_ref().unwrap().kept.preset),
                    REQUESTED.get()
                );
                // Keep progress fresh so only the absolute ceiling can fire.
                for _ in 0..2 {
                    advance(119);
                    live.menu.as_mut().unwrap().progress(stage).unwrap();
                }
                advance(1);
            }
            return;
        }
        if !live.first_scene_marked {
            assert_ne!(Some(live.confirm.applied().preset), REQUESTED.get());
            assert!(live.confirm.remaining(menu_now()).is_none());
            return;
        }
        assert!(live.runtime.menu_display.is_none());
        assert!(!live.startup.has_display());
        assert_eq!(Some(live.confirm.applied().preset), REQUESTED.get());
        assert_eq!(live.confirm.applied().frame_cap, Some(73));
        assert!(live.confirm.remaining(menu_now()).is_none());
        let saved = crate::settings::Settings::load("amper_menu_surface_test")
            .unwrap()
            .display;
        if live.confirm.applied() != live.confirm.confirmed() {
            // Kept with the first frame. It counts and is saved once a picture was drawn.
            assert_ne!(Some(live.confirm.confirmed().preset), REQUESTED.get());
            assert_ne!(saved.frame_cap, Some(73));
            REQUESTS.set(REQUESTS.get() + 1);
            assert!(REQUESTS.get() < 20, "the kept preset was never saved");
            return;
        }
        assert_eq!(saved, *live.confirm.confirmed());
        assert!(
            REQUESTS.get() > 2,
            "saved before a picture was drawn with it"
        );
        EXERCISED.set(true);
        events.exit();
        return;
    }
    if matches!(case, Case::Fallback | Case::OtherCopy) {
        fall_back(app, events);
        return;
    }
    if case == Case::SuspendSave {
        suspend_and_save(app, events, stage);
        return;
    }
    if matches!(case, Case::FifoResize | Case::FifoMiss) {
        let live = app.live.as_mut().unwrap();
        assert!(live.surface.waits_for_display());
        assert!(!live.first_scene_marked);
        app.limiter = Default::default();
        if stage == StartupStage::A {
            return;
        }
        if !WARMING.replace(true) {
            live.surface.gpu.compiler = crate::shell::gpu::Compiler::Fxc;
            advance(120);
        }
        if stage != StartupStage::Warm {
            if live.acquired.is_some() {
                event(app, WindowEvent::Resized(window.inner_size()));
            }
            return;
        }
        if case == Case::FifoResize {
            if live.acquired.is_none() {
                return;
            }
            event(app, WindowEvent::Resized(window.inner_size()));
            assert!(app.live.as_ref().unwrap().acquired.is_none());
        } else {
            if HANDOFF_FRAMES.get() == 0 {
                HANDOFF_FRAMES.set(1);
                event(app, WindowEvent::Resized(window.inner_size()));
            } else {
                assert!(live.acquired.is_none());
                assert!(ACQUIRE.take().is_none());
            }
            ACQUIRE.set(Some(if REQUESTS.get().is_multiple_of(2) {
                CurrentSurfaceTexture::Timeout
            } else {
                CurrentSurfaceTexture::Outdated
            }));
        }
        REQUESTS.set(REQUESTS.get() + 1);
        if REQUESTS.get() == 6 {
            EXERCISED.set(true);
        }
        advance(20);
        return;
    }
    if case == Case::FifoHide {
        hide_and_resize(app, events);
        return;
    }
    if case == Case::WarmPreset {
        let Some(preset) = REQUESTED.get() else {
            return;
        };
        let live = app.live.as_ref().unwrap();
        assert_eq!(stage, StartupStage::Warm);
        assert!(ACQUIRE.take().is_none());
        // Only the startup renderer warms in batches. The shell can
        // synchronously rebuild after the first successful scene.
        if !live.first_scene_marked {
            assert_eq!(
                live.renderer
                    .pipeline_collector()
                    .startup_stats()
                    .warmup_wait_ms,
                0.0
            );
        }
        if !EXERCISED.replace(true) {
            assert!(!live.first_scene_marked);
            assert!(live.runtime.menu_display.is_some());
            assert_ne!(live.confirm.applied().preset, preset);
            return;
        }
        if live.first_scene_marked {
            assert!(live.runtime.menu_display.is_none());
            assert_eq!(live.confirm.applied().preset, preset);
            assert!(live.confirm.remaining(menu_now()).is_some());
            events.exit();
        }
        return;
    }
    if case == Case::HiddenFxc {
        let live = app.live.as_mut().unwrap();
        if stage == StartupStage::A {
            return;
        }
        if !STARTED.replace(true) {
            assert_eq!(stage, StartupStage::B);
            assert!(app.compiling.is_some());
            assert!(live.menu.as_ref().unwrap().paused.is_some());
            live.surface.gpu.compiler = crate::shell::gpu::Compiler::Fxc;
            live.menu_visibility(false);
            let start = live.menu.as_ref().unwrap().start;
            // Observe the real completed collector only after drawable time
            // advances. Block submissions so only compilation can earn credit.
            advance(119);
            let job = app.compiling.as_mut().unwrap();
            let completed = job
                .ready
                .recv_timeout(Duration::from_secs(90))
                .expect("initial renderer did not finish within 90 seconds");
            assert!(job.collector.counts().total() > 0);
            let (send, ready) = std::sync::mpsc::sync_channel(1);
            assert!(send.try_send(completed).is_ok());
            job.ready = ready;
            live.warmup.pending = Some(Arc::new(std::sync::OnceLock::new()));
            app.frame(events, &window).unwrap();
            let live = app.live.as_ref().unwrap();
            assert_eq!(live.startup.stage(), StartupStage::Warming);
            let deadline = live.menu.as_ref().unwrap();
            assert!(deadline.finished > 0);
            assert_eq!(deadline.last, start + Duration::from_secs(119));
            advance(2);
            app.frame(events, &window).unwrap();
            advance(119);
        }
        EXERCISED.set(true);
        return;
    }
    if matches!(case, Case::ResidentReload | Case::ResidentReloadSuccess) {
        if stage == StartupStage::Warm {
            assert!(case == Case::ResidentReloadSuccess && WARMING.get());
            let live = app.live.as_ref().unwrap();
            if !live.first_scene_marked {
                return;
            }
            let assets = live.runtime.assets();
            let (id, revision, _) = assets.models().next().unwrap();
            assert_eq!(revision, 2);
            // sync_model_pixels releases buffers only for a matching upload.
            assert!(assets.pixels_released(id));
            assert!(live.runtime.last_render().jobs > 0);
            assert!(live.startup.events().is_empty());
            assert_eq!(
                live.renderer
                    .pipeline_collector()
                    .startup_stats()
                    .warmup_wait_ms,
                0.0
            );
            EXERCISED.set(true);
            events.exit();
            return;
        }
        if matches!(stage, StartupStage::A | StartupStage::B) {
            return;
        }
        assert_eq!(stage, StartupStage::Warming);
        let live = app.live.as_mut().unwrap();
        if live.renderer.pipeline_warmup().is_none() {
            return;
        }
        let (id, revision, _) = live.runtime.assets().models().next().unwrap();
        if !STARTED.replace(true) {
            // Keep the actual queue callback so the success case waits for the GPU.
            let held = live
                .warmup
                .pending
                .replace(Arc::new(std::sync::OnceLock::new()))
                .unwrap();
            HELD_SUBMISSION.set(Some(held));
            live.renderer
                .prewarm_models(&live.surface.gpu, live.runtime.assets(), &[id])
                .unwrap();
            assert!(
                live.renderer
                    .take_uploads()
                    .any(|upload| upload == (id, revision))
            );
            live.runtime.assets_mut().reload(id).unwrap();
            return;
        }
        if revision == 1 {
            return;
        }
        assert_eq!(revision, 2);
        if WARMING.get() {
            return;
        }
        assert!(
            matches!(live.startup.events(), [crate::assets::AssetEvent::Ready { id: ready, revision: 2 }, ..] if *ready == id)
        );
        assert_eq!(
            live.renderer
                .pipeline_collector()
                .startup_stats()
                .warmup_wait_ms,
            0.0
        );
        if case == Case::ResidentReloadSuccess {
            assert!(!live.runtime.assets().pixels_released(id));
            live.warmup.pending = HELD_SUBMISSION.take();
            WARMING.set(true);
            return;
        }
        app.limiter = Default::default();
        app.frame(events, &window).unwrap();
        assert_eq!(
            app.live.as_ref().unwrap().startup.stage(),
            StartupStage::Warming
        );
        event(app, WindowEvent::CloseRequested);
        assert!(!events.exiting());
        advance(121);
        assert_eq!(
            app.frame(events, &window).unwrap_err().to_string(),
            "renderer startup timed out (stage Warming)"
        );
        event(app, WindowEvent::CloseRequested);
        assert!(events.exiting());
        assert_eq!(CLOSE.get(), 2);
        EXERCISED.set(true);
        return;
    }
    if case == Case::PendingRecovery {
        match stage {
            StartupStage::A => return,
            StartupStage::B => {
                // Skip menu submissions that could dispatch the completion callback
                // before we get control back from the first material batch.
                event(app, WindowEvent::Occluded(true));
                return;
            }
            StartupStage::Warming => {}
            _ => panic!("missed material submission"),
        }
        let live = app.live.as_ref().unwrap();
        assert!(!live.warmup.vfx_submitted);
        let done = live.warmup.pending.clone().unwrap();
        assert!(done.get().is_none());
        // Keep the real callback connected. A healthy GPU can finish at any
        // point, including inside configure. This cannot model a device that
        // never drains or prove that the driver returns in that case.
        event(app, WindowEvent::Occluded(false));
        event(app, WindowEvent::CloseRequested);
        assert!(!events.exiting());
        assert_eq!(CLOSE.get(), 1);
        event(app, WindowEvent::Resized([640, 360].into()));
        let live = app.live.as_ref().unwrap();
        assert_eq!(live.surface.size, [640, 360]);
        assert!(live.acquired.is_none());
        ACQUIRE.set(Some(CurrentSurfaceTexture::Outdated));
        app.limiter = Default::default();
        app.frame(events, &window).unwrap();
        assert!(ACQUIRE.take().is_none());
        assert_eq!(
            app.live.as_ref().unwrap().startup.stage(),
            StartupStage::Warming
        );
        advance(121);
        let error = app.frame(events, &window).unwrap_err();
        assert_eq!(
            error.to_string(),
            "renderer startup timed out (stage Warming)"
        );
        event(app, WindowEvent::CloseRequested);
        assert!(events.exiting());
        assert_eq!(CLOSE.get(), 2);
        EXERCISED.set(true);
        return;
    }
    if matches!(case, Case::VfxDeadline | Case::VfxClose) {
        if stage == StartupStage::B && !STARTED.replace(true) {
            advance(60);
        }
        if stage != StartupStage::Warming {
            return;
        }
        let warmup = &mut app.live.as_mut().unwrap().warmup;
        if warmup.pending.is_none() || !warmup.vfx_submitted {
            return;
        }
        // Disconnect the real completion signal. Polling this submission can
        // never make progress, even when the driver has already finished.
        warmup.pending = Some(Arc::new(std::sync::OnceLock::new()));
        EXERCISED.set(true);
        advance(59);
        app.frame(events, &window).unwrap();
        let live = app.live.as_ref().unwrap();
        assert_eq!(live.startup.stage(), StartupStage::Warming);
        assert!(!live.first_scene_marked);
        if case == Case::VfxDeadline {
            advance(2);
            // about_to_wait must report failure on the original deadline.
            return;
        }
        event(app, WindowEvent::CloseRequested);
        assert!(!events.exiting());
        assert_eq!(CLOSE.get(), 1);
        event(app, WindowEvent::CloseRequested);
        assert!(events.exiting());
        assert_eq!(CLOSE.get(), 2);
        return;
    }
    if EXERCISED.get() {
        match stage {
            StartupStage::Warming => WARMING.set(true),
            StartupStage::Warm => {
                assert!(WARMING.get());
                let live = app.live.as_mut().unwrap();
                assert!(live.startup.status().pipelines_warm());
                assert!(live.startup.take_prewarm().is_empty());
                if live.first_scene_marked {
                    events.exit();
                }
            }
            _ => {}
        }
        return;
    }
    if matches!(case, Case::Deadline | Case::CloseA) {
        assert_eq!(stage, StartupStage::A);
        assert!(app.compiling.is_none());
    } else if stage == StartupStage::A {
        return;
    } else {
        assert_eq!(stage, StartupStage::B);
        assert!(app.compiling.is_some());
    }
    EXERCISED.set(true);
    match case {
        Case::LiveLights
        | Case::VideoRollback
        | Case::VideoFifoKeep
        | Case::FifoResize
        | Case::FifoMiss
        | Case::FifoHide
        | Case::FifoPreset
        | Case::EncodeDeadline
        | Case::EncodeLoss
        | Case::WarmPreset
        | Case::ResidentReload
        | Case::ResidentReloadSuccess
        | Case::HiddenFxc
        | Case::PendingRecovery
        | Case::VfxDeadline
        | Case::SuspendSave
        | Case::FailStart
        | Case::SuspendStart
        | Case::SuspendFocus
        | Case::Fallback
        | Case::OtherCopy
        | Case::VfxClose => unreachable!(),
        Case::CloseA | Case::CloseB => {
            event(app, WindowEvent::CloseRequested);
            assert!(!events.exiting());
            assert_eq!(CLOSE.get(), 1);
            assert_eq!(app.live.as_ref().unwrap().startup.stage(), stage);
            event(app, WindowEvent::CloseRequested);
            assert!(events.exiting());
            assert_eq!(CLOSE.get(), 2);
        }
        Case::Deadline => {
            assert!(ACQUIRE.take().is_none());
            advance(60);
            event(app, WindowEvent::Occluded(true));
            advance(200);
            app.frame(events, &window).unwrap();
            event(app, WindowEvent::Occluded(false));
            app.suspended(events);
            advance(200);
            app.resumed(events);
            advance(59);
            ACQUIRE.set(Some(CurrentSurfaceTexture::Outdated));
            app.limiter = Default::default();
            app.frame(events, &window).unwrap();
            assert!(ACQUIRE.take().is_none());
            assert!(app.compiling.is_none());
            advance(2);
            // The next about_to_wait must call fail before another acquire.
        }
        Case::WorkerError => {
            let (send, ready) = std::sync::mpsc::sync_channel(1);
            send.send(Err("injected build failure".into())).unwrap();
            app.compiling.as_mut().unwrap().ready = ready;
        }
        Case::Resize | Case::Minimize => {
            // Hold the real worker result until the event and recovery frame have run.
            let (_send, pending) = std::sync::mpsc::sync_channel(1);
            let ready = std::mem::replace(&mut app.compiling.as_mut().unwrap().ready, pending);
            if case == Case::Minimize {
                event(app, WindowEvent::Resized([0, 0].into()));
                app.window_status.minimized = true;
                advance(180);
                app.frame(events, &window).unwrap();
                assert!(app.live.as_ref().unwrap().acquired.is_none());
                app.window_status.minimized = false;
            }
            event(app, WindowEvent::Resized([640, 360].into()));
            let live = app.live.as_ref().unwrap();
            assert_eq!(live.surface.size, [640, 360]);
            assert!(live.acquired.is_none());
            ACQUIRE.set(Some(CurrentSurfaceTexture::Outdated));
            app.limiter = Default::default();
            app.frame(events, &window).unwrap();
            assert!(ACQUIRE.take().is_none());
            assert_eq!(app.live.as_ref().unwrap().startup.stage(), StartupStage::B);
            event(app, WindowEvent::Resized(window.inner_size()));
            app.compiling.as_mut().unwrap().ready = ready;
        }
    }
}

/// Suspends through the application handler, first with the startup menu open, then with a display
/// change on trial. The file is read as soon as the handler returns.
fn suspend_and_save<G: Game, F: FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static>(
    app: &mut App<G, F>,
    events: &ActiveEventLoop,
    stage: StartupStage,
) {
    let saved = || {
        let saved = crate::settings::Settings::load("amper_menu_surface_test").unwrap();
        let suspends = saved
            .game
            .get("suspends")
            .and_then(serde_json::Value::as_u64);
        (suspends, saved.display)
    };
    let live = app.live.as_mut().unwrap();
    if !STARTED.get() {
        if stage == StartupStage::A {
            return;
        }
        STARTED.set(true);
        let kept = live.runtime.menu_display.as_ref().unwrap().kept.clone();
        let id = live.window.id();
        app.window_event(events, id, WindowEvent::Occluded(true));
        app.suspended(events);
        assert_eq!((SUSPENDS.get(), saved().0), (1, None));
        app.window_event(events, id, WindowEvent::Occluded(false));
        app.resumed(events);
        assert!(!app.occluded);

        SAVE.set(true);
        let live = app.live.as_mut().unwrap();
        live.runtime.settings_mut().display.frame_cap = Some(73);
        app.suspended(events);
        assert_eq!(saved(), (Some(2), kept.clone()));
        // The platform repeats itself: the game is not told twice.
        app.suspended(events);
        assert_eq!((SUSPENDS.get(), saved().0), (2, Some(2)));
        app.resumed(events);
        app.suspended(events);
        assert_eq!(saved().0, Some(3));
        app.resumed(events);
        app.live.as_mut().unwrap().runtime.settings_mut().display = kept;
        return;
    }
    if !live.first_scene_marked {
        return;
    }
    assert!(live.runtime.menu_display.is_none());
    if live.confirm.remaining(menu_now()).is_none() {
        // The next frame applies the change and starts its trial.
        if REQUESTS.replace(1) == 0 {
            live.runtime.settings_mut().display.frame_cap = Some(73);
        }
        return;
    }
    let confirmed = live.confirm.confirmed().clone();
    assert_ne!(confirmed.frame_cap, Some(73));
    app.suspended(events);
    assert_eq!(saved(), (Some(4), confirmed));
    app.resumed(events);
    EXERCISED.set(true);
    events.exit();
}

/// The start before this one crashed with the High quality in the file.
fn fall_back<G: Game, F: FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static>(
    app: &mut App<G, F>,
    events: &ActiveEventLoop,
) {
    use crate::settings::QualityPreset::{High, Low};
    let stored = || {
        crate::settings::Settings::load("amper_menu_surface_test")
            .unwrap()
            .display
    };
    let live = app.live.as_mut().unwrap();
    assert_eq!(live.confirm.applied().preset, Low);
    assert_eq!(live.runtime.settings_mut().display.preset, Low);
    let told = live.runtime.display().error.as_deref();
    assert!(told.is_some_and(|text| text.contains("no picture")));
    if app.start_mark.borrow().unproven().is_none() && CASE.get() == Some(Case::OtherCopy) {
        // Its choice is newer than the one that failed here.
        assert_eq!(stored().preset, crate::settings::QualityPreset::Medium);
        EXERCISED.set(true);
        events.exit();
        return;
    }
    if CASE.get() == Some(Case::OtherCopy) {
        return;
    }
    if !live.first_scene_marked {
        if STARTED.get() {
            // Hiding the window in each frame would drop every image.
            return;
        }
        // A killed window that nobody sees is no failure of the quality.
        let marked = || {
            let dir = crate::settings::TEST_CONFIG.with_borrow(|dir| dir.clone().unwrap());
            std::fs::read_dir(dir.join("local/amper_menu_surface_test/start"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|kind| kind == "mark"))
                .all(|path| std::fs::read_to_string(path).unwrap().lines().count() == 2)
        };
        let id = app.window.as_ref().unwrap().id();
        assert!(marked());
        app.window_event(events, id, WindowEvent::Occluded(true));
        assert!(!marked());
        app.window_event(events, id, WindowEvent::Occluded(false));
        assert!(marked());
        // A system that takes the window back during the start gives the app a new session.
        let live = app.live.as_ref().unwrap();
        let shown = live.confirm.confirmed().clone();
        app.window_session = None;
        let session = WindowSession::open("amper_menu_surface_test", &shown, &shown);
        app.window_session = Some(session);
        app.hold_stored_quality();
        let live = app.live.as_mut().unwrap();
        // A save of the game before the picture keeps the player's quality.
        live.runtime.settings_mut().audio.music = 0.25;
        live.runtime
            .settings_mut()
            .save("amper_menu_surface_test")
            .unwrap();
        assert_eq!(stored().preset, High);
        STARTED.set(true);
        return;
    }
    assert!(STARTED.get());
    if app.start_mark.borrow().waiting() {
        return;
    }
    let saved = stored();
    assert_eq!(saved.preset, Low);
    assert_eq!(saved.frame_cap, Some(73));
    EXERCISED.set(true);
    events.exit();
}

/// Drops the held image more often than a swapchain has images, by hiding the window and by a resize
/// to the same size. Every time the next frame must get one again from the real surface.
fn hide_and_resize<G: Game, F: FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static>(
    app: &mut App<G, F>,
    events: &ActiveEventLoop,
) {
    let window = app.window.clone().unwrap();
    app.limiter = Default::default();
    let live = app.live.as_ref().unwrap();
    assert!(live.surface.waits_for_display());
    if !live.first_scene_marked {
        return;
    }
    assert!(live.menu.is_none());
    if live.acquired.is_none() {
        // An outdated surface may skip a frame. An exhausted swapchain never recovers.
        HANDOFF_FRAMES.set(HANDOFF_FRAMES.get() + 1);
        assert!(
            HANDOFF_FRAMES.get() < 4,
            "no image after {} drops",
            REQUESTS.get()
        );
        return;
    }
    HANDOFF_FRAMES.set(0);
    if REQUESTS.get() == 12 {
        EXERCISED.set(true);
        events.exit();
        return;
    }
    if REQUESTS.get().is_multiple_of(2) {
        app.window_event(events, window.id(), WindowEvent::Occluded(true));
        app.frame(events, &window).unwrap();
        assert!(app.live.as_ref().unwrap().acquired.is_none());
        app.window_event(events, window.id(), WindowEvent::Occluded(false));
    } else {
        let size = live.surface.size;
        app.window_event(events, window.id(), WindowEvent::Resized(size.into()));
    }
    assert!(app.live.as_ref().unwrap().acquired.is_none());
    REQUESTS.set(REQUESTS.get() + 1);
}

fn run_case(case: Case) {
    let socket = std::env::var_os("WAYLAND_DISPLAY").map(|display| {
        std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default())
            .join(display)
    });
    if !socket.is_some_and(|path| path.exists()) {
        use std::io::Write;
        // Bypass libtest capture so a headless run reports every skipped case.
        writeln!(
            std::io::stderr().lock(),
            "{} skipped (Wayland unavailable)",
            std::thread::current().name().unwrap()
        )
        .unwrap();
        return;
    }
    // Winit permits one event loop per process. Isolate each run, with a hang guard.
    if std::env::var_os("AMPER_MENU_CHILD").is_none() {
        let status = std::process::Command::new("timeout")
            .args(["-k", "5", "150"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env("AMPER_MENU_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("menu-surface-{}", std::process::id()));
    let previous = crate::settings::TEST_CONFIG.replace(Some(dir.clone()));
    if case == Case::LiveLights {
        let mut settings = Settings::default();
        settings.display.window_mode = crate::shell::WindowMode::Windowed;
        settings.display.resolution = Some(Default::default());
        settings.save("amper_menu_surface_test").unwrap();
    }
    if matches!(case, Case::Fallback | Case::OtherCopy) {
        let mut settings = Settings::default();
        settings
            .display
            .set_preset(crate::settings::QualityPreset::High);
        settings.display.frame_cap = Some(73);
        settings.save("amper_menu_surface_test").unwrap();
        let mut crashed = Start::new("amper_menu_surface_test", &settings.display);
        crashed.begin();
        crashed.renderer(crashed.base());
    }
    CASE.set(Some(case));
    // wall-clock: epoch for the injected startup clock.
    NOW.set(Some(NativeInstant::now()));
    if matches!(case, Case::Deadline | Case::CloseA) {
        ACQUIRE.set(Some(CurrentSurfaceTexture::Timeout));
    }
    let mut builder = EventLoop::with_user_event();
    builder.with_wayland().with_any_thread(true);
    let result = start(
        builder,
        AppConfig {
            settings_key: "amper_menu_surface_test",
            ..Default::default()
        },
        |cx| {
            if !starting() {
                cx.menu_first();
            }
            if matches!(
                CASE.get(),
                Some(Case::FifoPreset | Case::EncodeDeadline | Case::EncodeLoss)
            ) {
                use crate::settings::QualityPreset::{High, Low};
                let d = &mut cx.settings.display;
                d.set_preset(if d.preset == Low { High } else { Low });
                REQUESTED.set(Some(d.preset));
            }
            if matches!(CASE.get(), Some(Case::VideoRollback | Case::VideoFifoKeep)) {
                cx.render.post.bloom = Some(Default::default());
            }
            if !matches!(CASE.get(), Some(Case::VfxDeadline | Case::VfxClose)) {
                cx.render.prewarm(&[]);
            }
            if matches!(
                CASE.get(),
                Some(Case::ResidentReload | Case::ResidentReloadSuccess)
            ) {
                let id = cx.assets.request_path(
                    crate::DataPath::new(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/examples/skinned_character/robot.glb"
                    )),
                    None,
                    false,
                )?;
                // wall-clock: loader hang guard
                let until = NativeInstant::now() + Duration::from_secs(30);
                while !cx.assets.model_complete(id) {
                    cx.assets.poll(|_| {});
                    assert!(cx.assets.error(id).is_none());
                    // wall-clock: loader hang guard
                    assert!(NativeInstant::now() < until);
                    std::thread::yield_now();
                }
                return Ok(Probe(id));
            }
            Ok(Probe(cx.assets.reserve_terrain()?))
        },
    );
    let expected = match case {
        Case::FailStart => Some("startup failure"),
        Case::WorkerError => Some("injected build failure"),
        Case::FifoResize | Case::FifoMiss | Case::EncodeDeadline => {
            Some("renderer startup timed out (stage Warm)")
        }
        Case::EncodeLoss => Some(
            "the graphics device was lost: the browser took the WebGL context away. Restart the game.",
        ),
        Case::Deadline => Some("renderer startup timed out (stage A)"),
        Case::HiddenFxc | Case::VfxDeadline => Some("renderer startup timed out (stage Warming)"),
        _ => None,
    };
    assert_eq!(result.err().map(|e| e.to_string()).as_deref(), expected);
    assert_eq!(FAILED.take().as_deref(), expected);
    if case == Case::WarmPreset {
        assert_eq!(CACHE_EXPORTS.get(), 1);
    }
    assert!(EXERCISED.get());
    // Only a lost device leaves a mark for the next start.
    let marks = std::fs::read_dir(dir.join("local/amper_menu_surface_test/start"))
        .into_iter()
        .flatten()
        .filter(|entry| {
            let path = entry.as_ref().unwrap().path();
            path.extension().is_some_and(|kind| kind == "mark")
        })
        .count();
    assert_eq!(marks, usize::from(case == Case::EncodeLoss));
    if case == Case::EncodeDeadline {
        assert!(!dir.join("amper_menu_surface_test/settings.json").exists());
    }
    crate::settings::TEST_CONFIG.set(previous);
    if dir.exists() {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_live_light_edit_reaches_the_next_frame_and_keeps_the_dragged_size() {
    run_case(Case::LiveLights)
}

#[test]
fn first_scene_encode_reaches_ceiling_before_present() {
    run_case(Case::EncodeDeadline)
}

#[test]
fn a_device_lost_in_a_frame_explains_that_frames_error() {
    run_case(Case::EncodeLoss)
}

#[test]
fn stage_a_timeout_and_outdated_exclude_occlusion_and_suspend() {
    run_case(Case::Deadline)
}
#[test]
fn a_suspend_saves_before_it_returns() {
    run_case(Case::SuspendSave)
}
#[test]
fn a_suspend_while_the_renderer_builds_silences_the_game() {
    run_case(Case::SuspendStart);
}
#[test]
fn a_focus_change_in_the_background_holds_after_the_resume() {
    run_case(Case::SuspendFocus);
}
#[test]
fn a_start_after_a_crash_draws_with_low_quality_and_then_saves_it() {
    run_case(Case::Fallback)
}
#[test]
fn a_quality_another_copy_saves_during_the_start_is_not_replaced_by_the_fallback() {
    run_case(Case::OtherCopy)
}
#[test]
fn stage_a_close_veto_then_allow() {
    run_case(Case::CloseA)
}
#[test]
fn stage_b_close_veto_then_allow() {
    run_case(Case::CloseB)
}
#[test]
fn stage_b_build_failure_reaches_game() {
    run_case(Case::WorkerError)
}
#[test]
fn stage_b_resize_outdated_and_warm_batches() {
    run_case(Case::Resize)
}
#[test]
fn stage_b_minimize_restore_and_present() {
    run_case(Case::Minimize)
}

#[test]
fn vfx_without_materials_times_out() {
    run_case(Case::VfxDeadline)
}
#[test]
fn vfx_pending_close_veto_then_allow() {
    run_case(Case::VfxClose)
}

#[test]
fn pending_material_resize_outdated_deadline_and_close() {
    run_case(Case::PendingRecovery)
}

#[test]
fn resident_reload_during_pending_warmup_keeps_frames_deadline_and_close() {
    run_case(Case::ResidentReload)
}

#[test]
fn presentation_before_drawable_timer_preserves_fxc_progress() {
    run_case(Case::HiddenFxc)
}

#[test]
fn resident_reload_draws_replacement_in_first_scene_without_blocking() {
    run_case(Case::ResidentReloadSuccess)
}

#[test]
fn first_warm_preset_after_outdated_waits_for_first_scene() {
    run_case(Case::WarmPreset)
}

#[test]
fn fifo_applies_final_game_and_focus_edits_on_first_scene() {
    run_case(Case::FifoPreset)
}

#[test]
fn fifo_repeated_same_size_discards_fail_at_ceiling() {
    run_case(Case::FifoResize)
}

#[test]
fn fifo_keeps_presenting_after_hides_and_same_size_resizes() {
    run_case(Case::FifoHide)
}

#[test]
fn fifo_repeated_timeout_and_outdated_fail_at_ceiling() {
    run_case(Case::FifoMiss)
}

#[test]
fn even_useful_progress_cannot_revive_an_expired_first_scene() {
    // wall-clock: epoch for the virtual drawable clock.
    NOW.set(Some(NativeInstant::now()));
    let mut timer = FirstSceneDeadline::new(true);
    for _ in 0..3 {
        advance(60);
        timer.progress(StartupStage::B).unwrap();
    }
    timer.visibility(false, menu_now());
    advance(500);
    timer.visibility(true, menu_now());
    advance(59);
    timer.progress(StartupStage::Warming).unwrap();
    advance(1);
    assert_eq!(
        timer.progress(StartupStage::Warm).unwrap_err().to_string(),
        "renderer startup timed out (stage Warm)"
    );
    NOW.set(None);
}

#[test]
fn video_apply_can_revert_after_first_scene() {
    run_case(Case::VideoRollback)
}

#[test]
fn fifo_video_keep_preserves_direct_saves_until_confirmed() {
    run_case(Case::VideoFifoKeep);
}

#[test]
fn failure_during_renderer_build_reaches_the_game_once() {
    run_case(Case::FailStart);
}
