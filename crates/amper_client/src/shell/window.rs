//! Event loop and window lifecycle for interactive game sessions.
#[cfg(target_arch = "wasm32")]
use super::SurfaceStatus;
#[cfg(target_arch = "wasm32")]
use super::present_check::{PresentOutcome, PresentResult, PresentStatus};
use super::{
    DisplayApplied, DisplayStatus, ShellEvent,
    confirm::{DisplayConfirm, DisplayHost},
    display::{self, Acquired, SurfaceGpu},
    gpu::Renderer,
    lifecycle::{Lifecycle, LifecycleTarget},
    outputs,
    start_mark::{Profile, Start},
    warn,
};
#[cfg(target_arch = "wasm32")]
use crate::ui::SafeArea;
use crate::{
    Error,
    app::{AppConfig, FrameOptions, Game, InitCx, Runtime},
    capture::trace::Traces,
    clock::{Clock, Instant},
    input::CursorPresenter,
    platform::Platform,
    settings::{DisplaySettings, Settings, WindowSession},
};
use std::{cell::RefCell, rc::Rc, sync::Arc};
#[cfg(target_arch = "wasm32")]
use winit::event_loop::EventLoopProxy;
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopBuilder},
    window::{Window, WindowAttributes, WindowId},
};

#[cfg(not(target_os = "android"))]
/// Start the window event loop and report startup failures, exiting with status one on native
/// hosts.
pub fn run<G: Game>(
    config: AppConfig,
    make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static,
) {
    // UIKit looks the scene delegate up by name when it connects the scene.
    #[cfg(target_os = "ios")]
    amper_platform::ios::register_scene_delegate();
    if let Err(error) = start(EventLoop::with_user_event(), config, make) {
        report(&error);
        // A native client that cannot start (no display, no GPU adapter, missing data) must not exit 0: launchers and
        // the Steam package check the status. The browser has no process to exit.
        #[cfg(not(target_arch = "wasm32"))]
        std::process::exit(1);
    }
}

#[cfg(target_os = "android")]
/// Bind the Android application and start its event loop using internal storage when available.
///
/// # Errors
///
/// Reports event loop errors and failures during startup or the running game.
pub fn run_android<G: Game>(
    app: crate::app::AndroidApp,
    config: AppConfig,
    make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static,
) -> Result<(), Error> {
    use winit::platform::android::EventLoopBuilderExtAndroid;

    if let Some(path) = app.internal_data_path() {
        crate::settings::drop_backed_up_cache(&path, config.settings_key);
        let _ = crate::app::ANDROID_FILES_DIR.set(path);
    }
    let mut builder = EventLoop::with_user_event();
    builder.with_android_app(app);
    start(builder, config, make)
}

fn start<G: Game, F>(
    mut builder: EventLoopBuilder<Wake>,
    config: AppConfig,
    make: F,
) -> Result<(), Error>
where
    F: FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static,
{
    let config = AppConfig {
        intro: config.intro.enabled(),
        ..config
    };
    // iOS starts an app in the root folder, not in the bundle that holds its packed content.
    #[cfg(target_os = "ios")]
    let config = match std::env::current_exe() {
        Ok(executable) => config.rooted_at(executable.parent().unwrap_or(&executable)),
        Err(error) => {
            warn(&format!("could not find the app bundle: {error}"));
            config
        }
    };
    #[cfg(target_arch = "wasm32")]
    {
        super::marks::mark("amper:start");
        super::memory::reserve(super::memory::LOADING);
    }
    #[cfg(all(target_arch = "wasm32", feature = "load-profile"))]
    crate::assets::load_profile::start();
    #[cfg(not(target_arch = "wasm32"))]
    super::timing::reset();
    // `None`: Steam is relaunching the game through the client, so this process exits quietly.
    let Some(platform) = crate::platform::default_platform(config.steam_app_id) else {
        return Ok(());
    };
    let event_loop = builder.build()?;
    #[cfg(target_arch = "wasm32")]
    let visibility = VisibilityWake::new(event_loop.create_proxy())?;
    #[cfg(target_arch = "wasm32")]
    let present_proxy = event_loop.create_proxy();
    // Before the settings: a change by another copy in between then counts as newer.
    let stored_quality = Settings::stored_quality(config.settings_key);
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let (mut settings, mut saved_display) =
        match Settings::load_for_window(config.settings_key, G::migrate_settings) {
            Ok(settings) => settings,
            Err(error) => {
                warn(&format!("could not load settings: {error}"));
                (Settings::default(), false)
            }
        };
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut start_mark = Start::new(config.settings_key, &settings.display);
    #[cfg(not(target_arch = "wasm32"))]
    {
        start_mark.begin();
        if let Some(fallback) = start_mark.fallback() {
            fallback.apply(&mut settings.display);
            // The adapter must not choose another one.
            saved_display = true;
        }
    }
    #[cfg(target_arch = "wasm32")]
    let settings = {
        let mut settings = settings;
        if let Some(view) = search_params().and_then(|query| query.get("view")) {
            match view.parse() {
                Ok(view) => settings.debug_view = view,
                Err(error) => warn(&error),
            }
        }
        settings
    };
    // Opening the device needs nothing the window or the graphics device provide, so it runs
    // beside them. Mobile systems want their audio session set up first.
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    let opening_audio = {
        let mut audio = crate::audio::Audio::with_capacity(config.capacities.voices);
        audio.set_bus_volumes(settings.audio.volumes());
        audio.open_output().ok()
    };
    #[cfg(not(any(
        target_arch = "wasm32",
        target_os = "windows",
        target_os = "macos",
        target_os = "linux"
    )))]
    let opening_audio = None;
    let trace_capacity = trace_capacity();
    let traces =
        amper_client_core::heap_scope!(Render, Rc::new(RefCell::new(Traces::new(trace_capacity))));
    #[cfg(target_arch = "wasm32")]
    if trace_capacity > 0 {
        export_trace(&traces)?;
    }
    #[cfg(all(target_arch = "wasm32", feature = "heap-scopes"))]
    export_heap_scopes()?;
    #[cfg(not(target_arch = "wasm32"))]
    let placement = super::placement::Placement::load(config.settings_key);
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut app = App {
        skip_intro: false,
        intro_input: Default::default(),
        pending_intro: None,
        intro_area: crate::ui::SafeArea::ZERO,
        sting: None,
        #[cfg(target_os = "android")]
        insets: Default::default(),
        config,
        platform: Some(platform),
        #[cfg(target_arch = "wasm32")]
        _visibility: visibility,
        #[cfg(target_arch = "wasm32")]
        context_loss: None,
        #[cfg(target_arch = "wasm32")]
        present_proxy,
        settings: Some(settings),
        window_session: None,
        start_mark: Rc::new(RefCell::new(start_mark)),
        stored_quality,
        saved_display,
        #[cfg(not(target_arch = "wasm32"))]
        opening_audio,
        #[cfg(target_arch = "wasm32")]
        fullscreen: Rc::default(),
        display_status: None,
        make: Some(make),
        accessibility: None,
        window: None,
        pending: Rc::default(),
        surface_requested: false,
        lifecycle: Lifecycle::default(),
        #[cfg(not(target_arch = "wasm32"))]
        compiling: None,
        #[cfg(not(target_arch = "wasm32"))]
        warming: None,
        started: None,
        live: None,
        health: None,
        focused: true,
        #[cfg(not(target_arch = "wasm32"))]
        missed_focus: None,
        occluded: false,
        #[cfg(not(target_arch = "wasm32"))]
        window_status: WindowStatus::default(),
        #[cfg(not(target_arch = "wasm32"))]
        window_size: display::WindowSize::default(),
        #[cfg(not(target_arch = "wasm32"))]
        placement: Rc::new(RefCell::new(placement)),
        #[cfg(target_os = "windows")]
        open_maximized: false,
        error: None,
        traces,
        #[cfg(not(target_arch = "wasm32"))]
        limiter: super::limiter::Limiter::default(),
        #[cfg(target_arch = "wasm32")]
        pacer: super::frame_pacer::FramePacer::default(),
        rate: super::phone_rate::PhoneRate::default(),
        large_scene: super::phone_rate::LargeScene::default(),
        #[cfg(not(target_arch = "wasm32"))]
        background: false,
        still_menu: super::phone_rate::StillMenu::default(),
        rate_cap: None,
        rate_epoch: Instant::now(),
        phone: crate::mobile::detect(),
        #[cfg(not(target_arch = "wasm32"))]
        spare_power: false,
        #[cfg(any(target_os = "android", target_os = "ios"))]
        power_poll: None,
        #[cfg(target_os = "windows")]
        hidden_since: None,
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        let ended = event_loop.run_app(&mut app);
        // Also when the window system went away.
        app.start_mark.borrow_mut().end();
        ended?;
        if let Some(error) = app.error {
            return Err(error);
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        use winit::platform::web::EventLoopExtWebSys;
        event_loop.spawn_app(app);
    }
    Ok(())
}

/// Once the browser has presented, use a little of each later frame to build unused materials.
#[cfg(target_arch = "wasm32")]
const BACKGROUND_PIPELINES_PER_FRAME: usize = 4;
#[cfg(target_arch = "wasm32")]
const BACKGROUND_PIPELINE_BUDGET: std::time::Duration = std::time::Duration::from_millis(2);

/// Time a frame may spend on the textures of the scene that comes next.
#[cfg(target_arch = "wasm32")]
const TEXTURES_AHEAD: std::time::Duration = std::time::Duration::from_millis(24);

#[cfg(any(test, target_arch = "wasm32"))]
fn warmup_expired(elapsed: std::time::Duration) -> bool {
    elapsed >= std::time::Duration::from_secs(20)
}

/// Waits for the eager WebGPU scene warm-up to complete.
#[cfg(target_arch = "wasm32")]
struct WarmGate(Arc<std::sync::OnceLock<std::time::Duration>>);

#[cfg(target_arch = "wasm32")]
impl WarmGate {
    fn new(gpu: &super::gpu::GpuDevice) -> Self {
        let started = web_time::Instant::now();
        let elapsed = Arc::new(std::sync::OnceLock::new());
        let complete = Arc::clone(&elapsed);
        gpu.queue.on_submitted_work_done(move || {
            let _ = complete.set(started.elapsed());
        });
        amper_client_core::heap_scope!(Wgpu, gpu.queue.submit([]));
        Self(elapsed)
    }

    fn elapsed(&self) -> Option<std::time::Duration> {
        self.0.get().copied()
    }
}

struct Live<G> {
    // Boxed: moving these by value through startup outgrew the 1 MB iOS main-thread stack.
    runtime: Box<Runtime<G>>,
    surface: SurfaceGpu,
    renderer: Box<Renderer>,
    /// The window the live surface is for. Android hands back a new one after a suspend; the
    /// resume replaces this before recreating the surface.
    window: Arc<Window>,
    startup: super::startup::StartupState,
    #[cfg(target_arch = "wasm32")]
    warm_gate: Option<WarmGate>,
    #[cfg(target_arch = "wasm32")]
    warm_started: Instant,
    #[cfg(target_arch = "wasm32")]
    warm_rebuilt: bool,
    #[cfg(target_arch = "wasm32")]
    warm_warned: bool,
    #[cfg(target_arch = "wasm32")]
    reported_tier: Option<&'static str>,
    #[cfg(target_arch = "wasm32")]
    reported_pipelines: Option<crate::render::pipeline_stats::PipelineStartupStats>,
    #[cfg(target_arch = "wasm32")]
    gestures: WebGestures,
    /// Holds the keyboard while a text field is edited; `None` if the page refused it.
    #[cfg(target_arch = "wasm32")]
    ime: Option<crate::ui::WebIme>,
    #[cfg(target_arch = "wasm32")]
    surface_status: Option<SurfaceStatus>,
    #[cfg(target_arch = "wasm32")]
    pending_resize: Option<[u32; 2]>,
    /// The page's `env(safe-area-inset-*)` values, refreshed on every resize. Native desktop
    /// has none; the native mobile shells will set this from the platform's insets.
    #[cfg(target_arch = "wasm32")]
    safe_area: SafeArea,
    clock: Clock,
    confirm: DisplayConfirm,
    #[cfg(not(target_arch = "wasm32"))]
    rollback: Option<display::WindowSnapshot>,
    /// The window shows nothing, because it is minimized, covered or has no size.
    hidden: bool,
    /// The renderer in use presented a picture of the scene, not only of a menu.
    scene_drawn: bool,
    /// Sends `ShellEvent::SettingsApplied` once the applied settings present a frame.
    notify_applied: bool,
    #[cfg(not(target_arch = "wasm32"))]
    window_size: display::WindowSize,
    #[cfg(not(target_arch = "wasm32"))]
    placement: Rc<RefCell<super::placement::Placement>>,
    acquired: Option<Acquired>,
    #[cfg(not(target_arch = "wasm32"))]
    menu: Option<FirstSceneDeadline>,
    #[cfg(not(target_arch = "wasm32"))]
    warmup: MenuWarmup,
    #[cfg(not(target_arch = "wasm32"))]
    first_present_marked: bool,
    #[cfg(not(target_arch = "wasm32"))]
    first_scene_marked: bool,
    /// The mark for the last pipeline behind the first scene is written.
    #[cfg(not(target_arch = "wasm32"))]
    pipelines_marked: bool,
    cursor: CursorPresenter,
}

/// A FIFO window holds the next frame's surface texture between frames. Release it before
/// the surface: tearing down a swapchain with a texture still out panics in wgpu, and the
/// texture's own drop then finds its surface gone.
impl<G> Drop for Live<G> {
    fn drop(&mut self) {
        self.acquired = None;
    }
}

/// Suspending and resuming act on the live game: its surface, its mixer, its clock and the
/// game's hooks. Everything that survives a suspend (device, pipelines, assets, game state) is
/// left alone, so a resume does not re-run initialization.
impl<G: Game> LifecycleTarget for Live<G> {
    fn release(&mut self, release_surface: bool) {
        self.acquired = None;
        self.surface.stop_presenting(release_surface);
    }

    fn restore(&mut self) -> Result<(), Error> {
        let window = Arc::clone(&self.window);
        self.surface.restore(&window)
    }

    fn pause_audio(&mut self, paused: bool) {
        self.runtime.set_audio_suspended(paused);
    }

    fn pause_clock(&mut self, paused: bool) {
        self.clock.pause_for_lifecycle(paused);
    }

    fn game_suspended(&mut self) {
        self.runtime.game_suspended();
    }

    fn game_resumed(&mut self) {
        self.runtime.game_resumed();
    }
}

/// Saves if the game asked for it, with the display the player kept: `confirmed`, or while the
/// startup menu is open the one kept there.
fn save_if_asked<G: Game>(runtime: &mut Runtime<G>, confirmed: &DisplaySettings, key: &str) {
    if !runtime.take_save_request() {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(menu) = &runtime.menu_display {
        let kept = menu.kept.clone();
        save_display(runtime, key, kept);
        return;
    }
    save_display(runtime, key, confirmed.clone());
}

fn save_display<G: Game>(runtime: &mut Runtime<G>, key: &str, display: DisplaySettings) {
    runtime.video_save_failed = false;
    if let Err(error) = runtime.save_settings(key, display) {
        runtime.video_save_failed = true;
        warn(&format!("could not save settings: {error}"));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct MenuWarmup {
    pending: Option<Arc<std::sync::OnceLock<()>>>,
    submitted: Option<std::time::Instant>,
    vfx_submitted: bool,
}

#[cfg(not(target_arch = "wasm32"))]
struct EagerWarmup {
    since: std::time::Instant,
    renderer: Box<Renderer>,
    batches: MenuWarmup,
}

#[cfg(not(target_arch = "wasm32"))]
impl MenuWarmup {
    fn completed(&self, now: std::time::Instant, eager: bool) -> Result<bool, Error> {
        if self
            .pending
            .as_ref()
            .is_none_or(|done| done.get().is_some())
        {
            return Ok(true);
        }
        if eager
            && self.submitted.is_some_and(|start| {
                now.duration_since(start) > std::time::Duration::from_secs(120)
            })
        {
            return Err("renderer startup timed out (stage Warming)".into());
        }
        Ok(false)
    }

    // Submit at most one batch per event-loop turn, including a final VFX draw even
    // when the game requested no material prewarm.
    fn step<G: Game>(
        &mut self,
        surface: &SurfaceGpu,
        runtime: &mut Runtime<G>,
        renderer: &mut Renderer,
        deadline: Option<&mut FirstSceneDeadline>,
    ) -> Result<bool, Error> {
        let gpu = &surface.gpu;
        if self.pending.is_some() {
            gpu.device.poll(crate::render::wgpu::PollType::Poll)?;
            gpu.health.check()?;
            if !self.completed(std::time::Instant::now(), deadline.is_none())? {
                return Ok(false);
            }
            if deadline.is_none()
                && let Some(start) = self.submitted.take()
            {
                renderer
                    .pipeline_collector()
                    .record_warmup_wait(start.elapsed());
            }
            self.pending = None;
        }
        if self.vfx_submitted {
            return Ok(true);
        }
        if !renderer.submit_startup_batch(gpu)? {
            self.vfx_submitted = true;
            if !runtime.submit_startup_vfx(gpu, renderer)? {
                return Ok(true);
            }
        }
        if counts_progress(gpu)
            && let Some(timer) = deadline
        {
            timer.progress(super::startup::StartupStage::Warming)?;
        }
        let done = Arc::new(std::sync::OnceLock::new());
        self.submitted = Some(std::time::Instant::now());
        self.pending = Some(done.clone());
        gpu.queue.on_submitted_work_done(move || {
            let _ = done.set(());
        });
        Ok(false)
    }
}

// Native loaders publish whole models, so Ready has no stream to finish.
// When enabled, batched model warm-up draws every registered material program
// in main and preview views. Optional diffusion and diagnostic variants may
// still compile on first use. Repeating the same dummy draw for a replacement
// would block the event loop. Deferred prewarm or the first draw calls prepare_model,
// which uploads the published revision independently of Ready.
#[cfg(not(target_arch = "wasm32"))]
fn redundant_menu_ready(
    startup: &super::startup::StartupState,
    event: &crate::assets::AssetEvent,
) -> bool {
    startup.staged()
        && startup.stage() == super::startup::StartupStage::Warm
        && matches!(event, crate::assets::AssetEvent::Ready { .. })
}

struct StageBHandoff<'a, G> {
    runtime: &'a mut Runtime<G>,
    surface: &'a SurfaceGpu,
    renderer: &'a mut Renderer,
    startup: &'a mut super::startup::StartupState,
}

impl<G: Game> super::startup::StageBHandoff for StageBHandoff<'_, G> {
    fn prepare(&mut self) -> Result<(), Error> {
        #[cfg(not(target_arch = "wasm32"))]
        return self
            .runtime
            .prewarm_renderer_models(&self.surface.gpu, self.renderer);
        #[cfg(target_arch = "wasm32")]
        self.runtime
            .prepare_renderer(&self.surface.gpu, self.renderer)
    }

    fn replay(&mut self) -> Result<(), Error> {
        let events = self.startup.take_events();
        let assets = self.runtime.assets();
        super::startup::replay_events(
            events,
            |id| assets.revision(id),
            |id| assets.requested_revision(id),
            |event| {
                #[cfg(not(target_arch = "wasm32"))]
                if redundant_menu_ready(self.startup, &event) {
                    return;
                }
                self.renderer.asset_event(&self.surface.gpu, event);
            },
        );
        Ok(())
    }

    fn install(&mut self) {}
}

impl<G: Game> Live<G> {
    /// Whether the last frame shows what a large phone scene costs: not one of a startup screen
    /// or an intro video.
    fn shows_large_scene(&self) -> bool {
        self.runtime.large_scene() && !self.startup.scene_suppressed() && !self.surface.playing()
    }

    /// Tells the game how far the scene renderer's warm-up is.
    fn report_warmup(&self) {
        if self.startup.stage() == super::startup::StartupStage::Warming {
            self.startup
                .status()
                .set_waiting(self.renderer.warmup_waiting());
        }
    }

    /// Goes on with the materials the first scene did not wait for, and marks the end of it.
    #[cfg(not(target_arch = "wasm32"))]
    fn prepare_later(&mut self) {
        if self.startup.stage() != super::startup::StartupStage::Warm {
            return;
        }
        let left = self
            .runtime
            .prepare_later(&self.surface.gpu, &mut self.renderer);
        if left == 0 && self.first_scene_marked && !self.pipelines_marked {
            self.pipelines_marked = true;
            if self.startup.staged() {
                super::timing::mark("pipelines-ready", &pipeline_marks(&self.renderer));
            }
        }
    }

    fn install_scene(&mut self, mut renderer: Renderer) -> Result<(), Error> {
        // Prepare published models first, then replay buffered GPU work in order. The
        // buffer survives a failed candidate so a retry still has the geometry and mips.
        {
            let mut handoff = StageBHandoff {
                runtime: &mut self.runtime,
                surface: &self.surface,
                renderer: &mut renderer,
                startup: &mut self.startup,
            };
            super::startup::run_stage_b_handoff(&mut handoff)?;
        }
        #[cfg(target_arch = "wasm32")]
        super::marks::mark("amper:renderer");
        *self.renderer = renderer;
        self.startup.stage_b_submitted();
        #[cfg(target_arch = "wasm32")]
        {
            self.warm_started = Instant::now();
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn drawable(&self, obscured: bool) -> bool {
        #[cfg(all(test, target_os = "linux"))]
        if menu_tests::hidden_until_present() {
            return false;
        }
        !obscured && !self.surface.size.contains(&0) && self.window.is_visible() != Some(false)
    }

    fn discard_image(&mut self) {
        self.surface.discard(self.acquired.take());
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn menu_visibility(&mut self, obscured: bool) {
        if self.menu.is_none() {
            return;
        }
        let drawable = self.drawable(obscured);
        if let Some(timer) = &mut self.menu {
            timer.visibility(drawable, menu_now());
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn take_menu_setup(&mut self) -> crate::render::RenderSetup {
        let current = self.runtime.setup_for_startup();
        let mut setup = std::mem::take(current);
        // The worker needs a snapshot. Frame callbacks keep editing the live worlds.
        *current.worlds_mut() = setup.worlds_mut().clone();
        // Video reads scene capabilities while either worker owns the setup.
        current.post = setup.post.clone();
        setup
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn restore_menu_setup(&mut self, mut setup: crate::render::RenderSetup) {
        // Keep the world's id allocator and every command issued during compilation.
        let current = self.runtime.setup_for_startup();
        std::mem::swap(current.worlds_mut(), setup.worlds_mut());
        *current = setup;
    }

    fn prewarm_deferred(&mut self) {
        let prewarm = self.startup.take_prewarm();
        if !prewarm.is_empty()
            && let Err(error) =
                self.renderer
                    .prewarm_models(&self.surface.gpu, self.runtime.assets(), &prewarm)
        {
            warn(&error.to_string());
        }
    }

    /// Uploads some of the scene's textures. True once the renderer finds all of them ready and
    /// this frame has time left to build it. Inside its constructor they would hold up the page
    /// for seconds. The last step of a frame can outlast the frame's budget, see `upload_ahead`.
    #[cfg(target_arch = "wasm32")]
    fn textures_ahead(&mut self) -> Result<bool, Error> {
        let gpu = &self.surface.gpu;
        let started = Instant::now();
        let done = self.runtime.render_setup().upload_ahead(
            &crate::render::GpuCx {
                device: &gpu.device,
                queue: &gpu.queue,
                collector: self.renderer.pipeline_collector().clone(),
                cache: None,
                token: Some(&gpu.token),
            },
            TEXTURES_AHEAD,
        )?;
        // The next call finds them all uploaded, which takes no time.
        Ok(done && started.elapsed() < TEXTURES_AHEAD)
    }

    /// Installs the scene renderer. Pack compilation can span later UI frames.
    #[cfg(target_arch = "wasm32")]
    fn build_stage_b(&mut self) -> Result<(), Error> {
        super::memory::reserve(super::memory::SCENE);
        if !self.startup.begin_stage_b() {
            return Ok(());
        }
        let collector = self.renderer.pipeline_collector().clone();
        crate::render::compile_aside(|| {
            let renderer = Renderer::new_with_collector(
                &self.surface.gpu,
                self.surface.format(),
                self.runtime.render_setup(),
                Some(self.confirm.applied()),
                collector,
                crate::render::Warmup::Now,
            )?;
            self.install_scene(renderer)
        })?;
        if !self.runtime.render_setup().has_pack_pipelines() {
            self.warm_gate = Some(WarmGate::new(&self.surface.gpu));
        }
        Ok(())
    }

    /// Opens the scene gate for the renderer that completed warmup and records the marks.
    #[cfg(target_arch = "wasm32")]
    fn open_warm_gate(&mut self) {
        let counts = self.renderer.pipeline_collector().counts();
        super::marks::mark_counts("amper:pipelines-ready", counts);
        super::marks::mark_counts("amper:pipelines-warm", counts);
        self.startup.stage_b_warm();
    }

    /// The confirmation state and the parts of the live game a display change acts on.
    fn display_applier<'a>(
        &'a mut self,
        window: &'a Window,
        traces: &'a mut Traces,
    ) -> (&'a mut DisplayConfirm, DisplayApplier<'a, G>) {
        let hidden = self.hidden || self.startup.scene_suppressed();
        let host = DisplayApplier {
            runtime: &mut self.runtime,
            surface: &mut self.surface,
            renderer: &mut self.renderer,
            startup: &mut self.startup,
            acquired: &mut self.acquired,
            notify_applied: &mut self.notify_applied,
            #[cfg(not(target_arch = "wasm32"))]
            window_size: &mut self.window_size,
            #[cfg(not(target_arch = "wasm32"))]
            placement: &self.placement,
            #[cfg(not(target_arch = "wasm32"))]
            snapshot: self.rollback.as_ref(),
            hidden,
            scene_drawn: &mut self.scene_drawn,
            reverting: false,
            #[cfg(target_arch = "wasm32")]
            fullscreen: &self.gestures.fullscreen,
            window,
            traces,
        };
        (&mut self.confirm, host)
    }

    fn apply_requests(&mut self, window: &Window, traces: &mut Traces, key: &str) -> bool {
        let requests = self.runtime.shell_requests();
        let quit = requests.quit;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(menu) = &self.runtime.menu_display {
            if requests.save_settings {
                self.save_display(key, menu.kept.clone());
            }
            self.prewarm_requests(requests.prewarm_models);
            return quit;
        }
        let now = Instant::now();
        #[cfg(not(target_arch = "wasm32"))]
        let given = self.refused_size(window, now);
        #[cfg(target_arch = "wasm32")]
        let given = None;
        let (request, refused) = self.confirm.prepare(&mut self.runtime, &requests, given);
        #[cfg(not(target_arch = "wasm32"))]
        if self.runtime.video_pending.is_some()
            && self.rollback.is_none()
            && *self.runtime.requested_display() != *self.confirm.applied()
        {
            self.rollback = Some(display::WindowSnapshot::capture(window));
        }
        let (confirm, mut host) = self.display_applier(window, traces);
        let changed = confirm.dispatch(&mut host, request, now);
        confirm.publish(host.runtime, changed && !host.reverting);
        #[cfg(not(target_arch = "wasm32"))]
        if !self.runtime.video_owned()
            || (self.confirm.remaining(now).is_none() && !self.confirm.recovering())
        {
            self.rollback = None;
        }
        self.runtime.video_caps.recovering = self.confirm.recovering();
        self.prewarm_requests(requests.prewarm_models);
        self.show_remaining(now);
        let changed = changed || refused;
        if requests.save_settings || changed {
            self.save_settings(key);
        }
        quit
    }

    fn prewarm_requests(&mut self, prewarm: Vec<crate::render::ModelId>) {
        if !prewarm.is_empty() {
            if self.startup.rebuild_allowed() {
                if let Err(error) =
                    self.renderer
                        .prewarm_models(&self.surface.gpu, self.runtime.assets(), &prewarm)
                {
                    warn(&error.to_string());
                }
            } else {
                self.startup.defer_prewarm(prewarm);
            }
        }
    }

    /// Collect the OS response before routing this frame’s requests.
    #[cfg(not(target_arch = "wasm32"))]
    fn refused_size(&mut self, window: &Window, now: Instant) -> Option<[u32; 2]> {
        // The surface follows every resize, so no frame asks the window system for the size.
        if !self.window_size.waiting() {
            return None;
        }
        let given = self
            .window_size
            .refused(self.surface.size, window.scale_factor(), now)?;
        let asked = self.confirm.applied().resolution;
        warn(&format!(
            "the window system gave a {}x{} window, not the {asked:?} asked for",
            given[0], given[1]
        ));
        if let Some(applied) = &mut self.runtime.display_mut().applied {
            applied.fallback = Some(super::DisplayFallback::WindowSizeRefused);
        }
        self.notify_applied = true;
        Some(given)
    }

    /// Saves the settings with the display the player kept.
    fn save_settings(&mut self, key: &str) {
        self.save_display(key, self.confirm.confirmed().clone());
    }

    /// Does a save the game asked for without waiting for the next frame's requests.
    fn save_if_asked(&mut self, key: &str) {
        save_if_asked(&mut self.runtime, self.confirm.confirmed(), key);
    }

    fn save_display(&mut self, key: &str, display: DisplaySettings) {
        save_display(&mut self.runtime, key, display);
    }

    #[cfg(target_arch = "wasm32")]
    /// Applies the display change that waited for the renderer. Returns false when it was rejected.
    fn apply_deferred(
        &mut self,
        window: &Window,
        traces: &mut Traces,
        display: DisplaySettings,
        key: &str,
    ) -> bool {
        let now = Instant::now();
        let (confirm, mut host) = self.display_applier(window, traces);
        let applied = confirm.apply(&mut host, display, now);
        self.confirm.publish(&mut self.runtime, applied.save);
        self.show_remaining(now);
        if applied.save {
            self.save_settings(key);
        }
        applied.ok
    }

    /// Tells the game how long it can keep the change. A game may answer and save its own file at
    /// once, so it hears of a change of its own only after a picture was drawn with it.
    fn show_remaining(&mut self, now: Instant) {
        let shown = self.runtime.video_owned()
            || (self.runtime.display().applied.as_ref()).is_none_or(|applied| applied.presented);
        self.runtime.display_mut().confirm_remaining =
            self.confirm.remaining(now).filter(|_| shown);
    }

    /// Records a presented frame for the applied settings.
    fn presented(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        let resizing = self.window_size.waiting();
        #[cfg(target_arch = "wasm32")]
        let resizing = false;
        let first = self
            .runtime
            .display_mut()
            .applied
            .as_ref()
            .is_some_and(|a| !a.presented);
        if !self.runtime.video_caps.starting
            && !self.confirm.accept_frame(
                self.runtime.video_pending.is_some(),
                resizing,
                first,
                Instant::now(),
            )
        {
            return;
        }
        if let Some(applied) = &mut self.runtime.display_mut().applied {
            applied.presented = true;
            applied.framebuffer = self.surface.size;
        }
        if std::mem::take(&mut self.notify_applied) {
            self.runtime.shell_event(ShellEvent::SettingsApplied);
        }
    }
}

/// The window, surface and renderer a display change is applied to.
struct DisplayApplier<'a, G> {
    runtime: &'a mut Runtime<G>,
    surface: &'a mut SurfaceGpu,
    renderer: &'a mut Renderer,
    startup: &'a mut super::startup::StartupState,
    acquired: &'a mut Option<Acquired>,
    notify_applied: &'a mut bool,
    #[cfg(not(target_arch = "wasm32"))]
    window_size: &'a mut display::WindowSize,
    #[cfg(not(target_arch = "wasm32"))]
    placement: &'a RefCell<super::placement::Placement>,
    #[cfg(not(target_arch = "wasm32"))]
    snapshot: Option<&'a display::WindowSnapshot>,
    /// No picture of the scene can come now.
    hidden: bool,
    scene_drawn: &'a mut bool,
    reverting: bool,
    #[cfg(target_arch = "wasm32")]
    fullscreen: &'a Rc<super::fullscreen::Fullscreen>,
    window: &'a Window,
    traces: &'a mut Traces,
}

impl<G: Game> DisplayApplier<'_, G> {
    fn quality_renderer(&mut self, display: &DisplaySettings) -> Result<(), Error> {
        let collector = self.renderer.pipeline_collector().clone();
        // As at the start: what is on screen first, the rest behind it. The checks are the same
        // too, so a material the start accepted is never replaced by stock here.
        #[cfg(not(target_arch = "wasm32"))]
        let batched = self.startup.staged() && Compiling::supported(self.surface);
        #[cfg(target_arch = "wasm32")]
        let batched = false;
        let (gpu, format) = (&self.surface.gpu, self.surface.format());
        self.runtime
            .rebuild_renderer(gpu, self.renderer, |runtime| {
                let mut renderer = Renderer::new_with_collector(
                    gpu,
                    format,
                    runtime.render_setup(),
                    Some(display),
                    collector,
                    if batched {
                        crate::render::Warmup::Batched
                    } else {
                        crate::render::Warmup::Now
                    },
                )?;
                #[cfg(not(target_arch = "wasm32"))]
                if batched {
                    renderer.prepare_first(gpu, &runtime.asked_models())?;
                }
                // The VFX warmup is the fallible half. It runs before the models move, so a
                // failure keeps the old renderer whole.
                runtime.warmup_renderer_vfx(gpu, &mut renderer)?;
                Ok(renderer)
            })
    }
}

impl<G: Game> DisplayHost for DisplayApplier<'_, G> {
    fn preview_ready_at(&self, _started: Instant) -> Instant {
        Instant::now()
    }

    fn video_submission(&self, display: &DisplaySettings) -> bool {
        self.runtime.video_pending.as_ref() == Some(display)
    }

    fn drew(&self) -> bool {
        let applied = self.runtime.display().applied.as_ref();
        *self.scene_drawn
            && applied.is_none_or(|applied| applied.presented)
            && self.surface.gpu.health.check().is_ok()
    }

    fn hidden(&self) -> bool {
        self.hidden
    }

    fn begin_revert(&mut self) -> bool {
        self.reverting = self.runtime.video_owned();
        self.reverting
    }
    fn release_video(&mut self) {
        self.runtime.release_video();
        self.reverting = false;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.snapshot = None;
        }
    }
    fn requested(&mut self) -> &mut DisplaySettings {
        self.runtime.requested_display()
    }

    fn rebuild_allowed(&self) -> bool {
        self.startup.rebuild_allowed()
    }

    fn defer(&mut self, display: DisplaySettings) {
        self.runtime.video_caps.deferred = true;
        self.startup.defer_display(display);
    }

    fn clear_deferred(&mut self) {
        self.runtime.video_caps.deferred = false;
        self.startup.clear_display();
    }

    fn rejected(&mut self, message: String) {
        warn(&message);
        self.runtime.display_mut().error = Some(message);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn fitted_output(&mut self) -> Option<(usize, &[super::DisplayOutput])> {
        let status = self.runtime.display_mut();
        Some((status.applied.as_ref()?.monitor?, &status.outputs))
    }

    fn primary(&mut self) -> (Option<usize>, bool) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(snapshot) = self.snapshot.take() {
            return snapshot.fallback(self.window);
        }
        (None, false)
    }

    fn rebuild(
        &mut self,
        display: &DisplaySettings,
        applied: &DisplaySettings,
    ) -> Result<(), Error> {
        if display.same_renderer(applied) {
            self.renderer
                .set_point_lights(display.quality.point_lights as usize);
        } else {
            self.quality_renderer(display)?;
            *self.scene_drawn = false;
            #[cfg(not(target_arch = "wasm32"))]
            self.runtime.report_materials(self.renderer);
        }
        if self.reverting
            && let Some(status) = self.runtime.display_mut().applied.as_mut()
        {
            status.render_scale = display.render_scale();
        }
        Ok(())
    }

    fn window(
        &mut self,
        mut display: DisplaySettings,
        applied: &DisplaySettings,
    ) -> Result<DisplaySettings, Error> {
        if !self.reverting {
            outputs::forget_stale_name(&mut display, applied);
        }
        let asked = display.clone();
        #[cfg(not(target_arch = "wasm32"))]
        let change = display::WindowChange::edit(
            &display,
            applied,
            self.reverting && self.snapshot.is_none(),
        );
        #[cfg(not(target_arch = "wasm32"))]
        let (fitted, restored_size, placed) = display::apply_with_snapshot(
            self.window,
            &display,
            self.runtime.display_mut(),
            if self.reverting { self.snapshot } else { None },
            self.placement.borrow().place(),
            change,
        );
        #[cfg(not(target_arch = "wasm32"))]
        if self.reverting && self.snapshot.is_some() && restored_size.is_none() {
            return Err("original window is unavailable".into());
        }
        #[cfg(target_arch = "wasm32")]
        let fitted = display::apply_window_mode(
            self.window,
            &display,
            self.runtime.display_mut(),
            self.fullscreen,
            Some(applied),
        );
        let display = fitted.display.clone();
        if let Some(window) = WindowSession::active() {
            window.borrow_mut().preview(&asked, &display);
        }
        // Asking for a size again would count the player's own as a refusal.
        #[cfg(not(target_arch = "wasm32"))]
        if change != display::WindowChange::Kept {
            self.window_size.request(&display, Instant::now());
            if self.reverting {
                self.window_size.restored(restored_size);
            } else {
                self.window_size.placed(placed.as_ref());
            }
            if placed.is_some_and(|place| place.maximized) {
                self.window.set_maximized(true);
            }
        }
        self.surface.discard(self.acquired.take());
        self.surface.apply(&display, self.window);
        let large_mobile = self.runtime.video_caps.large_mobile;
        self.runtime.video_caps = self.surface.video_caps();
        self.runtime.video_caps.large_mobile = large_mobile;
        self.traces.set_present(
            format!("{:?}", display.present_mode),
            format!("{:?}", self.surface.present_mode()),
        );
        let status = self.runtime.display_mut();
        status.applied = Some(DisplayApplied::new(
            &fitted,
            display::present_setting(self.surface.present_mode()),
            self.surface.size,
        ));
        status.error = None;
        // Keep the fitted result in the same place as the request until Keep.
        self.runtime.requested_display().clone_from(&display);
        *self.notify_applied = true;
        Ok(display)
    }
}

type Pending = Rc<RefCell<Option<Result<SurfaceGpu, Error>>>>;

/// Builds the renderer in its own frame, so its by-value result is gone from the stack while
/// the rest of startup runs.
#[inline(never)]
fn boxed_renderer(
    gpu: &super::gpu::GpuDevice,
    format: crate::render::wgpu::TextureFormat,
    setup: &crate::render::RenderSetup,
    display: &DisplaySettings,
    collector: crate::render::pipeline_stats::PipelineCollector,
) -> Result<Box<Renderer>, Error> {
    Ok(Box::new(Renderer::new_with_collector(
        gpu,
        format,
        setup,
        Some(display),
        collector,
        #[cfg(target_arch = "wasm32")]
        crate::render::Warmup::Now,
        #[cfg(not(target_arch = "wasm32"))]
        crate::render::Warmup::Batched,
    )?))
}

/// A game whose runtime exists but whose renderer is not built yet.
struct Started<G> {
    surface: SurfaceGpu,
    runtime: Box<Runtime<G>>,
    startup: super::startup::StartupState,
    confirmed: crate::settings::DisplaySettings,
    stage_a: bool,
}

fn suspend_start<G: Game>(
    runtime: &mut Runtime<G>,
    confirmed: &DisplaySettings,
    key: &str,
    active: &mut bool,
) {
    if std::mem::take(active) {
        runtime.set_audio_suspended(true);
        runtime.game_suspended();
        save_if_asked(runtime, confirmed, key);
    }
}

fn resume_start<G: Game>(runtime: &mut Runtime<G>, active: &mut bool) {
    if !std::mem::replace(active, true) {
        runtime.set_audio_suspended(false);
        runtime.game_resumed();
    }
}

/// Advance renderer setup, keeping the initialized game between batches.
fn prepare_start<T, R>(
    started: &mut Option<T>,
    prepare: impl FnOnce(&mut T) -> Result<Option<R>, Error>,
) -> Result<Option<(T, R)>, Error> {
    // A failed renderer stops drawing, but iOS can still send a suspend.
    // Leave the game in the shell until it can move directly into Live.
    let game = started.as_mut().expect("initialized game");
    let renderer = prepare(game)?;
    Ok(renderer.map(|renderer| (started.take().expect("initialized game"), renderer)))
}

impl<G: Game> Started<G> {
    fn prepare_renderer(
        &mut self,
        window: &Arc<Window>,
        #[cfg(not(target_arch = "wasm32"))] compiling: &mut Option<Compiling>,
        #[cfg(not(target_arch = "wasm32"))] warming: &mut Option<EagerWarmup>,
    ) -> Result<Option<Box<Renderer>>, Error> {
        let Self {
            surface,
            runtime,
            confirmed,
            stage_a,
            #[cfg(not(target_arch = "wasm32"))]
            startup,
            ..
        } = self;
        let stage_a = *stage_a;
        surface.gpu.health.check()?;
        #[cfg(not(target_arch = "wasm32"))]
        let compiled = if warming.is_some() {
            None
        } else if let Some(mut job) = compiling.take() {
            if let Some((setup, renderer)) = job.poll(std::time::Instant::now)? {
                *runtime.setup_for_startup() = setup;
                Some((job.since, renderer))
            } else {
                *compiling = Some(job);
                return Ok(None);
            }
        } else if !stage_a && !cfg!(target_os = "ios") && Compiling::supported(surface) {
            // On iOS only the menu-first start builds beside the main thread. This build also draws, and
            // the system ends an app that does so in the background.
            let job = Compiling::start(
                surface,
                crate::render::Warmup::Now,
                || std::mem::take(runtime.setup_for_startup()),
                confirmed,
            )?;
            if !surface.playing() {
                surface.startup_placeholder(window)?;
            }
            *compiling = Some(job);
            return Ok(None);
        } else {
            None
        };
        // A resize between the two halves found no live game to tell.
        surface.resize(display::drawable_size(window), window);
        let collector = crate::render::pipeline_stats::PipelineCollector::default();
        #[cfg(not(target_arch = "wasm32"))]
        let renderer_started = warming
            .as_ref()
            .map(|warm| warm.since)
            .or_else(|| compiled.as_ref().map(|(since, _)| *since))
            .unwrap_or_else(std::time::Instant::now);
        let renderer = if stage_a {
            Box::new(Renderer::ui_only(
                &surface.gpu,
                surface.format(),
                runtime.render_setup(),
                collector,
            ))
        } else {
            let build = || {
                boxed_renderer(
                    &surface.gpu,
                    surface.format(),
                    runtime.render_setup(),
                    confirmed,
                    collector,
                )
            };
            #[cfg(target_arch = "wasm32")]
            let mut renderer = {
                super::memory::reserve(super::memory::SCENE);
                build()?
            };
            #[cfg(not(target_arch = "wasm32"))]
            let renderer = {
                let mut warm = if let Some(warm) = warming.take() {
                    warm
                } else {
                    let mut renderer = match compiled {
                        Some((_, renderer)) => Box::new(renderer),
                        None => {
                            let mut renderer = build()?;
                            renderer.prepare_eager_startup(&surface.gpu, runtime.render_setup());
                            renderer
                        }
                    };
                    runtime.prewarm_renderer_models(&surface.gpu, &mut renderer)?;
                    EagerWarmup {
                        since: renderer_started,
                        renderer,
                        batches: MenuWarmup::default(),
                    }
                };
                if !warm
                    .batches
                    .step(surface, runtime, &mut warm.renderer, None)?
                {
                    *warming = Some(warm);
                    return Ok(None);
                }
                warm.renderer
            };
            #[cfg(target_arch = "wasm32")]
            {
                runtime.prepare_renderer(&surface.gpu, &mut renderer)?;
                super::marks::mark("amper:renderer");
            }
            renderer
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            if stage_a {
                startup
                    .status()
                    .set_pipelines(renderer.pipeline_collector());
            } else {
                mark_renderer(&renderer, confirmed, renderer_started);
            }
        }
        Ok(Some(renderer))
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct StartupDeadline {
    last: std::time::Instant,
    finished: Option<usize>,
}

#[cfg(not(target_arch = "wasm32"))]
impl StartupDeadline {
    fn expired(&mut self, now: std::time::Instant, finished: usize) -> bool {
        if let Some(previous) = &mut self.finished
            && finished > *previous
        {
            *previous = finished;
            self.last = now;
        }
        now.duration_since(self.last) > std::time::Duration::from_secs(120)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn menu_now() -> std::time::Instant {
    #[cfg(all(test, target_os = "linux"))]
    if let Some(now) = menu_tests::NOW.get() {
        return now;
    }
    std::time::Instant::now()
}

/// Whether a build that keeps finishing pipelines may take longer than one that is stuck. FXC and a
/// phone with an empty shader cache are slow and not stuck.
#[cfg(not(target_arch = "wasm32"))]
fn counts_progress(gpu: &super::gpu::GpuDevice) -> bool {
    cfg!(target_os = "ios") || gpu.compiler == super::gpu::Compiler::Fxc
}

#[cfg(not(target_arch = "wasm32"))]
struct FirstSceneDeadline {
    start: std::time::Instant,
    last: std::time::Instant,
    paused: Option<std::time::Instant>,
    finished: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl FirstSceneDeadline {
    // Cold FXC took 16.6 s on the RTX 3080. Allow the old 120 s budget
    // twice for compilation, warm-up and acquisition of the first scene.
    const CEILING: std::time::Duration = std::time::Duration::from_secs(240);

    fn new(drawable: bool) -> Self {
        let now = menu_now();
        Self {
            start: now,
            last: now,
            paused: (!drawable).then_some(now),
            finished: 0,
        }
    }

    fn visibility(&mut self, drawable: bool, now: std::time::Instant) {
        if !drawable {
            self.paused.get_or_insert(now);
        } else if let Some(start) = self.paused.take() {
            let hidden = now.duration_since(start);
            self.start += hidden;
            self.last += hidden;
        }
    }

    fn check(&self, stage: super::startup::StartupStage) -> Result<(), Error> {
        let now = self.paused.unwrap_or_else(menu_now);
        if now.duration_since(self.start) >= Self::CEILING
            || now.duration_since(self.last) > std::time::Duration::from_secs(120)
        {
            return Err(format!("renderer startup timed out (stage {stage:?})").into());
        }
        Ok(())
    }

    fn progress(&mut self, stage: super::startup::StartupStage) -> Result<(), Error> {
        self.check(stage)?;
        self.last = self.paused.unwrap_or_else(menu_now);
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct Compiling {
    // Only the placeholder path owns a compile-only deadline.
    deadline: Option<StartupDeadline>,
    collector: crate::render::pipeline_stats::PipelineCollector,
    since: std::time::Instant,
    ready: std::sync::mpsc::Receiver<Result<(crate::render::RenderSetup, Renderer), String>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Compiling {
    /// Whether the renderer can be built on a thread of its own beside the menu. On iOS a frozen
    /// main thread would also let the system end the app. Android can take the window away
    /// in between, and GL has one context for everything.
    fn supported(surface: &SurfaceGpu) -> bool {
        !cfg!(target_os = "android")
            && surface.gpu.adapter.get_info().backend != crate::render::wgpu::Backend::Gl
    }

    fn start(
        surface: &SurfaceGpu,
        warmup: crate::render::Warmup,
        take_setup: impl FnOnce() -> crate::render::RenderSetup,
        confirmed: &DisplaySettings,
    ) -> Result<Self, Error> {
        let since = std::time::Instant::now();
        let gpu = surface.gpu.clone();
        let collector = crate::render::pipeline_stats::PipelineCollector::default();
        let fxc = gpu.compiler == super::gpu::Compiler::Fxc;
        let deadline = (warmup == crate::render::Warmup::Now).then_some(StartupDeadline {
            last: since,
            finished: fxc.then_some(0),
        });
        let progress = collector.clone();
        let format = surface.format();
        let setup = take_setup();
        let settings = confirmed.clone();
        let (send, ready) = std::sync::mpsc::sync_channel(1);
        // As on the placeholder path, detach. Exiting drops the receiver so a late
        // result is discarded without making winit join a driver compilation.
        std::thread::Builder::new()
            .name("renderer startup".into())
            .spawn(move || {
                crate::render::urgency::player_waits();
                let result = Renderer::new_with_collector(
                    &gpu,
                    format,
                    &setup,
                    Some(&settings),
                    collector,
                    warmup,
                )
                .map(|mut renderer| {
                    if warmup == crate::render::Warmup::Batched {
                        renderer.prepare_startup(&gpu);
                    }
                    (setup, renderer)
                })
                .map_err(|error| error.to_string());
                let _ = send.send(result);
            })?;
        Ok(Self {
            since,
            ready,
            deadline,
            collector: progress,
        })
    }

    fn poll(
        &mut self,
        now: impl FnOnce() -> std::time::Instant,
    ) -> Result<Option<(crate::render::RenderSetup, Renderer)>, Error> {
        use std::sync::mpsc::TryRecvError;
        match self.ready.try_recv() {
            Ok(result) => Ok(Some(result?)),
            Err(TryRecvError::Disconnected) => Err(super::startup::WorkerStopped.into()),
            Err(TryRecvError::Empty) => {
                if let Some(deadline) = &mut self.deadline
                    && deadline.expired(now(), self.collector.counts().total())
                {
                    return Err("renderer startup timed out".into());
                }
                Ok(None)
            }
        }
    }
}

/// The renderer's pipeline counts as a startup mark prints them.
#[cfg(not(target_arch = "wasm32"))]
fn pipeline_marks(renderer: &Renderer) -> String {
    let counts = renderer.pipeline_collector().counts();
    format!(
        "pipelines={} render={} compute={} shaders={} materials={} post={} vfx={} ui={} shell={}",
        counts.total(),
        counts.render,
        counts.compute,
        counts.shader_modules,
        counts.materials,
        counts.post,
        counts.vfx,
        counts.ui,
        counts.shell,
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn mark_renderer(
    renderer: &Renderer,
    confirmed: &DisplaySettings,
    renderer_started: std::time::Instant,
) {
    let (assemble_ms, modules_ms) = renderer.pipeline_collector().shader_times_ms();
    super::timing::mark(
        "renderer",
        &format!(
            "settings_preset={:?} render_preset={:?} render_ms={:.3} assemble_ms={assemble_ms:.3} modules_ms={modules_ms:.3} {}",
            confirmed.preset,
            renderer.preset(),
            renderer_started.elapsed().as_secs_f64() * 1000.0,
            pipeline_marks(renderer),
        ),
    );
}

mod intro_input;
fn request_skip(skip: &mut bool, _source: &str) {
    if !std::mem::replace(skip, true) {
        #[cfg(not(target_arch = "wasm32"))]
        eprintln!("amper:intro skip {_source}");
    }
}
struct App<G, F> {
    intro_input: intro_input::IntroInput,
    skip_intro: bool,
    pending_intro: Option<Instant>,
    intro_area: crate::ui::SafeArea,
    sting: Option<crate::audio::VoiceHandle>,
    #[cfg(target_os = "android")]
    insets: amper_platform::android::InsetsCache,
    config: AppConfig,
    platform: Option<Box<dyn Platform>>,
    #[cfg(target_arch = "wasm32")]
    _visibility: VisibilityWake,
    #[cfg(target_arch = "wasm32")]
    context_loss: Option<ContextLoss>,
    #[cfg(target_arch = "wasm32")]
    present_proxy: EventLoopProxy<Wake>,
    settings: Option<Settings>,
    /// Owns the session that saves look up. In the browser nothing else reads it.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    window_session: Option<Rc<RefCell<WindowSession>>>,
    /// Shared with the browser's detached startup.
    start_mark: Rc<RefCell<Start>>,
    /// The quality in the settings file when this start read it.
    stored_quality: Profile,
    saved_display: bool,
    /// The audio device, opening since before the window. The game's runtime takes it.
    #[cfg(not(target_arch = "wasm32"))]
    opening_audio: Option<crate::audio::OpeningOutput>,
    #[cfg(target_arch = "wasm32")]
    fullscreen: Rc<super::fullscreen::Fullscreen>,
    /// Outputs and the fitted startup mode, handed to the runtime when it starts.
    display_status: Option<DisplayStatus>,
    make: Option<F>,
    accessibility: Option<crate::ui::accessibility::Bridge>,
    window: Option<Arc<Window>>,
    pending: Pending,
    /// Whether a surface was ever requested for the current window. A suspend before the game
    /// started drops that request, and the resume asks for it again.
    surface_requested: bool,
    /// Whether the app is running or suspended, and the state machine both winit and the browser
    /// visibility handler drive.
    lifecycle: Lifecycle,
    #[cfg(not(target_arch = "wasm32"))]
    compiling: Option<Compiling>,
    #[cfg(not(target_arch = "wasm32"))]
    warming: Option<EagerWarmup>,
    started: Option<Started<G>>,
    live: Option<Live<G>>,
    /// Outlives a start that fails and drops its surface.
    health: Option<super::gpu::DeviceHealth>,
    focused: bool,
    /// The focus that changed while the live game was in the background. The resume tells it.
    #[cfg(not(target_arch = "wasm32"))]
    missed_focus: Option<bool>,
    occluded: bool,
    #[cfg(not(target_arch = "wasm32"))]
    window_status: WindowStatus,
    /// The windowed size asked for before the surface exists. `Live` takes it over.
    #[cfg(not(target_arch = "wasm32"))]
    window_size: display::WindowSize,
    /// Where the player left the windowed window.
    #[cfg(not(target_arch = "wasm32"))]
    placement: Rc<RefCell<super::placement::Placement>>,
    /// The window opens maximized once it is shown. Maximizing a hidden one shows it blank.
    #[cfg(target_os = "windows")]
    open_maximized: bool,
    error: Option<Error>,
    traces: Rc<RefCell<Traces>>,
    #[cfg(not(target_arch = "wasm32"))]
    limiter: super::limiter::Limiter,
    /// Skips animation-frame callbacks on a capped browser page.
    #[cfg(target_arch = "wasm32")]
    pacer: super::frame_pacer::FramePacer,
    /// Lowers the cap on a phone that needs it, with the cap it last chose.
    rate: super::phone_rate::PhoneRate,
    /// Makes a phone's scene smaller first, where a game draws it larger than usual.
    large_scene: super::phone_rate::LargeScene,
    /// Whether the last frame was drawn slowly on purpose.
    #[cfg(not(target_arch = "wasm32"))]
    background: bool,
    /// Lowers it further while a phone shows a menu in which nothing moves.
    still_menu: super::phone_rate::StillMenu,
    rate_cap: Option<u32>,
    /// The instant `rate` and the browser's `pacer` count from.
    rate_epoch: Instant,
    phone: bool,
    /// Whether the phone was hot or in battery saver at the last look.
    #[cfg(not(target_arch = "wasm32"))]
    spare_power: bool,
    #[cfg(any(target_os = "android", target_os = "ios"))]
    power_poll: Option<std::time::Duration>,
    /// When the window opened hidden; cleared once `reveal` has shown it.
    #[cfg(target_os = "windows")]
    hidden_since: Option<Instant>,
}

impl<G: Game, F: FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static> App<G, F> {
    /// Reports an error the shell cannot recover from and ends the app. On iOS, which does not let
    /// an app exit, it stays open without drawing and an alert says so.
    fn fail(&mut self, event_loop: &ActiveEventLoop, error: Error) {
        if !self.lifecycle.stop() {
            return;
        }
        {
            let lost = self
                .health
                .as_ref()
                .is_some_and(|health| health.check().is_err());
            #[cfg(not(target_arch = "wasm32"))]
            let lost = lost || error.is::<super::startup::WorkerStopped>();
            let mut start = self.start_mark.borrow_mut();
            // Missing data or a missing adapter has nothing to do with the quality.
            if lost {
                start.fail();
            } else {
                start.end();
            }
        }
        let error = match &self.health {
            Some(health) => health.explain(error),
            None => error,
        };
        #[cfg(target_arch = "wasm32")]
        {
            report(&error);
            if let Some(window) = &self.window {
                super::status::set_window_failed(window, &error.to_string());
            }
        }
        if let Some(live) = &mut self.live {
            #[cfg(not(target_arch = "wasm32"))]
            if live.startup.scene_suppressed() {
                live.startup.stage_b_failed(&error, true);
            }
            live.runtime.shell_failed(&error);
            #[cfg(target_os = "ios")]
            live.runtime.set_audio_suspended(true);
        } else if let Some(started) = &mut self.started {
            started.runtime.shell_failed(&error);
        }
        // The opening may already play before the game is live.
        #[cfg(target_os = "ios")]
        if let Some(started) = &mut self.started {
            started.runtime.set_audio_suspended(true);
        }
        #[cfg(target_os = "ios")]
        if let Some(window) = &self.window {
            amper_platform::ios::show_stopped(window, &error.to_string());
        }
        self.error = Some(error);
        event_loop.exit();
    }

    /// Keeps the quality in the settings file until the one this start uses instead drew. Each
    /// new window session needs this.
    fn hold_stored_quality(&mut self) {
        if let Some(session) = &self.window_session {
            session.borrow_mut().unproven = self.start_mark.borrow().unproven();
        }
    }

    /// Follows a picture of the scene until the GPU has finished it. The first one ends the
    /// start: from then on the quality in use is one that works.
    fn prove_quality(&mut self) {
        let Some(live) = &mut self.live else {
            return;
        };
        let mut start = self.start_mark.borrow_mut();
        if !start.waiting() {
            return;
        }
        // Nothing else asks the device while no frame is drawn.
        #[cfg(not(target_arch = "wasm32"))]
        let _ = live
            .surface
            .gpu
            .device
            .poll(crate::render::wgpu::PollType::Poll);
        if live.surface.gpu.health.check().is_err() {
            return;
        }
        let key = self.config.settings_key;
        let (stored, runtime) = (self.stored_quality, &mut live.runtime);
        let ended = start.finished(|shown| {
            // The player or another copy may have saved another choice meanwhile.
            match Settings::save_quality(key, &stored, &shown) {
                Ok(saved) => runtime.video_kept |= saved && shown.needs_video(),
                Err(error) => {
                    warn(&format!("could not save settings: {error}"));
                    return false;
                }
            }
            true
        });
        if ended && let Some(session) = &self.window_session {
            session.borrow_mut().unproven = None;
        }
    }

    /// Sizes the surface and creates the game runtime: the first half of `activate`.
    #[inline(never)]
    fn start_game(
        &mut self,
        surface: SurfaceGpu,
        #[cfg(not(target_arch = "wasm32"))] window: &Arc<Window>,
        #[cfg(not(target_arch = "wasm32"))] first: Option<display::Acquired>,
    ) -> Result<Started<G>, Error> {
        #[cfg(not(target_arch = "wasm32"))]
        let mut surface = surface;
        let settings = self.settings.take().expect("initial settings");
        let confirmed = settings.display.clone();
        let make = self.make.take().expect("game factory");
        let platform = self.platform.take().expect("initial platform");
        let stage_a = cfg!(target_arch = "wasm32")
            && surface.gpu.adapter.get_info().backend
                == crate::render::wgpu::Backend::BrowserWebGpu;
        let mut startup = super::startup::StartupState::new(stage_a);
        #[cfg(not(target_arch = "wasm32"))]
        let mut menu_first = false;
        #[cfg(not(target_arch = "wasm32"))]
        let muted = settings.audio.mute_unfocused && !self.focused;
        #[cfg(not(target_arch = "wasm32"))]
        let keep_pixels = self.config.keep_model_pixels;
        #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
        {
            let gain = (self.config.intro == crate::Intro::Amperhall && !self.skip_intro)
                .then_some(if muted {
                    0.
                } else {
                    settings.audio.master * settings.audio.ui
                });
            surface.recording =
                crate::capture::startup::Recording::start(&surface.gpu, surface.size, gain)?;
        }
        let mut runtime = Runtime::new_with_status(
            &self.config,
            settings,
            platform,
            None,
            true,
            Some(startup.status()),
            #[cfg(not(target_arch = "wasm32"))]
            self.opening_audio.take(),
            #[cfg(target_arch = "wasm32")]
            make,
            #[cfg(not(target_arch = "wasm32"))]
            |cx| {
                if !keep_pixels {
                    let support = crate::render::texture_support(&surface.gpu.device);
                    cx.assets.set_texture_support(support);
                }
                if let Some(frame) = first {
                    // Android starts the sting with the animation after blocking setup.
                    let silent = muted || self.skip_intro || cfg!(target_os = "android");
                    let launch = crate::intro::prepare(cx.audio, silent).and_then(|sound| {
                        if let Err(error) = surface.intro_frame(window, frame) {
                            if let Some(sound) = sound {
                                cx.audio.release_media(sound);
                            }
                            return Err(error);
                        }
                        self.sting = crate::intro::play(cx.audio, sound)?;
                        surface.animate()
                    });
                    if let Err(error) = launch {
                        if let Some(voice) = self.sting.take() {
                            cx.audio.stop(voice, 0.15);
                        }
                        surface.abandon_intro(&error);
                        #[cfg(feature = "capture")]
                        if let Some(recording) = &surface.recording {
                            recording.done()?;
                        }
                    }
                    #[cfg(target_os = "windows")]
                    if surface.playing() {
                        reveal(&mut self.hidden_since, window, self.open_maximized);
                    }
                }
                let game = make(cx)?;
                menu_first = cx.menu_first;
                Ok(game)
            },
        )?;
        // A game that loads its settings again brings back the quality that failed.
        self.start_mark
            .borrow()
            .insist(&mut runtime.settings_mut().display);
        // Loading must not freeze the window, so models drawn at once appear over a few frames.
        runtime.set_draw_uploads(crate::render_status::DrawUploads::Spread);
        #[cfg(target_arch = "wasm32")]
        let staged = {
            // Decoding every texture in the renderer's constructor would hold up the page, so
            // they are uploaded over several frames first, which only a staged start has.
            let setup = runtime.render_setup();
            setup.has_pack_pipelines() || setup.has_textures_to_decode()
        };
        #[cfg(not(target_arch = "wasm32"))]
        let staged = menu_first && Compiling::supported(&surface);
        if !surface.playing() {
            self.config.intro = crate::Intro::None;
        }
        // Only native menu-first leaves constructor edits pending. The
        // initial renderer uses the adapter's negotiated startup profile.
        let confirmed = if staged && !cfg!(target_arch = "wasm32") {
            confirmed
        } else {
            DisplayConfirm::initial(confirmed, &runtime.settings_mut().display)
        };
        if staged {
            startup.enable_staging();
        }
        let stage_a = startup.scene_suppressed();
        self.start_mark
            .borrow_mut()
            .renderer(Profile::of(&confirmed));
        Ok(Started {
            surface,
            runtime,
            startup,
            confirmed,
            stage_a,
        })
    }

    fn activate(&mut self, window: &Arc<Window>) -> Result<(), Error> {
        if self.started.is_none() {
            let Some(ready) = self.pending.borrow_mut().take() else {
                return Ok(());
            };
            let mut surface = ready?;
            #[cfg(target_arch = "wasm32")]
            {
                let fallback = self.start_mark.borrow().fallback();
                if let (Some(fallback), Some(settings)) = (fallback, &mut self.settings) {
                    fallback.apply(&mut settings.display);
                }
                self.hold_stored_quality();
            }
            self.health = Some(surface.gpu.health.clone());
            #[cfg(target_arch = "wasm32")]
            {
                if let Some(loss) = &self.context_loss {
                    loss.state.set_device(&surface.gpu.health);
                }
                surface.gpu.health.check()?;
            }
            surface.resize(display::drawable_size(window), window);
            #[cfg(not(target_arch = "wasm32"))]
            let mut first = None;
            if self.config.intro == crate::Intro::Amperhall && !surface.playing() {
                #[cfg(target_arch = "wasm32")]
                super::status::set_window_status(window, "intro");
                let since = self.pending_intro.get_or_insert_with(Instant::now);
                let attempt =
                    crate::intro::guard(|| surface.prepare_intro(window, self.intro_area));
                let failure = match attempt {
                    Ok(None) if since.elapsed().as_secs_f32() < 2.0 => {
                        *self.pending.borrow_mut() = Some(Ok(surface));
                        window.request_redraw();
                        return Ok(());
                    }
                    Ok(None) => Some(Error::from("initial intro acquisition timed out")),
                    Err(error) => Some(error),
                    Ok(Some(frame)) => {
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            first = Some(frame);
                            None
                        }
                        #[cfg(target_arch = "wasm32")]
                        match surface.intro_frame(window, frame) {
                            Ok(()) => {
                                *self.pending.borrow_mut() = Some(Ok(surface));
                                window.request_redraw();
                                return Ok(());
                            }
                            Err(error) => Some(error),
                        }
                    }
                };
                if let Some(error) = failure {
                    surface.abandon_intro(&error);
                    self.config.intro = crate::Intro::None;
                }
            }
            let started = self.start_game(
                surface,
                #[cfg(not(target_arch = "wasm32"))]
                window,
                #[cfg(not(target_arch = "wasm32"))]
                first,
            )?;
            self.started = Some(started);
            // The browser builds the renderer on the next frame: each is seconds of work
            // on a slow machine, and the page draws and answers input in between.
            #[cfg(target_arch = "wasm32")]
            {
                window.request_redraw();
                return Ok(());
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        let started = self.started.as_ref().expect("initialized game");
        #[cfg(not(target_arch = "wasm32"))]
        let menu = started.stage_a.then(|| {
            FirstSceneDeadline::new(
                !self.occluded
                    && !self.window_status.minimized
                    && !started.surface.size.contains(&0)
                    && window.is_visible() != Some(false),
            )
        });
        let Some((started, renderer)) = prepare_start(&mut self.started, |game| {
            game.prepare_renderer(
                window,
                #[cfg(not(target_arch = "wasm32"))]
                &mut self.compiling,
                #[cfg(not(target_arch = "wasm32"))]
                &mut self.warming,
            )
        })?
        else {
            return Ok(());
        };
        let Started {
            surface,
            mut runtime,
            startup,
            confirmed,
            #[cfg(target_arch = "wasm32")]
            stage_a,
            ..
        } = started;
        #[cfg(any(target_arch = "wasm32", target_os = "android"))]
        let mut surface = surface;
        #[cfg(any(target_arch = "wasm32", target_os = "android"))]
        if surface.playing() {
            if !self.skip_intro {
                // One-shots are dropped while WebAudio is locked, never replayed later.
                let muted = runtime.settings_mut().audio.mute_unfocused && !self.focused;
                #[cfg(target_arch = "wasm32")]
                let mixer = runtime.audio_for_gestures().upgrade().expect("live mixer");
                #[cfg(target_arch = "wasm32")]
                let audio = &mut *mixer.borrow_mut();
                #[cfg(target_os = "android")]
                let audio = runtime.audio_mut();
                match crate::intro::prepare(audio, muted)
                    .and_then(|sound| crate::intro::play(audio, sound))
                {
                    Ok(voice) => self.sting = voice,
                    Err(error) => surface.abandon_intro(&error),
                }
            }
            surface.resume_intro();
        }
        let mut status = self.display_status.take().unwrap_or_default();
        if let Some(applied) = &mut status.applied {
            applied.present_mode = display::present_setting(surface.present_mode());
            applied.framebuffer = surface.size;
        }
        if let Some(message) = self.start_mark.borrow().message(&Profile::of(&confirmed)) {
            warn(message);
            status.error = Some(message.into());
        }
        *runtime.display_mut() = status;
        runtime.video_caps = surface.video_caps();
        #[cfg(not(target_arch = "wasm32"))]
        if startup.staged() {
            runtime.start_menu_display(&confirmed);
        }
        let info = surface.gpu.adapter.get_info();
        let compiler = surface.gpu.compiler.status();
        if cfg!(target_os = "android") || !compiler.is_empty() {
            eprintln!("Amper adapter {:?} {}{compiler}", info.backend, info.name);
        }
        {
            let mut traces = self.traces.borrow_mut();
            traces.set_adapter(
                format!("{:?}", info.backend),
                format!("{}{compiler}", info.name),
            );
            traces.set_present(
                format!("{:?}", confirmed.present_mode),
                format!("{:?}", surface.present_mode()),
            );
        }
        #[cfg(target_arch = "wasm32")]
        if stage_a {
            startup
                .status()
                .set_pipelines(renderer.pipeline_collector());
        } else {
            let stats = renderer.pipeline_collector().startup_stats();
            super::status::set_window_progress(
                window,
                Some(&format!("Preparing first frame ({stats})")),
            );
        }
        #[cfg(target_arch = "wasm32")]
        let mut gestures = WebGestures::new(
            window,
            runtime.audio_for_gestures(),
            Rc::clone(&self.fullscreen),
        )?;
        #[cfg(target_arch = "wasm32")]
        let ime = {
            use winit::platform::web::WindowExtWebSys;
            let canvas = window.canvas().ok_or("missing application canvas")?;
            crate::ui::WebIme::new(canvas)
                .inspect_err(|error| warn(&format!("text input is unavailable: {error:?}")))
                .ok()
        };
        #[cfg(target_arch = "wasm32")]
        if let Some(ime) = &ime {
            gestures.listen_to_text_input(ime.element())?;
        }
        let mut live = Live {
            #[cfg(not(target_arch = "wasm32"))]
            window_size: std::mem::take(&mut self.window_size),
            #[cfg(not(target_arch = "wasm32"))]
            placement: Rc::clone(&self.placement),
            runtime,
            surface,
            renderer,
            window: Arc::clone(window),
            startup,
            #[cfg(target_arch = "wasm32")]
            warm_gate: None,
            #[cfg(target_arch = "wasm32")]
            warm_started: Instant::now(),
            #[cfg(target_arch = "wasm32")]
            warm_rebuilt: false,
            #[cfg(target_arch = "wasm32")]
            warm_warned: false,
            #[cfg(target_arch = "wasm32")]
            reported_tier: None,
            #[cfg(target_arch = "wasm32")]
            reported_pipelines: None,
            #[cfg(target_arch = "wasm32")]
            gestures,
            #[cfg(target_arch = "wasm32")]
            ime,
            #[cfg(target_arch = "wasm32")]
            surface_status: None,
            #[cfg(target_arch = "wasm32")]
            pending_resize: None,
            #[cfg(target_arch = "wasm32")]
            safe_area: {
                let area = page_safe_area(window);
                if !area.is_zero() {
                    super::marks::mark("amper:safe-area");
                }
                area
            },
            clock: frame_clock(&self.config),
            confirm: DisplayConfirm::new(confirmed),
            #[cfg(not(target_arch = "wasm32"))]
            rollback: None,
            hidden: false,
            scene_drawn: false,
            notify_applied: false,
            acquired: None,
            #[cfg(not(target_arch = "wasm32"))]
            menu,
            #[cfg(not(target_arch = "wasm32"))]
            warmup: MenuWarmup::default(),
            #[cfg(not(target_arch = "wasm32"))]
            first_present_marked: false,
            #[cfg(not(target_arch = "wasm32"))]
            first_scene_marked: false,
            #[cfg(not(target_arch = "wasm32"))]
            pipelines_marked: false,
            cursor: CursorPresenter::default(),
        };
        live.runtime.shell_event(ShellEvent::Focused(self.focused));
        self.live = Some(live);
        Ok(())
    }

    fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        if let Some(started) = &mut self.started {
            #[cfg(target_arch = "wasm32")]
            started.runtime.apply_audio_focus(focused);
            #[cfg(not(target_arch = "wasm32"))]
            started
                .runtime
                .intro_audio_focus(focused, started.surface.playing());
        }
        if let Some(live) = &mut self.live {
            #[cfg(target_arch = "wasm32")]
            live.runtime.apply_audio_focus(focused);
            #[cfg(not(target_arch = "wasm32"))]
            live.runtime
                .intro_audio_focus(focused, live.surface.playing());
            live.runtime.shell_event(ShellEvent::Focused(focused));
        }
    }

    /// Takes a focus change that comes while the app is away, on Android even without a window.
    #[cfg(not(target_arch = "wasm32"))]
    fn focus_while_away(&mut self, focused: bool) {
        if self.lifecycle.is_suspended() {
            self.missed_focus = Some(focused);
        } else {
            self.set_focused(focused);
        }
    }

    /// Follows the page's focus. The canvas's own focus also moves to the page's accessible
    /// controls and text field, and that must not mute the game as if the player had left.
    #[cfg(target_arch = "wasm32")]
    fn sync_page_focus(&mut self) {
        let Some(focused) = web_sys::window()
            .and_then(|window| window.document())
            .and_then(|document| {
                document
                    .has_focus()
                    .ok()
                    .map(|focus| focus && !document.hidden())
            })
        else {
            return;
        };
        if focused == self.focused {
            return;
        }
        self.set_focused(focused);
    }

    fn frame(&mut self, event_loop: &ActiveEventLoop, window: &Arc<Window>) -> Result<(), Error> {
        #[cfg(target_arch = "wasm32")]
        {
            super::memory::follow();
            self.sync_page_focus();
        }
        // A backgrounded app draws nothing until `resumed` rebuilds its surface.
        if !self.lifecycle.draws() || (self.started.is_some() && !self.surface_requested) {
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        if self
            .hidden_since
            .is_some_and(|since| since.elapsed() >= REVEAL_WITHOUT_FRAME)
        {
            reveal(&mut self.hidden_since, window, self.open_maximized);
        }
        if self.config.intro == crate::Intro::Amperhall
            && self.live.as_ref().is_none_or(|live| live.surface.playing())
        {
            #[cfg(target_arch = "wasm32")]
            let area = self
                .live
                .as_ref()
                .map_or_else(|| page_safe_area(window), |live| live.safe_area);
            #[cfg(target_os = "ios")]
            let [top, right, bottom, left] = amper_platform::ios::safe_area(window);
            #[cfg(target_os = "android")]
            let [top, right, bottom, left] = {
                use winit::platform::android::ActiveEventLoopExtAndroid;
                self.insets
                    .safe_area(event_loop.android_app(), window.scale_factor() as f32)
            };
            #[cfg(any(target_os = "ios", target_os = "android"))]
            let area = crate::ui::SafeArea {
                top,
                right,
                bottom,
                left,
            };
            #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
            {
                let scale = display::window_scale(window) as f32;
                self.intro_area = crate::ui::SafeArea {
                    left: area.left * scale,
                    right: area.right * scale,
                    top: area.top * scale,
                    bottom: area.bottom * scale,
                };
            }
        }
        #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
        if self
            .started
            .as_ref()
            .and_then(|s| s.surface.recording.as_ref())
            .map(|r| r.done())
            .transpose()?
            .unwrap_or(false)
        {
            event_loop.exit();
            return Ok(());
        }
        self.activate(window)?;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((surface, runtime)) = self
            .started
            .as_mut()
            .map(|s| (&mut s.surface, &mut s.runtime))
            .or_else(|| {
                self.live
                    .as_mut()
                    .map(|live| (&mut live.surface, &mut live.runtime))
            })
        {
            surface.collect_stopped(window)?;
            if !surface.playing()
                && let Some(voice) = self.sting.take()
            {
                runtime.audio_mut().stop(voice, 0.15);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if (self.compiling.is_some() || self.warming.is_some()) && self.live.is_none() {
            if let Some(started) = &mut self.started
                && started.surface.playing()
            {
                started.runtime.input.intercept_gamepad_buttons(true);
                started.runtime.input.poll_gamepads(self.focused);
                if started.runtime.input.intercept_gamepad_buttons(true) {
                    request_skip(&mut self.skip_intro, "gamepad");
                }
                if self.skip_intro
                    && let Some(voice) = self.sting.take()
                {
                    started.runtime.audio_mut().stop(voice, 0.15);
                }
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                std::time::Instant::now() + std::time::Duration::from_millis(4),
            ));
            return Ok(());
        }
        let Some(live) = &mut self.live else {
            return Ok(());
        };
        if self.config.intro == crate::Intro::Amperhall {
            live.surface.update_intro_area(self.intro_area);
            if live
                .runtime
                .input
                .intercept_gamepad_buttons(live.surface.playing())
            {
                request_skip(&mut self.skip_intro, "gamepad");
            }
        }
        if self.skip_intro && live.surface.playing() {
            live.surface.skip();
            #[cfg(target_arch = "wasm32")]
            if let Some(voice) = self.sting.take()
                && let Some(audio) = live.runtime.audio_for_gestures().upgrade()
            {
                audio.borrow_mut().stop(voice, 0.15);
            }
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(voice) = self.sting.take() {
                live.runtime.audio_mut().stop(voice, 0.15);
            }
        }
        // Winit drops a resize that comes while the activity is paused, as when the screen is split.
        #[cfg(target_os = "android")]
        {
            let size = display::drawable_size(window);
            if size != live.surface.size && !size.contains(&0) {
                live.discard_image();
                live.surface.resize(size, window);
            }
        }
        // A lost device draws nothing and cannot be revived. Stop with its message.
        live.surface.gpu.health.check()?;
        self.prove_quality();
        let Some(live) = &mut self.live else {
            return Ok(());
        };
        #[cfg(target_arch = "wasm32")]
        while let Some(shader) = crate::render::rejected() {
            log::error!("the browser refused a shader: {shader}");
            crate::assets::show_reload(
                "This browser cannot draw part of the picture. Reload, or try another browser.",
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        live.menu_visibility(self.occluded || self.window_status.minimized);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(timer) = &mut live.menu {
            timer.check(live.startup.stage())?;
            // Only the unconditional stage B job can report live progress.
            if counts_progress(&live.surface.gpu)
                && let Some(job) = &self.compiling
            {
                let finished = job.collector.counts().total();
                if finished > timer.finished {
                    timer.finished = finished;
                    timer.progress(live.startup.stage())?;
                }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(job) = &mut self.compiling
            && let Some((setup, renderer)) = job.poll(std::time::Instant::now)?
        {
            let since = job.since;
            self.compiling = None;
            live.restore_menu_setup(setup);
            live.install_scene(renderer)?;
            mark_renderer(&live.renderer, live.confirm.applied(), since);
        }
        #[cfg(not(target_arch = "wasm32"))]
        live.report_warmup();
        #[cfg(not(target_arch = "wasm32"))]
        if live.startup.stage() == super::startup::StartupStage::Warming
            && live.warmup.step(
                &live.surface,
                &mut live.runtime,
                &mut live.renderer,
                live.menu.as_mut(),
            )?
        {
            live.menu.as_ref().unwrap().check(live.startup.stage())?;
            // Before the game may draw, so it never takes a waiting model for a ready one.
            live.runtime.report_materials(&live.renderer);
            live.startup.stage_b_warm();
            super::startup::StageBHandoff::replay(&mut StageBHandoff {
                runtime: &mut live.runtime,
                surface: &live.surface,
                renderer: &mut live.renderer,
                startup: &mut live.startup,
            })?;
            live.prewarm_deferred();
        }
        #[cfg(not(target_arch = "wasm32"))]
        live.prepare_later();
        #[cfg(target_arch = "wasm32")]
        {
            use super::startup::StartupStage;

            if live.startup.stage() == StartupStage::B && !live.textures_ahead()? {
                // The next frame goes on with them.
            } else if live.startup.stage() == StartupStage::B
                && let Err(error) = live.build_stage_b()
            {
                let permanent = super::startup::startup_error_is_permanent(&error);
                if live.startup.stage_b_failed(&error, permanent) {
                    warn(&format!("renderer startup will retry: {error}"));
                    return Ok(());
                }
                return Err(error);
            }
            if live.startup.stage() == StartupStage::Warming
                && live.warm_gate.is_none()
                && live.renderer.prepare_pack_pipelines(
                    BACKGROUND_PIPELINES_PER_FRAME,
                    BACKGROUND_PIPELINE_BUDGET,
                )
            {
                super::marks::mark_counts(
                    "amper:pack-compiled",
                    live.renderer.pipeline_collector().counts(),
                );
                live.warm_gate = Some(WarmGate::new(&live.surface.gpu));
            }
            live.report_warmup();
            let warming = live.startup.stage() == StartupStage::Warming;
            let ready = warming
                && live.warm_gate.is_some()
                && crate::render::compiled()
                && live.renderer.prepare_pack_pipelines(
                    BACKGROUND_PIPELINES_PER_FRAME,
                    BACKGROUND_PIPELINE_BUDGET,
                );
            let elapsed = live
                .warm_gate
                .as_ref()
                .and_then(WarmGate::elapsed)
                .filter(|_| ready);
            if warming && (elapsed.is_some() || warmup_expired(live.warm_started.elapsed())) {
                if let Some(elapsed) = elapsed {
                    live.renderer
                        .pipeline_collector()
                        .record_warmup_wait(elapsed);
                } else if !std::mem::replace(&mut live.warm_warned, true) {
                    warn("Pipeline warmup exceeded 20 seconds. Continuing with stock materials.");
                }
                live.warm_gate = None;
                if let Some(display) = live.startup.take_display() {
                    self.start_mark.borrow_mut().replaced(Profile::of(&display));
                    // A deferred profile change rebuilds the renderer that will draw the
                    // first normal frame. Keep the gate shut until that renderer warms.
                    if live.apply_deferred(
                        window,
                        &mut self.traces.borrow_mut(),
                        display,
                        self.config.settings_key,
                    ) && !live.warm_rebuilt
                    {
                        // Give the replacement one fresh wait. Further edits cannot extend startup.
                        live.warm_rebuilt = true;
                        live.warm_started = Instant::now();
                        if !live.runtime.render_setup().has_pack_pipelines() {
                            live.warm_gate = Some(WarmGate::new(&live.surface.gpu));
                        }
                    } else {
                        live.open_warm_gate();
                    }
                } else {
                    live.open_warm_gate();
                }
                if live.startup.stage() == StartupStage::Warm {
                    live.prewarm_deferred();
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        if live.warm_gate.is_none()
            && let Some(size) = live.pending_resize.take()
        {
            live.acquired = None;
            live.surface.resize(size, window);
        }
        let scene_suppressed = live.startup.scene_suppressed();
        let minimized = self.occluded || live.surface.size.contains(&0);
        #[cfg(not(target_arch = "wasm32"))]
        let minimized = minimized || self.window_status.minimized;
        live.hidden = minimized;
        if minimized {
            live.discard_image();
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let display = live.confirm.applied();
            let wanted = if display.frame_cap_auto && self.phone {
                let now = self.rate_epoch.elapsed();
                #[cfg(any(target_os = "android", target_os = "ios"))]
                if self.power_poll.is_none_or(|at| now >= at) {
                    self.power_poll = Some(now + std::time::Duration::from_secs(2));
                    #[cfg(target_os = "android")]
                    {
                        use winit::platform::android::ActiveEventLoopExtAndroid;
                        self.spare_power =
                            amper_platform::android::spare_power(event_loop.android_app());
                    }
                    #[cfg(target_os = "ios")]
                    {
                        self.spare_power = amper_platform::ios::spare_power();
                    }
                }
                let cap = self.rate.cap(now, display.frame_cap, self.spare_power);
                self.still_menu.cap(now, cap)
            } else {
                display.frame_cap
            };
            let background = minimized || !self.focused && display.cap_unfocused;
            // A background frame is slow on purpose.
            self.rate_cap = if background { Some(30) } else { wanted };
            self.background = background;
            let refresh = self.window_status.refresh;
            let cap = frame_cap(
                wanted,
                background,
                live.surface.waits_for_display(),
                refresh,
            );
            let cap = if live.surface.playing() && !background {
                Some(60)
            } else {
                cap
            };
            self.limiter.set_cap(cap);
            if let Some(hz) = cap.map(f64::from).or(refresh) {
                self.traces.borrow_mut().set_target_hz(hz);
            }
            if let Some(wake) = self.limiter.coarse_wake() {
                // Warm-up runs before the limiter. Poll pending submissions between
                // capped menu draws without advancing simulation or presentation.
                let pending = live.warmup.pending.is_some();
                let wake = if pending && !minimized {
                    wake.min(Instant::now() + std::time::Duration::from_millis(2))
                } else {
                    wake
                };
                event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
                return Ok(());
            }
        }

        let deferred_acquire =
            cfg!(not(target_arch = "wasm32")) && live.surface.waits_for_display();
        #[cfg(all(test, target_os = "linux"))]
        let deferred_acquire = deferred_acquire && !menu_tests::acquire_in_frame();
        #[cfg(not(target_arch = "wasm32"))]
        let phase_start = Instant::now();
        #[cfg(target_arch = "wasm32")]
        let previously_presented = live
            .reported_pipelines
            .is_some_and(|stats| stats.first_presented);
        let mut presented = false;
        let startup = &mut live.startup;
        if live.runtime.debug_held() {
            let _ = live
                .surface
                .gpu
                .device
                .poll(crate::render::wgpu::PollType::Poll);
        }
        // Commit host text edits before sampling keys or dispatching a click
        // that can move focus away from the field they were typed into.
        let block_edits = self.intro_input.editing_blocked(live.surface.playing());
        #[cfg(target_arch = "wasm32")]
        if let Some(ime) = &mut live.ime {
            if block_edits {
                ime.discard_edits();
            } else {
                live.runtime.begin_web_input(ime);
            }
        }
        #[cfg(target_os = "ios")]
        if !block_edits {
            live.runtime.begin_ios_input();
        }
        let auto = live.confirm.applied().frame_cap_auto;
        live.runtime.watch_still_menu(self.phone && auto);
        live.runtime.frame(
            &mut live.clock,
            &mut self.traces.borrow_mut(),
            FrameOptions {
                applied_display: Some(live.confirm.applied()),
                script: None,
                recorder: None,
                ui_format: live.surface.format(),
                minimized,
                focused: self.focused,
                size: live.surface.size,
                scale_factor: display::window_scale(window) as f32,
                #[cfg(target_arch = "wasm32")]
                safe_area: live.safe_area,
                #[cfg(target_os = "ios")]
                safe_area: {
                    let [top, right, bottom, left] = amper_platform::ios::safe_area(window);
                    crate::ui::SafeArea {
                        top,
                        right,
                        bottom,
                        left,
                    }
                },
                #[cfg(target_os = "android")]
                safe_area: {
                    use winit::platform::android::ActiveEventLoopExtAndroid;
                    let [top, right, bottom, left] = self
                        .insets
                        .safe_area(event_loop.android_app(), window.scale_factor() as f32);
                    crate::ui::SafeArea {
                        top,
                        right,
                        bottom,
                        left,
                    }
                },
                #[cfg(not(any(
                    target_arch = "wasm32",
                    target_os = "ios",
                    target_os = "android"
                )))]
                safe_area: crate::ui::SafeArea::ZERO,
                draw_ui: true,
                native_resolution: false,
            },
            &mut (&mut live.surface, &mut live.renderer),
            |(surface, renderer), event| {
                // Asset polling can publish another replacement before acquisition
                // succeeds on the first warm frame.
                #[cfg(not(target_arch = "wasm32"))]
                if !live.first_scene_marked && redundant_menu_ready(startup, &event) {
                    return;
                }
                super::startup::route_asset_event(startup, event, |event| {
                    renderer.asset_event(&surface.gpu, event)
                });
            },
            |(surface, renderer), frame| {
                let texture = if deferred_acquire {
                    live.acquired.take()
                } else {
                    surface.acquire(window)?
                };
                match texture {
                    Some(texture) => {
                        let sample = if scene_suppressed {
                            surface.draw_first_frame(window, renderer, texture, frame)
                        } else {
                            #[cfg(not(target_arch = "wasm32"))]
                            if let Some(timer) = &live.menu {
                                timer.check(super::startup::StartupStage::Warm)?;
                            }
                            surface.draw(
                                window,
                                renderer,
                                texture,
                                frame,
                                #[cfg(not(target_arch = "wasm32"))]
                                || {
                                    if let Some(timer) = &live.menu {
                                        #[cfg(all(test, target_os = "linux"))]
                                        menu_tests::after_encode();
                                        timer.check(super::startup::StartupStage::Warm)?;
                                    }
                                    Ok(())
                                },
                            )
                        };
                        if let Ok(sample) = &sample {
                            presented = sample.presented;
                        }
                        sample
                    }
                    None => Ok(Default::default()),
                }
            },
        )?;
        #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
        if live
            .surface
            .recording
            .as_ref()
            .map(|r| r.done())
            .transpose()?
            .unwrap_or(false)
        {
            event_loop.exit();
            return Ok(());
        }
        if let Some(a) = &mut self.accessibility {
            a.sync(&mut live.runtime.ui);
        }
        // Stage A can present a loading frame before the scene renderer exists.
        #[cfg(target_arch = "wasm32")]
        if presented && !scene_suppressed {
            use crate::render::Preset;
            let tier = match live.renderer.preset() {
                Some(Preset::High) => "High",
                Some(Preset::Medium) => "Medium",
                Some(Preset::Mobile) => "Mobile",
                _ => "ui",
            };
            if live.reported_tier != Some(tier) {
                live.reported_tier = Some(tier);
                super::gpu::amper_graphics(tier);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !block_edits {
            live.runtime.sync_ime(window);
        }
        #[cfg(target_arch = "wasm32")]
        if let Some(ime) = &mut live.ime {
            if block_edits {
                ime.discard_edits();
            } else {
                live.runtime.sync_web_ime(ime);
            }
            // Release held keys when the text field loses the page; the next frame's
            // sync_page_focus tells the game.
            if let Some(focused) = ime.take_page_focus() {
                live.runtime.window_event(&WindowEvent::Focused(focused));
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if presented {
            super::timing::presented_frame();
        }
        #[cfg(not(target_arch = "wasm32"))]
        let first_present = presented && !live.first_present_marked;
        #[cfg(target_os = "windows")]
        if first_present {
            reveal(&mut self.hidden_since, window, self.open_maximized);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if first_present {
            live.first_present_marked = true;
            super::timing::mark("first-present", &pipeline_marks(&live.renderer));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if first_present {
            mark_gpu_memory("first-present", &live.surface.gpu);
            #[cfg(windows)]
            if let Some(cache) = &live.surface.gpu.shader_cache {
                let (hits, misses) = cache.stats();
                log::info!("DX12 shader cache at first present: hits={hits} misses={misses}");
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if presented && !scene_suppressed && !live.first_scene_marked {
            live.menu = None;
            live.first_scene_marked = true;
            if live.startup.staged() {
                // Use the ordinary end-of-frame dispatch exactly once.
                live.runtime.finish_menu_display();
                // Save once at exit, including pipelines created after the first scene.
                super::timing::mark(
                    "first-scene",
                    &format!(
                        "{} materials_left={}",
                        pipeline_marks(&live.renderer),
                        live.renderer.materials_left()
                    ),
                );
            } else {
                let started = Instant::now();
                match live.surface.gpu.save_pipeline_cache() {
                    Ok(Some(bytes)) => super::timing::mark(
                        "cache-save",
                        &format!(
                            "phase=first-present bytes={bytes} save_ms={:.3}",
                            started.elapsed().as_secs_f64() * 1000.0
                        ),
                    ),
                    Ok(None) => {}
                    Err(error) => warn(&format!("could not save pipeline cache: {error}")),
                }
            }
        }
        if presented {
            live.scene_drawn |= !scene_suppressed;
            live.presented();
        }
        let applied = Profile::of(live.confirm.applied());
        if presented
            && !scene_suppressed
            && applied == Profile::of(live.confirm.confirmed())
            && let Some(done) = self.start_mark.borrow_mut().presented(applied)
        {
            live.surface.gpu.queue.on_submitted_work_done(done);
        }
        #[cfg(target_arch = "wasm32")]
        {
            if presented && previously_presented && !scene_suppressed {
                live.renderer.prepare_background_pipelines(
                    BACKGROUND_PIPELINES_PER_FRAME,
                    BACKGROUND_PIPELINE_BUDGET,
                );
            }
            let stats = live.renderer.pipeline_collector().startup_stats();
            #[cfg(feature = "load-profile")]
            if presented && (!previously_presented || live.reported_pipelines != Some(stats)) {
                crate::assets::load_profile::present(stats.creation_ms);
                #[cfg(feature = "dev")]
                if !previously_presented {
                    web_sys::console::log_1(
                        &format!("Amper load {:?}", crate::load_profile()).into(),
                    );
                }
            }
            if live.reported_pipelines != Some(stats) {
                live.reported_pipelines = Some(stats);
                super::status::set_window_pipeline_stats(window, stats);
            }
            if presented && !previously_presented && !scene_suppressed {
                super::status::set_window_progress(window, None);
            }
        }
        if live.startup.finish_ui_frame(presented) {
            #[cfg(not(target_arch = "wasm32"))]
            {
                live.startup.begin_stage_b();
                let setup = live.take_menu_setup();
                let job = Compiling::start(
                    &live.surface,
                    crate::render::Warmup::Batched,
                    || setup,
                    live.confirm.applied(),
                )?;
                self.compiling = Some(job);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.limiter.record(phase_start, Instant::now());
            if self.phone {
                let now = self.rate_epoch.elapsed();
                self.rate.drew(now, self.rate_cap);
                let counts = !self.background && live.shows_large_scene();
                if self.large_scene.drew(now, self.rate_cap, counts) {
                    live.runtime.keep_usual_size();
                    self.rate.restart();
                }
                self.still_menu.drew(now, live.runtime.still_menu());
            }
            if live.runtime.debug_held() {
                event_loop.set_control_flow(ControlFlow::WaitUntil(
                    Instant::now() + std::time::Duration::from_millis(16),
                ));
            } else {
                event_loop.set_control_flow(ControlFlow::Poll);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(status) = live.surface.take_status() {
            live.runtime.shell_event(ShellEvent::Surface(status));
        }

        live.runtime.finish_models(
            &live.surface.gpu,
            &mut live.renderer,
            self.config.keep_model_pixels,
        );

        let changing = Profile::of(live.runtime.requested_display()) != applied;
        if changing {
            self.start_mark.borrow_mut().changing();
        }
        let quit = live.apply_requests(
            window,
            &mut self.traces.borrow_mut(),
            self.config.settings_key,
        );
        if changing {
            let changed = Profile::of(live.confirm.applied()) != applied;
            self.start_mark.borrow_mut().changed(changed);
        }
        if quit {
            event_loop.exit();
            return Ok(());
        }
        if let Err(error) = live.cursor.apply(
            window,
            &live.runtime.cursor_images,
            live.runtime
                .cursor_state(live.confirm.applied().window_mode != super::WindowMode::Windowed),
        ) {
            log::debug!("cursor presentation: {error}");
        }
        // FIFO can block here. The event loop dispatches input queued during that wait
        // before the next invocation samples input and draws into the held texture.
        if deferred_acquire
            && live.acquired.is_none()
            && live.surface.waits_for_display()
            && !minimized
        {
            live.acquired = live.surface.acquire(window)?;
        }
        Ok(())
    }

    /// Saves where the player left the window once it holds still, or at once when `closing`.
    #[cfg(not(target_arch = "wasm32"))]
    fn remember_place(&mut self, closing: bool) {
        let mut placement = self.placement.borrow_mut();
        if !placement.pending() || !closing && !placement.settled(Instant::now()) {
            return;
        }
        let (Some(live), Some(window)) = (&mut self.live, &self.window) else {
            return;
        };
        // Minimized, or showing a display the player has not kept: look again later.
        if self.window_status.minimized
            || live.runtime.menu_display.is_some()
            || live.confirm.on_trial()
            || live.confirm.recovering()
            || live.window_size.waiting()
        {
            return;
        }
        live.window_size.rested();
        let display = live.confirm.applied();
        if crate::mobile::detect()
            || display.window_mode != super::WindowMode::Windowed
            || window.fullscreen().is_some()
        {
            placement.skip();
            return;
        }
        let position = window.outer_position().ok().map(Into::into);
        let chosen = self
            .window_session
            .as_ref()
            .expect("open window")
            .borrow()
            .confirmed
            .chosen_display(display);
        if placement.record(
            display,
            chosen.resolution.map(|mode| [mode.width, mode.height]),
            window.inner_size().into(),
            position,
            window.is_maximized(),
        ) && let Err(error) = placement.save(self.config.settings_key)
        {
            warn(&format!("could not save the window's place: {error}"));
        }
    }

    /// Creates a window from the config, with the title and canvas the shell knows.
    fn create_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        requested: &DisplaySettings,
    ) -> Result<Arc<Window>, Error> {
        let window = Arc::new(event_loop.create_window(attributes(&self.config, requested)?)?);
        self.occluded = false;
        #[cfg(target_os = "ios")]
        amper_platform::ios::attach_startup_window(
            &window,
            self.config.intro == crate::Intro::Amperhall,
        );
        #[cfg(target_arch = "wasm32")]
        super::status::set_window_status(&window, "starting");
        #[cfg(target_os = "windows")]
        super::start_mark::watch_window(&window);
        self.accessibility = Some(crate::ui::accessibility::Bridge::new(event_loop, &window));
        #[cfg(not(any(target_os = "windows", target_arch = "wasm32")))]
        window.set_visible(true);
        // On Windows it opens hidden and `reveal` shows it.
        #[cfg(not(any(target_os = "windows", target_arch = "wasm32")))]
        super::timing::mark("window", "");
        Ok(window)
    }

    /// Builds the surface for `window`; [`App::frame`] activates the game once it is ready.
    fn start_surface(&mut self, event_loop: &ActiveEventLoop, window: Arc<Window>) {
        let Some(settings) = self.settings.as_mut() else {
            return;
        };
        let saved_display = self.saved_display;
        #[cfg(not(target_arch = "wasm32"))]
        let cache_policy =
            super::gpu::CachePolicy::from_settings(settings, self.config.settings_key);
        #[cfg(target_arch = "wasm32")]
        let cache_policy = None;
        // Browser startup outlives this borrow. Native startup runs inline and
        // applies the adapter's preset directly to the settings passed to the game.
        #[cfg(target_arch = "wasm32")]
        let mut settings = settings.display.clone();
        #[cfg(not(target_arch = "wasm32"))]
        let settings = &mut settings.display;
        let descriptor = display::descriptor(event_loop);
        self.window = Some(Arc::clone(&window));
        self.surface_requested = true;
        // Before the surface makes the context, which can be lost while the device is made.
        #[cfg(target_arch = "wasm32")]
        match ContextLoss::new(&window) {
            Ok(loss) => self.context_loss = Some(loss),
            Err(error) => {
                *self.pending.borrow_mut() = Some(Err(error));
                window.request_redraw();
                return;
            }
        }
        #[cfg(target_arch = "wasm32")]
        let proxy = self.present_proxy.clone();
        let pending = Rc::clone(&self.pending);
        #[cfg(target_arch = "wasm32")]
        let start_mark = Rc::clone(&self.start_mark);
        #[cfg(not(target_arch = "wasm32"))]
        self.start_mark.borrow_mut().renderer(Profile::of(settings));
        let init = async move {
            #[cfg(target_arch = "wasm32")]
            Start::begin(&start_mark).await;
            #[cfg(target_arch = "wasm32")]
            let settings = &mut settings;
            let surface =
                amper_client_core::heap_scope!(async Wgpu, SurfaceGpu::new(descriptor, Arc::clone(&window), settings, saved_display, cache_policy)).await;
            #[cfg(target_arch = "wasm32")]
            let surface = {
                let mut surface = surface;
                if let Ok(surface) = &mut surface {
                    surface.set_present_notifier(proxy);
                }
                surface
            };
            *pending.borrow_mut() = Some(surface);
            window.request_redraw();
        };
        #[cfg(not(target_arch = "wasm32"))]
        pollster::block_on(init);
        #[cfg(target_arch = "wasm32")]
        {
            event_loop.set_control_flow(ControlFlow::Wait);
            // Detached startup cannot return a panic to the JS module initializer.
            // Keep the application's diagnostics and install at most once per module.
            static HOOK: std::sync::Once = std::sync::Once::new();
            HOOK.call_once(|| {
                let previous = std::panic::take_hook();
                std::panic::set_hook(Box::new(move |info| {
                    super::gpu::amper_graphics("startup-panic");
                    super::start_mark::panicked();
                    previous(info);
                }));
            });
            wasm_bindgen_futures::spawn_local(init);
        }
    }

    /// Resumes the live game after a suspend without re-running initialization: makes a window
    /// where the platform took the old one, recreates the surface, restores audio and the frame
    /// clock, then calls the game's resume hook.
    fn resume_live(&mut self, event_loop: &ActiveEventLoop) {
        if self.live.is_none() {
            return;
        }
        if self.window.is_none() {
            let requested = self
                .live
                .as_mut()
                .expect("live")
                .runtime
                .settings_mut()
                .display
                .clone();
            let window = match self.create_window(event_loop, &requested) {
                Ok(window) => window,
                Err(error) => {
                    self.fail(event_loop, error);
                    return;
                }
            };
            // A fresh window is not fullscreen or at the saved size until the mode is applied.
            let fitted = {
                let live = self.live.as_mut().expect("live");
                let applied = display::apply_window_mode(
                    &window,
                    &requested,
                    live.runtime.display_mut(),
                    #[cfg(target_arch = "wasm32")]
                    &self.fullscreen,
                    None,
                );
                #[cfg(not(target_arch = "wasm32"))]
                let (applied, _) = applied;
                applied
            };
            if fitted.display != requested {
                self.live
                    .as_mut()
                    .expect("live")
                    .runtime
                    .settings_mut()
                    .display = fitted.display;
            }
            self.window = Some(window);
        }
        let Some(window) = self.window.clone() else {
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        self.window_status.update(&window);
        let resumed = {
            let live = self.live.as_mut().expect("live");
            live.window = Arc::clone(&window);
            #[cfg(not(target_arch = "wasm32"))]
            {
                let focused = self.missed_focus.unwrap_or(self.focused);
                live.runtime.window_event(&WindowEvent::Focused(focused));
                // Before the sound comes back, not with the next frame.
                live.runtime.apply_audio_focus(focused);
            }
            live.confirm.shown_again(Instant::now());
            self.lifecycle.resume(live)
        };
        #[cfg(target_os = "ios")]
        {
            amper_platform::ios::fit_layers(&window);
            amper_platform::ios::log_geometry(&window, "resumed");
        }
        match resumed {
            Ok(_) => {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(focused) = self.missed_focus.take()
                    && focused != self.focused
                {
                    self.set_focused(focused);
                }
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(live) = &mut self.live {
                    live.menu_visibility(self.occluded || self.window_status.minimized);
                }
                window.request_redraw();
            }
            Err(error) => self.fail(event_loop, error),
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn deliver_present(&mut self, result: PresentResult) {
        let window = self.window.clone();
        let Some(live) = &mut self.live else {
            return;
        };
        if !live.surface.accept_present(&result) {
            return;
        }
        let status = match result.outcome {
            PresentOutcome::Decided(PresentStatus::Presenting) => SurfaceStatus::Presenting,
            PresentOutcome::Decided(PresentStatus::NotPresenting) => SurfaceStatus::NotPresenting,
            PresentOutcome::Unchecked => SurfaceStatus::Unchecked,
            PresentOutcome::Failed(message) => {
                log::warn!("client shell: present check skipped: {message}");
                SurfaceStatus::Unchecked
            }
        };
        let changed = live.surface_status != Some(status);
        live.surface_status = Some(status);
        if let Some(window) = &window {
            super::status::set_window_status(window, status.attribute());
        }
        if status == SurfaceStatus::NotPresenting {
            let message = "client shell: the canvas renders but the browser never presents it; \
                           in headless Chrome pass --enable-unsafe-webgpu \
                           --enable-features=Vulkan --use-vulkan=swiftshader --use-angle=swiftshader";
            log::error!("{message}");
            warn(message);
        }
        if changed {
            live.runtime.shell_event(ShellEvent::Surface(status));
        }
    }
}

impl<G: Game, F: FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static> ApplicationHandler<Wake>
    for App<G, F>
{
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.lifecycle.is_stopped() {
            return;
        }
        self.start_mark.borrow_mut().set_foreground(page_shows());
        // A resume after a suspend rebuilds the surface and never re-runs game init.
        if self.lifecycle.is_suspended() {
            self.resume_live(event_loop);
            return;
        }
        // Winit may resume again without a suspend, and a browser page can be restored from the
        // back/forward cache while it still runs. Neither needs anything.
        if self.live.is_some() {
            return;
        }
        // Android took the window with the suspend, also while startup still warms the renderer.
        #[cfg(target_os = "android")]
        if self.window.is_none()
            && let Some(display) = self.started.as_ref().map(|s| s.confirmed.clone())
        {
            match self.create_window(event_loop, &display) {
                Ok(window) => {
                    self.window = Some(window);
                }
                Err(error) => {
                    self.fail(event_loop, error);
                    return;
                }
            }
        }
        if let Some(started) = &mut self.started
            && let Some(window) = &self.window
        {
            if self.surface_requested {
                return;
            }
            // Time in the background is not a stalled GPU.
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(warming) = &mut self.warming
                && warming.batches.submitted.is_some()
            {
                warming.batches.submitted = Some(std::time::Instant::now());
            }
            if let Err(error) = started.surface.restore(window) {
                self.fail(event_loop, error);
            } else {
                // Without an intro there has been no frame to apply focus yet.
                started.runtime.apply_audio_focus(self.focused);
                resume_start(&mut started.runtime, &mut self.surface_requested);
                window.request_redraw();
            }
            return;
        }
        if let Some(window) = self.window.clone() {
            // A suspend before the game started dropped the surface request; make it again for
            // the window that is here now.
            if !self.surface_requested {
                #[cfg(target_os = "ios")]
                if self.pending.borrow().is_some() {
                    self.surface_requested = true;
                    window.request_redraw();
                    return;
                }
                self.start_surface(event_loop, window);
            }
            return;
        }
        let Some(requested) = self
            .settings
            .as_ref()
            .map(|settings| settings.display.clone())
        else {
            return;
        };
        let window = match self.create_window(event_loop, &requested) {
            Ok(window) => window,
            Err(error) => {
                self.fail(event_loop, error);
                return;
            }
        };
        #[cfg(target_os = "windows")]
        {
            self.hidden_since = Some(Instant::now());
        }
        // Fit the saved mode to the live outputs before the surface exists.
        let mut status = DisplayStatus::default();
        let fitted = display::apply_window_mode(
            &window,
            &requested,
            &mut status,
            #[cfg(target_arch = "wasm32")]
            &self.fullscreen,
            #[cfg(target_arch = "wasm32")]
            None,
            #[cfg(not(target_arch = "wasm32"))]
            self.placement.borrow().place(),
        );
        #[cfg(not(target_arch = "wasm32"))]
        let (fitted, placed) = fitted;
        let settings = self.settings.as_mut().expect("initial settings");
        let session = WindowSession::open(self.config.settings_key, &requested, &fitted.display);
        settings.display = fitted.display.clone();
        // The file gets the name and index of the chosen output, but never a substitute for it.
        let save_output = session.borrow().confirmed.chosen_display(&fitted.display) != requested;
        self.window_session = Some(session);
        self.hold_stored_quality();
        let settings = fitted.display.clone();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.window_size.request(&settings, Instant::now());
            self.window_size.placed(placed.as_ref());
            if settings
                .monitor
                .is_some_and(|index| index >= status.outputs.len())
            {
                self.placement.borrow_mut().opened_elsewhere(Instant::now());
            }
            let maximized = placed.is_some_and(|place| place.maximized);
            #[cfg(target_os = "windows")]
            {
                self.open_maximized = maximized;
            }
            #[cfg(not(target_os = "windows"))]
            if maximized {
                window.set_maximized(true);
            }
        }
        status.applied = Some(DisplayApplied::new(
            &fitted,
            settings.present_mode,
            display::drawable_size(&window),
        ));
        self.display_status = Some(status);
        #[cfg(not(target_arch = "wasm32"))]
        self.window_status.update(&window);
        self.start_surface(event_loop, window);
        // A first-run window correction must not persist High before the native
        // adapter has selected the initial quality.
        if save_output
            && let Some(settings) = &self.settings
            && let Err(error) = settings.save(self.config.settings_key)
        {
            warn(&format!("could not save settings: {error}"));
        }
    }

    fn memory_warning(&mut self, _: &ActiveEventLoop) {
        if self.lifecycle.is_stopped() {
            return;
        }
        if let Some(live) = &mut self.live {
            // The event loop never delivers this while a frame is being recorded.
            live.runtime
                .release_graphics_memory(&live.surface.gpu, &mut live.renderer);
            live.runtime.memory_warning();
            live.save_if_asked(self.config.settings_key);
        } else if let Some(started) = &mut self.started {
            started.runtime.memory_warning();
            save_if_asked(
                &mut started.runtime,
                &started.confirmed,
                self.config.settings_key,
            );
        }
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "ios")]
        super::timing::mark("suspended", "");
        self.start_mark.borrow_mut().set_foreground(false);
        self.intro_input.interrupt();
        if let Some(live) = &mut self.live {
            #[cfg(not(target_arch = "wasm32"))]
            live.menu_visibility(true);
            // UIKit can interrupt a gesture without delivering its final touch.
            #[cfg(target_os = "ios")]
            live.runtime.window_event(&WindowEvent::Focused(false));
            // Android destroys the surface on suspend, so it goes. iOS keeps its view and Metal
            // layer while the app is inactive or in the background; the client only stops
            // drawing, and a new surface would add a second layer. A page entering the
            // back/forward cache keeps its canvas.
            let release_surface = !cfg!(any(target_arch = "wasm32", target_os = "ios"));
            if !self.lifecycle.suspend(live, release_surface) {
                return;
            }
            // The next frame would save, but the platform may end the app before it comes.
            live.save_if_asked(self.config.settings_key);
            #[cfg(target_os = "android")]
            {
                // The surface is gone with the window; the resume creates a new one.
                self.window = None;
            }
        } else {
            // The game does not draw yet. A native platform that takes the window away
            // never lets the half-made surface be used, so drop the request and make it again
            // for the window that comes back. The browser's canvas survives, so its pending
            // surface is left alone.
            if let Some(started) = &mut self.started {
                started
                    .surface
                    .stop_presenting(!cfg!(any(target_os = "ios", target_arch = "wasm32")));
                suspend_start(
                    &mut started.runtime,
                    &started.confirmed,
                    self.config.settings_key,
                    &mut self.surface_requested,
                );
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                #[cfg(not(target_os = "ios"))]
                {
                    *self.pending.borrow_mut() = None;
                }
                self.surface_requested = false;
                #[cfg(target_os = "android")]
                {
                    self.window = None;
                }
            }
        }
        // Nothing wakes the loop until the platform resumes the app.
        event_loop.set_control_flow(ControlFlow::Wait);
    }

    #[cfg(feature = "dev")]
    fn device_event(
        &mut self,
        _: &ActiveEventLoop,
        _: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        if let winit::event::DeviceEvent::MouseMotion { delta } = event
            && let Some(live) = &mut self.live
            && live.runtime.game.dev_freelook()
            && self
                .window
                .as_ref()
                .is_some_and(|window| window.has_focus())
        {
            live.runtime
                .game
                .dev_motion(glam::Vec2::new(delta.0 as f32, delta.1 as f32));
        }
    }
    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))] mut event: WindowEvent,
    ) {
        if self.lifecycle.is_stopped() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let WindowEvent::Focused(focused) = event
            && (self.lifecycle.is_suspended() || self.window.is_none())
        {
            self.focus_while_away(focused);
        }
        let Some(window) = self
            .window
            .as_ref()
            .filter(|window| window.id() == id)
            .cloned()
        else {
            return;
        };
        // Every other event may change what is shown, so a still menu answers it at once.
        if !matches!(event, WindowEvent::RedrawRequested) {
            self.still_menu.woke();
        }
        #[cfg(target_arch = "wasm32")]
        shrink_event(&window, &mut event);
        let covered = self.config.intro == crate::Intro::Amperhall
            && self.live.as_ref().is_none_or(|live| live.surface.playing())
            && self
                .started
                .as_ref()
                .is_none_or(|started| started.surface.playing());
        if let Some(press) = self.intro_input.intercept(&event, covered) {
            if press && !self.lifecycle.is_suspended() {
                let source = match event {
                    WindowEvent::KeyboardInput { .. } => "key",
                    WindowEvent::Touch(_) => "touch",
                    WindowEvent::MouseInput { .. } => "mouse",
                    _ => "other",
                };
                request_skip(&mut self.skip_intro, source);
            }
            #[cfg(not(target_arch = "wasm32"))]
            if self.skip_intro
                && let Some(started) = &mut self.started
                && let Some(voice) = self.sting.take()
            {
                started.runtime.audio_mut().stop(voice, 0.15);
            }
            return;
        }
        if let Some(a) = &mut self.accessibility {
            a.event(&window, &event);
        }
        // This event comes when the app is already suspended, so it has to be read before the
        // check below. Suspending alone is too early: a password manager's sheet does it too.
        #[cfg(target_os = "ios")]
        if matches!(event, WindowEvent::Occluded(true))
            && let Some(live) = &mut self.live
        {
            live.runtime.leave_ios_input();
        }
        if let WindowEvent::Occluded(occluded) = event {
            self.occluded = occluded;
        }
        // A backgrounded app has no surface to resize or draw into; the resume reads the window
        // size back. A close asked for while suspended still ends the app.
        if self.lifecycle.is_suspended() && !matches!(event, WindowEvent::CloseRequested) {
            return;
        }
        // The canvas blurs when the text input takes the keyboard; the page keeps focus.
        #[cfg(target_arch = "wasm32")]
        if matches!(event, WindowEvent::Focused(false))
            && self
                .live
                .as_ref()
                .and_then(|live| live.ime.as_ref())
                .is_some_and(crate::ui::WebIme::has_focus)
        {
            return;
        }
        if let Some(live) = &mut self.live {
            if matches!(event, WindowEvent::Touch(_)) {
                live.runtime
                    .set_touch_scale(display::window_scale(&window) as f32);
            }
            live.runtime.window_event(&event);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::Focused(_)
                | WindowEvent::Occluded(_)
        ) {
            self.window_status.update(&window);
            // Players end a window they do not see for reasons of their own.
            let shows = !self.occluded && !self.window_status.minimized;
            self.start_mark.borrow_mut().set_foreground(shows);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_)) {
            self.placement.borrow_mut().touched(Instant::now());
        }
        // Outputs can change while the game is in the background. The mode lists are kept
        // while the outputs are the same ones.
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(
            event,
            WindowEvent::Focused(true) | WindowEvent::ScaleFactorChanged { .. }
        ) && let Some(live) = &mut self.live
        {
            display::refresh_outputs(&window, live.runtime.display_mut());
            if live.rollback.is_some() {
                live.confirm
                    .outputs_refreshed(&live.runtime.display_mut().outputs, Instant::now());
            }
        }
        // Placement only identifies Auto's current output. A move never proves loss.
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::Focused(true)
                | WindowEvent::ScaleFactorChanged { .. }
        ) && let Some(live) = &mut self.live
            && live.rollback.is_some()
            && let Some(current) = window.current_monitor()
        {
            let outputs = &live.runtime.display_mut().outputs;
            let pos = current.position();
            let name = current.name();
            if let Some(index) = outputs
                .iter()
                .position(|o| o.position == [pos.x, pos.y] && o.name == name)
            {
                live.confirm.moved_to(index, outputs);
            }
        }
        // A windowed resolution is physical pixels: keep them when the scale factor changes.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let window_size = match &mut self.live {
                Some(live) => &mut live.window_size,
                None => &mut self.window_size,
            };
            match &mut event {
                WindowEvent::ScaleFactorChanged {
                    inner_size_writer, ..
                } => {
                    if let Some([width, height]) =
                        window_size.scale_changed(window.is_maximized(), Instant::now())
                        && let Err(error) = inner_size_writer
                            .request_inner_size(winit::dpi::PhysicalSize::new(width, height))
                    {
                        warn(&format!("could not keep the window size: {error}"));
                    }
                }
                WindowEvent::Resized(size) => window_size.resized((*size).into()),
                _ => {}
            }
        }
        match event {
            WindowEvent::CloseRequested => {
                if let Some(live) = &mut self.live {
                    live.runtime.shell_event(ShellEvent::CloseRequested);
                    if !live.runtime.game.allow_close() {
                        window.request_redraw();
                        return;
                    }
                    live.apply_requests(
                        &window,
                        &mut self.traces.borrow_mut(),
                        self.config.settings_key,
                    );
                } else if let Some(started) = &mut self.started {
                    started.runtime.shell_event(ShellEvent::CloseRequested);
                    let allowed = started.runtime.game.allow_close();
                    save_if_asked(
                        &mut started.runtime,
                        &started.confirmed,
                        self.config.settings_key,
                    );
                    if !allowed {
                        window.request_redraw();
                        return;
                    }
                }
                event_loop.exit();
            }
            // On the web this is the canvas's focus, which moves to the page's own controls.
            #[cfg(target_arch = "wasm32")]
            WindowEvent::Focused(_) => self.sync_page_focus(),
            #[cfg(not(target_arch = "wasm32"))]
            WindowEvent::Focused(focused) => self.set_focused(focused),
            WindowEvent::Occluded(occluded) => {
                if occluded && let Some(live) = &mut self.live {
                    live.discard_image();
                }
            }
            WindowEvent::Resized(size) => {
                #[cfg(target_os = "ios")]
                {
                    amper_platform::ios::fit_layers(&window);
                    amper_platform::ios::log_geometry(&window, "resized");
                }
                if let Some(live) = &mut self.live {
                    // The size can be the old one, so `resize` below may not configure.
                    live.discard_image();
                    // A rotation arrives as a resize with the dimensions swapped, and the
                    // browser's insets usually change with it.
                    #[cfg(target_arch = "wasm32")]
                    {
                        live.safe_area = page_safe_area(&window);
                    }
                    #[cfg(target_arch = "wasm32")]
                    if live.warm_gate.is_some() {
                        live.pending_resize = Some(size.into());
                        return;
                    }
                    live.surface.resize(size.into(), &window);
                }
            }
            #[cfg(target_arch = "wasm32")]
            WindowEvent::RedrawRequested => {
                let now = self.rate_epoch.elapsed();
                if let Some(live) = &self.live {
                    let display = live.confirm.applied();
                    let cap = if live.surface.playing() {
                        Some(60)
                    } else if display.frame_cap_auto && self.phone {
                        let cap = self.rate.cap(now, display.frame_cap, false);
                        self.still_menu.cap(now, cap)
                    } else {
                        display.frame_cap
                    };
                    self.rate_cap = cap;
                    self.pacer.set_cap(cap);
                }
                if !self.pacer.due(now) {
                    // This refresh is not due: skip the draw and ask for the next one. A
                    // browser frame cap skips callbacks; it never blocks the page.
                    window.request_redraw();
                    return;
                }
                match self.frame(event_loop, &window) {
                    Ok(()) if self.live.is_some() => {
                        self.pacer.drew(now);
                        if self.phone
                            && let Some(live) = &mut self.live
                        {
                            self.rate.drew(now, self.rate_cap);
                            let counts = live.shows_large_scene();
                            if self.large_scene.drew(now, self.rate_cap, counts) {
                                live.runtime.keep_usual_size();
                                self.rate.restart();
                            }
                            self.still_menu.drew(now, live.runtime.still_menu());
                        }
                        window.request_redraw();
                    }
                    Ok(()) => {}
                    Err(error) => self.fail(event_loop, error),
                }
            }
            _ => {}
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(live) = &mut self.live {
            live.menu_visibility(
                self.lifecycle.is_suspended() || self.occluded || self.window_status.minimized,
            );
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: Wake) {
        match event {
            Wake::Visibility => {
                self.sync_page_focus();
                let shows = page_shows();
                self.start_mark.borrow_mut().set_foreground(shows);
                if let Some(live) = &mut self.live {
                    // This comes with each change of focus too. Only a return counts.
                    if shows && std::mem::take(&mut live.hidden) {
                        live.confirm.shown_again(Instant::now());
                    }
                    live.hidden = !shows;
                    live.runtime.poll_platform(&mut live.clock);
                    // A hidden page draws no frame, and the browser may drop it.
                    live.save_if_asked(self.config.settings_key);
                } else if let Some(started) = &mut self.started {
                    // The frame clock is created when the renderer is ready.
                    started.runtime.poll_platform(&mut Clock::real());
                    save_if_asked(
                        &mut started.runtime,
                        &started.confirmed,
                        self.config.settings_key,
                    );
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            Wake::Present(result) => self.deliver_present(result),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if !self.lifecycle.draws() {
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }
        if !event_loop.exiting()
            && self.surface_requested
            && let Some(window) = self.window.clone()
            && let Err(error) = self.frame(event_loop, &window)
        {
            self.fail(event_loop, error);
        }
        self.remember_place(false);
        #[cfg(all(test, target_os = "linux"))]
        if (self.live.is_some() || menu_tests::starting()) && !event_loop.exiting() {
            menu_tests::drive(self, event_loop);
        }
    }

    /// The page is closing or going to another address for good. The browser says so only here,
    /// and the game gets the same last chance to save as when the app is put away.
    #[cfg(target_arch = "wasm32")]
    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.suspended(event_loop);
        self.start_mark.borrow_mut().end();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.start_mark.borrow_mut().end();
        // The system ended the app without closing the window: Quit in the macOS menu or Dock.
        // The game cannot refuse it, but it hears of it and what it asks to save is saved.
        if !event_loop.exiting()
            && self.error.is_none()
            && !crate::mobile::detect()
            && let Some(live) = &mut self.live
        {
            live.runtime.shell_event(ShellEvent::CloseRequested);
            live.save_if_asked(self.config.settings_key);
        }
        self.remember_place(true);
        if let Some(live) = &self.live
            && live.runtime.debug_connected()
        {
            let _ = live
                .surface
                .gpu
                .device
                .poll(crate::render::wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: Some(std::time::Duration::from_millis(250)),
                });
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.error.is_none()
            && let Some(live) = &self.live
            && live.startup.rebuild_allowed()
        {
            #[cfg(all(test, target_os = "linux"))]
            menu_tests::CACHE_EXPORTS.set(menu_tests::CACHE_EXPORTS.get() + 1);
            let started = Instant::now();
            match live.surface.gpu.save_pipeline_cache() {
                Ok(Some(bytes)) => super::timing::mark(
                    "cache-save",
                    &format!(
                        "phase=exit bytes={bytes} save_ms={:.3}",
                        started.elapsed().as_secs_f64() * 1000.0
                    ),
                ),
                Ok(None) => {}
                Err(error) => warn(&format!("could not save pipeline cache: {error}")),
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(live) = &self.live {
            let memory = mark_gpu_memory("exit", &live.surface.gpu);
            self.traces.borrow_mut().set_gpu_memory(memory);
        }
        let traces = self.traces.borrow();
        if !traces.rows().is_empty()
            && let Err(error) = traces.save(std::path::Path::new(".scratch/frame-trace"))
        {
            warn(&format!("could not save frame trace: {error}"));
        }
    }
}

/// How many of the largest blocks and resources a GPU memory line names.
#[cfg(not(target_arch = "wasm32"))]
const GPU_MEMORY_TOP: usize = 8;

/// Prints what the GPU allocator holds as an `amper:gpu-memory` line, where the backend reports it.
#[cfg(not(target_arch = "wasm32"))]
fn mark_gpu_memory(
    phase: &str,
    gpu: &super::gpu::GpuDevice,
) -> Option<crate::gpu_memory::GpuMemory> {
    let memory = crate::gpu_memory::GpuMemory::read(&gpu.device, GPU_MEMORY_TOP)?;
    super::timing::mark("gpu-memory", &format!("phase={phase} {}", memory.line()));
    Some(memory)
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct WindowStatus {
    minimized: bool,
    refresh: Option<f64>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WindowStatus {
    fn update(&mut self, window: &Window) {
        self.minimized = window.is_minimized().unwrap_or(false);
        self.refresh = window
            .current_monitor()
            .and_then(|monitor| monitor.refresh_rate_millihertz())
            .map(|rate| f64::from(rate) / 1_000.0);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn frame_cap(cap: Option<u32>, background: bool, fifo: bool, refresh: Option<f64>) -> Option<u32> {
    if background {
        Some(cap.unwrap_or(30).min(30))
    } else {
        cap.filter(|&cap| !fifo || refresh.is_none_or(|hz| f64::from(cap) + 0.5 < hz))
    }
}

/// Whether the app is in front. A browser may start a page in a tab that is hidden.
fn page_shows() -> bool {
    #[cfg(target_arch = "wasm32")]
    return web_sys::window()
        .and_then(|window| window.document())
        .is_none_or(|document| !document.hidden());
    #[cfg(not(target_arch = "wasm32"))]
    true
}

pub(crate) enum Wake {
    #[cfg(target_arch = "wasm32")]
    Visibility,
    #[cfg(target_arch = "wasm32")]
    Present(PresentResult),
}

#[cfg(target_arch = "wasm32")]
struct VisibilityWake {
    document: web_sys::Document,
    callback: wasm_bindgen::closure::Closure<dyn FnMut()>,
}

#[cfg(target_arch = "wasm32")]
impl VisibilityWake {
    fn new(proxy: winit::event_loop::EventLoopProxy<Wake>) -> Result<Self, Error> {
        use wasm_bindgen::{JsCast, closure::Closure};
        let document = web_sys::window()
            .and_then(|window| window.document())
            .ok_or("missing document")?;
        let callback = Closure::new(move || {
            let _ = proxy.send_event(Wake::Visibility);
        });
        document
            .add_event_listener_with_callback("visibilitychange", callback.as_ref().unchecked_ref())
            .map_err(|error| format!("registering visibility listener: {error:?}"))?;
        let wake = Self { document, callback };
        // A text field or an accessible control may own focus instead of the canvas.
        if let Some(window) = web_sys::window() {
            for name in ["focus", "blur"] {
                window
                    .add_event_listener_with_callback(name, wake.callback.as_ref().unchecked_ref())
                    .map_err(|error| format!("registering page focus listener: {error:?}"))?;
            }
        }
        Ok(wake)
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for VisibilityWake {
    fn drop(&mut self) {
        use wasm_bindgen::JsCast;
        if let Some(window) = web_sys::window() {
            for name in ["focus", "blur"] {
                let _ = window.remove_event_listener_with_callback(
                    name,
                    self.callback.as_ref().unchecked_ref(),
                );
            }
        }
        let _ = self.document.remove_event_listener_with_callback(
            "visibilitychange",
            self.callback.as_ref().unchecked_ref(),
        );
    }
}

/// Reports a WebGL context the browser took away, after a driver reset or for want of memory. The
/// next frame then fails like any other lost device. A context given back would come without its
/// buffers, textures and programs, so the shell does not ask for it.
#[cfg(target_arch = "wasm32")]
struct ContextLoss {
    state: Rc<super::gpu::ContextState>,
    canvas: web_sys::HtmlCanvasElement,
    callback: wasm_bindgen::closure::Closure<dyn FnMut()>,
}

#[cfg(target_arch = "wasm32")]
impl ContextLoss {
    const EVENT: &str = "webglcontextlost";

    fn new(window: &Arc<Window>) -> Result<Self, Error> {
        use wasm_bindgen::{JsCast, closure::Closure};
        use winit::platform::web::WindowExtWebSys;

        let canvas = window.canvas().ok_or("missing application canvas")?;
        let state = Rc::<super::gpu::ContextState>::default();
        let (window, lost) = (Arc::clone(window), Rc::clone(&state));
        let callback = Closure::new(move || {
            lost.lose();
            window.request_redraw();
        });
        canvas
            .add_event_listener_with_callback(Self::EVENT, callback.as_ref().unchecked_ref())
            .map_err(|error| format!("registering context listener: {error:?}"))?;
        Ok(Self {
            state,
            canvas,
            callback,
        })
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for ContextLoss {
    fn drop(&mut self) {
        use wasm_bindgen::JsCast;
        let _ = self.canvas.remove_event_listener_with_callback(
            Self::EVENT,
            self.callback.as_ref().unchecked_ref(),
        );
    }
}

#[cfg(target_arch = "wasm32")]
struct WebGestures {
    fullscreen: Rc<super::fullscreen::Fullscreen>,
    /// Each element the callback listens on, with the event name.
    listening: Vec<(web_sys::EventTarget, &'static str)>,
    callback: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::Event)>,
}

#[cfg(target_arch = "wasm32")]
impl WebGestures {
    // Winit cancels pointerdown, which suppresses the compatibility mousedown event.
    const EVENTS: [&str; 5] = ["keydown", "pointerdown", "pointerup", "touchend", "click"];

    fn new(
        window: &Window,
        audio: std::rc::Weak<RefCell<crate::audio::Audio>>,
        fullscreen: Rc<super::fullscreen::Fullscreen>,
    ) -> Result<Self, Error> {
        use wasm_bindgen::closure::Closure;
        use winit::platform::web::WindowExtWebSys;

        let canvas = window.canvas().ok_or("missing application canvas")?;
        let target = canvas.clone();
        let pending = Rc::clone(&fullscreen);
        let mut marked = false;
        let callback = Closure::new(move |event: web_sys::Event| {
            if !event.is_trusted() {
                return;
            }
            let field = |name: &str| {
                js_sys::Reflect::get(&event, &name.into())
                    .ok()
                    .and_then(|value| value.as_string())
            };
            let (key, pointer) = (field("key"), field("pointerType"));
            if !super::gesture::counts(&event.type_(), key.as_deref(), pointer.as_deref()) {
                return;
            }
            // Fullscreen is asked for once, so not in an event this browser grants nothing for.
            if user_active() != Some(false) {
                pending.activate(&target);
            }
            if let Some(audio) = audio.upgrade()
                && let Ok(mut audio) = audio.try_borrow_mut()
            {
                match audio.unlock() {
                    Ok(()) if !marked => {
                        super::marks::mark("amper:audio-unlock");
                        marked = true;
                    }
                    Ok(()) => {}
                    Err(error) => warn(&format!("could not unlock audio: {error}")),
                }
            }
        });
        let mut gestures = Self {
            fullscreen,
            listening: Vec::new(),
            callback,
        };
        for event in Self::EVENTS {
            gestures.listen(&canvas, event)?;
        }
        Ok(gestures)
    }

    /// Keys typed into the engine's hidden text input are gestures too: while a field is edited the
    /// canvas sees no key, and a context the browser suspended would otherwise wait for a click.
    fn listen_to_text_input(&mut self, input: &web_sys::EventTarget) -> Result<(), Error> {
        self.listen(input, "keydown")
    }

    fn listen(&mut self, target: &web_sys::EventTarget, event: &'static str) -> Result<(), Error> {
        use wasm_bindgen::JsCast;
        target
            .add_event_listener_with_callback_and_bool(
                event,
                self.callback.as_ref().unchecked_ref(),
                true,
            )
            .map_err(|error| format!("registering browser gesture listener: {error:?}"))?;
        self.listening.push((target.clone(), event));
        Ok(())
    }
}

/// Whether the browser holds the page's user activation right now. `None` before Safari 16.4 and
/// Firefox 120, which cannot say.
#[cfg(target_arch = "wasm32")]
fn user_active() -> Option<bool> {
    let navigator = web_sys::window()?.navigator();
    let activation = js_sys::Reflect::get(&navigator, &"userActivation".into()).ok()?;
    js_sys::Reflect::get(&activation, &"isActive".into())
        .ok()?
        .as_bool()
}

#[cfg(target_arch = "wasm32")]
impl Drop for WebGestures {
    fn drop(&mut self) {
        use wasm_bindgen::JsCast;
        for (target, event) in &self.listening {
            let _ = target.remove_event_listener_with_callback_and_bool(
                event,
                self.callback.as_ref().unchecked_ref(),
                true,
            );
        }
    }
}

/// The clock the window shell drives. `AppConfig::clock` lets a game hold the frame to a fixed or
/// scripted step; `None` follows real time.
fn frame_clock(config: &AppConfig) -> Clock {
    #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
    if crate::capture::startup::enabled() {
        return Clock::fixed(1. / 60.);
    }
    config.clock.clone().unwrap_or_else(Clock::real)
}

/// How long a window that has presented nothing stays hidden before it is shown anyway, so a slow
/// or failing start still puts something on screen.
#[cfg(target_os = "windows")]
const REVEAL_WITHOUT_FRAME: std::time::Duration = std::time::Duration::from_secs(4);

/// Shows a window that opened hidden (`attributes`) and gives it the keyboard.
#[cfg(target_os = "windows")]
fn reveal(hidden_since: &mut Option<Instant>, window: &Window, maximized: bool) {
    if hidden_since.take().is_some() {
        window.set_visible(true);
        super::timing::mark("window", "");
        if maximized {
            window.set_maximized(true);
        }
        window.focus_window();
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn attributes(config: &AppConfig, display: &DisplaySettings) -> Result<WindowAttributes, Error> {
    let attributes = Window::default_attributes().with_title(config.title);
    #[cfg(target_os = "ios")]
    {
        let _ = display;
        Ok(attributes)
    }
    // Windows paints a new window white until something is drawn on it. The window opens hidden
    // and `reveal` shows it with its first frame already presented.
    #[cfg(not(target_os = "ios"))]
    let attributes = attributes.with_visible(false);
    // A windowed resolution is physical pixels. Opening at that size keeps a compositor that
    // announces its scale later from resizing a window that opened at a logical size.
    #[cfg(not(target_os = "ios"))]
    Ok(match display.resolution {
        Some(mode) if display.window_mode == super::WindowMode::Windowed => {
            attributes.with_inner_size(winit::dpi::PhysicalSize::new(mode.width, mode.height))
        }
        _ => attributes.with_inner_size(winit::dpi::LogicalSize::new(1280, 720)),
    })
}

#[cfg(target_arch = "wasm32")]
fn attributes(config: &AppConfig, _display: &DisplaySettings) -> Result<WindowAttributes, Error> {
    use wasm_bindgen::JsCast;
    use winit::platform::web::WindowAttributesExtWebSys;
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or("missing document")?;
    let element = if let Some(id) = config.canvas_id {
        document.get_element_by_id(id)
    } else {
        document
            .query_selector("canvas")
            .map_err(|error| format!("looking up canvas: {error:?}"))?
    };
    let canvas = element
        .and_then(|element| element.dyn_into::<web_sys::HtmlCanvasElement>().ok())
        .ok_or("missing application canvas")?;
    super::gpu::amper_canvas(&canvas);
    Ok(Window::default_attributes()
        .with_title(config.title)
        .with_canvas(Some(canvas)))
}

#[cfg(not(target_arch = "wasm32"))]
fn trace_capacity() -> usize {
    const CAPACITY: usize = 32_768;
    let trace = trace_requested(std::env::args_os(), std::env::var_os("AMPER_TRACE"));
    if cfg!(feature = "dev") || trace {
        CAPACITY
    } else {
        0
    }
}

/// Whether the command line or a nonempty `AMPER_TRACE` asks for frame tracing.
/// Android starts a game without arguments, so only the variable works there.
#[cfg(not(target_arch = "wasm32"))]
fn trace_requested(
    mut args: impl Iterator<Item = std::ffi::OsString>,
    variable: Option<std::ffi::OsString>,
) -> bool {
    variable.is_some_and(|value| !value.is_empty()) || args.any(|arg| arg == "--trace")
}

#[cfg(target_arch = "wasm32")]
fn search_params() -> Option<web_sys::UrlSearchParams> {
    web_sys::window()
        .and_then(|window| window.location().search().ok())
        .and_then(|query| web_sys::UrlSearchParams::new_with_str(&query).ok())
}

#[cfg(target_arch = "wasm32")]
fn trace_capacity() -> usize {
    let trace = search_params().is_some_and(|query| query.has("trace"));
    if cfg!(feature = "dev") || trace {
        32_768
    } else {
        0
    }
}

/// Exposes the buffered trace as `window.amperTraceCsv()` for a headless-Chrome bench.
#[cfg(target_arch = "wasm32")]
fn export_trace(traces: &Rc<RefCell<Traces>>) -> Result<(), Error> {
    use wasm_bindgen::{JsCast, JsValue, closure::Closure};

    let window = web_sys::window().ok_or("missing window")?;
    let traces = Rc::clone(traces);
    let callback = Closure::<dyn Fn() -> String>::new(move || {
        traces
            .borrow()
            .csv()
            .unwrap_or_else(|error| format!("trace export failed: {error}"))
    });
    let function: &js_sys::Function = callback.as_ref().unchecked_ref();
    js_sys::Reflect::set(&window, &JsValue::from_str("amperTraceCsv"), function)
        .map_err(|_| "could not register window.amperTraceCsv")?;
    callback.forget();
    Ok(())
}

#[cfg(all(target_arch = "wasm32", feature = "heap-scopes"))]
fn export_heap_scopes() -> Result<(), Error> {
    use wasm_bindgen::{JsValue, closure::Closure};

    let window = web_sys::window().ok_or("missing window")?;
    let callback = Closure::<dyn Fn() -> JsValue>::new(|| {
        let snapshot = amper_client_core::heap::snapshot();
        serde_json::to_string(&snapshot)
            .ok()
            .and_then(|json| js_sys::JSON::parse(&json).ok())
            .unwrap_or(JsValue::NULL)
    });
    js_sys::Reflect::set(
        &window,
        &JsValue::from_str("amperHeapScopes"),
        callback.as_ref(),
    )
    .map_err(|_| "could not register window.amperHeapScopes")?;
    callback.forget();
    Ok(())
}

/// Moves a page event onto a canvas drawn smaller than the page's pixels.
#[cfg(target_arch = "wasm32")]
fn shrink_event(window: &Window, event: &mut WindowEvent) {
    if let WindowEvent::Resized(size) = event {
        let page: [u32; 2] = (*size).into();
        *size = display::shrunk(page, display::canvas_shrink(page)).into();
        return;
    }
    let by = display::canvas_shrink(window.inner_size().into());
    if by >= 1.0 {
        return;
    }
    match event {
        WindowEvent::CursorMoved { position, .. } => {
            position.x *= by;
            position.y *= by;
        }
        WindowEvent::Touch(touch) => {
            touch.location.x *= by;
            touch.location.y *= by;
        }
        WindowEvent::ScaleFactorChanged { scale_factor, .. } => *scale_factor *= by,
        _ => {}
    }
}

/// The page's CSS `env(safe-area-inset-*)` values, clipped to the canvas, in logical
/// (CSS) pixels.
///
/// A hidden element borrows the four `env()` values as padding, the browser resolves them
/// to pixels, and the element is removed again. The insets describe the whole viewport, so
/// only the part that overlaps the canvas applies to the drawn UI: a canvas below a heading
/// is not under the notch. A page whose viewport meta has no `viewport-fit=cover`, or a
/// browser without `env()`, reads back zero. The shell calls this once the canvas exists and
/// again after every resize, which covers a rotation.
#[cfg(target_arch = "wasm32")]
fn page_safe_area(window: &Window) -> SafeArea {
    use wasm_bindgen::JsCast;
    use winit::platform::web::WindowExtWebSys;

    let Some(page) = web_sys::window() else {
        return SafeArea::ZERO;
    };
    let Some(document) = page.document() else {
        return SafeArea::ZERO;
    };
    let Some(body) = document.body() else {
        return SafeArea::ZERO;
    };
    let Ok(probe) = document.create_element("div") else {
        return SafeArea::ZERO;
    };
    let Ok(probe) = probe.dyn_into::<web_sys::HtmlElement>() else {
        return SafeArea::ZERO;
    };
    let style = "position:fixed;visibility:hidden;pointer-events:none;padding-top:env(safe-area-inset-top);padding-right:env(safe-area-inset-right);padding-bottom:env(safe-area-inset-bottom);padding-left:env(safe-area-inset-left);";
    if probe.set_attribute("style", style).is_err() || body.append_child(&probe).is_err() {
        return SafeArea::ZERO;
    }
    let computed = page.get_computed_style(&probe).ok().flatten();
    let read = |property: &str| {
        computed
            .as_ref()
            .and_then(|style| style.get_property_value(property).ok())
            .and_then(|value| value.trim().strip_suffix("px")?.trim().parse::<f32>().ok())
            .filter(|value| value.is_finite())
            .unwrap_or(0.0)
    };
    let viewport = SafeArea {
        top: read("padding-top"),
        right: read("padding-right"),
        bottom: read("padding-bottom"),
        left: read("padding-left"),
    }
    .sanitized();
    let _ = body.remove_child(&probe);
    if viewport.is_zero() {
        return SafeArea::ZERO;
    }
    let Ok(width) = page.inner_width() else {
        return SafeArea::ZERO;
    };
    let Ok(height) = page.inner_height() else {
        return SafeArea::ZERO;
    };
    let Some(canvas) = window.canvas() else {
        return SafeArea::ZERO;
    };
    let (Some(width), Some(height)) = (width.as_f64(), height.as_f64()) else {
        return SafeArea::ZERO;
    };
    let (width, height) = (width as f32, height as f32);
    let rect = canvas.get_bounding_client_rect();
    let left = rect.left().max(0.0) as f32;
    let top = rect.top().max(0.0) as f32;
    let right = (rect.right() as f32).min(width);
    let bottom = (rect.bottom() as f32).min(height);
    SafeArea {
        top: (viewport.top - top).max(0.0),
        right: (right - (width - viewport.right)).max(0.0),
        bottom: (bottom - (height - viewport.bottom)).max(0.0),
        left: (viewport.left - left).max(0.0),
    }
    .sanitized()
}

#[cfg(not(target_os = "android"))]
fn report(error: &Error) {
    let message = error.to_string();
    let message = message.lines().map(str::trim).collect::<Vec<_>>().join(" ");
    log::error!("client shell: {message}");
    warn(&format!("client shell: {message}"));
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn browser_warmup_has_a_deadline() {
        use std::time::Duration;
        assert!(!warmup_expired(Duration::from_millis(19_999)));
        assert!(warmup_expired(Duration::from_secs(20)));
    }

    #[test]
    fn tracing_needs_the_argument_or_a_nonempty_variable() {
        let requested = |args: &[&str], variable: Option<&str>| {
            trace_requested(args.iter().map(Into::into), variable.map(Into::into))
        };
        assert!(!requested(&["game"], None));
        assert!(!requested(&["game", "--traced"], Some("")));
        assert!(requested(&["game", "--trace"], None));
        assert!(requested(&["game"], Some("1")));
        assert!(requested(&[], Some("1")), "no arguments, as on Android");
    }

    #[test]
    fn worker_poll_distinguishes_pending_error_disconnect_and_fxc_stall() {
        let (sender, ready) = std::sync::mpsc::sync_channel(1);
        // wall-clock: epoch for simulated worker polls.
        let since = std::time::Instant::now();
        let mut job = Compiling {
            deadline: Some(StartupDeadline {
                last: since,
                finished: Some(0),
            }),
            collector: Default::default(),
            since,
            ready,
        };
        assert!(job.poll(|| since).unwrap().is_none());
        let stalled = since + std::time::Duration::from_secs(121);
        assert_eq!(
            job.poll(|| stalled).err().unwrap().to_string(),
            "renderer startup timed out"
        );
        sender.send(Err("build failed".into())).unwrap();
        assert_eq!(
            job.poll(|| since).err().unwrap().to_string(),
            "build failed"
        );
        drop(sender);
        assert_eq!(
            job.poll(|| since).err().unwrap().to_string(),
            "renderer worker stopped"
        );
    }

    #[test]
    fn eager_startup_yields_until_the_gpu_finishes_or_stalls() {
        use std::time::{Duration, Instant};
        // wall-clock: epoch for simulated GPU completions.
        let start = Instant::now();
        let done = Arc::new(std::sync::OnceLock::new());
        let batch = MenuWarmup {
            pending: Some(done.clone()),
            submitted: Some(start),
            vfx_submitted: true,
        };
        assert!(!batch.completed(start, true).unwrap());
        let late = start + Duration::from_secs(121);
        assert!(batch.completed(late, true).is_err());
        // Menu startup has its own drawable-time deadline.
        assert!(!batch.completed(late, false).unwrap());
        done.set(()).unwrap();
        assert!(batch.completed(late, true).unwrap());
    }

    #[test]
    fn renderer_startup_deadline() {
        use std::time::{Duration, Instant};
        // wall-clock: epoch for the simulated pipeline completion times below.
        let start = Instant::now();
        let mut fixed = StartupDeadline {
            last: start,
            finished: None,
        };
        assert!(!fixed.expired(start + Duration::from_secs(120), 1));
        assert!(fixed.expired(start + Duration::from_secs(121), 2));
        let mut idle = StartupDeadline {
            last: start,
            finished: Some(0),
        };
        assert!(!idle.expired(start + Duration::from_secs(110), 1));
        assert!(!idle.expired(start + Duration::from_secs(220), 2));
        assert!(!idle.expired(start + Duration::from_secs(340), 2));
        assert!(idle.expired(start + Duration::from_secs(341), 2));
    }

    #[test]
    fn shell_clock_honours_the_app_config() {
        let mut config = AppConfig::default();
        assert!(!frame_clock(&config).begin().fixed);

        config.clock = Some(Clock::fixed(0.25));
        let mut clock = frame_clock(&config);
        let first = clock.begin();
        assert!(first.fixed);
        assert_eq!(first.now, 0.0);
        let second = clock.begin();
        assert!(second.fixed);
        assert_eq!(second.now, 0.25);
    }

    #[test]
    fn fifo_does_not_compete_with_the_monitor_at_its_refresh_rate() {
        assert_eq!(frame_cap(Some(60), false, true, Some(59.94)), None);
        assert_eq!(frame_cap(Some(60), false, true, Some(60.0)), None);
        assert_eq!(frame_cap(Some(60), false, true, Some(144.0)), Some(60));
        assert_eq!(frame_cap(Some(60), false, false, Some(60.0)), Some(60));
        assert_eq!(frame_cap(None, true, true, Some(60.0)), Some(30));
        assert_eq!(frame_cap(Some(120), true, false, Some(144.0)), Some(30));
        assert_eq!(frame_cap(Some(20), true, false, Some(144.0)), Some(20));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_windowed_resolution_opens_the_window_at_that_size_in_physical_pixels() {
        use crate::settings::Resolution;
        use winit::dpi::{LogicalSize, PhysicalSize, Size};
        let config = AppConfig::default();
        let mut display = DisplaySettings {
            window_mode: crate::shell::WindowMode::Windowed,
            resolution: Some(Resolution {
                width: 1600,
                height: 900,
                refresh_millihz: None,
            }),
            ..Default::default()
        };
        let size = |display: &DisplaySettings| attributes(&config, display).unwrap().inner_size;
        assert_eq!(
            size(&display),
            Some(Size::Physical(PhysicalSize::new(1600, 900)))
        );
        // Fullscreen modes and a window without a resolution open as before.
        let default = Some(Size::Logical(LogicalSize::new(1280.0, 720.0)));
        display.window_mode = crate::shell::WindowMode::Borderless;
        assert_eq!(size(&display), default);
        display.window_mode = crate::shell::WindowMode::Windowed;
        display.resolution = None;
        assert_eq!(size(&display), default);
    }

    /// Counts its suspends in the settings, and asks for a save and a quit when told to.
    #[derive(Default)]
    struct Saver {
        put_away: u64,
        resumed: u64,
        save: bool,
        quit: bool,
    }

    impl Game for Saver {
        fn simulate(&mut self, _: &mut crate::app::SimCx<'_>) {}
        fn present(&mut self, _: &mut crate::app::PresentCx<'_>) {}
        fn ui(&mut self, _: &mut crate::app::UiCx<'_>) {}
        fn resumed(&mut self, _: &mut crate::app::ShellCx<'_>) {
            self.resumed += 1;
        }
        fn suspended(&mut self, cx: &mut crate::app::ShellCx<'_>) {
            self.put_away += 1;
            cx.settings
                .game
                .insert("put_away".into(), self.put_away.into());
            cx.shell.save_settings = self.save;
            cx.shell.quit = self.quit;
        }
    }

    /// Runs `check` with a game and a function that suspends it as the shell does, against an
    /// empty settings folder. The function returns what is on disk before any later frame.
    fn suspending(
        name: &str,
        check: impl FnOnce(&mut Runtime<Saver>, &dyn Fn(&mut Runtime<Saver>) -> Option<Settings>),
    ) {
        use crate::settings::TEST_CONFIG;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.scratch")
            .join(format!("suspend-{name}-{}", std::process::id()));
        let file = dir.join("player/settings.json");
        let previous = TEST_CONFIG.replace(Some(dir.clone()));
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| Ok(Saver::default()),
        )
        .unwrap();
        check(&mut runtime, &|runtime| {
            runtime.game_suspended();
            save_if_asked(runtime, &DisplaySettings::default(), "player");
            file.exists().then(|| Settings::load("player").unwrap())
        });
        TEST_CONFIG.set(previous);
        if dir.exists() {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn browser_suspend_during_start_saves_once() {
        suspending("browser-start", |runtime, _| {
            runtime.game.save = true;
            let mut active = true;
            for _ in 0..2 {
                suspend_start(runtime, &DisplaySettings::default(), "player", &mut active);
            }
            assert_eq!(runtime.game.put_away, 1);
            assert_eq!(Settings::load("player").unwrap().game["put_away"], 1);
            resume_start(runtime, &mut active);
            resume_start(runtime, &mut active);
            assert_eq!(runtime.game.resumed, 1);
        });
    }

    #[test]
    fn a_renderer_error_after_init_still_allows_a_background_save() {
        suspending("failed-start", |runtime, suspend| {
            runtime.game.save = true;
            let mut started = Some(runtime);
            // An unfinished batch, then a lost device before the next batch.
            assert!(
                prepare_start(&mut started, |_| Ok(None::<()>))
                    .unwrap()
                    .is_none()
            );
            let result = prepare_start::<_, ()>(&mut started, |_| Err("device lost".into()));
            assert!(result.is_err());
            let game = started.expect("the suspend hook needs the initialized game");
            assert_eq!(suspend(game).unwrap().game["put_away"], 1);
        });
    }

    #[test]
    fn a_save_asked_for_while_suspending_is_on_disk_before_the_next_frame() {
        suspending("save", |runtime, suspend| {
            assert!(suspend(runtime).is_none(), "nobody asked for a save");
            runtime.game.save = true;
            assert_eq!(suspend(runtime).unwrap().game["put_away"], 2);
            // The app comes back and goes again: the later state replaces the earlier one.
            runtime.game_resumed();
            assert_eq!(suspend(runtime).unwrap().game["put_away"], 3);
            // An earlier save leaves no request behind for a suspend that asks for none.
            runtime.game.save = false;
            assert_eq!(suspend(runtime).unwrap().game["put_away"], 3);
        });
    }

    #[test]
    fn a_save_while_suspending_leaves_the_other_requests_for_the_next_frame() {
        suspending("requests", |runtime, suspend| {
            runtime.game.save = true;
            runtime.game.quit = true;
            assert!(suspend(runtime).is_some());
            let left = runtime.shell_requests();
            assert!(left.quit, "the save dropped the request to quit");
            assert!(!left.save_settings, "the next frame would save again");
        });
    }

    #[test]
    fn a_save_while_suspending_leaves_out_a_display_choice_the_player_has_not_kept() {
        suspending("display", |runtime, suspend| {
            runtime.game.save = true;
            let default = DisplaySettings::default();
            let choice = |cap| DisplaySettings {
                frame_cap: Some(cap),
                ..Default::default()
            };
            // Shown on trial after the first scene: the confirmed settings are still the default.
            runtime.settings_mut().display = choice(73);
            assert_eq!(suspend(runtime).unwrap().display, default);

            // The startup menu is open. A kept choice is saved, a later one only shown is not.
            runtime.start_menu_display(&default);
            runtime.shell_callback(|_, cx| {
                cx.settings.display = choice(48);
                cx.shell.confirm_display = true;
            });
            runtime.settings_mut().display = choice(73);
            assert_eq!(suspend(runtime).unwrap().display, choice(48));
            assert_eq!(
                runtime.settings_mut().display,
                choice(73),
                "the open menu lost the player's choice"
            );
        });
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(super) mod menu_tests;
