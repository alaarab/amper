//! Fixed-step client driver for presenters and capture.
//!
//! On a GPU it drops uploaded CPU texture pixels and mesh buffers unless
//! `AppConfig::keep_model_pixels` is set, matching the windowed client.
//! `Gpu::None` keeps all CPU model data.

use crate::{
    Error,
    app::{AppConfig, FrameOptions, Game, InitCx, Runtime},
    capture::trace::Traces,
    clock::{Clock, valid_step},
    glam::Vec2,
    input::{ActionId, Input},
    render::{SceneStats, StaticWorldDesc, StaticWorldId},
    settings::{DisplaySettings, Settings},
    testing::Recorder,
};
use std::collections::BTreeMap;

#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod allocation_profile;

/// The graphics backend a headless run uses. `None` records calls and skips GPU work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Gpu {
    #[default]
    /// Run game callbacks without a rendering device or screenshots.
    None,
    /// Request a fallback Vulkan adapter for software rendering.
    Lavapipe,
    /// Restrict offscreen rendering to the GL backend.
    Gl,
    /// Let the graphics instance select an available backend.
    Any,
}

#[derive(Clone, Debug)]
/// How a headless run renders and steps: the app config, the GPU backend (or none), the image
/// size, the fixed step, optional scripted steps and whether to record calls or traces.
pub struct HeadlessConfig {
    /// `app.keep_model_pixels` controls whether a GPU-backed run keeps CPU texture pixels and mesh
    /// buffers after upload. `Gpu::None` keeps all CPU model data.
    pub app: AppConfig,
    /// Offscreen device selection, defaulting to no GPU.
    pub gpu: Gpu,
    /// Nonzero width and height in physical pixels.
    pub size: [u32; 2],
    /// Positive fallback frame interval in seconds, also used for the trace target rate.
    pub step_seconds: f64,
    /// Positive finite intervals in seconds after frame zero, consumed before the fallback step.
    pub scripted_steps: Vec<f64>,
    /// Collect ordered presentation calls for later assertions.
    pub record: bool,
    /// Maximum retained frame measurements. Zero disables tracing.
    pub trace_capacity: usize,
    /// Mix the game's sound on an offline 48 kHz backend that [`Headless::render_audio`]
    /// pulls from, so a capture can store it beside its frames. Without it, audio calls are
    /// recorded but nothing is mixed. Native targets only.
    pub offline_audio: bool,
}

impl Default for HeadlessConfig {
    fn default() -> Self {
        Self {
            app: AppConfig::default(),
            gpu: Gpu::None,
            size: [640, 360],
            step_seconds: 1.0 / 60.0,
            scripted_steps: Vec::new(),
            record: false,
            trace_capacity: 0,
            offline_audio: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// One action state to inject on a scripted frame.
pub struct ScriptAction {
    /// Input action whose state should change.
    pub action: ActionId,
    /// Whether to mark the action as down.
    pub held: bool,
    /// Two-dimensional analog value passed to the action map.
    pub axis: Vec2,
}

#[derive(Clone, Debug, Default)]
/// Input changes scheduled together for one frame.
pub struct ScriptFrame {
    /// Action states applied in list order.
    pub actions: Vec<ScriptAction>,
    /// Explicit world XZ pointer position overriding pixel projection.
    pub cursor_ground: Option<Vec2>,
}

#[derive(Default)]
/// Action and pointer schedules indexed by zero-based frame number.
pub struct ScriptedInput {
    frames: BTreeMap<u64, ScriptFrame>,
    cursors: BTreeMap<u64, Vec2>,
}

impl ScriptedInput {
    /// Replace the action and ground cursor schedule for one frame, preserving pixel events.
    pub fn set_frame(&mut self, index: u64, frame: ScriptFrame) {
        self.frames.insert(index, frame);
    }

    /// Moves the cursor at frame `index` to `pixels`, in physical pixels of the frame, as a
    /// window's mouse does: the UI hovers what is under it and a scripted press of the pointer
    /// action clicks it. The cursor stays there until it is moved again. Unless the frame's
    /// [ScriptFrame] gives a `cursor_ground`, the ground point is the one under these pixels.
    pub fn set_cursor_pixels(&mut self, index: u64, pixels: Vec2) {
        self.cursors.insert(index, pixels);
    }

    /// Remove all scheduled frames and cursor positions.
    pub fn clear(&mut self) {
        self.frames.clear();
        self.cursors.clear();
    }

    /// `ground` projects cursor pixels through the camera, as an unscripted frame does.
    pub(crate) fn apply(
        &self,
        index: u64,
        input: &mut Input,
        ground: impl FnOnce(Vec2) -> Option<Vec2>,
    ) {
        let frame = self.frames.get(&index);
        let cursor = self.cursors.get(&index).copied();
        if let Some(frame) = frame {
            for action in &frame.actions {
                input.set_action(action.action, action.held, action.axis);
            }
        }
        if let Some(pixels) = cursor {
            input.queue_cursor(pixels);
        }
        if frame.is_some() || cursor.is_some() {
            input.set_cursor_ground(
                frame
                    .and_then(|frame| frame.cursor_ground)
                    .or_else(|| cursor.and_then(ground)),
            );
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// Offscreen color readback in packed RGBA order.
pub struct Image {
    /// Number of pixels per row.
    pub width: u32,
    /// Number of pixel rows.
    pub height: u32,
    /// Four bytes per pixel in row order, with alpha last.
    pub rgba: Vec<u8>,
}

impl Image {
    /// Encode the image as PNG into a byte stream.
    ///
    /// # Errors
    ///
    /// Propagates encoding and output failures.
    pub fn write_png(&self, out: impl std::io::Write) -> Result<(), Error> {
        let mut encoder = png::Encoder::new(out, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&self.rgba)?;
        writer.finish()?;
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Create or replace a PNG file with this image.
    ///
    /// # Errors
    ///
    /// Propagates file creation, encoding and write failures.
    pub fn save_png(&self, path: impl AsRef<std::path::Path>) -> Result<(), Error> {
        self.write_png(std::io::BufWriter::new(std::fs::File::create(path)?))
    }
}

/// Runs a [`Game`] without a window: a fixed or scripted clock, optional
/// scripted input, call recording and PNG output. Tests and capture tools use it to get the
/// same frame order as the window shell.
pub struct Headless<G> {
    runtime: Runtime<G>,
    clock: Clock,
    script: ScriptedInput,
    recorder: Option<Recorder>,
    traces: Traces,
    size: [u32; 2],
    draw_ui: bool,
    minimized: bool,
    native_resolution: bool,
    #[cfg(not(target_arch = "wasm32"))]
    target: Option<(Offscreen, crate::shell::gpu::Renderer)>,
    #[cfg(not(target_arch = "wasm32"))]
    keep_model_pixels: bool,
}

impl<G: Game> Headless<G> {
    /// Construct the game with default preferences and optional offscreen rendering.
    ///
    /// # Errors
    ///
    /// Rejects invalid durations, zero dimensions and GPU-backed runs on wasm32.
    /// Also reports device, game and renderer setup failures.
    pub fn new(
        cfg: HeadlessConfig,
        make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error>,
    ) -> Result<Self, Error> {
        Self::create(cfg, None, make)
    }

    /// Construct a headless game with in-memory display preferences.
    ///
    /// The offscreen renderer uses the windowed client's quality and shadow
    /// settings after game initialization. Render scale applies to the scene
    /// within the output size specified by [`HeadlessConfig`].
    ///
    /// # Errors
    ///
    /// Returns the same initialization errors as [`Self::new`].
    pub fn new_with_display(
        cfg: HeadlessConfig,
        display: DisplaySettings,
        make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error>,
    ) -> Result<Self, Error> {
        Self::create(cfg, Some(display), make)
    }

    fn create(
        cfg: HeadlessConfig,
        display: Option<DisplaySettings>,
        make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error>,
    ) -> Result<Self, Error> {
        if !valid_step(cfg.step_seconds) || !cfg.scripted_steps.iter().copied().all(valid_step) {
            return Err("headless steps must be positive finite durations".into());
        }
        if cfg.size.contains(&0) {
            return Err("headless dimensions must be nonzero".into());
        }

        #[cfg(not(target_arch = "wasm32"))]
        let offscreen = Offscreen::new(cfg.gpu, cfg.size)?;
        #[cfg(target_arch = "wasm32")]
        if cfg.gpu != Gpu::None {
            return Err("synchronous headless GPU requires a native target".into());
        }

        #[cfg(not(target_arch = "wasm32"))]
        let use_display = display.is_some();
        let mut settings = Settings::default();
        if let Some(display) = display {
            settings.display = display;
        }
        #[cfg(target_arch = "wasm32")]
        if cfg.offline_audio {
            return Err("offline headless audio requires a native target".into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        let offline_audio = cfg.offline_audio;
        let make = move |cx: &mut InitCx<'_>| {
            #[cfg(not(target_arch = "wasm32"))]
            if offline_audio {
                cx.audio.enable_offline_output()?;
            }
            make(cx)
        };
        let recorder = cfg.record.then(Recorder::default);
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut runtime = Runtime::new(
            &cfg.app,
            settings,
            Box::new(crate::platform::Desktop),
            recorder.as_ref(),
            false,
            make,
        )?;
        let mut traces = Traces::new(cfg.trace_capacity);
        traces.set_target_hz(1.0 / cfg.step_seconds);

        #[cfg(not(target_arch = "wasm32"))]
        let target = offscreen
            .map(|offscreen| -> Result<_, Error> {
                use crate::shell::gpu::{OFFSCREEN_FORMAT, Renderer};
                let info = offscreen.gpu.adapter.get_info();
                traces.set_adapter(format!("{:?}", info.backend), info.name);
                let built = if use_display {
                    let display = runtime.settings_mut().display.clone();
                    Renderer::new_with_collector(
                        &offscreen.gpu,
                        OFFSCREEN_FORMAT,
                        runtime.render_setup(),
                        Some(&display),
                        Default::default(),
                        crate::render::Warmup::Now,
                    )
                } else {
                    Renderer::new(&offscreen.gpu, OFFSCREEN_FORMAT, runtime.render_setup())
                };
                let built = built.and_then(|mut renderer| {
                    runtime.prepare_renderer(&offscreen.gpu, &mut renderer)?;
                    Ok(renderer)
                });
                // A failed device explains an error of the start.
                let renderer = offscreen.gpu.health.outcome(built)?;
                Ok((offscreen, renderer))
            })
            .transpose()?;
        Ok(Self {
            runtime,
            clock: Clock::scripted(cfg.step_seconds, cfg.scripted_steps),
            script: ScriptedInput::default(),
            recorder,
            traces,
            size: cfg.size,
            draw_ui: true,
            minimized: false,
            native_resolution: false,
            #[cfg(not(target_arch = "wasm32"))]
            target,
            #[cfg(not(target_arch = "wasm32"))]
            keep_model_pixels: cfg.app.keep_model_pixels,
        })
    }

    /// Runs the game for `amper agent` without a window, until the agent disconnects or the game
    /// quits. Needs the `agent` feature and a build with debug assertions.
    ///
    /// # Errors
    ///
    /// Fails when no agent started this process, and propagates frame failures.
    #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
    pub fn run_agent(&mut self) -> Result<(), Error> {
        if !amper_debug::agent::launched() || !self.runtime.debug_connected() {
            return Err("start this game with `amper agent`".into());
        }
        while self.runtime.debug_connected() {
            // Drawing is most of a frame's cost and only a step's end is looked at. The last few
            // frames draw, so layout, poses and effects settle before a picture.
            let minimized = self.minimized;
            self.minimized |= self.runtime.debug_steps_left() > 3;
            let stepped = self.try_step();
            self.minimized = minimized;
            stepped?;
            if self.runtime.debug_held() {
                // wall-clock: wait for the agent's next request without spinning.
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        Ok(())
    }

    /// Advance the requested number of frames with scripted input.
    ///
    /// # Panics
    ///
    /// Panics on the first failed frame. Use [`Self::try_step`] to handle errors.
    pub fn step(&mut self, frames: u32) {
        for _ in 0..frames {
            self.try_step().expect("headless frame");
        }
    }

    /// The main scene as the last frame left it: what the game submitted, read-only. Tests use
    /// it to check that an object made it into the scene without drawing a frame.
    pub fn scene(&self) -> &amper_render::Scene {
        self.runtime.scene()
    }

    /// The main scene's [`SceneStats`]: its high-water mark, its starting reservation, its
    /// quality tier's budget and any refused submissions.
    pub fn scene_stats(&self) -> SceneStats {
        self.runtime.scene_stats()
    }

    /// Builds a static world mid-run. The next step applies it, so a scene that sets the
    /// returned id in its present hook draws it.
    pub fn build_static_world(&mut self, desc: &StaticWorldDesc) -> StaticWorldId {
        self.runtime.worlds_mut().build(desc)
    }

    /// Replaces a live world's content, keeping its id. Returns false for a dropped id.
    pub fn replace_static_world(&mut self, id: StaticWorldId, desc: &StaticWorldDesc) -> bool {
        self.runtime.worlds_mut().replace(id, desc)
    }

    /// Drops a world. Returns false for an id that was never built or is already dropped.
    pub fn drop_static_world(&mut self, id: StaticWorldId) -> bool {
        self.runtime.worlds_mut().drop(id)
    }

    /// Sets what the game reads from `cx.render.pipelines_warm()` in every context from the
    /// next frame on. A headless run starts warm; a test passes false to stay in the cold
    /// stage of a two-stage startup and true to leave it, as the window shell does once its
    /// warmup has been submitted.
    pub fn set_pipelines_warm(&mut self, warm: bool) {
        self.runtime.set_pipelines_warm(warm);
    }

    /// Simulates a minimized window while continuing to advance the scripted clock.
    pub fn set_minimized(&mut self, minimized: bool) {
        self.minimized = minimized;
    }

    /// Advances `frames` frames as fast as the CPU allows, for tests that need a game's
    /// simulation and not its picture. Each frame runs the game's `simulate` and `present`
    /// hooks on the scripted clock, as a minimized window does: posing, VFX, `after_anim`,
    /// UI layout and rendering are skipped, with or without a GPU. Nothing in a headless run
    /// waits for wall time, so a game that does not wait itself runs unpaced. Scripted input
    /// for these frames applies as usual. The minimized state set by
    /// [`Self::set_minimized`] is restored afterwards.
    ///
    /// # Errors
    ///
    /// Stops at the first failed frame.
    pub fn fast_forward(&mut self, frames: u32) -> Result<(), Error> {
        let minimized = std::mem::replace(&mut self.minimized, true);
        let result = (0..frames).try_for_each(|_| self.try_step());
        self.minimized = minimized;
        result
    }

    /// Mixes the next `frames.len()` stereo samples at 48 kHz of the game's sound. Returns
    /// false, leaving `frames` untouched, unless the run was created with
    /// [`HeadlessConfig::offline_audio`]. Sounds the game started in a frame begin in the
    /// first block rendered after it, so a capture that renders each frame's share of samples
    /// right after stepping it keeps sound on its frames.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn render_audio(&mut self, frames: &mut [[f32; 2]]) -> bool {
        self.runtime.audio_mut().render_offline(frames)
    }

    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) fn preview_layers(&mut self, id: amper_render::ModelId, m: &amper_assets::Material) {
        if let Some((target, renderer)) = &mut self.target {
            renderer.preview_layers(&target.gpu, id, m);
        }
    }

    /// Run one frame of game callbacks and optional offscreen drawing.
    ///
    /// # Errors
    ///
    /// Propagates frame processing and rendering errors. Also fails once the graphics device is
    /// lost or out of memory, because nothing is drawn after that.
    pub fn try_step(&mut self) -> Result<(), Error> {
        #[cfg(not(target_arch = "wasm32"))]
        let draw_ui = self.draw_ui && self.target.is_some();
        #[cfg(target_arch = "wasm32")]
        let draw_ui = self.draw_ui;
        #[cfg(not(target_arch = "wasm32"))]
        let target = &mut self.target;
        #[cfg(target_arch = "wasm32")]
        let target = &mut ();
        let framed = self.runtime.frame(
            &mut self.clock,
            &mut self.traces,
            FrameOptions {
                applied_display: None,
                script: Some(&self.script),
                recorder: self.recorder.as_ref(),
                ui_format: crate::render::wgpu::TextureFormat::Rgba8UnormSrgb,
                minimized: self.minimized,
                focused: true,
                size: self.size,
                scale_factor: 1.0,
                safe_area: crate::ui::SafeArea::ZERO,
                draw_ui,
                native_resolution: self.native_resolution,
            },
            target,
            |target, event| {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some((target, renderer)) = target {
                    renderer.asset_event(&target.gpu, event);
                }
                #[cfg(target_arch = "wasm32")]
                let _ = (target, event);
            },
            |target, frame| {
                #[cfg(all(test, target_os = "linux", target_env = "gnu"))]
                let _profile = allocation_profile::Phase::start();
                #[cfg(not(target_arch = "wasm32"))]
                if let Some((target, renderer)) = target {
                    let sample = renderer.draw(&target.gpu, &target.view, self.size, frame)?;
                    renderer.pipeline_collector().mark_presented();
                    return Ok(sample);
                }
                let _ = (target, frame);
                // Without a GPU no later frame draws the targets either.
                Ok(crate::app::RenderSample {
                    targets_done: true,
                    ..Default::default()
                })
            },
        );
        #[cfg(not(target_arch = "wasm32"))]
        let framed = match &mut self.target {
            Some((target, renderer)) => {
                if framed.is_ok() {
                    self.runtime
                        .finish_models(&target.gpu, renderer, self.keep_model_pixels);
                }
                // A failed device explains an error of this frame.
                target.gpu.health.outcome(framed)
            }
            None => framed,
        };
        framed?;
        #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
        if self.target.is_some()
            && let Some(path) = amper_debug::agent::take_shot()
        {
            let saved = self
                .try_screenshot()
                .and_then(|image| image.save_png(&path));
            amper_debug::agent::shot_done(saved.map(|()| path).map_err(|e| e.to_string()));
        }
        Ok(())
    }

    #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
    pub(crate) fn configure_capture(&mut self, step: crate::capture::FixedStep, draw_ui: bool) {
        self.clock = Clock::capture(step);
        self.draw_ui = draw_ui;
        self.native_resolution = true;
        // A captured frame must not miss a model.
        self.runtime
            .set_draw_uploads(crate::render_status::DrawUploads::AtOnce);
    }

    #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
    pub(crate) fn set_capture_camera(
        &mut self,
        camera: Option<(crate::glam::Mat4, crate::glam::Mat4)>,
    ) {
        self.runtime.set_capture_camera(camera);
    }

    #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
    pub(crate) fn offscreen(&self) -> Result<&Offscreen, Error> {
        self.target
            .as_ref()
            .map(|(target, _)| target)
            .ok_or_else(|| "capture requires a headless GPU".into())
    }

    /// Uses the supplied pose snapshot for subsequent headless frames.
    pub fn set_external_palettes(&mut self, palettes: crate::core::PaletteArena) {
        self.runtime.set_external_palettes(palettes);
    }

    /// Blocks until the GPU has finished every submitted frame, like a present with no queued frames.
    /// Benchmarks use it to time whole frames on backends without timestamp queries (GL).
    ///
    /// # Errors
    ///
    /// Fails if waiting fails, or once the graphics device is lost or out of memory.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn wait_gpu(&self) -> Result<(), Error> {
        if let Some((target, _)) = &self.target {
            let waited = target.gpu.device.poll(wgpu::PollType::wait_indefinitely());
            target.gpu.health.check()?;
            waited?;
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Read GPU pass durations in milliseconds, empty without a target or timing data.
    ///
    /// # Errors
    ///
    /// Propagates GPU timing readback failures. Also fails once the graphics device is lost or
    /// out of memory.
    pub fn render_timings(&self) -> Result<Vec<(&'static str, f64)>, Error> {
        self.target.as_ref().map_or_else(
            || Ok(Vec::new()),
            |(target, renderer)| {
                let timings = renderer.read_timings(&target.gpu);
                target.gpu.health.check()?;
                timings
            },
        )
    }

    /// Sends a key as the window shell would: the field being edited types it and keeps
    /// it from the game's actions, otherwise its physical key reaches the action map. It
    /// takes effect at the next step.
    pub fn key(&mut self, key: &crate::ui::KeyStroke) {
        self.runtime.key(key);
    }

    /// Sets the text a paste shortcut types. A headless client keeps its own clipboard and
    /// never touches the system's.
    pub fn set_clipboard(&mut self, text: &str) {
        self.runtime.set_clipboard_text(text);
    }

    /// The text a copy or cut shortcut left, or the text set last.
    pub fn clipboard(&self) -> Option<&str> {
        self.runtime.clipboard_text()
    }

    /// Delivers a window event as the window shell does, for IME composition, modifier
    /// changes, the cursor and its buttons.
    pub fn window_event(&mut self, event: &winit::event::WindowEvent) {
        self.runtime.window_event(event);
    }

    /// Types `text` into the field being edited, one press and release per character with
    /// no physical key, so nothing reaches the action map.
    pub fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            for key in crate::ui::KeyStroke::typed(character) {
                self.runtime.key(&key);
            }
        }
    }

    /// Schedule action and cursor changes by frame index.
    pub fn input(&mut self) -> &mut ScriptedInput {
        &mut self.script
    }
    /// Read the offscreen color image.
    ///
    /// # Panics
    ///
    /// Panics without a GPU or if readback fails. Use [`Self::try_screenshot`] for recovery.
    pub fn screenshot(&mut self) -> Image {
        self.try_screenshot().expect("headless screenshot")
    }

    /// Reads the optional class mask at the renderer's internal resolution.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn screenshot_mask(&self) -> Result<Option<Image>, Error> {
        let Some((target, renderer)) = &self.target else {
            return Ok(None);
        };
        let Some(texture) = renderer.capture_mask() else {
            return Ok(None);
        };
        let mut staging = Staging::new(&target.gpu.device, [texture.width(), texture.height()])?;
        staging.submit(&target.gpu, texture);
        staging.read(&target.gpu).map(Some)
    }

    /// Read the current offscreen color pixels without advancing the game.
    ///
    /// # Errors
    ///
    /// Fails without an offscreen GPU, if texture readback fails, or once the graphics device is
    /// lost or out of memory. The picture would be black or incomplete.
    pub fn try_screenshot(&mut self) -> Result<Image, Error> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((target, _)) = &mut self.target {
            return target.screenshot(self.size);
        }
        Err("headless screenshots require a GPU".into())
    }

    /// Inspect or change game state between simulated frames.
    pub fn game(&mut self) -> &mut G {
        &mut self.runtime.game
    }
    /// Inspect presentation calls when recording was enabled at startup.
    pub fn recorder(&self) -> Option<&Recorder> {
        self.recorder.as_ref()
    }
    /// Inspect frame measurements retained during this run.
    pub fn traces(&self) -> &Traces {
        &self.traces
    }
    /// Adjust trace parameters between steps.
    pub fn traces_mut(&mut self) -> &mut Traces {
        &mut self.traces
    }

    /// What the renderer recorded for the latest stepped frame: draws, instanced draws, state
    /// changes, upload bytes, kept jobs and CPU time per stage. It needs no trace capacity,
    /// so a long run can read it every frame. All zero without a GPU, and for a frame that
    /// drew nothing (a minimized one).
    pub fn frame_stats(&self) -> crate::render::pipeline_stats::FrameStats {
        self.runtime.last_render()
    }
    /// Inspect resources loaded by the game between steps.
    pub fn assets(&self) -> &crate::assets::Assets {
        self.runtime.assets()
    }
    /// Inspect models and rendering resources registered by the game.
    pub fn render_setup(&self) -> &crate::render::RenderSetup {
        self.runtime.render_setup()
    }

    /// Returns the number of renderer pipelines prewarmed at initialization and their elapsed time.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn pipeline_warmup(&self) -> Option<(usize, std::time::Duration)> {
        self.target.as_ref()?.1.pipeline_warmup()
    }

    /// Pipeline creations before and after the first offscreen frame submission.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn pipeline_stats(&self) -> Option<crate::render::pipeline_stats::PipelineStartupStats> {
        Some(self.target.as_ref()?.1.pipeline_collector().startup_stats())
    }

    /// Reports the live render pipelines on a native wgpu device.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn render_pipeline_count(&self) -> Option<usize> {
        Some(
            self.target
                .as_ref()?
                .0
                .gpu
                .instance
                .generate_report()?
                .hub
                .render_pipelines
                .num_kept_from_user,
        )
    }

    /// What the GPU allocator holds now, with its `top` largest blocks and resources. `None`
    /// without a GPU and on a backend that does not report. It is not free: see
    /// [`GpuMemory`](crate::gpu_memory::GpuMemory).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn gpu_memory(&self, top: usize) -> Option<crate::gpu_memory::GpuMemory> {
        let (target, _) = self.target.as_ref()?;
        crate::gpu_memory::GpuMemory::read(&target.gpu.device, top)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cfg(feature = "capture")]
    pub(crate) fn compiler_status(&self) -> &'static str {
        self.target
            .as_ref()
            .map_or("", |(target, _)| target.gpu.compiler.status())
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Inspect the selected adapter, or `None` in a CPU-only run.
    pub fn adapter_info(&self) -> Option<crate::render::wgpu::AdapterInfo> {
        self.target
            .as_ref()
            .map(|(target, _)| target.gpu.adapter.get_info())
    }
}

#[cfg(not(target_arch = "wasm32"))]
use crate::{
    capture::readback::Staging,
    render::wgpu,
    shell::gpu::{GpuDevice, OFFSCREEN_FORMAT, extent},
};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Offscreen {
    pub gpu: GpuDevice,
    pub color: wgpu::Texture,
    view: wgpu::TextureView,
    readback: Option<Staging>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Offscreen {
    fn new(selection: Gpu, size: [u32; 2]) -> Result<Option<Self>, Error> {
        use wgpu::*;
        if selection == Gpu::None {
            return Ok(None);
        }
        let selected = pollster::block_on(crate::render::instance::create(
            || {
                let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
                match selection {
                    Gpu::None => unreachable!(),
                    Gpu::Lavapipe => desc.backends = Backends::VULKAN,
                    Gpu::Gl => desc.backends = Backends::GL,
                    Gpu::Any => {}
                }
                desc
            },
            async |instance| {
                let adapter = GpuDevice::select(instance, None, selection == Gpu::Lavapipe).await?;
                Ok::<_, crate::Error>((adapter, ()))
            },
        ))?;
        let gpu = pollster::block_on(GpuDevice::create(
            &selected.instance,
            selected.adapter,
            None,
            None,
            selected.dxc,
        ))?;
        Self::with_device(gpu, size).map(Some)
    }

    fn with_device(gpu: GpuDevice, size: [u32; 2]) -> Result<Self, Error> {
        use wgpu::*;
        let max = gpu.device.limits().max_texture_dimension_2d;
        if size.iter().any(|&n| n > max) {
            return Err(format!(
                "headless dimensions {size:?} exceed this adapter's {max}px texture limit"
            )
            .into());
        }
        let color = gpu.device.create_texture(&TextureDescriptor {
            label: Some("headless color"),
            size: extent(size),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = color.create_view(&TextureViewDescriptor::default());
        Ok(Self {
            gpu,
            color,
            view,
            readback: None,
        })
    }

    fn screenshot(&mut self, size: [u32; 2]) -> Result<Image, Error> {
        if self.readback.is_none() {
            self.readback = Some(Staging::new(&self.gpu.device, size)?);
        }
        let readback = self.readback.as_mut().expect("staging buffer");
        readback.submit(&self.gpu, &self.color);
        readback.read(&self.gpu)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    #![allow(unsafe_code)]

    use super::*;
    use crate::{
        DataPath,
        anim::{GraphVars, OverlaySample, ParamId, PoseEdit, PoseHooks, RigConfig},
        app::{PresentCx, SimCx, UiCx},
        assets::{
            self, Bone, Bounds, Clip, Indices, Joint, Material, Mesh, Mip, Model, Primitive, Skin,
            Texture, TextureFormat, TextureUsage, Trs, Vertex,
        },
        core::{LayerId, RigId},
        glam::{Affine3A, Mat4, Quat, Vec3, camera::rh},
        render::{Lod, Look, ModelId, Preset, TargetId, TargetView, wgpu::Backend},
        vfx::{Anchor, Quad, RecipeId, ShaderId, SpawnParams, TextureId},
    };
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        cell::Cell,
        path::PathBuf,
    };

    thread_local! {
        static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    }

    struct Counter;

    fn count() {
        let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        allocation_profile::record();
    }
    fn allocations() -> u64 {
        ALLOCATIONS.with(Cell::get)
    }

    // SAFETY: System owns the allocations and receives the original pointers and layouts.
    unsafe impl GlobalAlloc for Counter {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            count();
            unsafe { System.alloc(layout) }
        }
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            count();
            unsafe { System.alloc_zeroed(layout) }
        }
        unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            count();
            unsafe { System.realloc(p, layout, size) }
        }
        unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
            unsafe { System.dealloc(p, layout) }
        }
    }

    #[global_allocator]
    static ALLOCATOR: Counter = Counter;

    struct Workload {
        model: ModelId,
        rigs: [RigId; 4],
        ticks: u64,
        effect: (ShaderId, TextureId),
        overlay_calls: u64,
        mirrored_overrides: u64,
        edit_calls: u64,
        speed: ParamId,
        saw_blend: bool,
        saw_two_blend_weights: bool,
        saw_previous: bool,
        saw_duration: bool,
    }

    const MODEL_COLOR: [u8; 3] = [255, 0, 0];
    // A target submitted briefly at startup, then left idle in the measured frames.
    const GATE_TARGET: TargetId = TargetId(0);

    fn scene_model() -> Model {
        let width = 0.35;
        let height = 0.8;
        let quad = [
            [-width, 0.0, 0.0],
            [width, 0.0, 0.0],
            [width, height, 0.0],
            [-width, height, 0.0],
        ];
        let vertices = quad
            .into_iter()
            .zip([[0, 65535], [65535, 65535], [65535, 0], [0, 0]])
            .map(|(position, uv)| Vertex {
                position,
                normal: [0; 2],
                tangent: [32766, 0],
                uv,
                joints: [0; 4],
                weights: [255, 0, 0, 0],
            })
            .collect();
        Model {
            meshes: vec![Mesh {
                name: "unit".into(),
                lod: 0,
                transform: Mat4::IDENTITY,
                skinned: true,
                primitives: vec![Primitive {
                    material: Some(0),
                    bounds: Bounds {
                        min: Vec3::new(-width, 0.0, 0.0),
                        max: Vec3::new(width, height, 0.0),
                    },
                    vertices,
                    indices: Indices::U16(vec![0, 1, 2, 0, 2, 3]),
                    uv_scale: [1.0; 2],
                    uv_offset: [0.0; 2],
                    uv1: None,
                    colors: vec![],
                }],
            }],
            skin: Some(Skin {
                bones: vec![
                    Bone {
                        name: "root".into(),
                        parent: None,
                        rest: Trs {
                            translation: Vec3::ZERO,
                            rotation: Quat::IDENTITY,
                            scale: Vec3::ONE,
                        },
                    },
                    Bone {
                        name: "tip".into(),
                        parent: Some(0),
                        rest: Trs {
                            translation: Vec3::Y,
                            rotation: Quat::IDENTITY,
                            scale: Vec3::ONE,
                        },
                    },
                ],
                joints: vec![Joint {
                    bone: 0,
                    inverse_bind: Mat4::IDENTITY,
                }],
                sockets: vec![],
            }),
            sidecar: assets::AnimSidecar {
                fps: 30,
                clips: [(
                    "idle".into(),
                    assets::ClipMarkers {
                        frames: 30,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
            clips: vec![Clip {
                name: "idle".into(),
                fps: 30,
                duration: 1.0,
                sample_count: 31,
                tracks: vec![assets::BoneTrack {
                    bone: 1,
                    rotation: None,
                    translation: Some(assets::Track::Samples(
                        (0..31)
                            .map(|frame| Vec3::new(0.0, frame as f32 / 30.0, 0.0))
                            .collect(),
                    )),
                }],
            }],
            materials: vec![Material {
                shading: Default::default(),
                double_sided: true,
                base_color_texture: Some(assets::TextureRef {
                    texture: 0,
                    uv_set: 0,
                    min_filter: None,
                    mag_filter: None,
                    wrap: [assets::Wrap::Repeat; 2],
                }),
                name: "unit".into(),
                base_color: [1.0; 4],
                metallic: 0.0,
                roughness: 1.0,
                emissive: [0.0; 3],
                emissive_strength: 0.0,
                alpha: assets::AlphaMode::Opaque,
                metallic_roughness_texture: None,
                normal_texture: None,
                lobes: Default::default(),
                normal_scale: 1.0,
                occlusion_texture: None,
                occlusion_strength: 1.0,
                emissive_texture: None,
            }],
            textures: vec![Texture {
                name: "unit color".into(),
                format: TextureFormat::Rgba8Srgb,
                usage: TextureUsage::Color,
                mips: vec![Mip {
                    width: 8,
                    height: 8,
                    bytes: [72, 163, 232, 255].repeat(64),
                }],
            }],
            ..Model::default()
        }
    }

    fn load_test_model(
        cx: &mut InitCx<'_>,
        model: &Model,
        texture_cap: u32,
    ) -> Result<ModelId, Error> {
        let packed = assets::write_zpak(model, texture_cap, &assets::RustBlockEncoder)?;
        let model =
            cx.assets
                .request_path(DataPath::from_bytes("unit.zpak", packed, 0), None, false)?;
        wait_for_test_models(cx.assets, &[model])?;
        Ok(model)
    }

    /// Stops a test whose loader thread never answers. No test checks it: a
    /// loaded host may not schedule that thread for seconds.
    const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

    fn wait_for_test_models(assets: &mut assets::Assets, ids: &[ModelId]) -> Result<(), Error> {
        poll_assets_until(assets, ids, |assets| {
            ids.iter().all(|&id| assets.model_complete(id))
        })
    }

    /// Polls the loader until `done`, or until one of `ids` fails to load.
    fn poll_assets_until(
        assets: &mut assets::Assets,
        ids: &[ModelId],
        done: impl Fn(&assets::Assets) -> bool,
    ) -> Result<(), Error> {
        // wall-clock: hang guard
        let deadline = std::time::Instant::now() + HANG_GUARD;
        while !done(assets) {
            assets.poll(|_| {});
            if let Some(error) = ids.iter().find_map(|&id| assets.error(id)) {
                return Err(error.to_owned().into());
            }
            // wall-clock: hang guard
            if std::time::Instant::now() >= deadline {
                return Err("test asset load timed out".into());
            }
            std::thread::yield_now();
        }
        Ok(())
    }

    impl Workload {
        fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
            let model = load_test_model(cx, &scene_model(), 8)?;
            let graph = cx.anim.load_graph(
                &DataPath::from_bytes(
                    "unit.graph.json",
                    &br#"{"graph":"unit","params":{"speed":"f32","lead":"foot"},"layers":[
                    {"name":"base","timeline":"world","initial":"idle","states":{
                        "idle":{"clip":"idle","loop":true},
                        "locomotion":{"blend1d":{"param":"speed","points":[
                            [0,{"clip":"idle","playback_scale":1.0}],
                            [1,{"clip":"idle","playback_scale":2.0}]]},"loop":true},
                        "stop":{"clip":"idle","loop":false,"hold_last":true}},
                     "transitions":[
                        {"from":"idle","to":"locomotion","when":"speed > 0.5","blend":0.1},
                        {"from":"locomotion","to":"stop","when":"speed < 0.2","blend":0.1},
                        {"from":"stop","to":"locomotion","when":"speed > 0.5","blend":0.1}]},
                    {"name":"upper","timeline":"rig","states":{"idle":{"clip":"idle","loop":true}}},
                    {"name":"mirrored","timeline":"rig","states":{"warp":{
                        "variants":{"foot_l":"idle","foot_r":["missing"]},
                        "pick":"planted_foot","pick_param":"lead","loop":true}}}
                ]}"#[..],
                    0,
                ),
                &GraphVars::default(),
            )?;
            let speed = cx.anim.param(graph, "speed");
            let rigs =
                std::array::from_fn(|_| cx.anim.add_rig(model, graph, &RigConfig::default()));
            let lead = cx.anim.param(graph, "lead");
            for &rig in &rigs {
                cx.anim
                    .rig(rig)
                    .set_foot_param(lead, crate::anim::Foot::Right);
            }
            cx.render.preset = Preset::Medium;
            cx.render.prewarm_models(&[model]);
            cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
            cx.render.set_capture_class(model, MODEL_COLOR);
            cx.vfx.load_recipes(&DataPath::from_bytes(
                "allocation-gate.json",
                &br#"{"recipe":"dot","anchor":"event","clock":"world","life":2.0,"priority":"minor","layers":[{"quad":{"shape":"glow","size":0.3}}]}"#[..],
                0,
            ))?;
            let effect = (
                cx.vfx.register_quad_shader(
                    "allocation gate glow",
                    "fn shade(v: Fragment) -> vec4<f32> { return atlas_sample(v, v.uv); }",
                )?,
                cx.vfx
                    .register_texture("allocation gate atlas", [2, 2], vec![255; 16])?,
            );
            let screen = cx.ui.load_screen(&DataPath::from_bytes(
                "allocation-gate.screen.json",
                &br#"{"screen":"match","layer":"hud","root":{"box":{"children":[
                    {"box":{"style":{"size":[480,120],"background":[0.8,0.1,0.3,1.0]}}},
                    {"box":{"style":{"size":[480,120],"background":[0.1,0.3,0.8,1.0]}}},
                    {"image":{"image":"preview","style":{"size":[64,64],"background":[0.2,0.2,0.2,1.0]}}}
                ]}}}"#[..],
                0,
            ))?;
            cx.ui.register_target_image("preview", GATE_TARGET);
            cx.ui.push(screen);
            Ok(Self {
                model,
                rigs,
                ticks: 0,
                effect,
                overlay_calls: 0,
                mirrored_overrides: 0,
                edit_calls: 0,
                speed,
                saw_blend: false,
                saw_two_blend_weights: false,
                saw_previous: false,
                saw_duration: false,
            })
        }
    }

    impl Game for Workload {
        fn simulate(&mut self, cx: &mut SimCx<'_>) {
            let _ = cx.input.tick_latch().consume();
            self.ticks += 1;
        }

        fn present(&mut self, cx: &mut PresentCx<'_>) {
            if self.ticks <= 2 {
                // Render once, then leave the target registered and idle.
                cx.render_target(
                    GATE_TARGET,
                    [32, 32],
                    TargetView {
                        view: Mat4::IDENTITY,
                        projection: Mat4::IDENTITY,
                        eye: Vec3::ZERO,
                        clear: crate::render::wgpu::Color {
                            g: 1.0,
                            ..crate::render::wgpu::Color::BLACK
                        },
                        lighting: None,
                    },
                );
            }
            let eye = Vec3::new(0.0, 3.0, 8.0);
            let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
            let projection = rh::proj::directx::orthographic(-4.0, 4.0, -3.0, 3.0, 0.1, 20.0);
            cx.camera.set_matrices(view, projection);
            if self.ticks == 300 {
                cx.vfx.quad(Quad {
                    origin: Vec3::Y,
                    shader: self.effect.0,
                    texture: self.effect.1,
                    ..Default::default()
                });
            }
            cx.scene.set_game_uniform(bytemuck::bytes_of(&[0.0_f32; 4]));
            let speed = if (cx.time.index / 8).is_multiple_of(2) {
                0.6
            } else {
                0.0
            };
            for rig in self.rigs {
                cx.anim.rig(rig).set_param(self.speed, speed);
            }
            for (index, rig) in self.rigs.into_iter().enumerate() {
                let root =
                    Affine3A::from_translation(Vec3::new(-2.25 + index as f32 * 1.5, 0.0, 0.0));
                cx.anim.rig(rig).set_root(root);
                // An already-world-space palette must ignore the supplied root.
                cx.scene.skinned_at(
                    self.model,
                    Lod::Lod0,
                    rig,
                    root,
                    &Look::default(),
                    [[1.0; 4], [0.0; 4]],
                );
                if cx.time.index.is_multiple_of(120) {
                    cx.vfx.spawn(
                        RecipeId(0),
                        Anchor::Point(Vec3::from(root.translation) + Vec3::Y),
                        &SpawnParams::default(),
                    );
                }
            }
            for index in 0..12 {
                let root = Affine3A::from_scale_rotation_translation(
                    Vec3::splat(0.45),
                    Quat::IDENTITY,
                    Vec3::new(
                        (index % 6) as f32 - 2.5,
                        0.0,
                        (index / 6) as f32 * 3.0 - 1.5,
                    ),
                );
                cx.scene.mesh(self.model, root, &Look::default());
            }
            // A valid asset with an unpublished rig must never produce an origin draw.
            if cx.time.index.is_multiple_of(2) {
                cx.scene
                    .skinned(self.model, Lod::Lod0, RigId(4), &Look::default());
            }
        }

        fn ui(&mut self, _: &mut UiCx<'_>) {}

        fn pose_hooks(&mut self) -> Option<&mut dyn PoseHooks> {
            Some(self)
        }
    }

    impl PoseHooks for Workload {
        fn sample_overlay(&mut self, sample: &mut OverlaySample<'_>) {
            self.overlay_calls += 1;
            if sample.mirrored() {
                self.mirrored_overrides += 1;
            }
            assert!(sample.set_time(1, sample.seconds + 0.1));
        }

        fn edit_pose(&mut self, edit: &mut PoseEdit<'_>) {
            self.edit_calls += 1;
            let mut sum = 0.0;
            for layer in edit.layers() {
                sum += layer.state().unwrap_or(0) as f32
                    + layer.elapsed()
                    + layer.duration().unwrap_or(0.0)
                    + layer.weight()
                    + layer.phase()
                    + layer.cadence()
                    + layer.speed();
                if let Some(name) = layer.state_name() {
                    sum += name.len() as f32;
                }
                if !layer.blend().is_empty() {
                    self.saw_blend = true;
                }
                let mut positive_weights = 0;
                for &(clip, weight) in layer.blend() {
                    sum += clip.0 as f32 + weight;
                    positive_weights += usize::from(weight > 0.0);
                }
                if positive_weights >= 2 {
                    self.saw_two_blend_weights = true;
                }
                if layer.duration().is_some() {
                    self.saw_duration = true;
                }
                if let Some(previous) = layer.previous() {
                    self.saw_previous = true;
                    sum += previous.state() as f32
                        + previous.state_name().len() as f32
                        + previous.age();
                }
            }
            if let Some(layer) = edit.layer(LayerId(0)) {
                sum += layer.state().unwrap_or(0) as f32 + layer.weight();
            }
            assert!(sum.is_finite());
            edit.translations_mut()[0].y += 0.01;
        }
    }

    #[test]
    fn headless_audio_applies_settings_and_retires_a_cue_while_minimized() -> Result<(), Error> {
        use crate::audio::{Bus, Emit, PlayParams, SoundId, VoiceHandle};

        struct AudioGame {
            sound: SoundId,
            voice: Option<VoiceHandle>,
            retired_while_minimized: bool,
        }

        impl Game for AudioGame {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                if cx.time.index == 0 {
                    assert_eq!(cx.audio.bus_volume(Bus::Master), 0.5);
                    self.voice = Some(
                        cx.audio
                            .play_one_shot(self.sound, Emit::Ui, &PlayParams::default())
                            .expect("null-backend cue"),
                    );
                } else {
                    for (bus, volume) in [
                        (Bus::Master, 0.5),
                        (Bus::Music, 0.25),
                        (Bus::Sfx, 0.375),
                        (Bus::Ui, 0.625),
                        (Bus::Voice, 0.75),
                    ] {
                        assert_eq!(cx.audio.bus_volume(bus), volume);
                    }
                    self.retired_while_minimized =
                        cx.audio.voice_mix(self.voice.unwrap()).is_none();
                }
            }

            fn ui(&mut self, cx: &mut UiCx<'_>) {
                assert_eq!(cx.time.index, 0, "minimized frame ran UI");
                cx.settings.audio.music = 0.25;
                cx.settings.audio.sfx = 0.375;
                cx.settings.audio.ui = 0.625;
                cx.settings.audio.voice = 0.75;
            }
        }

        let mut client = Headless::new(
            HeadlessConfig {
                step_seconds: 0.25,
                ..Default::default()
            },
            |cx| {
                cx.settings.audio.master = 0.5;
                cx.audio.load_bank(&DataPath::from_bytes(
                    "test-bank.json",
                    &br#"{"beep":{"files":["unavailable.ogg"],"bus":"ui","duration":0.1}}"#[..],
                    0,
                ))?;
                Ok(AudioGame {
                    sound: cx.audio.sound("beep").expect("test cue"),
                    voice: None,
                    retired_while_minimized: false,
                })
            },
        )?;
        client.try_step()?;
        client.set_minimized(true);
        client.try_step()?;
        assert!(client.game().retired_while_minimized);
        Ok(())
    }

    /// Counts the hooks a frame ran and plays a tone on one frame.
    struct Hooks {
        simulated: u32,
        presented: u32,
        ui: u32,
        last_now: f64,
        tone: Option<(crate::audio::SoundId, u64)>,
    }

    impl Game for Hooks {
        fn simulate(&mut self, cx: &mut SimCx<'_>) {
            self.simulated += 1;
            self.last_now = cx.time.now;
        }

        fn present(&mut self, cx: &mut PresentCx<'_>) {
            self.presented += 1;
            if let Some((sound, frame)) = self.tone
                && cx.time.index == frame
            {
                cx.audio
                    .play_one_shot(
                        sound,
                        crate::audio::Emit::Ui,
                        &crate::audio::PlayParams::default(),
                    )
                    .expect("tone");
            }
        }

        fn ui(&mut self, _: &mut UiCx<'_>) {
            self.ui += 1;
        }
    }

    fn hooks() -> Hooks {
        Hooks {
            simulated: 0,
            presented: 0,
            ui: 0,
            last_now: -1.0,
            tone: None,
        }
    }

    #[test]
    fn fast_forward_runs_the_simulation_on_the_scripted_clock_without_drawing() -> Result<(), Error>
    {
        let mut client = Headless::new(
            HeadlessConfig {
                step_seconds: 0.5,
                ..Default::default()
            },
            |_| Ok(hooks()),
        )?;
        client.step(2);
        assert_eq!(client.game().ui, 2);
        client.fast_forward(600)?;
        let game = client.game();
        assert_eq!((game.simulated, game.presented, game.ui), (602, 602, 2));
        assert_eq!(game.last_now, 601.0 * 0.5, "the scripted clock advanced");
        // The run is drawn again afterwards, and a minimized run stays minimized.
        client.step(1);
        assert_eq!(client.game().ui, 3);
        client.set_minimized(true);
        client.fast_forward(1)?;
        client.step(1);
        assert_eq!(client.game().ui, 3);
        Ok(())
    }

    /// Unsigned 8-bit mono PCM at 48 kHz holding a constant level.
    fn level_wave(frames: u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(44 + frames as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + frames).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        bytes.extend_from_slice(&48_000_u32.to_le_bytes());
        bytes.extend_from_slice(&48_000_u32.to_le_bytes());
        bytes.extend_from_slice(b"\x01\0\x08\0data");
        bytes.extend_from_slice(&frames.to_le_bytes());
        bytes.resize(44 + frames as usize, 192);
        bytes
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn offline_audio_renders_a_cue_from_the_frame_that_played_it() -> Result<(), Error> {
        const PER_FRAME: usize = 800;
        let make = |offline_audio| {
            Headless::new(
                HeadlessConfig {
                    step_seconds: 1.0 / 60.0,
                    offline_audio,
                    ..Default::default()
                },
                |cx| {
                    let wave: std::sync::Arc<[u8]> = level_wave(4_800).into();
                    cx.audio.load_bank_with(
                        &DataPath::from_bytes(
                            "tone-bank.json",
                            &br#"{"tone":{"files":["tone.wav"],"bus":"ui"}}"#[..],
                            0,
                        ),
                        |_| Ok(wave.clone()),
                    )?;
                    let sound = cx.audio.sound("tone").expect("tone cue");
                    Ok(Hooks {
                        tone: Some((sound, 3)),
                        ..hooks()
                    })
                },
            )
        };
        let mut client = make(true)?;
        let mut samples = Vec::new();
        for _ in 0..6 {
            client.try_step()?;
            let mut block = [[0.0; 2]; PER_FRAME];
            assert!(client.render_audio(&mut block));
            samples.extend(block.iter().map(|frame| frame[0].abs() + frame[1].abs()));
        }
        let first = samples.iter().position(|&level| level > 0.01);
        assert_eq!(
            first.map(|sample| sample / PER_FRAME),
            Some(3),
            "the tone starts in the block of the frame that played it"
        );
        assert!(
            samples[3 * PER_FRAME..4 * PER_FRAME]
                .iter()
                .all(|&level| level > 0.01)
        );

        // Without offline audio nothing is mixed and the block is left alone.
        let mut silent = make(false)?;
        silent.step(4);
        let mut block = [[7.0; 2]; 4];
        assert!(!silent.render_audio(&mut block));
        assert_eq!(block, [[7.0; 2]; 4]);
        Ok(())
    }

    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    #[test]
    fn idle_asset_watcher_allocates_nothing() -> Result<(), Error> {
        let dir = std::env::temp_dir().join(format!("amper-idle-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let mut client = Headless::new(HeadlessConfig::default(), |cx| {
            cx.watch_assets(&dir)?;
            cx.assets.watch_data(dir.join("tuning.json"))?;
            Workload::new(cx)
        })?;
        client.step(300);
        let before = allocations();
        client.step(240);
        assert_eq!(allocations() - before, 0);
        drop(client);
        std::fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn steady_state_headless_frame_has_zero_allocations() -> Result<(), Error> {
        let mut client = Headless::new(HeadlessConfig::default(), Workload::new)?;
        client.step(300);
        assert!(client.game().mirrored_overrides > 0);
        {
            let game = client.game();
            game.saw_blend = false;
            game.saw_two_blend_weights = false;
            game.saw_previous = false;
            game.saw_duration = false;
        }
        let before = allocations();
        let overlays = client.game().overlay_calls;
        let mirrored = client.game().mirrored_overrides;
        let edits = client.game().edit_calls;
        // Keys take the window path through text entry to the action map with no field edited.
        let key = crate::ui::KeyStroke::named(
            winit::keyboard::KeyCode::Space,
            winit::keyboard::NamedKey::Space,
            true,
        );
        let release = crate::ui::KeyStroke {
            pressed: false,
            text: None,
            ..key.clone()
        };
        for _ in 0..3_000 {
            client.key(&key);
            client.key(&release);
            client.step(1);
        }
        let measured = allocations() - before;
        assert_eq!(client.game().ticks, 3_300);
        assert!(client.game().overlay_calls > overlays);
        assert!(client.game().mirrored_overrides > mirrored);
        assert!(client.game().edit_calls > edits);
        assert!(client.game().saw_blend, "hook never saw blend weights");
        assert!(
            client.game().saw_two_blend_weights,
            "hook never saw two positive blend weights"
        );
        assert!(client.game().saw_previous, "hook never saw a transition");
        assert!(
            client.game().saw_duration,
            "hook never saw a state duration"
        );
        assert_eq!(measured, 0);
        Ok(())
    }

    #[test]
    fn warmed_ui_placement_and_paint_keep_their_buffers() -> Result<(), Error> {
        use crate::ui::Ui;

        let mut ui = Ui::default();
        ui.load_font(&DataPath::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
        ))?;
        ui.register_image("ink", [1, 1], &[128, 128, 128, 255])?;
        ui.register_target_image("preview", GATE_TARGET);
        let screen = ui.load_screen(&DataPath::from_bytes(
            "allocation-gate.screen.json",
            &br#"{"screen":"hud","layer":"hud","root":{"box":{"children":[
                {"box":{"id":"card","style":{"anchor":"top_left","left":400,"top":400,
                    "size":[480,180],"image":"ink","tile":true,"tile_scale":8,
                    "blend":"multiply","mask":"ink"},"children":[
                    {"image":{"image":"preview","style":{"size":[64,64]}}},
                    {"text":{"text":"WWWWWWWWWWWW","style":{"size":[160,90],"font_size":56,
                        "letter_spacing":8,"overflow":"ellipsis"}}}
                ]}}
            ]}},"world_labels":{"outlined":{"font_size":36,
                "outline":{"width":2,"colour":[1,0,0]},
                "shadow":{"offset":[2,2],"colour":[0,0,0],"softness":1}}}}"#[..],
            0,
        ))?;
        ui.push(screen);
        let card = ui.node(screen, "card").unwrap();
        let style = ui.world().label_style("outlined").unwrap();
        let label = ui.world().register_text("label", "H");
        let rigs = crate::anim::Anim::default();
        let mut compose = |angle| {
            assert!(ui.set_rotation(card, angle, None));
            ui.world().label(Vec3::new(0.0, 0.0, 0.5), label, style);
            ui.update(Default::default(), &rigs, Mat4::IDENTITY);
            ui.compose([2560, 1440], Mat4::IDENTITY);
            assert!(ui.stats().quads > 6);
        };
        for _ in 0..120 {
            compose(20.0);
        }
        let before = allocations();
        for _ in 0..120 {
            compose(30.0);
            compose(20.0);
        }
        assert_eq!(allocations() - before, 0);
        Ok(())
    }

    /// The UI's `dev` tools are compiled into this test build. Off, or on with nothing to do,
    /// they add no allocation and no quad to a warmed frame.
    #[test]
    fn idle_ui_dev_tools_paint_and_allocate_nothing() -> Result<(), Error> {
        use crate::ui::{Ui, UiInput};

        let mut ui = Ui::default();
        ui.load_font(&DataPath::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
        ))?;
        ui.set_live_reload(true);
        let screen = ui.load_screen(&DataPath::from_bytes(
            "inspector-gate.screen.json",
            &br#"{"screen":"hud","layer":"hud","root":{"box":{"children":[
                {"button":{"id":"go","text":"Go","style":{"anchor":"top_left","left":400,
                    "top":400,"size":[480,180]}}}]}}}"#[..],
            0,
        ))?;
        ui.push(screen);
        let rigs = crate::anim::Anim::default();
        let mut now = 0.0;
        let mut compose = |ui: &mut Ui| {
            now += 1.0 / 60.0;
            assert!(ui.reload_settled(now).is_empty());
            ui.update(Default::default(), &rigs, Mat4::IDENTITY);
            ui.compose([2560, 1440], Mat4::IDENTITY);
            ui.stats().quads
        };
        for _ in 0..60 {
            compose(&mut ui);
        }
        let quads = compose(&mut ui);

        ui.set_inspector(true);
        ui.input(UiInput::Pointer(Vec2::new(500.0, 450.0)));
        for _ in 0..60 {
            assert!(compose(&mut ui) > quads);
        }
        ui.set_inspector(false);
        ui.input(UiInput::Pointer(Vec2::new(500.0, 450.0)));
        for _ in 0..60 {
            assert_eq!(compose(&mut ui), quads);
        }
        let before = allocations();
        for _ in 0..240 {
            compose(&mut ui);
        }
        assert_eq!(allocations() - before, 0);
        Ok(())
    }

    /// A screen paints without allocating in each size class once that class is warm. The
    /// frame of a switch lays the screen out again and may allocate; a class worn for the first
    /// time also warms its new text sizes over a few frames. Back in a class it has worn, the
    /// screen allocates nothing from the frame after the switch.
    #[test]
    fn online_ui_frames_do_not_allocate() -> Result<(), Error> {
        use crate::ui::{LayerName, Ui, UiScale, online::*};
        let rigs = crate::anim::Anim::default();
        for theme in [DUSK, CLAY] {
            let mut ui = Ui::default();
            ui.load_font(&DataPath::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/assets/Inter-Regular.ttf"),
            ))?;
            ui.set_scale_policy(UiScale::Auto);
            let kit = Screens::load(&mut ui, theme)?;
            ui.model().set_text(kit.code, "K7M2Q9");
            for size in [[390, 844], [1280, 720]] {
                for page in PAGES {
                    ui.push(kit.screen(page));
                    let mut frame = |i: u32| {
                        kit.tick(&mut ui, page, i as f32 / 60.);
                        kit.party(&mut ui, &["You", "Rook"], 4);
                        kit.lobby(
                            &mut ui,
                            &[LobbyRow {
                                team: "A",
                                name: "You",
                                faction: "",
                                ready: true,
                            }],
                            false,
                            true,
                            true,
                        );
                        kit.loading(
                            &mut ui,
                            &[LoadRow {
                                name: "You",
                                task: "Arena model",
                                done: 1,
                                total: Some(2),
                            }],
                        );
                        kit.progress(&mut ui, "Arena model", 1, Some(2));
                        ui.update(Default::default(), &rigs, Mat4::IDENTITY);
                        ui.compose(size, Mat4::IDENTITY);
                    };
                    for i in 0..12 {
                        frame(i);
                    }
                    let before = allocations();
                    for i in 12..20 {
                        frame(i);
                    }
                    assert_eq!(allocations(), before, "{page:?} {size:?}");
                    ui.pop(LayerName::Menu);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn a_screen_with_size_classes_paints_without_allocating_once_each_class_is_warm()
    -> Result<(), Error> {
        use crate::ui::Ui;

        let mut ui = Ui::default();
        ui.load_font(&DataPath::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
        ))?;
        let screen = ui.load_screen(&DataPath::from_bytes(
            "size-class-gate.screen.json",
            &br#"{"screen":"hud","layer":"hud",
                "size_classes":[{"name":"narrow","max_width":1000},{"name":"wide"}],
                "root":{"box":{"children":[
                {"box":{"id":"card","style":{"anchor":"top_left","left":400,"top":400,
                    "size":[480,180],"background":[0.2,0.2,0.2]},
                    "size_classes":{"narrow":{"style":{"left":100,"size":[300,240],
                        "background":[0.6,0.2,0.2]}}},
                    "children":[
                    {"text":{"text":"Gold 1,250","style":{"font_size":40,
                        "text_shadow":{"colour":[0,0,0],"softness":4},
                        "text_glow":{"colour":[1,1,0],"radius":6},
                        "text_gradient":{"top":[1,1,1],"bottom":[1,0.5,0]}},
                        "size_classes":{"narrow":{"style":{"font_size":64}}}}},
                    {"box":{"id":"wide_only","style":{"size":[40,40]},
                        "size_classes":{"narrow":{"visible":false}}}}
                ]}}
            ]}}}"#[..],
            0,
        ))?;
        ui.push(screen);
        let card = ui.node(screen, "card").unwrap();
        let rigs = crate::anim::Anim::default();
        let compose = |ui: &mut Ui| {
            ui.update(Default::default(), &rigs, Mat4::IDENTITY);
            ui.compose([2560, 1440], Mat4::IDENTITY);
            assert!(ui.stats().quads > 2);
        };
        // A 2560-point window, then the same window at four pixels a point: 640 points.
        let mut rects = Vec::new();
        for (factor, class, worn) in [
            (1.0, "wide", false),
            (4.0, "narrow", false),
            (1.0, "wide", true),
        ] {
            ui.set_scale_factor(factor);
            // The switch frame, then a warm-up only for a class not worn before.
            let warm = if worn { 1 } else { 60 };
            for _ in 0..warm {
                compose(&mut ui);
            }
            assert_eq!(ui.size_class(screen), Some(class));
            rects.push(ui.node_rect(card).unwrap());
            let before = allocations();
            for _ in 0..120 {
                compose(&mut ui);
            }
            assert_eq!(allocations() - before, 0, "{class}");
        }
        assert_ne!(rects[0], rects[1]);
        assert_eq!(rects[0], rects[2]);
        Ok(())
    }

    #[test]
    fn a_headless_run_reports_the_pipeline_warmth_the_test_sets() -> Result<(), Error> {
        /// Records what each context reported, in call order per frame.
        #[derive(Default)]
        struct Probe(Vec<bool>);

        impl Game for Probe {
            fn simulate(&mut self, cx: &mut SimCx<'_>) {
                self.0.push(cx.render.pipelines_warm());
            }
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                self.0.push(cx.render.pipelines_warm());
            }
            fn ui(&mut self, cx: &mut UiCx<'_>) {
                self.0.push(cx.render.pipelines_warm());
            }
        }

        let mut run = Headless::new(HeadlessConfig::default(), |cx| {
            cx.menu_first(); // Headless has no desktop worker.
            Ok(Probe::default())
        })?;
        run.step(1);
        let seen = std::mem::take(&mut run.game().0);
        assert!(!seen.is_empty() && seen.iter().all(|&warm| warm));

        run.set_pipelines_warm(false);
        run.step(1);
        let cold = std::mem::take(&mut run.game().0);
        assert_eq!(cold.len(), seen.len());
        assert!(cold.iter().all(|&warm| !warm));

        run.set_pipelines_warm(true);
        run.step(1);
        assert!(run.game().0.iter().all(|&warm| warm));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_png_and_allocation_gate() -> Result<(), Error> {
        gpu_gate(Gpu::Lavapipe, Backend::Vulkan, "lavapipe", 3_000)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_world_ui_uses_scaled_scene_depth() -> Result<(), Error> {
        use crate::{
            render::primitives,
            ui::{Bar, BarOptions},
        };

        const BOX: ModelId = ModelId(10);
        struct Bars;
        impl Game for Bars {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_view_projection(Mat4::IDENTITY);
                cx.scene.mesh(
                    BOX,
                    Affine3A::from_scale_rotation_translation(
                        Vec3::new(0.7, 0.8, 0.2),
                        Quat::IDENTITY,
                        Vec3::new(0.0, 0.0, 0.5),
                    ),
                    &Look::default(),
                );
            }

            fn ui(&mut self, cx: &mut UiCx<'_>) {
                if cx.time.index == 0 {
                    return;
                }
                let bar = Bar {
                    fill: 1.0,
                    trail: 1.0,
                    overlay: 0.0,
                    color: [0.0, 1.0, 0.0],
                };
                let options = BarOptions {
                    size: Some([160.0, 70.0]),
                    ..BarOptions::default()
                };
                let overlay = BarOptions {
                    occlude: false,
                    ..options
                };
                for (x, z, options) in [
                    (0.0, 0.8, options),
                    (0.18, 0.2, options),
                    (-0.18, 0.8, overlay),
                    (0.55, 0.8, options),
                ] {
                    cx.ui.world().bar_with(Vec3::new(x, 0.45, z), &bar, options);
                }
            }
        }

        for preset in [Preset::High, Preset::Medium] {
            let mut client = Headless::new(
                HeadlessConfig {
                    gpu: Gpu::Lavapipe,
                    size: [256, 160],
                    ..Default::default()
                },
                |cx| {
                    cx.render.preset = preset;
                    cx.settings.display.render_scale = Some(0.625);
                    cx.render.register_model(BOX, primitives::cuboid());
                    cx.render
                        .set_material_module(BOX, primitives::unlit_material([1.0; 3]));
                    Ok(Bars)
                },
            )?;

            client.try_step()?;
            let scene = client.try_screenshot()?;
            assert_ne!(
                pixel_at(&scene, 128, 47),
                pixel_at(&scene, 198, 47),
                "{preset:?}: box must cover the rear bar's pixel"
            );
            client.try_step()?;
            let ui = client.try_screenshot()?;
            assert_eq!(
                pixel_at(&ui, 128, 47),
                pixel_at(&scene, 128, 47),
                "{preset:?}: rear bar must be hidden by the box"
            );
            for (pixel, case) in [
                (151, "front"),
                (105, "occlusion disabled"),
                (198, "outside the box"),
            ] {
                let [r, g, b, _] = pixel_at(&ui, pixel, 47);
                assert!(
                    g > 240 && r < 15 && b < 15,
                    "{preset:?}: {case} bar should be green, got ({r}, {g}, {b})"
                );
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_draws_images_after_the_ui_atlas_grows() -> Result<(), Error> {
        #[derive(Default)]
        struct AtlasScreen {
            add_blue: bool,
            replace_green: bool,
        }

        fn register(ui: &mut crate::ui::Ui, name: &str, color: [u8; 4]) -> Result<(), Error> {
            ui.register_image(name, [2046, 1024], &color.repeat(2046 * 1024))
        }

        impl Game for AtlasScreen {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, cx: &mut UiCx<'_>) {
                if std::mem::take(&mut self.add_blue) {
                    register(cx.ui, "blue", [0, 0, 255, 255]).unwrap();
                }
                if std::mem::take(&mut self.replace_green) {
                    assert!(cx.ui.unregister_image("green"));
                    register(cx.ui, "green", [255, 255, 0, 255]).unwrap();
                    assert_eq!(cx.ui.clear_images("red"), 1);
                }
            }
        }
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [96, 32],
                ..Default::default()
            },
            |cx| {
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                register(cx.ui, "red", [255, 0, 0, 255])?;
                register(cx.ui, "green", [0, 255, 0, 255])?;
                let screen = cx.ui.load_screen(&DataPath::from_bytes(
                    "paged-images.screen.json",
                    &br#"{"screen":"pages","layer":"hud","root":{"box":{"style":{"flex":"row"},"children":[
                        {"image":{"image":"red","style":{"size":["33.333%","100%"]}}},
                        {"image":{"image":"green","style":{"size":["33.333%","100%"]}}},
                        {"nine":{"image":"blue","style":{"size":["33.333%","100%"]}}}
                    ]}}}"#[..],
                    0,
                ))?;
                cx.ui.push(screen);
                Ok(AtlasScreen::default())
            },
        )?;
        let centers = |image: &Image| {
            [16, 48, 80].map(|x| {
                let i = ((16 * image.width + x) * 4) as usize;
                <[u8; 4]>::try_from(&image.rgba[i..i + 4]).unwrap()
            })
        };
        client.try_step()?;
        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        let blue = [0, 0, 255, 255];
        let black = [0, 0, 0, 255];
        assert_eq!(centers(&client.screenshot()), [red, green, black]);

        client.game().add_blue = true;
        client.try_step()?;
        assert_eq!(centers(&client.screenshot()), [red, green, blue]);

        client.game().replace_green = true;
        client.try_step()?;
        assert_eq!(
            centers(&client.screenshot()),
            [black, [255, 255, 0, 255], blue]
        );
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn cosmetic_variants_golden() -> Result<(), Error> {
        use crate::render::{
            MaterialModule, MaterialPass, MaterialPhase, MaterialVariant, MaterialVariantId,
            SkinnedInstance, SocketAttachment, TargetView, wgpu::Color,
        };

        const TOOL: ModelId = ModelId(u32::MAX);
        struct Cosmetics {
            unit: ModelId,
            rigs: [RigId; 2],
            variants: [MaterialVariantId; 2],
            selected: [ModelId; 2],
            unused: ModelId,
            unload_left: bool,
        }

        impl Cosmetics {
            fn draw(&self, scene: &mut crate::render::Scene, socket: crate::core::SocketId) {
                let look = Look::default();
                for (rig, variant) in self.rigs.into_iter().zip(self.variants) {
                    scene.skinned_instance(
                        SkinnedInstance {
                            model: self.unit,
                            lod: Lod::Lod0,
                            rig,
                            root: Affine3A::IDENTITY,
                            variant: Some(variant),
                        },
                        &look,
                        look.payload(),
                    );
                }
                scene.attach_mesh(
                    SocketAttachment {
                        model: TOOL,
                        lod: Lod::Lod0,
                        rig: self.rigs[0],
                        socket,
                        local: Affine3A::from_scale_rotation_translation(
                            Vec3::new(0.45, 0.22, 1.0),
                            Quat::IDENTITY,
                            Vec3::X * 0.25,
                        ),
                        variant: None,
                    },
                    &look,
                    look.payload(),
                );
            }
        }

        impl Game for Cosmetics {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                if self.unload_left {
                    cx.assets.unload(self.selected[0]);
                }
                let left = if self.unload_left { -1.0 } else { -0.7 };
                for (rig, x) in self.rigs.into_iter().zip([left, 0.7]) {
                    cx.anim
                        .rig(rig)
                        .set_root(Affine3A::from_translation(Vec3::new(x, 0.2, 0.0)));
                }
                let eye = Vec3::Z * 4.0;
                let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
                cx.camera.set_matrices(
                    view,
                    rh::proj::directx::orthographic(-1.6, 1.6, -1.6, 1.6, 0.1, 10.0),
                );
                let socket = cx
                    .anim
                    .socket_id("socket_tool")
                    .expect("registered unit socket");
                self.draw(cx.scene, socket);
                self.draw(
                    cx.render_target(
                        TargetId(0),
                        [128, 64],
                        TargetView {
                            view,
                            projection: rh::proj::directx::orthographic(
                                -1.6, 1.6, 0.0, 1.6, 0.1, 10.0,
                            ),
                            eye,
                            clear: Color::BLACK,
                            lighting: None,
                        },
                    ),
                    socket,
                );
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: TEST_GPU,
                size: [128, 128],
                trace_capacity: 3,
                ..Default::default()
            },
            |cx| {
                let mut model = scene_model();
                let map = model.materials[0].base_color_texture.take();
                let texture = model.textures.pop().unwrap();
                model.skin.as_mut().unwrap().sockets.push(assets::Socket {
                    name: "socket_tool".into(),
                    bone: 1,
                });
                model.clips[0].tracks[0].translation =
                    Some(assets::Track::Constant(Vec3::Y * 0.95));
                let unit = load_test_model(cx, &model, 8)?;
                let graph = cx.anim.load_graph(
                    &DataPath::from_bytes(
                        "cosmetics.graph.json",
                        &br#"{"graph":"unit","layers":[{"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}}]}"#[..],
                        0,
                    ),
                    &GraphVars::default(),
                )?;
                let rigs =
                    std::array::from_fn(|_| cx.anim.add_rig(unit, graph, &RigConfig::default()));

                let mut material = model.materials[0].clone();
                material.base_color_texture = map;
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                let mut pass =
                    MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("paint"));
                pass.cull = None;
                cx.render.set_material_module(
                    unit,
                    MaterialModule {
                        label: "cosmetics fixture".into(),
                        source: r#"
                        @group(1) @binding(6) var detail: texture_2d<f32>;
                        @fragment fn paint(v: Fragment) -> @location(0) vec4<f32> {
                            return surface.color * textureSample(base_map, surface_sampler, v.uv)
                                * textureSample(detail, surface_sampler, v.uv);
                        }
                    "#
                        .into(),
                        passes: vec![pass],
                        textures: vec![texture.clone().into()],
                    },
                );
                let extra_pixels = |mut texture: Texture, rgba: [u8; 4]| {
                    texture.mips[0].bytes = rgba.repeat(64);
                    texture
                };
                let unused =
                    cx.assets
                        .reserve_path(DataPath::new("unused-variant.zpak"), None, false)?;
                cx.render.register_material_variant(MaterialVariant {
                    textures: Some(unused),
                    ..Default::default()
                });
                let mut selected = Vec::new();
                let mut variants = Vec::new();
                let mut selected_bytes = 0;
                for (name, paint, detail, tint) in [
                    (
                        "red",
                        [240, 75, 35, 255],
                        [255, 125, 255, 255],
                        [0.64, 1.0, 1.0, 1.0],
                    ),
                    (
                        "blue",
                        [35, 125, 240, 255],
                        [125, 255, 255, 255],
                        [1.0, 1.0, 0.65, 1.0],
                    ),
                ] {
                    let pack = Model {
                        materials: vec![material.clone()],
                        textures: vec![
                            extra_pixels(texture.clone(), paint),
                            extra_pixels(texture.clone(), detail),
                        ],
                        ..Default::default()
                    };
                    let packed = assets::write_zpak(&pack, 8, &assets::RustBlockEncoder)?;
                    selected_bytes += assets::read_zpak(&packed)?
                        .textures
                        .iter()
                        .flat_map(|texture| &texture.mips)
                        .map(|mip| mip.bytes.len())
                        .sum::<usize>();
                    let id = cx.assets.reserve_path(
                        DataPath::from_bytes(format!("{name}.zpak"), packed, 0),
                        None,
                        false,
                    )?;
                    selected.push(id);
                    variants.push(cx.render.register_material_variant(MaterialVariant {
                        textures: Some(id),
                        tint,
                        extra_textures: vec![Some(1)],
                    }));
                }
                assert_eq!(cx.assets.cpu_texture_bytes(), 0);
                for &id in &selected {
                    cx.assets.load(id)?;
                }
                wait_for_test_models(cx.assets, &selected)?;
                assert_eq!(cx.assets.cpu_texture_bytes(), selected_bytes);
                assert_eq!(cx.assets.requested_revision(unused), None);

                model.meshes[0].skinned = false;
                model.materials[0].base_color = [0.9, 0.75, 0.02, 1.0];
                cx.render.register_model(TOOL, model);
                cx.ui.register_target_image("cosmetics", TargetId(0));
                let screen = cx.ui.load_screen(&DataPath::from_bytes(
                    "cosmetics.screen.json",
                    &br#"{"screen":"cosmetics","layer":"hud","root":{"box":{"style":{"size":["100%","100%"],"flex":"column"},"children":[
                        {"box":{"style":{"size":["100%","50%"]}}},
                        {"image":{"image":"cosmetics","style":{"size":["100%","50%"]}}}
                    ]}}}"#[..],
                    0,
                ))?;
                cx.ui.push(screen);
                Ok(Cosmetics {
                    unit,
                    rigs,
                    unused,
                    unload_left: false,
                    selected: selected.try_into().unwrap(),
                    variants: variants.try_into().unwrap(),
                })
            },
        )?;

        client.try_step()?;
        let unused = client.game().unused;
        assert_eq!(client.assets().requested_revision(unused), None);
        assert_eq!(
            client.assets().cpu_texture_bytes(),
            0,
            "uploaded mip bytes were released"
        );
        assert_eq!(
            client.traces().rows().last().unwrap().model_uploads,
            3,
            "one unit and two texture sets"
        );
        let image = client.try_screenshot()?;
        for offset in [0, 64] {
            let red = pixel_at(&image, 36, 40 + offset);
            let blue = pixel_at(&image, 92, 40 + offset);
            let tool = pixel_at(&image, 46, 14 + offset);
            assert!(red[2] < red[0] / 2, "{red:?}");
            assert!(blue[0] < blue[2] / 2, "{blue:?}");
            assert!(tool[0] > 100 && tool[1] > 100 && tool[2] < 70, "{tool:?}");
        }
        let reference = include_bytes!("../../../tests/golden/cosmetics/match-and-preview.png");
        let mut reader = png::Decoder::new(std::io::Cursor::new(reference)).read_info()?;
        let mut rgba = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut rgba)?;
        assert_eq!([image.width, image.height], [frame.width, frame.height]);
        // The reference is byte-exact on lavapipe. Metal can round filtered
        // sRGB colours to the adjacent code point. Alpha must still match.
        let reference = &rgba[..frame.buffer_size()];
        assert_eq!(image.rgba.len(), reference.len());
        for (i, (&actual, &expected)) in image.rgba.iter().zip(reference).enumerate() {
            let rounding = u8::from(cfg!(target_os = "macos") && i % 4 != 3);
            assert!(
                actual.abs_diff(expected) <= rounding,
                "match and preview byte {i}: {actual} vs {expected}"
            );
        }

        let left = client.game().selected[0];
        let revision = client.assets().revision(left).unwrap();
        client.game().unload_left = true;
        client.try_step()?;
        assert_eq!(client.assets().requested_revision(left), None);
        let moved = client.try_screenshot()?;
        for offset in [0, 64] {
            assert_eq!(pixel_at(&moved, 46, 14 + offset), [0, 0, 0, 255]);
            let tool = pixel_at(&moved, 34, 14 + offset);
            assert!(tool[0] > 100 && tool[1] > 100 && tool[2] < 70, "{tool:?}");
            assert_ne!(
                pixel_at(&moved, 24, 40 + offset),
                pixel_at(&image, 36, 40 + offset)
            );
            assert_eq!(
                pixel_at(&moved, 92, 40 + offset),
                pixel_at(&image, 92, 40 + offset)
            );
        }
        let assets = client.runtime.assets_mut();
        assets.load(left)?;
        wait_for_test_models(assets, &[left])?;
        assert!(assets.revision(left).unwrap() > revision);
        client.game().unload_left = false;
        client.try_step()?;
        assert_eq!(client.traces().rows().last().unwrap().model_uploads, 1);
        assert!(client.try_screenshot()? == image, "reloaded skin differs");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_render_target_ui_golden() -> Result<(), Error> {
        use crate::render::{
            DirectionalLight, FrameInputs, LightingFrame, TargetId, TargetView, wgpu::Color,
        };

        struct UnitPreview;
        impl Game for UnitPreview {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                let eye = Vec3::Z * 4.0;
                let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
                cx.camera.set_matrices(
                    view,
                    rh::proj::directx::orthographic(-2.0, 2.0, -1.5, 1.5, 0.1, 10.0),
                );
                cx.scene.set_frame_inputs(FrameInputs {
                    lighting: Some(LightingFrame {
                        sun: DirectionalLight {
                            direction: Vec3::Z,
                            color: Vec3::splat(0.25),
                        },
                        sh: std::array::from_fn(
                            |i| if i == 0 { Vec3::splat(0.5) } else { Vec3::ZERO },
                        ),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
                cx.scene.mesh(
                    ModelId(u32::MAX),
                    Affine3A::from_translation(Vec3::new(1.25, -0.7, 0.0)),
                    &Look::default(),
                );

                let preview = TargetView {
                    view,
                    projection: rh::proj::directx::orthographic(-0.8, 0.8, -0.25, 1.05, 0.1, 10.0),
                    eye,
                    clear: Color {
                        r: 1.0,
                        ..Color::TRANSPARENT
                    },
                    lighting: None,
                };
                cx.render_target(TargetId(0), [48, 48], preview).skinned(
                    ModelId(u32::MAX),
                    Lod::Lod0,
                    RigId(0),
                    &Look::default(),
                );
                cx.render_target(
                    TargetId(1),
                    [4, 4],
                    TargetView {
                        clear: Color {
                            r: 1.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.5,
                        },
                        ..preview
                    },
                );
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [128, 72],
                trace_capacity: 2,
                ..Default::default()
            },
            |cx| {
                let mut model = scene_model();
                // Opaque materials must cover their samples even when the albedo alpha is below one.
                model.materials[0].base_color[3] = 0.5;
                cx.render.register_model(ModelId(u32::MAX), model);
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.render.post.exposure_ev = -1.0;
                cx.ui.register_target_image("unit", TargetId(0));
                cx.ui.register_target_image("swatch", TargetId(1));
                let screen = cx.ui.load_screen(&DataPath::from_bytes(
                "render-targets.screen.json",
                &br#"{"screen":"preview","layer":"hud","root":{"box":{"style":{"size":["100%","100%"]},"children":[
                    {"image":{"image":"unit","style":{"position":"absolute","left":160,"top":160,"size":[960,960],
                        "background":[0,0.25,0,1],"radius":160}}},
                    {"icon":{"image":"swatch","style":{"position":"absolute","left":1280,"top":160,"size":[320,320],
                        "radius":120,"opacity":0.5}}}
                ]}}}"#[..],
                0,
            ))?;
                cx.ui.push(screen);
                Ok(UnitPreview)
            },
        )?;
        let mut palettes = crate::core::PaletteArena::new(1, 1);
        palettes.write_rig(RigId(0)).unwrap()[0] = Mat4::from_translation(Vec3::X * 0.18);
        client.set_external_palettes(palettes);

        client.try_step()?;
        // Two targets and the main view share one palette upload for the frame.
        assert_eq!(
            client.traces().rows().last().unwrap().palette_bytes,
            size_of::<Mat4>(),
            "palette uploads once per frame"
        );
        let image = client.try_screenshot()?;
        let unit = pixel_at(&image, 37, 32);
        assert!(
            unit[2] > unit[1] && unit[1] > unit[0],
            "posed unit: {unit:?}"
        );
        assert_eq!(
            pixel_at(&image, 12, 32),
            [0, 64, 0, 255],
            "transparent clear"
        );
        assert_eq!(pixel_at(&image, 8, 8), [0, 0, 0, 255], "rounded panel");
        assert_eq!(
            pixel_at(&image, 64, 8),
            [0, 0, 0, 255],
            "rounded target pixels"
        );
        assert!(pixel_at(&image, 72, 16)[0] > 80, "translucent swatch");
        assert!(pixel_at(&image, 104, 48)[2] > 100, "main scene mesh");

        // FNV-1a of the unencoded RGBA frame on lavapipe.
        let hash = image
            .rgba
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
            });
        assert_eq!(hash, 0x1db0_9dc8_abec_4755, "render target frame hash");

        // Grow the shared palette past its initial 256 joints after both targets have
        // cached their bind groups. The frame must rebind and keep the same pose.
        let mut grown = crate::core::PaletteArena::new(1, 300);
        // Move the unit out of view: stale bind groups would keep the old pose.
        grown.write_rig(RigId(0)).unwrap()[0] = Mat4::from_translation(Vec3::X * 1.6);
        client.set_external_palettes(grown);
        client.try_step()?;
        assert_eq!(
            client.traces().rows().last().unwrap().palette_bytes,
            300 * size_of::<Mat4>(),
            "the grown shared palette uploads once"
        );
        assert_ne!(
            client.try_screenshot()?,
            image,
            "growth rebinds the shared palette"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_late_ui_target_pipeline_charges_the_active_collector_after_rebuild()
    -> Result<(), Error> {
        use crate::{
            render::{TargetView, wgpu::Color},
            shell::gpu::{OFFSCREEN_FORMAT, Renderer},
            ui::ScreenId,
        };

        struct LateUiTarget {
            frame: u32,
            plain: ScreenId,
            late: ScreenId,
            plain_pushed: bool,
            late_pushed: bool,
        }
        impl Game for LateUiTarget {
            fn simulate(&mut self, _: &mut SimCx<'_>) {
                self.frame += 1;
            }

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
                cx.render_target(
                    TargetId(0),
                    [8, 8],
                    TargetView {
                        view: Mat4::IDENTITY,
                        projection: Mat4::IDENTITY,
                        eye: Vec3::Z,
                        clear: Color::TRANSPARENT,
                        lighting: None,
                    },
                );
            }

            fn ui(&mut self, cx: &mut UiCx<'_>) {
                if !self.plain_pushed {
                    cx.ui.push(self.plain);
                    self.plain_pushed = true;
                }
                if self.frame >= 2 && !self.late_pushed {
                    cx.ui.push(self.late);
                    self.late_pushed = true;
                }
            }
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32; 2],
                ..Default::default()
            },
            |cx| {
                let plain = cx.ui.load_screen(&DataPath::from_bytes(
                    "plain.screen.json",
                    &br#"{"screen":"plain","layer":"hud","root":{"box":{"style":{"size":["100%","100%"]},"children":[
                        {"box":{"style":{"size":[960,960],"background":[0,1,0,1]}}}
                    ]}}}"#[..],
                    0,
                ))?;
                let late = cx.ui.load_screen(&DataPath::from_bytes(
                    "late.screen.json",
                    &br#"{"screen":"late","layer":"hud","root":{"box":{"style":{"size":["100%","100%"]},"children":[
                        {"image":{"image":"late","style":{"position":"absolute","left":0,"top":0,"size":[960,960]}}}
                    ]}}}"#[..],
                    0,
                ))?;
                cx.ui.register_target_image("late", TargetId(0));
                Ok(LateUiTarget {
                    frame: 0,
                    plain,
                    late,
                    plain_pushed: false,
                    late_pushed: false,
                })
            },
        )?;
        client.try_step()?;

        // The first frame created the alpha, multiply and world UI pipelines under the first collector.
        let (target, renderer) = client.target.as_mut().expect("real GPU");
        let before = renderer.pipeline_counts_for_test();
        let old_collector = renderer.pipeline_collector().clone();
        assert_eq!(before.ui, 3);
        let mut rebuilt =
            Renderer::new(&target.gpu, OFFSCREEN_FORMAT, client.runtime.render_setup())?;
        rebuilt.take_models(&target.gpu, renderer);
        *renderer = rebuilt;

        // The next frame draws the target image for the first time. The UI renderer is
        // reused, so the target-sampling pipeline must charge the active collector.
        client.try_step()?;
        let (_, renderer) = client.target.as_ref().expect("real GPU");
        let after = renderer.pipeline_counts_for_test();
        assert_eq!(
            after.ui, 1,
            "late UI target pipeline charged the rebuilt collector"
        );
        assert_eq!(
            old_collector.counts().ui,
            3,
            "the retired collector is unchanged"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_render_target_resize_retains_and_releases_ui_image() -> Result<(), Error> {
        use crate::render::{TargetId, TargetView, wgpu::Color};

        struct ResizePreview {
            size: Option<[u32; 2]>,
            remove: bool,
            invalid_other: bool,
            fail_uniform: bool,
        }

        impl Game for ResizePreview {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                if self.remove {
                    cx.remove_render_target(TargetId(0));
                }
                let view = TargetView {
                    view: Mat4::IDENTITY,
                    projection: Mat4::IDENTITY,
                    eye: Vec3::ZERO,
                    clear: Color {
                        g: 1.0,
                        ..Color::BLACK
                    },
                    lighting: None,
                };
                if let Some(size) = self.size {
                    let scene = cx.render_target(TargetId(0), size, view);
                    if self.fail_uniform {
                        // Not a multiple of four: the frame fails while encoding the resized target.
                        scene.set_game_uniform(&[1, 2, 3]);
                    }
                }
                if self.invalid_other {
                    cx.render_target(TargetId(1), [0, 2], view);
                }
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32, 16],
                ..Default::default()
            },
            |cx| {
                cx.render.preset = Preset::Medium;
                cx.render.post.ldr_grade = Some(
                "fn game_grade(c: vec3<f32>, uv: vec2<f32>) -> vec3<f32> { return vec3(uv.x * c.g, 0.0, 0.0); }".into(),
            );
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.ui.register_target_image("preview", TargetId(0));
                let screen = cx.ui.load_screen(&DataPath::from_bytes(
                "resize-preview.screen.json",
                &br#"{"screen":"resize","layer":"hud","root":{"image":{"image":"preview","style":{"size":["100%","100%"]}}}}"#[..],
                0,
            ))?;
                cx.ui.push(screen);
                Ok(ResizePreview {
                    size: Some([1, 1]),
                    remove: false,
                    invalid_other: false,
                    fail_uniform: false,
                })
            },
        )?;

        let edges = |image: &Image| [pixel_at(image, 4, 8), pixel_at(image, 27, 8)];
        client.try_step()?;
        let [left, right] = edges(&client.try_screenshot()?);
        assert_eq!(left, right, "one texel covers the entire image");
        assert!(left[0] > 180);

        client.game().size = Some([8, 2]);
        client.try_step()?;
        let resized = client.try_screenshot()?;
        let [left, right] = edges(&resized);
        assert!(right[0] > left[0] + 70, "resize must expose the new texels");

        client.game().size = None;
        client.try_step()?;
        assert_eq!(
            client.try_screenshot()?,
            resized,
            "idle target retains its image"
        );

        // A collapsed or oversized panel skips only that submission. The frame succeeds,
        // the last valid image stays, and an invalid sibling does not block a valid target.
        for size in [[0, 0], [u32::MAX, 4]] {
            client.game().size = Some(size);
            client.game().invalid_other = true;
            client.try_step()?;
            assert_eq!(
                client.try_screenshot()?,
                resized,
                "invalid size keeps the previous image"
            );
        }
        client.game().invalid_other = false;

        // A resize that installs a fresh attachment and then fails before submission must
        // not expose that attachment. The UI keeps the last successfully rendered one.
        client.game().size = Some([16, 4]);
        client.game().fail_uniform = true;
        let error = client.try_step().unwrap_err().to_string();
        assert!(error.contains("game uniform"), "{error}");
        client.game().fail_uniform = false;
        client.game().size = Some([0, 0]);
        client.game().invalid_other = true;
        client.try_step()?;
        assert_eq!(
            client.try_screenshot()?,
            resized,
            "failed resize keeps the rendered image"
        );

        // A valid target renders while an invalid sibling stays active.
        client.game().size = Some([1, 1]);
        client.try_step()?;
        let recovered = client.try_screenshot()?;
        let edges_now = edges(&recovered);
        assert_eq!(edges_now[0], edges_now[1], "one texel after recovery");
        assert_ne!(
            recovered, resized,
            "valid recovery renders beside an invalid sibling"
        );
        client.game().invalid_other = false;

        client.game().size = None;
        client.game().remove = true;
        client.try_step()?;
        assert_eq!(edges(&client.try_screenshot()?), [[0, 0, 0, 255]; 2]);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_idle_render_target_keeps_only_its_picture() -> Result<(), Error> {
        use crate::render::{TargetId, TargetView, wgpu::Color};

        struct Portrait {
            draw: bool,
            bytes: u64,
        }

        impl Game for Portrait {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                if let Some(memory) = cx.render.gpu_memory(0) {
                    self.bytes = memory.allocated_bytes;
                }
                if self.draw {
                    let clear = Color {
                        g: 1.0,
                        ..Color::BLACK
                    };
                    cx.render_target(
                        TargetId(0),
                        [1024, 1024],
                        TargetView {
                            view: Mat4::IDENTITY,
                            projection: Mat4::IDENTITY,
                            eye: Vec3::ZERO,
                            clear,
                            lighting: None,
                        },
                    );
                }
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32, 16],
                ..Default::default()
            },
            |cx| {
                cx.render.preset = Preset::High;
                cx.ui.register_target_image("portrait", TargetId(0));
                let screen = cx.ui.load_screen(&DataPath::from_bytes(
                    "portrait.screen.json",
                    &br#"{"screen":"portrait","layer":"hud","root":{"image":{"image":"portrait","style":{"size":["100%","100%"]}}}}"#[..],
                    0,
                ))?;
                cx.ui.push(screen);
                Ok(Portrait {
                    draw: true,
                    bytes: 0,
                })
            },
        )?;
        for _ in 0..4 {
            client.try_step()?;
        }
        let shown = client.try_screenshot()?;
        let drawing = client.game().bytes;
        client.game().draw = false;
        for _ in 0..80 {
            client.try_step()?;
        }
        assert_eq!(client.try_screenshot()?, shown, "the picture stays");
        let resting = client.game().bytes;
        // High draws with 4 samples of 8-byte colour. The multisample buffer alone is 32 MiB.
        assert!(
            resting + 32 * 1024 * 1024 <= drawing,
            "{drawing} bytes while drawing, {resting} at rest"
        );
        client.game().draw = true;
        client.try_step()?;
        assert_eq!(client.try_screenshot()?, shown, "it draws again");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_memory_warning_frees_the_view_and_the_next_picture_is_the_same() -> Result<(), Error> {
        use crate::render::{PointLight, TargetId, TargetView, primitives, wgpu::Color};

        const BOX: ModelId = ModelId(10);
        const PORTRAIT: TargetId = TargetId(0);
        struct Lamp {
            portrait: bool,
            bytes: u64,
        }

        impl Game for Lamp {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                if let Some(memory) = cx.render.gpu_memory(0) {
                    self.bytes = memory.allocated_bytes;
                }
                cx.camera.set_view_projection(Mat4::IDENTITY);
                // Every picture starts without history, so any two are comparable.
                cx.scene.cut_camera();
                let at = Affine3A::from_scale_rotation_translation(
                    Vec3::splat(0.4),
                    Quat::IDENTITY,
                    Vec3::new(0.0, 0.0, 0.5),
                );
                cx.scene.mesh(BOX, at, &Look::default());
                let lamp = PointLight {
                    position: Vec3::new(0.3, 0.5, 0.1),
                    color: [1.0; 3],
                    intensity: 2.0,
                    radius: 3.0,
                };
                cx.scene.shadowed_point_light(1, lamp);
                if self.portrait {
                    let view = TargetView {
                        view: Mat4::IDENTITY,
                        projection: Mat4::IDENTITY,
                        eye: Vec3::ZERO,
                        clear: Color::GREEN,
                        lighting: None,
                    };
                    cx.render_target(PORTRAIT, [64, 64], view);
                }
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [512, 512],
                ..Default::default()
            },
            |cx| {
                cx.render.preset = Preset::High;
                cx.render.register_model(BOX, primitives::cuboid());
                cx.ui.register_target_image("portrait", PORTRAIT);
                let screen = cx.ui.load_screen(&DataPath::from_bytes(
                    "portrait.screen.json",
                    &br#"{"screen":"portrait","layer":"hud","root":{"image":{"image":"portrait","style":{"size":[64,64]}}}}"#[..],
                    0,
                ))?;
                cx.ui.push(screen);
                Ok(Lamp {
                    portrait: true,
                    bytes: 0,
                })
            },
        )?;
        for _ in 0..3 {
            client.try_step()?;
        }
        // From here on the portrait is a picture that nothing draws again.
        client.game().portrait = false;
        client.try_step()?;
        let before = client.try_screenshot()?;
        let held = client.game().bytes;

        let (target, renderer) = client.target.as_mut().expect("real GPU");
        client
            .runtime
            .release_graphics_memory(&target.gpu, renderer);
        client.runtime.memory_warning();
        client.try_step()?;
        let freed = client.game().bytes;
        // The shadow atlas is 12 MiB, and four samples of 8 bytes colour take 8 MiB.
        assert!(
            freed + 20 * 1024 * 1024 <= held,
            "{held} bytes before the warning, {freed} after"
        );
        assert_eq!(client.try_screenshot()?, before);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_quality_frees_the_old_view_first_and_leaves_nothing_behind() -> Result<(), Error> {
        use crate::{
            gpu_memory::GpuMemory,
            render::{Warmup, pipeline_stats::PipelineCollector, primitives},
            settings::QualityPreset,
            shell::gpu::Renderer,
        };

        struct Still;
        impl Game for Still {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_view_projection(Mat4::IDENTITY);
                cx.scene.cut_camera();
                let at = Affine3A::from_scale(Vec3::splat(0.4));
                cx.scene.mesh(ModelId(10), at, &Look::default());
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [512, 512],
                ..Default::default()
            },
            |cx| {
                cx.render.register_model(ModelId(10), primitives::cuboid());
                Ok(Still)
            },
        )?;
        let mut kept = Vec::new();
        let mut shown = Vec::new();
        for _ in 0..3 {
            for preset in [QualityPreset::High, QualityPreset::Low] {
                let drawing = client
                    .gpu_memory(0)
                    .expect("Vulkan reports")
                    .allocated_bytes;
                let mut display = DisplaySettings::default();
                display.set_preset(preset);
                let (target, renderer) = client.target.as_mut().expect("real GPU");
                let gpu = &target.gpu;
                let mut building = 0;
                client.runtime.rebuild_renderer(gpu, renderer, |runtime| {
                    building = GpuMemory::read(&gpu.device, 0)
                        .expect("Vulkan reports")
                        .allocated_bytes;
                    Renderer::new_with_collector(
                        gpu,
                        OFFSCREEN_FORMAT,
                        runtime.render_setup(),
                        Some(&display),
                        PipelineCollector::default(),
                        Warmup::Now,
                    )
                })?;
                client.try_step()?;
                shown.push(client.try_screenshot()?);
                kept.push(
                    client
                        .gpu_memory(0)
                        .expect("Vulkan reports")
                        .allocated_bytes,
                );
                // Colour, depth and the resolved depth of 512x512 pixels are 3 MiB on Low.
                if shown.len() > 1 {
                    assert!(
                        building + 2 * 1024 * 1024 <= drawing,
                        "{drawing} bytes while drawing, {building} at the rebuild"
                    );
                }
            }
        }
        assert!(shown[..2] == shown[4..], "the pictures are the same");
        for (first, last) in kept[..2].iter().zip(&kept[4..]) {
            // Upload buffers come and go.
            assert!(
                *last < first + 1024 * 1024,
                "{kept:?} bytes after each change"
            );
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_model_uploads_before_anything_draws_it() -> Result<(), Error> {
        struct Ahead {
            models: [ModelId; 2],
            uploaded: [bool; 2],
            clips: [bool; 2],
            unload: bool,
        }

        impl Game for Ahead {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                self.uploaded = self.models.map(|id| cx.render.uploaded(cx.assets, id));
                self.clips = self.models.map(|id| cx.anim.clip(id, "idle").is_some());
                if std::mem::take(&mut self.unload) {
                    cx.assets.unload(self.models[0]);
                }
            }
            fn ui(&mut self, cx: &mut UiCx<'_>) {
                // Room for less than one model: one is uploaded after each frame.
                cx.render.set_upload_budget(1);
                for id in self.models {
                    cx.render.upload_model(id);
                }
            }
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32, 16],
                ..Default::default()
            },
            |cx| {
                let model = scene_model();
                Ok(Ahead {
                    models: [
                        load_test_model(cx, &model, 8)?,
                        load_test_model(cx, &model, 8)?,
                    ],
                    uploaded: [false; 2],
                    clips: [false; 2],
                    unload: false,
                })
            },
        )?;
        let mut seen = Vec::new();
        for _ in 0..8 {
            client.try_step()?;
            let now = client.game().uploaded;
            if seen.last() != Some(&now) {
                seen.push(now);
            }
            if now == [true; 2] {
                break;
            }
        }
        assert_eq!(seen.last(), Some(&[true; 2]), "{seen:?}");
        assert!(seen.len() > 2, "both in one frame: {seen:?}");
        assert_eq!(client.game().clips, [true; 2]);
        client.game().unload = true;
        client.try_step()?;
        client.try_step()?;
        assert_eq!(client.game().uploaded, [false, true]);
        assert_eq!(client.game().clips, [false, true], "no rig used the clips");
        Ok(())
    }

    /// Draws two models from the first frame on, in the scene or in a target, or once both
    /// were uploaded ahead.
    #[cfg(target_os = "linux")]
    struct DrawsBoth {
        models: [ModelId; 2],
        budget: Option<usize>,
        portrait: bool,
        groups: Option<[std::sync::Arc<crate::render::multimesh::MultiMesh>; 2]>,
        ahead: bool,
        uploaded: [bool; 2],
    }

    #[cfg(target_os = "linux")]
    impl Game for DrawsBoth {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            if let Some(bytes) = self.budget {
                cx.render.set_upload_budget(bytes);
            }
            self.uploaded = self.models.map(|id| cx.render.uploaded(cx.assets, id));
            if self.ahead && self.uploaded != [true; 2] {
                for id in self.models {
                    cx.render.upload_model(id);
                }
                return;
            }
            let view = TargetView {
                view: Mat4::IDENTITY,
                projection: Mat4::IDENTITY,
                eye: Vec3::ZERO,
                clear: Default::default(),
                lighting: None,
            };
            let scene = if self.portrait {
                cx.render_target(TargetId(0), [8, 8], view)
            } else {
                &mut *cx.scene
            };
            if let Some(groups) = &self.groups {
                for (group, id) in groups.iter().zip(self.models) {
                    group.submit(scene, id, [0.; 3], None);
                }
            } else {
                for id in self.models {
                    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
                }
            }
        }
        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }

    #[cfg(target_os = "linux")]
    fn draws_both(budget: Option<usize>, portrait: bool) -> Result<Headless<DrawsBoth>, Error> {
        draws_both_of(scene_model(), budget, portrait)
    }

    /// The model without its skeleton and clips.
    #[cfg(target_os = "linux")]
    fn still(mut model: Model) -> Model {
        model.meshes[0].skinned = false;
        for vertex in &mut model.meshes[0].primitives[0].vertices {
            vertex.weights = [0; 4];
        }
        model.skin = None;
        model.clips.clear();
        model.sidecar = Default::default();
        model
    }

    #[cfg(target_os = "linux")]
    fn draws_both_of(
        model: Model,
        budget: Option<usize>,
        portrait: bool,
    ) -> Result<Headless<DrawsBoth>, Error> {
        Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32, 16],
                trace_capacity: 8,
                ..Default::default()
            },
            |cx| {
                let model = still(model);
                Ok(DrawsBoth {
                    models: [
                        load_test_model(cx, &model, 16)?,
                        load_test_model(cx, &model, 16)?,
                    ],
                    budget,
                    portrait,
                    groups: None,
                    ahead: false,
                    uploaded: [false; 2],
                })
            },
        )
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_draws_upload_models_within_the_budget() -> Result<(), Error> {
        let uploads = |client: &Headless<DrawsBoth>| -> Vec<_> {
            let rows = client.traces().rows().iter();
            rows.map(|row| row.model_uploads).collect()
        };
        // Everything at once, as a run without a window does unless the game sets a budget.
        let mut whole = draws_both(None, false)?;
        whole.step(3);
        assert_eq!(uploads(&whole), [2, 0, 0]);
        // Room for less than one model: one is uploaded each frame, and nothing is lost.
        let mut spread = draws_both(Some(1), false)?;
        spread.step(3);
        assert_eq!(uploads(&spread), [1, 1, 0]);
        assert_eq!(spread.game().uploaded, [true; 2]);
        assert_eq!(spread.try_screenshot()?, whole.try_screenshot()?);
        let row = &spread.traces().rows()[0].render;
        assert!(row.model_upload_ms > 0.0);
        // A target may be drawn a single time, so it is complete from its first frame.
        let mut target = draws_both(Some(1), true)?;
        target.step(1);
        assert_eq!(uploads(&target), [2]);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    const MIB: usize = 1024 * 1024;

    /// Colours as BC1 stores them.
    #[cfg(target_os = "linux")]
    const RED: u16 = 0xca82;
    #[cfg(target_os = "linux")]
    const BLUE: u16 = 0x115b;

    /// A model with one texture of so many KiB.
    #[cfg(target_os = "linux")]
    fn painted(color: u16, kib: usize) -> Model {
        let mut model = still(scene_model());
        let [low, high] = color.to_le_bytes();
        let paint = &mut model.textures[0];
        paint.format = TextureFormat::Bc1Srgb;
        paint.mips = vec![Mip {
            width: 2048,
            height: kib as u32,
            // Both ends of each block, then its texels, which all take the first.
            bytes: [low, high, low, high, 0, 0, 0, 0].repeat(kib * 128),
        }];
        model
    }

    /// A model with three textures of 4 MiB, the first of which paints it.
    #[cfg(target_os = "linux")]
    fn large_model(color: u16) -> Model {
        let mut model = painted(color, 4096);
        model.textures = vec![model.textures[0].clone(); 3];
        model
    }

    /// Asks for a large model ahead, or draws it in the scene or in a target.
    #[cfg(target_os = "linux")]
    struct Large {
        id: ModelId,
        budget: Option<usize>,
        show: Show,
        /// Other models, which the scene draws before `id`.
        first: Vec<ModelId>,
        uploaded: bool,
    }

    #[cfg(target_os = "linux")]
    #[derive(Clone, Copy, PartialEq)]
    enum Show {
        Ahead,
        Scene,
        Portrait,
        Nothing,
    }

    #[cfg(target_os = "linux")]
    impl Game for Large {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            if let Some(bytes) = self.budget {
                cx.render.set_upload_budget(bytes);
            }
            self.uploaded = cx.render.uploaded(cx.assets, self.id);
            for &first in &self.first {
                cx.scene.mesh(first, Affine3A::IDENTITY, &Look::default());
            }
            let view = TargetView {
                view: Mat4::IDENTITY,
                projection: Mat4::IDENTITY,
                eye: Vec3::ZERO,
                clear: Default::default(),
                lighting: None,
            };
            let scene = match self.show {
                Show::Nothing => return,
                Show::Ahead => return cx.render.upload_model(self.id),
                Show::Scene => &mut *cx.scene,
                Show::Portrait => cx.render_target(TargetId(0), [8, 8], view),
            };
            scene.mesh(self.id, Affine3A::IDENTITY, &Look::default());
        }
        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }

    #[cfg(target_os = "linux")]
    fn large(budget: Option<usize>, show: Show) -> Result<Headless<Large>, Error> {
        Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32, 16],
                trace_capacity: 8,
                ..Default::default()
            },
            |cx| {
                let id = load_test_model(cx, &large_model(RED), 4096)?;
                Ok(Large {
                    id,
                    budget,
                    show,
                    first: Vec::new(),
                    uploaded: false,
                })
            },
        )
    }

    #[cfg(target_os = "linux")]
    fn model_uploads(client: &Headless<Large>) -> Vec<usize> {
        let rows = client.traces().rows().iter();
        rows.map(|row| row.model_uploads).collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_model_above_the_budget_uploads_in_steps_and_frees_its_pixels_on_the_way()
    -> Result<(), Error> {
        let mut whole = large(None, Show::Scene)?;
        whole.step(1);
        assert_eq!(
            model_uploads(&whole),
            [1],
            "a run without a budget draws all"
        );
        whole.step(1);

        // A frame takes one texture, and the meshes one of their own.
        let mut ahead = large(Some(4 * MIB), Show::Ahead)?;
        let mut waiting = Vec::new();
        for _ in 0..4 {
            ahead.step(1);
            assert!(!ahead.game().uploaded, "half of it does not count");
            waiting.push(ahead.assets().cpu_texture_bytes() / MIB);
        }
        assert_eq!(waiting, [8, 4, 0, 0]);
        ahead.step(1);
        assert!(ahead.game().uploaded);
        ahead.game().show = Show::Scene;
        ahead.step(1);
        assert_eq!(ahead.try_screenshot()?, whole.try_screenshot()?);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_large_model_is_drawn_once_all_of_it_is_uploaded() -> Result<(), Error> {
        let mut whole = large(None, Show::Scene)?;
        whole.step(2);
        let mut spread = large(Some(4 * MIB), Show::Scene)?;
        spread.step(4);
        assert_eq!(model_uploads(&spread), [0, 0, 0, 1]);
        assert_eq!(spread.try_screenshot()?, whole.try_screenshot()?);

        // A target may be drawn a single time: what is left goes at once.
        let mut target = large(Some(4 * MIB), Show::Scene)?;
        target.step(1);
        target.game().show = Show::Portrait;
        target.step(1);
        assert_eq!(model_uploads(&target), [0, 1]);
        assert_eq!(target.assets().cpu_texture_bytes(), 0);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn large_models_drawn_together_upload_one_after_the_other() -> Result<(), Error> {
        let mut client = large(Some(4 * MIB), Show::Scene)?;
        let assets = client.runtime.assets_mut();
        let first = assets.reserve_terrain()?;
        assets.publish_terrain(first, large_model(BLUE));
        client.game().first = vec![first];
        client.step(4);
        // Its vertices leave main memory once all of a model is uploaded.
        let whole = |client: &Headless<Large>, id| {
            let model = client.assets().model(id).unwrap();
            model.meshes[0].primitives[0].vertices.is_empty()
        };
        let id = client.game().id;
        assert_eq!(model_uploads(&client), [0, 0, 0, 1]);
        assert!(whole(&client, first) && !whole(&client, id));
        // The frame that took the meshes of the first began the second.
        assert!(client.assets().pixels_released(id));
        client.step(3);
        assert_eq!(model_uploads(&client), [0, 0, 0, 1, 0, 0, 1]);
        assert!(whole(&client, id));
        assert_eq!(client.assets().cpu_texture_bytes(), 0);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn small_uploads_in_every_frame_do_not_hold_up_a_large_model() -> Result<(), Error> {
        // The smallest budget: any other upload uses it up.
        let mut client = large(Some(1), Show::Ahead)?;
        let changing = client.runtime.assets_mut().reserve_terrain()?;
        client.game().first = vec![changing];
        for _ in 0..30 {
            let assets = client.runtime.assets_mut();
            assets.publish_terrain(changing, still(scene_model()));
            client.step(1);
            if client.game().uploaded {
                return Ok(());
            }
        }
        panic!("the large model waits behind the small ones");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_queued_model_without_room_beside_the_draws_goes_first_in_the_next_frame()
    -> Result<(), Error> {
        // Too small for steps, and too large beside what each frame draws anew.
        let mut client = large(Some(4 * MIB), Show::Ahead)?;
        let assets = client.runtime.assets_mut();
        let [queued, changing] = [assets.reserve_terrain()?, assets.reserve_terrain()?];
        assets.publish_terrain(queued, painted(RED, 3584));
        client.game().id = queued;
        client.game().first = vec![changing];
        for _ in 0..3 {
            assert!(!client.game().uploaded);
            let assets = client.runtime.assets_mut();
            assets.publish_terrain(changing, painted(BLUE, 1024));
            client.step(1);
        }
        assert!(client.game().uploaded);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_drawn_model_without_room_beside_the_others_goes_first_in_the_next_frame()
    -> Result<(), Error> {
        // As above, but nothing asks for the model ahead: the scene only draws it.
        let mut client = large(Some(4 * MIB), Show::Scene)?;
        let assets = client.runtime.assets_mut();
        let [drawn, changing] = [assets.reserve_terrain()?, assets.reserve_terrain()?];
        assets.publish_terrain(drawn, painted(RED, 3584));
        client.game().id = drawn;
        client.game().first = vec![changing];
        for _ in 0..3 {
            assert!(!client.game().uploaded);
            let assets = client.runtime.assets_mut();
            assets.publish_terrain(changing, painted(BLUE, 1024));
            client.step(1);
        }
        assert!(client.game().uploaded);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_large_model_replaced_half_way_is_drawn_beside_small_uploads() -> Result<(), Error> {
        let mut client = large(Some(4 * MIB), Show::Scene)?;
        client.step(1);
        let id = client.game().id;
        let assets = client.runtime.assets_mut();
        let changing = assets.reserve_terrain()?;
        assets.publish_terrain(id, large_model(BLUE));
        client.game().first = vec![changing];
        for _ in 0..3 {
            assert!(!client.game().uploaded);
            let assets = client.runtime.assets_mut();
            assets.publish_terrain(changing, painted(BLUE, 1024));
            client.step(1);
        }
        assert!(client.game().uploaded);
        Ok(())
    }

    /// Asks once for a model ahead and notes whether the engine still waits for it.
    #[cfg(target_os = "linux")]
    struct AsksOnce {
        id: ModelId,
        ask: bool,
        waits: bool,
        error: Option<String>,
    }

    #[cfg(target_os = "linux")]
    impl Game for AsksOnce {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            if std::mem::take(&mut self.ask) {
                cx.render.upload_model(self.id);
            }
            self.waits = cx.render.preparing();
            self.error = cx.render.upload_error(cx.assets, self.id);
        }
        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_released_model_whose_file_is_gone_leaves_the_upload_queue() -> Result<(), Error> {
        use crate::shell::gpu::{OFFSCREEN_FORMAT, Renderer};

        let file = std::env::temp_dir().join(format!("amper-gone-{}.zpak", std::process::id()));
        let pack = assets::write_zpak(&still(scene_model()), 16, &assets::RustBlockEncoder)?;
        std::fs::write(&file, pack)?;
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32, 16],
                ..Default::default()
            },
            |cx| {
                let source = DataPath::new(&file);
                let id = cx.assets.request_path(source, None, false)?;
                wait_for_test_models(cx.assets, &[id])?;
                Ok(AsksOnce {
                    id,
                    ask: true,
                    waits: false,
                    error: None,
                })
            },
        )?;
        client.step(2);
        let id = client.game().id;
        assert_eq!(client.game().error, None);
        assert!(!client.game().waits && client.assets().pixels_released(id));

        // A new renderer needs the pixels again.
        std::fs::remove_file(&file)?;
        let (target, renderer) = client.target.as_mut().expect("real GPU");
        *renderer = Renderer::new(&target.gpu, OFFSCREEN_FORMAT, client.runtime.render_setup())?;
        client.game().ask = true;
        client.step(1);
        assert!(client.game().waits);
        // wall-clock: the loader thread answers on its own time
        let started = std::time::Instant::now();
        while client.game().waits && started.elapsed() < std::time::Duration::from_secs(10) {
            client.step(1);
            // wall-clock: poll backoff while the loader thread restores the model
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(client.assets().error(id).is_some());
        assert!(!client.game().waits, "a still menu would never save power");
        let error = client.game().error.take().unwrap();
        assert!(error.contains("could not be restored"), "{error}");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_game_hears_why_a_model_did_not_upload_until_a_good_version_comes() -> Result<(), Error> {
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32, 16],
                ..Default::default()
            },
            |cx| {
                let id = cx.assets.reserve_terrain()?;
                let mut broken = still(scene_model());
                broken.textures[0].mips[0].bytes.pop();
                cx.assets.publish_terrain(id, broken);
                Ok(AsksOnce {
                    id,
                    ask: true,
                    waits: false,
                    error: None,
                })
            },
        )?;
        client.step(2);
        let error = client.game().error.clone().unwrap();
        assert!(error.contains("invalid mip 0"), "{error}");

        let id = client.game().id;
        let assets = client.runtime.assets_mut();
        assets.publish_terrain(id, still(scene_model()));
        client.game().ask = true;
        client.step(2);
        assert_eq!(client.game().error, None);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_model_that_cannot_upload_takes_no_turn_from_one_that_can() -> Result<(), Error> {
        let mut client = large(Some(4 * MIB), Show::Ahead)?;
        let assets = client.runtime.assets_mut();
        let [queued, broken] = [assets.reserve_terrain()?, assets.reserve_terrain()?];
        assets.publish_terrain(queued, painted(RED, 3584));
        // As large as the other one: beside what each frame draws anew, it would need a turn too.
        let mut model = painted(BLUE, 3584);
        model.textures[0].mips[0].bytes.pop();
        assets.publish_terrain(broken, model);
        let changing = assets.reserve_terrain()?;
        // It has failed once before the other one waits behind what each frame draws anew.
        client.game().first = vec![broken];
        client.game().show = Show::Nothing;
        client.step(1);
        client.game().first = vec![changing, broken];
        client.game().show = Show::Ahead;
        client.game().id = queued;
        for _ in 0..4 {
            assert!(!client.game().uploaded);
            let assets = client.runtime.assets_mut();
            assets.publish_terrain(changing, painted(BLUE, 1024));
            client.step(1);
            if client.game().uploaded {
                return Ok(());
            }
        }
        panic!("the broken model holds up the queued one");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_smaller_budget_counts_for_an_upload_under_way() -> Result<(), Error> {
        let mut client = large(Some(8 * MIB), Show::Scene)?;
        client.step(1);
        assert_eq!(client.assets().cpu_texture_bytes(), 4 * MIB);
        client.game().budget = Some(4 * MIB);
        client.step(2);
        // The last texture alone fills the second frame.
        assert_eq!(model_uploads(&client), [0, 0, 1]);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_half_uploaded_generated_model_is_still_there_for_another_renderer() -> Result<(), Error> {
        use crate::shell::gpu::{OFFSCREEN_FORMAT, Renderer};

        let mut whole = large(None, Show::Scene)?;
        whole.step(1);
        let mut client = large(Some(4 * MIB), Show::Ahead)?;
        let id = client.game().id;
        let assets = client.runtime.assets_mut();
        assets.publish_terrain(id, large_model(RED));
        client.step(2);
        assert!(!client.game().uploaded);
        assert_eq!(client.assets().cpu_texture_bytes(), 12 * MIB);

        // It takes nothing from the first one, like the renderer of a second device.
        let (target, renderer) = client.target.as_mut().expect("real GPU");
        *renderer = Renderer::new(&target.gpu, OFFSCREEN_FORMAT, client.runtime.render_setup())?;
        client.step(5);
        assert!(client.game().uploaded);
        assert_eq!(client.assets().cpu_texture_bytes(), 0);
        client.game().show = Show::Scene;
        client.step(1);
        assert_eq!(client.try_screenshot()?, whole.try_screenshot()?);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_large_model_published_in_every_frame_is_drawn_from_the_second_on() -> Result<(), Error> {
        let mut whole = large(None, Show::Scene)?;
        let mut client = large(Some(4 * MIB), Show::Scene)?;
        for frame in 0..6 {
            for client in [&mut whole, &mut client] {
                let id = client.game().id;
                let assets = client.runtime.assets_mut();
                assets.publish_terrain(id, painted(RED, 5 * 1024));
                client.step(1);
            }
            if frame > 0 {
                assert_eq!(client.try_screenshot()?, whole.try_screenshot()?, "{frame}");
            }
        }
        assert_eq!(model_uploads(&whole), [1; 6]);
        assert_eq!(model_uploads(&client), [0, 1, 1, 1, 1, 1]);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_large_model_that_left_the_scene_half_way_still_ends_its_upload() -> Result<(), Error> {
        let mut client = large(Some(4 * MIB), Show::Scene)?;
        client.step(1);
        assert_eq!(client.assets().cpu_texture_bytes(), 8 * MIB);
        client.game().show = Show::Nothing;
        client.step(1);
        assert_eq!(client.assets().cpu_texture_bytes(), 4 * MIB);
        client.step(3);
        assert!(client.game().uploaded);
        assert_eq!(client.assets().cpu_texture_bytes(), 0);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_half_uploaded_model_can_be_replaced() -> Result<(), Error> {
        let mut whole = large(None, Show::Scene)?;
        let mut client = large(Some(4 * MIB), Show::Ahead)?;
        client.step(2);
        let id = client.game().id;
        for client in [&mut whole, &mut client] {
            let assets = client.runtime.assets_mut();
            assets.publish_terrain(id, large_model(BLUE));
            assert!(!assets.pixels_released(id));
            client.step(1);
            assert_eq!(client.assets().cpu_texture_bytes(), 0, "in one piece");
        }
        client.game().show = Show::Scene;
        client.step(1);
        assert_eq!(client.try_screenshot()?, whole.try_screenshot()?);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_half_uploaded_model_can_be_unloaded_or_move_to_a_new_renderer() -> Result<(), Error> {
        use crate::shell::gpu::{OFFSCREEN_FORMAT, Renderer};

        let mut whole = large(None, Show::Scene)?;
        whole.step(1);
        let id = whole.game().id;

        // A new renderer on the same device goes on where the old one was.
        let mut client = large(Some(4 * MIB), Show::Ahead)?;
        client.step(1);
        assert_eq!(client.assets().cpu_texture_bytes(), 8 * MIB);
        let (target, renderer) = client.target.as_mut().expect("real GPU");
        let mut rebuilt =
            Renderer::new(&target.gpu, OFFSCREEN_FORMAT, client.runtime.render_setup())?;
        rebuilt.take_models(&target.gpu, renderer);
        *renderer = rebuilt;
        client.step(1);
        assert_eq!(client.assets().cpu_texture_bytes(), 4 * MIB);
        client.step(3);
        assert!(client.game().uploaded);
        client.game().show = Show::Scene;
        client.step(1);
        assert_eq!(client.try_screenshot()?, whole.try_screenshot()?);

        // Unloaded half way, it leaves nothing that a later draw could find.
        let mut client = large(Some(4 * MIB), Show::Scene)?;
        client.step(2);
        client.runtime.assets_mut().unload(id);
        client.step(4);
        assert_eq!(model_uploads(&client), [0; 6]);
        assert!(!client.game().uploaded);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn registered_groups_share_the_draw_upload_budget() -> Result<(), Error> {
        use crate::render::multimesh::{MultiMesh, Placement};

        let grouped = |portrait| -> Result<_, Error> {
            let mut client = draws_both(Some(1), portrait)?;
            client.game().groups = Some([-0.5, 0.5].map(|x| {
                let transform = Affine3A::from_translation(Vec3::new(x, 0., 0.5));
                let placement = Placement::new(transform, [1.; 4], [0.; 4]);
                std::sync::Arc::new(MultiMesh::new([placement], 1., 1., 0.))
            }));
            // Three clients at once are too large for the stack of a test in a debug build.
            Ok(Box::new(client))
        };
        let mut spread = grouped(false)?;
        spread.step(1);
        let first = spread.try_screenshot()?;
        spread.step(2);
        let uploads: Vec<_> = spread
            .traces()
            .rows()
            .iter()
            .map(|row| row.model_uploads)
            .collect();
        assert_eq!(uploads, [1, 1, 0]);
        assert_eq!(spread.game().uploaded, [true; 2]);
        let both = spread.try_screenshot()?;
        assert_ne!(pixel_at(&first, 24, 5), pixel_at(&both, 24, 5));
        for x in [8, 24] {
            assert_ne!(pixel_at(&both, x, 5), pixel_at(&both, x, 13));
        }

        let mut target = grouped(true)?;
        target.step(1);
        assert_eq!(target.traces().rows()[0].model_uploads, 2);

        let mut loading = grouped(false)?;
        loading.game().ahead = true;
        loading.step(3);
        assert_eq!(loading.game().uploaded, [true; 2]);
        assert_eq!(loading.try_screenshot()?, both);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn decoded_textures_count_with_their_size_in_the_upload_budget() -> Result<(), Error> {
        let mut model = scene_model();
        let paint = &mut model.textures[0];
        // The base is not block-aligned, so every adapter decodes the chain.
        paint.format = TextureFormat::Bc1Srgb;
        paint.mips = [14u32, 7, 3, 1]
            .map(|edge| Mip {
                width: edge,
                height: edge,
                bytes: vec![0; 8 * edge.div_ceil(4).pow(2) as usize],
            })
            .into();
        for alone in [false, true] {
            let mut client = draws_both_of(model.clone(), None, false)?;
            let id = client.game().models[0];
            let packed = client.assets().model(id).unwrap().heap_bytes();
            // Both fit as they are packed, but not decoded. A model above the budget goes alone.
            client.game().budget = Some(if alone { 1 } else { 2 * packed });
            client.step(3);
            let rows = client.traces().rows().iter();
            let uploads: Vec<_> = rows.map(|row| row.model_uploads).collect();
            assert_eq!(uploads, [1, 1, 0], "alone: {alone}");
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_models_uploaded_ahead_are_all_in_the_first_frame_that_draws_them()
    -> Result<(), Error> {
        let mut whole = draws_both(None, false)?;
        whole.step(1);
        let mut client = draws_both(Some(1), false)?;
        client.runtime.game.ahead = true;
        client.step(1);
        assert_ne!(client.try_screenshot()?, whole.try_screenshot()?);
        for _ in 0..8 {
            if client.game().uploaded == [true; 2] {
                break;
            }
            client.step(1);
        }
        // The first frame that draws them has no room to upload both, and misses neither.
        assert_eq!(client.game().uploaded, [true; 2]);
        assert_eq!(client.try_screenshot()?, whole.try_screenshot()?);
        let last = client.traces().rows().iter().last().unwrap();
        assert_eq!(last.model_uploads, 0);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_render_target_recreation_drops_the_removed_image() -> Result<(), Error> {
        use crate::render::{TargetId, TargetView, wgpu::Color};

        struct Recreated {
            phase: u8,
        }

        fn view(clear: Color) -> TargetView {
            TargetView {
                view: Mat4::IDENTITY,
                projection: Mat4::IDENTITY,
                eye: Vec3::ZERO,
                clear,
                lighting: None,
            }
        }

        impl Game for Recreated {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                match self.phase {
                    0 => {
                        cx.render_target(
                            TargetId(0),
                            [8, 8],
                            view(Color {
                                g: 1.0,
                                ..Color::BLACK
                            }),
                        );
                    }
                    1 => {
                        cx.remove_render_target(TargetId(0));
                        cx.render_target(
                            TargetId(0),
                            [8, 8],
                            view(Color {
                                b: 1.0,
                                ..Color::BLACK
                            }),
                        );
                    }
                    2 => {}
                    _ => {
                        cx.render_target(
                            TargetId(0),
                            [8, 8],
                            view(Color {
                                r: 1.0,
                                ..Color::BLACK
                            }),
                        );
                    }
                }
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32, 16],
                ..Default::default()
            },
            |cx| {
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.ui.register_target_image("preview", TargetId(0));
                let screen = cx.ui.load_screen(&DataPath::from_bytes(
                    "recreated-preview.screen.json",
                    &br#"{"screen":"recreated","layer":"hud","root":{"image":{"image":"preview","style":{"size":["100%","100%"],"background":[0,0,0,1]}}}}"#[..],
                    0,
                ))?;
                cx.ui.push(screen);
                Ok(Recreated { phase: 0 })
            },
        )?;

        client.try_step()?;
        assert_eq!(pixel_at(&client.try_screenshot()?, 16, 8), [0, 255, 0, 255]);

        // Removing and recreating the ID while no frame is drawn leaves the GPU cache
        // holding the old lifetime until the next draw.
        client.set_minimized(true);
        client.game().phase = 1;
        client.try_step()?;
        client.set_minimized(false);
        client.game().phase = 2;
        client.try_step()?;
        assert_eq!(
            pixel_at(&client.try_screenshot()?, 16, 8),
            [0, 0, 255, 255],
            "the submission of the hidden frame is drawn, not the removed lifetime's image"
        );

        client.game().phase = 3;
        client.try_step()?;
        assert_eq!(
            pixel_at(&client.try_screenshot()?, 16, 8),
            [255, 0, 0, 255],
            "the recreated target draws once it is submitted again"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_portrait_drawn_once_survives_a_new_renderer() -> Result<(), Error> {
        use crate::{
            render::{TargetId, TargetView, wgpu::Color},
            shell::gpu::Renderer,
        };

        struct Portrait(Option<Color>);
        impl Game for Portrait {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                if let Some(clear) = self.0.take() {
                    cx.render_target(
                        TargetId(0),
                        [8, 8],
                        TargetView {
                            view: Mat4::IDENTITY,
                            projection: Mat4::IDENTITY,
                            eye: Vec3::ZERO,
                            clear,
                            lighting: None,
                        },
                    );
                }
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }
        fn rebuild(client: &mut Headless<Portrait>) -> Result<(), Error> {
            let (target, renderer) = client.target.as_mut().expect("real GPU");
            let mut rebuilt =
                Renderer::new(&target.gpu, OFFSCREEN_FORMAT, client.runtime.render_setup())?;
            rebuilt.take_models(&target.gpu, renderer);
            *renderer = rebuilt;
            Ok(())
        }

        let green = Color {
            g: 1.0,
            ..Color::BLACK
        };
        let blue = Color {
            b: 1.0,
            ..Color::BLACK
        };
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32, 16],
                ..Default::default()
            },
            |cx| {
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.ui.register_target_image("portrait", TargetId(0));
                let screen = cx.ui.load_screen(&DataPath::from_bytes(
                    "portrait.screen.json",
                    &br#"{"screen":"portrait","layer":"hud","root":{"image":{"image":"portrait","style":{"size":["100%","100%"],"background":[0,0,0,1]}}}}"#[..],
                    0,
                ))?;
                cx.ui.push(screen);
                Ok(Portrait(Some(green)))
            },
        )?;
        client.try_step()?;
        // Twice: the second renderer has only the picture, and no target of its own.
        for _ in 0..2 {
            rebuild(&mut client)?;
            client.try_step()?;
            assert_eq!(pixel_at(&client.try_screenshot()?, 16, 8), [0, 255, 0, 255]);
        }

        // Submitted once while hidden, with a new renderer before the next drawn frame.
        client.set_minimized(true);
        client.game().0 = Some(blue);
        client.try_step()?;
        rebuild(&mut client)?;
        client.set_minimized(false);
        for _ in 0..2 {
            client.try_step()?;
            assert_eq!(pixel_at(&client.try_screenshot()?, 16, 8), [0, 0, 255, 255]);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_render_target_dark_colour_matches_the_main_view() -> Result<(), Error> {
        use crate::render::{TargetId, TargetView, wgpu::Color};

        struct DarkPreview;
        impl Game for DarkPreview {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
                cx.render_target(
                    TargetId(0),
                    [8, 8],
                    TargetView {
                        view: Mat4::IDENTITY,
                        projection: Mat4::IDENTITY,
                        eye: Vec3::ZERO,
                        clear: Color {
                            r: 0.001,
                            g: 0.001,
                            b: 0.001,
                            a: 1.0,
                        },
                        lighting: None,
                    },
                );
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32, 16],
                ..Default::default()
            },
            |cx| {
                cx.render.preset = Preset::Medium;
                // The main view and the preview share this dark linear clear.
                cx.render.set_clear_color([0.001, 0.001, 0.001, 1.0]);
                cx.ui.register_target_image("dark", TargetId(0));
                let screen = cx.ui.load_screen(&DataPath::from_bytes(
                    "dark-preview.screen.json",
                    &br#"{"screen":"dark","layer":"hud","root":{"image":{"image":"dark","style":{"position":"absolute","left":0,"top":0,"size":["50%","100%"],"background":[1,0,1,1]}}}}"#[..],
                    0,
                ))?;
                cx.ui.push(screen);
                Ok(DarkPreview)
            },
        )?;

        client.try_step()?;
        let image = client.try_screenshot()?;
        let preview = pixel_at(&image, 8, 8);
        let main = pixel_at(&image, 24, 8);
        assert!(
            main[0] >= 2,
            "the main view keeps dark values above black: {main:?}"
        );
        assert_ne!(
            preview,
            [255, 0, 255, 255],
            "the target must cover its opaque background: {preview:?}"
        );
        assert!(
            preview[0].abs_diff(main[0]) <= 1,
            "preview {preview:?} must match the main view {main:?}"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_render_target_preview_model_upload_is_counted() -> Result<(), Error> {
        use crate::render::{TargetId, TargetView, wgpu::Color};

        struct PreviewModel(ModelId);
        impl Game for PreviewModel {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.render_target(
                    TargetId(0),
                    [8, 8],
                    TargetView {
                        view: Mat4::IDENTITY,
                        projection: Mat4::IDENTITY,
                        eye: Vec3::ZERO,
                        clear: Color::BLACK,
                        lighting: None,
                    },
                )
                .mesh(self.0, Affine3A::IDENTITY, &Look::default());
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [32, 16],
                trace_capacity: 2,
                ..Default::default()
            },
            |cx| Ok(PreviewModel(load_test_model(cx, &scene_model(), 8)?)),
        )?;

        client.try_step()?;
        assert_eq!(
            client.traces().rows().last().unwrap().model_uploads,
            1,
            "a model that first appears in a preview counts as an upload"
        );
        client.try_step()?;
        assert_eq!(
            client.traces().rows().last().unwrap().model_uploads,
            0,
            "a later frame reuses the uploaded model and counts no uploads"
        );
        Ok(())
    }

    // macOS builds ship Metal only. Keep the reference rasterizer on Linux.
    const TEST_GPU: Gpu = if cfg!(target_os = "macos") {
        Gpu::Any
    } else {
        Gpu::Lavapipe
    };

    #[test]
    fn lavapipe_frame_stats_follow_the_latest_frame_with_tracing_off() -> Result<(), Error> {
        struct Units {
            model: ModelId,
            count: usize,
        }
        impl Game for Units {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                for index in 0..self.count {
                    let at = Vec3::new(index as f32 * 0.1 - 0.2, -0.4, 0.5);
                    cx.scene
                        .mesh(self.model, Affine3A::from_translation(at), &Look::default());
                }
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: TEST_GPU,
                size: [32, 16],
                ..Default::default()
            },
            |cx| {
                Ok(Units {
                    model: load_test_model(cx, &scene_model(), 8)?,
                    count: 3,
                })
            },
        )?;
        assert_eq!(
            client.frame_stats().draws,
            0,
            "nothing is drawn before a step"
        );

        client.try_step()?;
        let full = client.frame_stats();
        assert!(client.traces().rows().is_empty(), "tracing is off");
        assert!(full.draws > 0 && full.jobs == 3, "{full:?}");
        assert!(full.uploads.instance_bytes > 0);

        // The next frame's stats replace it, and a frame that draws nothing reads zero.
        client.game().count = 0;
        client.try_step()?;
        let empty = client.frame_stats();
        assert!(empty.jobs == 0 && empty.draws < full.draws, "{empty:?}");
        client.set_minimized(true);
        client.try_step()?;
        assert_eq!(client.frame_stats().draws, 0);
        Ok(())
    }

    /// Draws 600 skinned units three ways and prints what each costs. The counts are
    /// asserted; the milliseconds are this machine's and are only reported.
    #[test]
    fn lavapipe_crowd_of_six_hundred_reports_its_cost() -> Result<(), Error> {
        use crate::anim::{ClipId, PosePool, UpdateRate};
        use crate::render::pipeline_stats::FrameStage;

        const UNITS: usize = 600;
        const POSES: u32 = 12;
        const FRAMES: usize = 40;
        const WARMUP: usize = 8;

        #[derive(Clone, Copy, PartialEq)]
        enum Mode {
            /// Every unit draws one of twelve shared pose rigs.
            Shared,
            /// Every unit has a rig of its own, evaluated every frame.
            Own,
            /// The same, evaluated every fourth frame.
            OwnQuarter,
        }
        struct Crowd {
            model: ModelId,
            /// Found once the animation runtime has the model, a frame after it loads.
            clip: Option<ClipId>,
            pool: PosePool,
            rigs: Vec<RigId>,
            mode: Mode,
        }
        impl Game for Crowd {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                let eye = Vec3::Z * 4.0;
                cx.camera.set_matrices(
                    rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y),
                    rh::proj::directx::orthographic(-16.0, 16.0, -11.0, 11.0, 0.1, 10.0),
                );
                self.clip = self.clip.or_else(|| cx.anim.clip(self.model, "idle"));
                let Some(clip) = self.clip else { return };
                let look = Look::default();
                for (unit, &own) in self.rigs.iter().enumerate() {
                    let at = Vec3::new((unit % 30) as f32 - 14.5, (unit / 30) as f32 - 10.0, 0.0);
                    let root = Affine3A::from_translation(at);
                    let shared = self.mode == Mode::Shared;
                    let mut rig = cx.anim.rig(own);
                    rig.set_seen(!shared);
                    rig.set_root(root);
                    rig.set_update_rate(if self.mode == Mode::OwnQuarter {
                        UpdateRate::Quarter
                    } else {
                        UpdateRate::EveryFrame
                    });
                    let rig = if shared {
                        self.pool
                            .looped(cx.anim, self.model, clip, unit as u32, POSES)
                    } else {
                        own
                    };
                    cx.scene
                        .skinned_at(self.model, Lod::Lod0, rig, root, &look, look.payload());
                }
                self.pool.end_frame(cx.anim);
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut config = HeadlessConfig {
            gpu: TEST_GPU,
            size: [320, 220],
            trace_capacity: 3 * FRAMES,
            ..Default::default()
        };
        config.app.capacities.rigs = UNITS + POSES as usize;
        config.app.capacities.joints_per_rig = 4;
        let mut client = Headless::new(config, |cx| {
            let model = load_test_model(cx, &scene_model(), 8)?;
            let graph = cx.anim.load_graph(
                &DataPath::from_bytes(
                    "crowd.graph.json",
                    &br#"{"graph":"crowd","layers":[
                        {"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}},
                        {"name":"act","timeline":"world","driven":true}]}"#[..],
                    0,
                ),
                &GraphVars::default(),
            )?;
            cx.render.preset = Preset::Medium;
            let rigs = (0..UNITS)
                .map(|_| cx.anim.add_rig(model, graph, &RigConfig::default()))
                .collect();
            Ok(Crowd {
                model,
                clip: None,
                pool: PosePool::new(graph, cx.anim.layer(graph, "act").ok_or("the act layer")?),
                rigs,
                mode: Mode::Shared,
            })
        })?;

        let median = |mut values: Vec<f64>| {
            values.sort_by(f64::total_cmp);
            values[values.len() / 2]
        };
        let mut draws = Vec::new();
        for (mode, name) in [
            (Mode::Shared, "12 shared pose rigs"),
            (Mode::Own, "600 rigs, every frame"),
            (Mode::OwnQuarter, "600 rigs, every 4th frame"),
        ] {
            client.game().mode = mode;
            if mode == Mode::Shared {
                // The animation runtime takes the model in on the first frame.
                client.step(2);
                assert!(client.game().clip.is_some());
            }
            let from = client.traces().rows().len();
            client.step(FRAMES as u32);
            let rows = &client.traces().rows()[from + WARMUP..];
            let evaluated: Vec<usize> = rows.iter().map(|row| row.anim.rigs).collect();
            match mode {
                Mode::Shared => assert!(evaluated.iter().all(|&rigs| rigs == 12), "{evaluated:?}"),
                Mode::Own => assert!(evaluated.iter().all(|&rigs| rigs == UNITS), "{evaluated:?}"),
                Mode::OwnQuarter => {
                    assert!(
                        evaluated.iter().all(|&rigs| rigs == UNITS / 4),
                        "{evaluated:?}"
                    );
                }
            }
            let last = rows.last().expect("measured frames");
            assert_eq!((last.render.jobs, last.render.culled_skinned), (UNITS, 0));
            draws.push(last.render.draws);
            println!(
                "amper:crowd {UNITS} skinned instances, {name}: {} rigs evaluated a frame, \
                 anim p50 {:.3} ms, render prep p50 {:.3} ms, {} draws ({} instanced), \
                 {} instance bytes, {} palette bytes",
                evaluated[0],
                median(rows.iter().map(|row| row.anim.total_ms).collect()),
                median(
                    rows.iter()
                        .map(|row| row.render.cpu_ms(FrameStage::Prep))
                        .collect()
                ),
                last.render.draws,
                last.render.instanced_draws,
                last.render.uploads.instance_bytes,
                last.palette_bytes,
            );
        }
        // However the crowd is animated it is the same few draws.
        assert!(draws.iter().all(|&count| count == draws[0]), "{draws:?}");
        assert_eq!(client.game().pool.len(), POSES as usize);
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn pixel_at(image: &Image, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * image.width + x) * 4) as usize;
        image.rgba[i..i + 4].try_into().unwrap()
    }

    #[test]
    #[ignore = "requires Mesa surfaceless EGL"]
    fn gl_png() -> Result<(), Error> {
        gpu_gate(Gpu::Gl, Backend::Gl, "gl", 1)?;
        #[cfg(target_os = "linux")]
        streamed_pack_pixels(Gpu::Gl)?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires Mesa surfaceless EGL"]
    fn gl_creates_material_pipelines_on_the_frame_that_draws_them() -> Result<(), Error> {
        use crate::render::{MaterialModule, MaterialPass, MaterialPhase};

        struct SwitchMaterial(bool);

        impl Game for SwitchMaterial {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
                cx.scene.mesh(
                    ModelId(u32::from(self.0)),
                    Affine3A::from_translation(Vec3::new(0.0, -0.4, 0.5)),
                    &Look::default(),
                );
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Gl,
                size: [64, 64],
                ..Default::default()
            },
            |cx| {
                cx.render.prewarm(&[]);
                cx.render.pipelines_on_demand(true);
                for (id, color) in [(0, "1.0, 0.0, 0.0"), (1, "0.0, 1.0, 0.0")] {
                    let mut pass =
                        MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("test_color"));
                    pass.cull = None;
                    cx.render.register_model(ModelId(id), scene_model());
                    cx.render.set_material_module(
                        ModelId(id),
                        MaterialModule {
                            label: format!("test material {id}"),
                            source: format!(
                                "@fragment fn test_color() -> @location(0) vec4<f32> {{ return vec4({color}, 1.0); }}"
                            )
                            .into(),
                            passes: vec![pass],
                            textures: Vec::new(),
                        },
                    );
                }
                Ok(SwitchMaterial(false))
            },
        )?;

        let stats = client.pipeline_stats().expect("GL renderer");
        assert_eq!(stats.before_first_present.materials, 0, "{stats:?}");
        client.try_step()?;
        let first = client.pipeline_stats().expect("GL renderer");
        assert!(first.first_presented);
        // Medium draws a depth and a color pass for the one opaque material.
        assert_eq!(first.before_first_present.materials, 2, "{first:?}");
        assert_eq!(first.after_first_present.materials, 0, "{first:?}");
        let red = pixel_at(&client.try_screenshot()?, 32, 32);
        assert!(red[0] > 200 && red[1] < 20, "{red:?}");

        client.game().0 = true;
        client.try_step()?;
        let second = client.pipeline_stats().expect("GL renderer");
        assert_eq!(second.before_first_present, first.before_first_present);
        assert_eq!(second.after_first_present.materials, 2, "{second:?}");
        let green = pixel_at(&client.try_screenshot()?, 32, 32);
        assert!(green[1] > 200 && green[0] < 20, "{green:?}");

        client.try_step()?;
        assert_eq!(client.pipeline_stats().expect("GL renderer"), second);
        Ok(())
    }

    /// The device can reject a pipeline of a valid shader. A material built on first use must
    /// then draw with the stock program, like one that was checked during setup.
    #[cfg(target_os = "linux")]
    fn rejected_on_first_use(gpu: Gpu) -> Result<(), Error> {
        use crate::render::{MaterialModule, MaterialPass, MaterialPhase};

        struct Rejected;

        impl Game for Rejected {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
                cx.scene.mesh(
                    ModelId(0),
                    Affine3A::from_translation(Vec3::new(0.0, -0.4, 0.5)),
                    &Look::default(),
                );
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu,
                size: [64, 64],
                ..Default::default()
            },
            |cx| {
                cx.render.pipelines_on_demand(true);
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.render.set_lighting(&crate::render::Lighting {
                    ambient: [1.0; 3],
                    ..Default::default()
                });
                cx.render.register_model(ModelId(0), scene_model());
                let mut pass =
                    MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("absent"));
                pass.cull = None;
                cx.render.set_material_module(
                    ModelId(0),
                    MaterialModule {
                        label: "rejected".into(),
                        source: "fn unused() {}".into(),
                        passes: vec![pass],
                        textures: Vec::new(),
                    },
                );
                Ok(Rejected)
            },
        )?;
        let stats = client.pipeline_stats().expect("renderer");
        assert_eq!(stats.before_first_present.materials, 0, "{stats:?}");
        // The first draw finds out and is skipped. The next frame uses stock.
        client.try_step()?;
        client.try_step()?;
        let pixel = pixel_at(&client.try_screenshot()?, 32, 32);
        assert!(pixel[..3].iter().any(|&c| c > 20), "{pixel:?}");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_material_rejected_on_first_use_draws_with_stock() -> Result<(), Error> {
        rejected_on_first_use(Gpu::Lavapipe)
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires Mesa surfaceless EGL"]
    fn gl_material_rejected_on_first_use_draws_with_stock() -> Result<(), Error> {
        rejected_on_first_use(Gpu::Gl)
    }

    /// A registered UI image must draw its own texels on GL. There the UI shader's
    /// `texture_2d_array` bindings are only real array textures if the texture was created
    /// with two or more layers; with one layer wgpu-hal ignores the array view and the image
    /// unit samples the glyph atlas instead. The image is green because an R8 glyph atlas
    /// read can only reach the red channel, so green cannot be a false pass.
    ///
    /// The image covers the viewport and carries the text on top, so the label needs no
    /// device-pixel layout; UI sizes are in 2560x1440 reference pixels and scale down here.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires Mesa surfaceless EGL"]
    fn gl_ui_image_draws_its_own_pixels() -> Result<(), Error> {
        const IMAGE: [u8; 4] = [0, 255, 0, 255];

        struct GlImage;
        impl Game for GlImage {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Gl,
                size: [128, 96],
                ..Default::default()
            },
            |cx| {
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.ui.load_font(&DataPath::new(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
                ))?;
                cx.ui
                    .register_image("solid", [16, 16], &IMAGE.repeat(16 * 16))?;
                let screen = cx.ui.load_screen(&DataPath::from_bytes(
                    "gl-ui-image.screen.json",
                    &br#"{"screen":"gl-image","layer":"hud","root":{"box":{"style":{"size":["100%","100%"]},"children":[
                        {"image":{"image":"solid","style":{"position":"absolute","left":0,"top":0,"size":["100%","100%"]}}},
                        {"text":{"id":"label","text":"GL UI","style":{"font_size":480,"colour":[1,1,1,1]}}}
                    ]}}}"#[..],
                    0,
                ))?;
                cx.ui.push(screen);
                Ok(GlImage)
            },
        )?;
        assert_eq!(
            client.adapter_info().expect("GL adapter").backend,
            Backend::Gl
        );

        client.try_step()?;
        let shot = client.try_screenshot()?;
        let [r, g, b, _] = pixel_at(&shot, 64, 48);
        assert!(
            g > 240 && r < 15 && b < 15,
            "the registered image must draw its own pixels, got ({r}, {g}, {b})"
        );
        // The label draws white glyphs over the green image in the same pass, so the glyph
        // atlas is bound and populated rather than left empty for the wrong-texture read.
        let white = |x, y| {
            let [r, _, b, _] = pixel_at(&shot, x, y);
            r > 96 && b > 96
        };
        assert!(
            (0..30).any(|y| (0..128).any(|x| white(x, y))),
            "the label must draw glyphs over the image"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn streamed_pack_draws_and_upgrades_before_completion() -> Result<(), Error> {
        streamed_pack_pixels(Gpu::Lavapipe)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn streamed_pack_pixels_survive_renderer_rebuild() -> Result<(), Error> {
        use crate::{
            render::{MaterialModule, MaterialPass, MaterialPhase},
            shell::gpu::{OFFSCREEN_FORMAT, Renderer},
        };
        use assets::{AssetEvent, PackStep, ZpakStream};

        struct StreamedScene(ModelId);
        impl Game for StreamedScene {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
                cx.scene.mesh(self.0, Affine3A::IDENTITY, &Look::default());
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut model = scene_model();
        model.meshes[0].skinned = false;
        for vertex in &mut model.meshes[0].primitives[0].vertices {
            vertex.weights = [0; 4];
        }
        model.textures.push(model.textures[0].clone());
        let paint = &mut model.textures[0];
        paint.format = TextureFormat::Bc1Srgb;
        paint.mips = [(8u32, 0x001fu16), (4, 0x001f), (2, 0x07e0), (1, 0xf800)]
            .map(|(edge, color)| {
                let mut block = [0; 8];
                block[..2].copy_from_slice(&color.to_le_bytes());
                Mip {
                    width: edge,
                    height: edge,
                    bytes: block.repeat(edge.div_ceil(4).pow(2) as usize),
                }
            })
            .into();
        let bytes = assets::write_zpak(&model, 8, &assets::RustBlockEncoder)?;
        let load = bytes.clone();

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [64; 2],
                ..Default::default()
            },
            move |cx| {
                // Load the very pack that streams below, so release checks match a real client.
                let id = cx.assets.request_path(
                    DataPath::from_bytes("stream.zpak", load, 0),
                    None,
                    false,
                )?;
                poll_assets_until(cx.assets, &[id], |assets| assets.model(id).is_some())?;
                let mut pass =
                    MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("pixel"));
                pass.cull = None;
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.render.set_material_module(
                    id,
                    MaterialModule {
                        label: "streamed rebuild fixture".into(),
                        source: r#"
                        @fragment fn pixel(v: Fragment) -> @location(0) vec4<f32> {
                            return textureSample(base_map, surface_sampler, v.uv);
                        }
                    "#
                        .into(),
                        passes: vec![pass],
                        textures: vec![],
                    },
                );
                Ok(StreamedScene(id))
            },
        )?;
        let id = client.game().0;
        let revision = client.assets().revision(id).unwrap();
        let forward = |client: &mut Headless<StreamedScene>, event| {
            let (target, renderer) = client.target.as_mut().expect("real GPU");
            renderer.asset_event(&target.gpu, event);
        };
        let mut stream = ZpakStream::default();
        stream.push(&bytes)?;
        loop {
            match stream.advance()? {
                PackStep::Decoding | PackStep::Texture => (),
                PackStep::Model => forward(
                    &mut client,
                    AssetEvent::GeometryReady {
                        id,
                        revision,
                        model: std::sync::Arc::new(stream.model().unwrap().clone()),
                    },
                ),
                PackStep::Mip {
                    texture,
                    level,
                    layout,
                    mip,
                } => forward(
                    &mut client,
                    AssetEvent::MipReady {
                        id,
                        revision,
                        texture,
                        level,
                        layout,
                        mip: mip.clone(),
                        lease: None,
                    },
                ),
                PackStep::NeedBytes => return Err("the stream stalled".into()),
                PackStep::Complete => {
                    forward(&mut client, AssetEvent::Ready { id, revision });
                    break;
                }
            }
        }
        // A finished stream reports itself; release the CPU copy before the first frame.
        let (_, renderer) = client.target.as_mut().expect("real GPU");
        client.runtime.sync_model_pixels(renderer, false);
        assert!(client.assets().pixels_released(id));
        assert_eq!(client.assets().cpu_texture_bytes(), 0);

        client.try_step()?;
        let expected = client.try_screenshot()?;
        let offset = (20 * 64 + 32) * 4;
        let [r, g, b] = expected.rgba[offset..offset + 3] else {
            unreachable!("three color channels");
        };
        assert!(b > 200 && r < 20 && g < 20, "streamed paint: {r}, {g}, {b}");

        let (target, renderer) = client.target.as_mut().expect("real GPU");
        let mut rebuilt =
            Renderer::new(&target.gpu, OFFSCREEN_FORMAT, client.runtime.render_setup())?;
        rebuilt.take_models(&target.gpu, renderer);
        *renderer = rebuilt;
        client.try_step()?;
        assert_eq!(client.try_screenshot()?, expected);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    struct StreamedDecodeScene(ModelId);

    #[cfg(target_os = "linux")]
    impl Game for StreamedDecodeScene {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}

        fn present(&mut self, cx: &mut PresentCx<'_>) {
            cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
            cx.scene.mesh(self.0, Affine3A::IDENTITY, &Look::default());
        }

        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }

    /// A BC1 texture whose 6x6 base is not block-aligned, so every adapter decodes it.
    #[cfg(target_os = "linux")]
    fn streamed_decode_pack() -> Result<Vec<u8>, Error> {
        let mut model = scene_model();
        model.meshes[0].skinned = false;
        for vertex in &mut model.meshes[0].primitives[0].vertices {
            vertex.weights = [0; 4];
        }
        let paint = &mut model.textures[0];
        paint.format = TextureFormat::Bc1Srgb;
        paint.mips = [(6u32, 0x001fu16), (3, 0x07e0), (1, 0xf800)]
            .map(|(edge, color)| {
                let mut block = [0; 8];
                block[..2].copy_from_slice(&color.to_le_bytes());
                Mip {
                    width: edge,
                    height: edge,
                    bytes: block.repeat(edge.div_ceil(4).pow(2) as usize),
                }
            })
            .into();
        assets::write_zpak(&model, 8, &assets::RustBlockEncoder)
    }

    #[cfg(target_os = "linux")]
    fn streamed_decode_client(bytes: &[u8]) -> Result<Headless<StreamedDecodeScene>, Error> {
        use crate::render::{MaterialModule, MaterialPass, MaterialPhase};

        let load = bytes.to_vec();
        Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [64; 2],
                ..Default::default()
            },
            move |cx| {
                // Load the very pack that streams below, so release checks match a real client.
                let id = cx.assets.request_path(
                    DataPath::from_bytes("stream-decode.zpak", load, 0),
                    None,
                    false,
                )?;
                poll_assets_until(cx.assets, &[id], |assets| assets.model(id).is_some())?;
                let mut pass =
                    MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("pixel"));
                pass.cull = None;
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.render.set_material_module(
                    id,
                    MaterialModule {
                        label: "streamed decode fixture".into(),
                        source: r#"
                        @fragment fn pixel(v: Fragment) -> @location(0) vec4<f32> {
                            return textureSample(base_map, surface_sampler, v.uv);
                        }
                    "#
                        .into(),
                        passes: vec![pass],
                        textures: vec![],
                    },
                );
                Ok(StreamedDecodeScene(id))
            },
        )
    }

    /// Forwards every event of the pack once as `id` at `revision`, returning how many were sent.
    #[cfg(target_os = "linux")]
    fn forward_streamed_decode_events(
        client: &mut Headless<StreamedDecodeScene>,
        id: ModelId,
        revision: u64,
        bytes: &[u8],
    ) -> Result<usize, Error> {
        use assets::{AssetEvent, PackStep, ZpakStream};

        let mut stream = ZpakStream::default();
        stream.push(bytes)?;
        let mut forwarded = 0;
        loop {
            let event = match stream.advance()? {
                PackStep::Decoding | PackStep::Texture => continue,
                PackStep::Model => AssetEvent::GeometryReady {
                    id,
                    revision,
                    model: std::sync::Arc::new(stream.model().unwrap().clone()),
                },
                PackStep::Mip {
                    texture,
                    level,
                    layout,
                    mip,
                } => AssetEvent::MipReady {
                    id,
                    revision,
                    texture,
                    level,
                    layout,
                    mip: mip.clone(),
                    lease: None,
                },
                PackStep::NeedBytes => return Err("the stream stalled".into()),
                PackStep::Complete => {
                    let (target, renderer) = client.target.as_mut().expect("real GPU");
                    renderer.asset_event(&target.gpu, AssetEvent::Ready { id, revision });
                    forwarded += 1;
                    break;
                }
            };
            let (target, renderer) = client.target.as_mut().expect("real GPU");
            renderer.asset_event(&target.gpu, event);
            forwarded += 1;
        }
        Ok(forwarded)
    }

    #[cfg(target_os = "linux")]
    fn deferred_streamed_events(client: &Headless<StreamedDecodeScene>) -> usize {
        client
            .target
            .as_ref()
            .expect("real GPU")
            .1
            .deferred_stream_events()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn streamed_decode_budget_spreads_mips_across_frames() -> Result<(), Error> {
        let bytes = streamed_decode_pack()?;
        let mut client = streamed_decode_client(&bytes)?;
        let (_, renderer) = client.target.as_mut().expect("real GPU");
        renderer.set_stream_decode_budget(1);
        let id = client.game().0;
        let revision = client.assets().revision(id).unwrap();
        let forwarded = forward_streamed_decode_events(&mut client, id, revision, &bytes)?;
        // The geometry and the first mip apply at once; the remaining mips and Ready wait.
        assert_eq!(
            deferred_streamed_events(&client),
            forwarded - 2,
            "only the first decoded mip may pass before a frame"
        );

        // The first frame starts with the budget already spent by the mip applied above, so it
        // only resets it. Every frame after that must drain at least one queued event.
        client.try_step()?;
        let mut previous = deferred_streamed_events(&client);
        assert!(previous > 0, "the remaining mips wait for later frames");
        while previous > 0 {
            client.try_step()?;
            let current = deferred_streamed_events(&client);
            assert!(
                current < previous,
                "each frame must drain at least one event: {previous} -> {current}"
            );
            previous = current;
        }

        let image = client.try_screenshot()?;
        let [r, g, b, _] = pixel_at(&image, 32, 20);
        assert!(b > 200 && r < 20 && g < 20, "streamed paint: {r}, {g}, {b}");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn streamed_deferred_events_survive_renderer_rebuild() -> Result<(), Error> {
        use crate::shell::gpu::{OFFSCREEN_FORMAT, Renderer};

        let bytes = streamed_decode_pack()?;
        let mut client = streamed_decode_client(&bytes)?;
        let (_, renderer) = client.target.as_mut().expect("real GPU");
        renderer.set_stream_decode_budget(1);
        let id = client.game().0;
        let revision = client.assets().revision(id).unwrap();
        let forwarded = forward_streamed_decode_events(&mut client, id, revision, &bytes)?;
        let queued = forwarded - 2;
        assert_eq!(deferred_streamed_events(&client), queued);

        let (target, renderer) = client.target.as_mut().expect("real GPU");
        let mut rebuilt =
            Renderer::new(&target.gpu, OFFSCREEN_FORMAT, client.runtime.render_setup())?;
        rebuilt.take_models(&target.gpu, renderer);
        rebuilt.set_stream_decode_budget(1);
        *renderer = rebuilt;
        assert_eq!(
            deferred_streamed_events(&client),
            queued,
            "a renderer rebuild keeps the queued events"
        );

        let mut previous = deferred_streamed_events(&client);
        while previous > 0 {
            client.try_step()?;
            let current = deferred_streamed_events(&client);
            assert!(
                current < previous,
                "the rebuilt renderer must keep draining"
            );
            previous = current;
        }

        let image = client.try_screenshot()?;
        let [r, g, b, _] = pixel_at(&image, 32, 20);
        assert!(b > 200 && r < 20 && g < 20, "streamed paint: {r}, {g}, {b}");
        Ok(())
    }

    /// A client whose drawn model lost its CPU pixels while its stream, sent as the revision
    /// that `sent` makes of the published one, waits behind the mips of another model.
    #[cfg(target_os = "linux")]
    fn stream_behind_another(
        sent: impl Fn(u64) -> u64,
    ) -> Result<(Headless<StreamedDecodeScene>, u64), Error> {
        let bytes = streamed_decode_pack()?;
        let mut client = streamed_decode_client(&bytes)?;
        let drawn = client.game().0;
        let assets = client.runtime.assets_mut();
        let first = assets.request_path(
            DataPath::from_bytes("stream-first.zpak", bytes.clone(), 0),
            None,
            false,
        )?;
        poll_assets_until(assets, &[first], |assets| assets.model(first).is_some())?;
        assets.release_pixels(drawn);
        assert!(assets.pixels_released(drawn));
        let revisions = [first, drawn].map(|id| assets.revision(id).unwrap());

        let (_, renderer) = client.target.as_mut().expect("real GPU");
        renderer.set_stream_decode_budget(1);
        forward_streamed_decode_events(&mut client, first, revisions[0], &bytes)?;
        let before = deferred_streamed_events(&client);
        assert!(before > 0, "the first model's mips spend the budget");
        let events =
            forward_streamed_decode_events(&mut client, drawn, sent(revisions[1]), &bytes)?;
        assert_eq!(deferred_streamed_events(&client), before + events);
        Ok((client, revisions[1]))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_model_whose_stream_is_queued_is_not_loaded_again() -> Result<(), Error> {
        let (mut client, revision) = stream_behind_another(|published| published)?;
        let id = client.game().0;
        // The first frame only resets the budget, and draws the model while its stream waits.
        client.try_step()?;
        assert_eq!(client.assets().requested_revision(id), Some(revision));
        let mut previous = deferred_streamed_events(&client);
        assert!(previous > 0, "the stream waits for later frames");
        while previous > 0 {
            client.try_step()?;
            let current = deferred_streamed_events(&client);
            assert!(
                current < previous,
                "each frame must drain at least one event: {previous} -> {current}"
            );
            previous = current;
        }

        let image = client.try_screenshot()?;
        let [r, g, b, _] = pixel_at(&image, 32, 20);
        assert!(b > 200 && r < 20 && g < 20, "streamed paint: {r}, {g}, {b}");
        assert_eq!(client.assets().requested_revision(id), Some(revision));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_queued_stream_of_a_replaced_revision_does_not_hold_the_model_back() -> Result<(), Error> {
        let (mut client, revision) = stream_behind_another(|published| published - 1)?;
        let id = client.game().0;
        client.try_step()?;
        assert!(
            client.assets().requested_revision(id) > Some(revision),
            "nothing in the queue uploads the published revision, so it loads again"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn model_pixel_run(gpu: Gpu, keep: bool) -> Result<(), Error> {
        struct Pixels(ModelId);
        impl Game for Pixels {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.scene.mesh(self.0, Affine3A::IDENTITY, &Look::default());
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let cfg = HeadlessConfig {
            app: AppConfig {
                keep_model_pixels: keep,
                ..AppConfig::default()
            },
            gpu,
            size: [64; 2],
            trace_capacity: 2,
            ..Default::default()
        };
        let mut client = Headless::new(cfg, |cx| {
            let id = load_test_model(cx, &scene_model(), 8)?;
            // Let the first frame upload lazily when the opt-in run needs to count it.
            if !keep {
                cx.render.prewarm_models(&[id]);
            }
            Ok(Pixels(id))
        })?;
        let id = client.game().0;
        let expected = client.assets().cpu_texture_bytes();
        let primitive = &client.assets().model(id).unwrap().meshes[0].primitives[0];
        let (vertices, indices, bounds) = (
            primitive.vertices.len(),
            primitive.indices.len(),
            primitive.bounds,
        );
        assert!(vertices > 0 && indices > 0, "the fixture has geometry");
        assert!(expected > 0, "the fixture has texture pixels");
        assert!(!client.assets().pixels_released(id));

        client.try_step()?;
        if keep {
            assert_eq!(
                client.traces().rows().last().unwrap().model_uploads,
                1,
                "the first frame uploads the model exactly once"
            );
        }
        let released = gpu != Gpu::None && !keep;
        assert_eq!(client.assets().pixels_released(id), released);
        assert_eq!(
            client.assets().cpu_texture_bytes(),
            if released { 0 } else { expected }
        );
        let primitive = &client.assets().model(id).unwrap().meshes[0].primitives[0];
        assert_eq!(
            primitive.vertices.len(),
            if released { 0 } else { vertices }
        );
        assert_eq!(primitive.indices.len(), if released { 0 } else { indices });
        assert_eq!(primitive.bounds, bounds);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_releases_uploaded_model_pixels_by_default() -> Result<(), Error> {
        model_pixel_run(Gpu::Lavapipe, false)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_keeps_uploaded_model_pixels_when_configured() -> Result<(), Error> {
        model_pixel_run(Gpu::Lavapipe, true)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_without_a_gpu_keeps_model_pixels() -> Result<(), Error> {
        model_pixel_run(Gpu::None, false)
    }

    #[cfg(target_os = "linux")]
    fn clip_run(keep: bool) -> Result<(usize, Vec<f32>), Error> {
        struct Clips {
            model: ModelId,
            rigs: Vec<RigId>,
            heights: Vec<f32>,
        }
        impl Game for Clips {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                if self.rigs.len() == 1 && cx.time.index == 3 {
                    // One that arrives after the loaded copy is gone.
                    let graph = cx.anim.single_clip_graph("idle");
                    let rig = cx.anim.add_rig(self.model, graph, &RigConfig::default());
                    self.rigs.push(rig);
                }
                for &rig in &self.rigs {
                    cx.scene
                        .skinned(self.model, Lod::Lod0, rig, &Look::default());
                    if let Some(pose) = cx.anim.pose(rig) {
                        self.heights.push(pose.translations[1].y);
                    }
                }
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let cfg = HeadlessConfig {
            app: AppConfig {
                keep_model_clips: keep,
                ..AppConfig::default()
            },
            gpu: Gpu::Lavapipe,
            size: [32, 16],
            ..Default::default()
        };
        let mut client = Headless::new(cfg, |cx| {
            let model = load_test_model(cx, &scene_model(), 8)?;
            let graph = cx.anim.single_clip_graph("idle");
            let rig = cx.anim.add_rig(model, graph, &RigConfig::default());
            Ok(Clips {
                model,
                rigs: vec![rig],
                heights: Vec::new(),
            })
        })?;
        for _ in 0..12 {
            client.try_step()?;
        }
        let model = client.game().model;
        let clip = client.assets().model(model).unwrap().clip("idle").unwrap();
        assert_eq!((clip.duration, clip.sample_count), (1.0, 31));
        let tracks = clip.tracks.len();
        Ok((tracks, std::mem::take(&mut client.game().heights)))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn units_animate_the_same_after_the_loaded_clips_are_dropped() -> Result<(), Error> {
        let (kept, expected) = clip_run(true)?;
        let (dropped, heights) = clip_run(false)?;
        assert_eq!((kept, dropped), (1, 0), "tracks in the loaded copy");
        assert!(
            expected.windows(2).any(|pair| pair[0] != pair[1]),
            "the fixture moves"
        );
        assert_eq!(heights, expected);
        Ok(())
    }

    #[test]
    fn ui_atlas_growth_matches_starting_at_full_size() -> Result<(), Error> {
        struct Hud {
            grow: bool,
            image_layers: u32,
        }
        fn expand(ui: &mut crate::ui::Ui) -> Result<(), Error> {
            ui.register_image("cyan", [1, 1023], &[0, 255, 255, 255].repeat(1023))?;
            let screen = ui.load_screen(&DataPath::from_bytes(
                "expanded.screen.json",
                &br#"{"screen":"expanded","layer":"hud","root":{"box":{"children":[
                    {"text":{"text":"ABCDEFGHIJKLMNOPQRST","style":{"font_size":512,"text_gradient":{"top":[1,1,1],"bottom":[1,1,1]},"size":[16000,600]}}},
                    {"image":{"image":"cyan","style":{"anchor":"bottom_right","size":[64,64]}}}
                ]}}}"#[..],
                0,
            ))?;
            ui.push(screen);
            Ok(())
        }
        impl Game for Hud {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, cx: &mut UiCx<'_>) {
                if let Some([glyphs, images]) = cx.ui.atlas_usage() {
                    let image_height = if self.grow { 128 } else { 2048 };
                    // Warming Score before the large text changes where rows wrap.
                    let bottom = glyphs.occupied.iter().map(|size| size[1]).max().unwrap();
                    let glyph_height = u64::from(bottom.max(128).next_power_of_two());
                    if self.grow {
                        assert_eq!(glyph_height, 128);
                    } else {
                        assert!(glyph_height >= 1024);
                    }
                    assert_eq!(images.layers, self.image_layers);
                    assert_eq!(
                        images.bytes,
                        u64::from(images.layers) * 4 * 2048 * image_height
                    );
                    assert_eq!(glyphs.bytes, u64::from(glyphs.layers) * 2048 * glyph_height);
                }
                if std::mem::take(&mut self.grow) {
                    expand(cx.ui).unwrap();
                }
            }
        }
        let render = |start_full: bool| -> Result<Image, Error> {
            let mut client = Headless::new(
                HeadlessConfig {
                    gpu: TEST_GPU,
                    size: [1920, 1080],
                    ..Default::default()
                },
                |cx| {
                    cx.render.preset = Preset::Medium;
                    cx.render.set_clear_color([0., 0., 0., 1.]);
                    cx.ui.load_font(&DataPath::new(
                        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                            .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
                    ))?;
                    cx.ui
                        .register_image("icon", [16; 2], &[255, 0, 0, 255].repeat(256))?;
                    let screen = cx.ui.load_screen(&DataPath::from_bytes(
                        "small.screen.json",
                        &br#"{"screen":"small","layer":"hud","root":{"box":{"children":[
                            {"image":{"image":"icon","style":{"anchor":"bottom_left","size":[64,64]}}},
                            {"text":{"text":"Score","style":{"anchor":"center","font_size":48,"colour":[1,1,1],"size":[250,90]}}}
                        ]}}}"#[..],
                        0,
                    ))?;
                    cx.ui.push(screen);
                    if start_full {
                        expand(cx.ui)?;
                    }
                    Ok(Hud {
                        grow: false,
                        image_layers: 1,
                    })
                },
            )?;
            if client.adapter_info().unwrap().backend == crate::render::wgpu::Backend::Gl {
                client.game().image_layers = 2;
            }
            client.try_step()?;
            client.game().grow = !start_full;
            client.try_step()?;
            let image = client.screenshot();
            // Inspect the growth frame’s textures in the next UI callback.
            client.try_step()?;
            Ok(image)
        };
        let grown = render(false)?;
        let full = render(true)?;
        let pixels = grown.rgba.as_chunks::<4>().0;
        assert!(pixels.contains(&[255, 0, 0, 255]));
        assert!(pixels.contains(&[0, 255, 255, 255]));
        assert!(pixels.contains(&[255; 4]));
        assert!(grown.rgba == full.rgba);
        Ok(())
    }

    #[test]
    fn cached_ui_texels_survive_growth_and_rebuild() -> Result<(), Error> {
        use crate::render::wgpu::TextureFormat;
        struct Hud {
            frame: usize,
            full: bool,
        }
        fn expand(ui: &mut crate::ui::Ui) -> Result<(), Error> {
            // Neither existing layer has room for this row.
            ui.register_image("wide", [2046, 1023], &vec![0; 2046 * 1023 * 4])?;
            // Gradients use full-resolution coverage even on the MSDF preset.
            // Transparent endpoints leave the reference picture unchanged.
            let screen = ui.load_screen(&DataPath::from_bytes(
                "pressure.screen.json",
                &br#"{"screen":"pressure","layer":"hud","root":{"text":{
                    "text":"ABCDEFGHIJKLMNOPQRST",
                    "style":{"font_size":512,"size":[16000,600],"text_gradient":{
                        "top":[0,0,0,0],"bottom":[0,0,0,0]}}
                }}}"#[..],
                0,
            ))?;
            ui.push(screen);
            Ok(())
        }
        impl Game for Hud {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.world_ui.number(
                    Vec3::new(0., 0., 0.5),
                    &crate::ui::Number {
                        value: 123,
                        color: [0., 1., 0.],
                        scale: 1.,
                    },
                );
            }
            fn ui(&mut self, cx: &mut UiCx<'_>) {
                cx.ui.set_text_quality(Preset::Medium);
                if self.frame > 0 {
                    let [glyphs, images] = cx.ui.atlas_usage().unwrap();
                    let expanded = self.full || self.frame >= 3;
                    assert_eq!(glyphs.layers, 2);
                    assert_eq!(glyphs.bytes, 2 * 2048 * if expanded { 1024 } else { 128 });
                    assert_eq!(images.layers, if expanded { 3 } else { 2 });
                    assert_eq!(images.bytes, u64::from(images.layers) * 4 * 2048 * 2048);
                }
                match self.frame {
                    1 => cx
                        .ui
                        .register_image("badge", [4, 1], &[255, 0, 255, 255].repeat(4))
                        .unwrap(),
                    2 if !self.full => expand(cx.ui).unwrap(),
                    3 => {
                        cx.ui.set_target_format(TextureFormat::Rgba8Unorm);
                        cx.ui.set_target_format(TextureFormat::Rgba8UnormSrgb);
                        assert!(cx.ui.atlas_usage().is_none());
                    }
                    _ => {}
                }
                self.frame += 1;
            }
        }
        let render = |full| -> Result<Image, Error> {
            let mut client = Headless::new(
                HeadlessConfig {
                    gpu: TEST_GPU,
                    size: [1920, 1080],
                    ..Default::default()
                },
                |cx| {
                    cx.render.preset = Preset::Medium;
                    cx.render.set_clear_color([0., 0., 0., 1.]);
                    cx.ui.load_font(&DataPath::new(
                        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                            .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
                    ))?;
                    let style = cx
                        .ui
                        .world()
                        .register_label_style("numbers", "Inter", 42, [1.; 4]);
                    cx.ui.world().set_number_style(style);
                    // The mask's coordinates on page zero are fully opaque.
                    cx.ui
                        .register_image("opaque", [2, 1023], &vec![255; 2 * 1023 * 4])?;
                    let pixels: Vec<_> = (0..64u8)
                        .flat_map(|i| [i * 4, 255 - i * 4, i, 255])
                        .collect();
                    cx.ui.register_image("pattern", [8, 8], &pixels)?;
                    cx.ui
                        .register_image("badge", [4, 1], &[255, 255, 0, 255].repeat(4))?;
                    // Finish the first row (4 + 10 + 6 + 2028 with gutters).
                    // Only 1023 rows remain, so the 1024-row mask starts page one.
                    cx.ui.register_image("spacer", [2026, 1], &[0; 2026 * 4])?;
                    cx.ui.register_image(
                        "cut",
                        [2, 1022],
                        &[255, 255, 255, 0, 255, 255, 255, 255].repeat(1022),
                    )?;
                    if full {
                        expand(cx.ui)?;
                    }
                    let screen = cx.ui.load_screen(&DataPath::from_bytes(
                        "cached.screen.json",
                        &br#"{"screen":"cached","layer":"hud","root":{"box":{"children":[
                            {"image":{"image":"pattern","style":{"anchor":"bottom_left","size":[128,128]}}},
                            {"image":{"image":"badge","style":{"anchor":"bottom_right","size":[128,128],"mask":"cut"}}},
                            {"text":{"text":"M","style":{"font_size":96,"colour":[1,1,1],"size":[200,150]}}}
                        ]}}}"#[..],
                        0,
                    ))?;
                    cx.ui.push(screen);
                    Ok(Hud { frame: 0, full })
                },
            )?;
            client.try_step()?;
            client.try_step()?;
            let before = client.screenshot();
            let pixels = before.rgba.as_chunks::<4>().0;
            assert!(pixels.contains(&[255; 4]));
            assert!(pixels[400 * 1920..700 * 1920].contains(&[0, 255, 0, 255]));
            let row = &pixels[1040 * 1920..1041 * 1920];
            assert_ne!(row[1], row[90]);
            assert_eq!(row[1830], [0, 0, 0, 255]);
            assert_eq!(row[1919], [255, 0, 255, 255]);
            client.try_step()?;
            assert!(before.rgba == client.screenshot().rgba, "growth");
            client.try_step()?;
            assert!(before.rgba == client.screenshot().rgba, "rebuild");
            Ok(before)
        };
        assert!(render(false)?.rgba == render(true)?.rgba);
        Ok(())
    }

    #[test]
    fn ui_atlas_growth_matches_two_initial_glyph_layers() -> Result<(), Error> {
        struct Hud {
            numbers: bool,
            layers: u32,
        }
        impl Game for Hud {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                if self.numbers {
                    cx.world_ui.number(
                        Vec3::new(0., 0., 0.5),
                        &crate::ui::Number {
                            value: 123,
                            color: [0., 1., 0.],
                            scale: 1.,
                        },
                    );
                }
            }
            fn ui(&mut self, cx: &mut UiCx<'_>) {
                if let Some([glyphs, _]) = cx.ui.atlas_usage() {
                    self.layers = glyphs.layers;
                }
            }
        }
        let render = |numbers| -> Result<Image, Error> {
            let mut client = Headless::new(
                HeadlessConfig {
                    gpu: TEST_GPU,
                    size: [640, 360],
                    ..Default::default()
                },
                |cx| {
                    cx.render.preset = Preset::Medium;
                    cx.render.set_clear_color([0., 0., 0., 1.]);
                    cx.ui.load_font(&DataPath::new(
                        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                            .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
                    ))?;
                    let style = cx
                        .ui
                        .world()
                        .register_label_style("numbers", "Inter", 42, [1.; 4]);
                    cx.ui.world().set_number_style(style);
                    let screen = cx.ui.load_screen(&DataPath::from_bytes(
                        "score.screen.json",
                        &br#"{"screen":"score","layer":"hud","root":{"text":{"text":"Score","style":{"font_size":48,"colour":[1,1,1],"size":[250,90]}}}}"#[..],
                        0,
                    ))?;
                    cx.ui.push(screen);
                    Ok(Hud { numbers, layers: 0 })
                },
            )?;
            client.try_step()?;
            client.game().numbers = true;
            client.try_step()?;
            let gl = client.adapter_info().unwrap().backend == crate::render::wgpu::Backend::Gl;
            assert_eq!(client.game().layers, if numbers || gl { 2 } else { 1 });
            let result = client.screenshot();
            client.try_step()?;
            assert_eq!(client.game().layers, 2);
            Ok(result)
        };
        let grown = render(false)?;
        let initial = render(true)?;
        let pixels = grown.rgba.as_chunks::<4>().0;
        assert!(pixels.contains(&[255; 4]));
        assert!(pixels.contains(&[0, 255, 0, 255]));
        assert!(grown.rgba == initial.rgba);
        Ok(())
    }

    #[test]
    fn expedition_menu_ui_atlas_usage() -> Result<(), Error> {
        #[derive(Default)]
        struct Menu {
            gl: bool,
            measured: bool,
        }
        impl Game for Menu {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, cx: &mut UiCx<'_>) {
                if let Some([glyphs, images]) = cx.ui.atlas_usage() {
                    println!("Expedition 1920x1080 glyphs {glyphs:?} images {images:?}");
                    let (layers, bytes, placeholder) = if self.gl {
                        (2, 524_288, 8)
                    } else {
                        (1, 262_144, 4)
                    };
                    assert_eq!(glyphs.layers, layers);
                    assert_eq!(glyphs.bytes / (u64::from(layers) * 2048), 128);
                    assert_eq!(glyphs.bytes, bytes);
                    assert_eq!(images.layers, layers);
                    assert_eq!(images.bytes / (u64::from(layers) * 4), 1);
                    assert_eq!(images.bytes, placeholder);
                    assert_ne!(glyphs.occupied[0], [0; 2]);
                    self.measured = true;
                }
            }
        }
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: TEST_GPU,
                size: [1920, 1080],
                ..Default::default()
            },
            |cx| {
                let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
                cx.ui.load_font(&DataPath::new(
                    root.join("tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
                ))?;
                let menu = cx
                    .ui
                    .load_screen(&DataPath::new(root.join("examples/editor/menu.json")))?;
                cx.ui.push(menu);
                Ok(Menu::default())
            },
        )?;
        client.game().gl = client.adapter_info().unwrap().backend == Backend::Gl;
        client.try_step()?;
        client.try_step()?;
        assert!(client.game().measured);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn high_small_ui_gpu_memory() -> Result<(), Error> {
        high_ui_memory(false)
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "release performance check at High display settings"]
    fn perf_high_gpu_memory() -> Result<(), Error> {
        high_ui_memory(true)
    }

    #[cfg(target_os = "linux")]
    fn high_ui_memory(use_display: bool) -> Result<(), Error> {
        struct Hud;
        impl Game for Hud {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }
        let config = HeadlessConfig {
            gpu: Gpu::Lavapipe,
            size: [1920, 1080],
            ..Default::default()
        };
        fn init(cx: &mut InitCx<'_>) -> Result<Hud, Error> {
            cx.render.preset = Preset::High;
            cx.ui.load_font(&DataPath::new(
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
            ))?;
            cx.ui.register_image("icon", [16, 16], &[255; 1024])?;
            let screen = cx.ui.load_screen(&DataPath::from_bytes(
                "memory.screen.json",
                &br#"{"screen":"memory","layer":"hud","root":{"box":{"children":[
                        {"text":{"text":"Health"}},
                        {"text":{"text":"Score"}},
                        {"text":{"text":"Time"}},
                        {"image":{"image":"icon","style":{"size":[16,16]}}}
                    ]}}}"#[..],
                0,
            ))?;
            cx.ui.push(screen);
            Ok(Hud)
        }
        let mut client = if use_display {
            let mut display = DisplaySettings::default();
            display.set_preset(crate::settings::QualityPreset::High);
            Headless::new_with_display(config, display, init)?
        } else {
            Headless::new(config, init)?
        };
        client.try_step()?;
        let memory = client
            .gpu_memory(if use_display { 5 } else { 32 })
            .expect("Vulkan reports its allocator");
        if use_display {
            println!("perf-memory {}", memory.line());
            return Ok(());
        }
        println!("{:>12}  resource", "bytes");
        for allocation in memory.largest_allocations {
            println!("{:>12}  {}", allocation.size, allocation.name);
        }
        println!("{:>12}  total allocated", memory.allocated_bytes);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_gpu_memory_reports_blocks_and_the_largest_resources() -> Result<(), Error> {
        #[derive(Default)]
        struct Asks(Option<crate::gpu_memory::GpuMemory>);
        impl Game for Asks {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                self.0 = cx.render.gpu_memory(3);
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [64; 2],
                ..Default::default()
            },
            |_| Ok(Asks::default()),
        )?;
        client.try_step()?;
        let memory = client.gpu_memory(3).expect("Vulkan reports its allocator");
        assert!(memory.allocated_bytes > 0);
        assert!(memory.reserved_bytes >= memory.allocated_bytes);
        assert!(memory.blocks > 0 && memory.allocations >= memory.blocks);
        // Native devices ask for small blocks; wgpu's default opens 128 MiB for the first resource.
        assert!(
            memory.reserved_bytes < 96 << 20,
            "a 64x64 scene reserved {} bytes",
            memory.reserved_bytes
        );
        assert_eq!(memory.largest_allocations.len(), 3);
        assert!(memory.largest_blocks.len() <= 3);
        assert!(
            memory
                .largest_blocks
                .iter()
                .all(|block| block.allocated_bytes <= block.size)
        );
        let sizes = |sizes: Vec<u64>| sizes.windows(2).all(|pair| pair[0] >= pair[1]);
        assert!(sizes(
            memory.largest_blocks.iter().map(|b| b.size).collect()
        ));
        assert!(sizes(
            memory.largest_allocations.iter().map(|a| a.size).collect()
        ));
        // The engine labels what it creates, so the largest resources can be told apart.
        assert!(
            memory
                .largest_allocations
                .iter()
                .all(|allocation| !allocation.name.is_empty()),
            "{memory:?}"
        );
        assert!(
            memory.line().starts_with("reserved_bytes="),
            "{}",
            memory.line()
        );
        // The game reads the same allocator through its render status.
        let seen = client.game().0.take().expect("the game's report");
        assert!(seen.reserved_bytes > 0);
        assert_eq!(seen.largest_allocations.len(), 3);

        let mut cpu = Headless::new(HeadlessConfig::default(), |_| Ok(Asks::default()))?;
        cpu.try_step()?;
        assert_eq!(cpu.gpu_memory(3), None);
        assert_eq!(cpu.game().0, None);
        Ok(())
    }

    /// A native host draws no frame while it builds its renderer and warms the pipelines, which
    /// takes seconds on D3D12. The loader used to decode every requested model meanwhile, and
    /// the first frame then held all of their pixels at once.
    #[cfg(target_os = "linux")]
    #[test]
    fn lavapipe_decoded_pixels_stay_bounded_while_no_frame_is_drawn() -> Result<(), Error> {
        const MODELS: usize = 12;

        struct Crowd(Vec<ModelId>);
        impl Game for Crowd {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
                for &id in &self.0 {
                    cx.scene.mesh(id, Affine3A::IDENTITY, &Look::default());
                }
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut model = scene_model();
        model.meshes[0].skinned = false;
        for vertex in &mut model.meshes[0].primitives[0].vertices {
            vertex.weights = [0; 4];
        }
        let packed = assets::write_zpak(&model, 8, &assets::RustBlockEncoder)?;
        let bytes: usize = assets::read_zpak(&packed)?
            .textures
            .iter()
            .flat_map(|texture| &texture.mips)
            .map(|mip| mip.bytes.len())
            .sum();
        assert!(bytes > 0);
        // Room for two and a half models: the worker stops once the third is decoded.
        let bound = 3 * bytes;

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [64; 2],
                ..Default::default()
            },
            move |cx| {
                cx.render.preset = Preset::Medium;
                cx.assets.set_decode_backlog_limit(bytes * 5 / 2);
                let models = (0..MODELS)
                    .map(|at| {
                        let path = DataPath::from_bytes(format!("{at}.zpak"), packed.clone(), 0);
                        cx.assets.request_path(path, None, false)
                    })
                    .collect::<Result<_, _>>()?;
                Ok(Crowd(models))
            },
        )?;

        // The renderer is built and no frame has run: the worker waits with the backlog full.
        // wall-clock: hang guard
        let deadline = std::time::Instant::now() + HANG_GUARD;
        while !client.assets().decode_stalled() {
            // wall-clock: hang guard
            let late = std::time::Instant::now() >= deadline;
            assert!(!late, "the loader never stalled");
            std::thread::yield_now();
        }
        assert_eq!(client.assets().decode_backlog_bytes(), bound);
        assert_eq!(client.assets().cpu_texture_bytes(), 0);

        // Frames take what was decoded, upload it and release it, so loading goes on.
        let models = client.game().0.clone();
        while !models.iter().all(|&id| client.assets().pixels_released(id)) {
            client.try_step()?;
            // wall-clock: hang guard
            let late = std::time::Instant::now() >= deadline;
            assert!(!late, "the models never loaded");
        }
        assert_eq!(client.assets().cpu_texture_bytes(), 0);
        assert_eq!(client.assets().peak_decode_backlog_bytes(), bound);
        assert!(
            client.assets().peak_cpu_texture_bytes() <= bound,
            "{} bytes of pixels waited for upload at once, of {} loaded",
            client.assets().peak_cpu_texture_bytes(),
            MODELS * bytes
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn released_model_pixels_survive_renderer_rebuild() -> Result<(), Error> {
        use crate::{
            render::{MaterialModule, MaterialPass, MaterialPhase},
            shell::gpu::{OFFSCREEN_FORMAT, Renderer},
        };

        struct PaintedScene(ModelId);
        impl Game for PaintedScene {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
                cx.scene.mesh(self.0, Affine3A::IDENTITY, &Look::default());
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let path = std::env::temp_dir().join(format!(
            "amper-released-pixels-{}-{:?}.zpak",
            std::process::id(),
            std::thread::current().id()
        ));
        let mut model = scene_model();
        model.meshes[0].skinned = false;
        for vertex in &mut model.meshes[0].primitives[0].vertices {
            vertex.weights = [0; 4];
        }
        let packed = assets::write_zpak(&model, 8, &assets::RustBlockEncoder)?;
        std::fs::write(&path, &packed)?;
        let load = path.clone();

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [64; 2],
                ..Default::default()
            },
            move |cx| {
                let id = cx.assets.request_path(DataPath::new(load), None, false)?;
                poll_assets_until(cx.assets, &[id], |assets| assets.model(id).is_some())?;
                let mut pass =
                    MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("pixel"));
                pass.cull = None;
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.render.set_material_module(
                    id,
                    MaterialModule {
                        label: "model paint".into(),
                        source: r#"
                        @fragment fn pixel(v: Fragment) -> @location(0) vec4<f32> {
                            return textureSample(base_map, surface_sampler, v.uv);
                        }"#
                        .into(),
                        passes: vec![pass],
                        textures: vec![],
                    },
                );
                Ok(PaintedScene(id))
            },
        )?;
        client.try_step()?;
        let expected = client.try_screenshot()?;
        let sample = (20 * 64 + 32) * 4;
        let [r, g, b] = expected.rgba[sample..sample + 3] else {
            unreachable!("three color channels");
        };
        assert!(b > g && g > r && b > 180, "model paint: {r}, {g}, {b}");
        let id = client.game().0;
        let revision = client.assets().revision(id).unwrap();
        // The default headless config releases the uploaded model's pixels on this first frame.
        assert!(client.assets().pixels_released(id));
        assert_eq!(client.assets().cpu_texture_bytes(), 0);

        let (target, renderer) = client.target.as_mut().expect("real GPU");
        let mut rebuilt =
            Renderer::new(&target.gpu, OFFSCREEN_FORMAT, client.runtime.render_setup())?;
        rebuilt.take_models(&target.gpu, renderer);
        *renderer = rebuilt;
        client.runtime.sync_model_pixels(renderer, false);
        assert_eq!(client.assets().cpu_texture_bytes(), 0);
        client.try_step()?;
        assert_eq!(client.try_screenshot()?, expected);

        // A reload that fails once must be retried, not leave the released model hidden.
        std::fs::remove_file(&path)?;
        let (target, renderer) = client.target.as_mut().expect("real GPU");
        *renderer = Renderer::new(&target.gpu, OFFSCREEN_FORMAT, client.runtime.render_setup())?;
        // The frame asks for the missing pixels and draws nothing until they return.
        client.try_step()?;
        assert!(
            client
                .try_screenshot()?
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3] == [0; 3])
        );
        let Headless {
            runtime, target, ..
        } = &mut client;
        let (target, renderer) = target.as_mut().expect("real GPU");
        let gpu = &target.gpu;
        // wall-clock: hang guard
        let deadline = std::time::Instant::now() + HANG_GUARD;
        while runtime.assets().error(id).is_none() {
            runtime
                .assets_mut()
                .poll(|event| renderer.asset_event(gpu, event));
            // wall-clock: hang guard
            let hung = std::time::Instant::now() >= deadline;
            assert!(!hung, "the reload with no file did not fail");
            std::thread::yield_now();
        }
        std::fs::write(&path, &packed)?;
        // The failure cleared the request, so preparing the model asks for a second reload.
        renderer.prewarm_models(gpu, runtime.assets(), &[id])?;
        runtime.sync_model_pixels(renderer, false);
        // wall-clock: hang guard
        let deadline = std::time::Instant::now() + HANG_GUARD;
        // wall-clock: hang guard
        while std::time::Instant::now() < deadline {
            client.try_step()?;
            if client.assets().revision(id) != Some(revision) {
                assert_eq!(client.try_screenshot()?, expected);
                let _ = std::fs::remove_file(&path);
                return Ok(());
            }
            std::thread::yield_now();
        }
        let _ = std::fs::remove_file(&path);
        Err("renderer did not retry the released pixels".into())
    }

    /// A module texture registered with a source leaves RAM at the first upload, and a
    /// same-device rebuild draws it from that upload. A replacement device, which takes the
    /// source, is covered in `amper_render` (`renderer::shared_texture_tests`): this runtime's
    /// VFX batch keeps the first device's layouts, so a whole frame cannot move devices.
    #[cfg(target_os = "linux")]
    #[test]
    fn released_module_pixels_survive_a_renderer_rebuild() -> Result<(), Error> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        use crate::{
            render::{
                MaterialModule, MaterialPass, MaterialPhase, ModuleTexture, RetainedTexture,
                TextureSource,
            },
            shell::gpu::{OFFSCREEN_FORMAT, Renderer},
        };

        struct Masked {
            id: ModelId,
            retained: Vec<RetainedTexture>,
        }
        impl Game for Masked {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
                cx.scene.mesh(self.id, Affine3A::IDENTITY, &Look::default());
                self.retained = cx.render.retained_textures();
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        fn mask(name: &str) -> Texture {
            Texture {
                name: name.into(),
                usage: TextureUsage::Data,
                format: TextureFormat::Rgba8,
                mips: vec![Mip {
                    width: 4,
                    height: 4,
                    bytes: [40, 200, 120, 255].repeat(16),
                }],
            }
        }
        let names = |retained: &[RetainedTexture]| {
            retained
                .iter()
                .map(|texture| texture.name.clone())
                .collect::<Vec<_>>()
        };

        let decoded = Arc::new(AtomicUsize::new(0));
        let source = {
            let decoded = Arc::clone(&decoded);
            TextureSource::new(move || {
                decoded.fetch_add(1, Ordering::Relaxed);
                Ok(mask("structure mask"))
            })
        };
        let mut model = scene_model();
        model.meshes[0].skinned = false;
        model.skin = None;
        let id = ModelId(u32::MAX - 1);
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [64; 2],
                ..Default::default()
            },
            move |cx| {
                let mut pass =
                    MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("pixel"));
                pass.cull = None;
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.render.register_model(id, model);
                cx.render.set_material_module(
                    id,
                    MaterialModule {
                        label: "structure mask".into(),
                        source: r#"
                        @group(1) @binding(6) var mask: texture_2d<f32>;
                        @fragment fn pixel(v: Fragment) -> @location(0) vec4<f32> {
                            return textureSample(mask, surface_sampler, v.uv);
                        }"#
                        .into(),
                        passes: vec![pass],
                        textures: vec![
                            ModuleTexture::with_source(mask("structure mask"), source),
                            mask("raw pixels").into(),
                        ],
                    },
                );
                assert_eq!(
                    names(&cx.render.retained_textures()),
                    ["structure mask", "raw pixels"],
                    "both are held until a renderer uploads them"
                );
                Ok(Masked {
                    id,
                    retained: Vec::new(),
                })
            },
        )?;
        client.try_step()?;
        let expected = client.try_screenshot()?;
        let sample = (20 * 64 + 32) * 4;
        let [r, g, b] = expected.rgba[sample..sample + 3] else {
            unreachable!("three color channels");
        };
        assert!(g > b && b > r, "the mask paints the model: {r}, {g}, {b}");
        assert_eq!(
            names(&client.render_setup().retained_textures()),
            ["raw pixels"]
        );
        assert_eq!(
            names(&client.game().retained),
            ["raw pixels"],
            "the game reads what the setup holds after the renderer was prepared"
        );

        let (target, renderer) = client.target.as_mut().expect("real GPU");
        *renderer = Renderer::new(&target.gpu, OFFSCREEN_FORMAT, client.runtime.render_setup())?;
        client.try_step()?;
        assert_eq!(client.try_screenshot()?, expected);
        assert_eq!(
            decoded.load(Ordering::Relaxed),
            0,
            "a rebuild reuses the upload"
        );
        assert_eq!(
            names(&client.render_setup().retained_textures()),
            ["raw pixels"]
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn streamed_pack_pixels(gpu: Gpu) -> Result<(), Error> {
        use crate::render::{MaterialModule, MaterialPass, MaterialPhase};
        use assets::{AssetEvent, PackStep, ZpakStream};

        struct StreamedScene;
        const ID: ModelId = ModelId(0);
        impl Game for StreamedScene {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
                cx.scene.mesh(ID, Affine3A::IDENTITY, &Look::default());
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut model = scene_model();
        model.meshes[0].skinned = false;
        for vertex in &mut model.meshes[0].primitives[0].vertices {
            vertex.weights = [0; 4];
        }
        model.textures.push(model.textures[0].clone());
        let paint = &mut model.textures[0];
        paint.format = TextureFormat::Bc1Srgb;
        // The authored mip colors let the image identify which level is being sampled.
        paint.mips = [(8u32, 0x001fu16), (4, 0x001f), (2, 0x07e0), (1, 0xf800)]
            .map(|(edge, color)| {
                let mut block = [0; 8];
                block[..2].copy_from_slice(&color.to_le_bytes());
                Mip {
                    width: edge,
                    height: edge,
                    bytes: block.repeat(edge.div_ceil(4).pow(2) as usize),
                }
            })
            .into();
        let bytes = assets::write_zpak(&model, 8, &assets::RustBlockEncoder)?;
        let mut stream = ZpakStream::default();
        stream.push(&bytes[..bytes.len() - 1])?;

        let mut client = Headless::new(
            HeadlessConfig {
                gpu,
                size: [64; 2],
                trace_capacity: 16,
                ..Default::default()
            },
            |cx| {
                let mut pass =
                    MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("pixel"));
                pass.cull = None;
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.render.set_material_module(
                    ID,
                    MaterialModule {
                        label: "stream fixture".into(),
                        source: r#"
                        @fragment fn pixel(v: Fragment) -> @location(0) vec4<f32> {
                            return textureSample(base_map, surface_sampler, v.uv);
                        }
                    "#
                        .into(),
                        passes: vec![pass],
                        textures: vec![],
                    },
                );
                Ok(StreamedScene)
            },
        )?;
        client.traces_mut().set_allocation_counter(allocations);
        let forward = |client: &mut Headless<StreamedScene>, event| {
            let (target, renderer) = client.target.as_mut().expect("real GPU");
            renderer.asset_event(&target.gpu, event);
            assert_eq!(
                renderer.deferred_stream_events(),
                0,
                "block-aligned BC mips never spend the CPU decode budget"
            );
        };
        let pixel = |client: &mut Headless<StreamedScene>| -> Result<[u8; 3], Error> {
            client.try_step()?;
            let offset = (20 * 64 + 32) * 4;
            Ok(client.try_screenshot()?.rgba[offset..offset + 3].try_into()?)
        };
        let mut paint_levels = 0;
        loop {
            match stream.advance()? {
                PackStep::Decoding | PackStep::Texture => (),
                PackStep::Model => {
                    forward(
                        &mut client,
                        AssetEvent::GeometryReady {
                            id: ID,
                            revision: 1,
                            model: std::sync::Arc::new(stream.model().unwrap().clone()),
                        },
                    );
                    assert_eq!(pixel(&mut client)?, [255; 3]);
                }
                PackStep::Mip {
                    texture,
                    level,
                    layout,
                    mip,
                } => {
                    forward(
                        &mut client,
                        AssetEvent::MipReady {
                            id: ID,
                            revision: 1,
                            texture,
                            level,
                            layout,
                            mip: mip.clone(),
                            lease: None,
                        },
                    );
                    if texture == 0 {
                        let rgb = pixel(&mut client)?;
                        let dominant = [2, 2, 1, 0][level as usize];
                        assert!(rgb[dominant] > 200, "level {level}: {rgb:?}");
                        assert!(
                            rgb.iter()
                                .enumerate()
                                .all(|(i, &v)| i == dominant || v < 20),
                            "level {level}: {rgb:?}"
                        );
                        paint_levels += 1;
                    }
                }
                PackStep::NeedBytes => break,
                PackStep::Complete => panic!("the download is missing its final byte"),
            }
        }
        assert_eq!(paint_levels, 4);
        assert_eq!(client.assets().revision(ID), None);
        let blue = pixel(&mut client)?;
        assert_eq!(pixel(&mut client)?, blue);
        let last = client.traces().rows().last().unwrap();
        assert_eq!(last.model_uploads, 0);
        let counts = last.allocations.unwrap();
        assert_eq!(counts[..7], [0; 7]);
        assert_eq!(counts[8], 0);
        forward(
            &mut client,
            AssetEvent::Failed {
                id: ID,
                error: "truncated stream".into(),
            },
        );
        assert_eq!(pixel(&mut client)?, [0; 3]);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    struct PixelWorkload {
        faulty_asset: ModelId,
    }

    #[cfg(target_os = "linux")]
    impl Game for PixelWorkload {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}

        fn present(&mut self, cx: &mut PresentCx<'_>) {
            use crate::render::{Cascade, FrameInputs, ShadowFrame};
            let eye = Vec3::new(0.0, 0.4, 8.0);
            cx.camera.set_matrices(
                rh::view::look_at_mat4(eye, Vec3::new(0.0, 0.4, 0.0), Vec3::Y),
                rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 0.1, 20.0),
            );
            cx.scene.set_game_uniform(bytemuck::bytes_of(&[3.0_f32; 4]));
            cx.scene.set_frame_inputs(FrameInputs {
                shadows: Some(ShadowFrame {
                    cascades: [
                        Cascade {
                            clip: Mat4::from_translation(Vec3::X),
                            ..Default::default()
                        },
                        Cascade::default(),
                        Cascade::default(),
                        Cascade::default(),
                    ],
                }),
                ..Default::default()
            });
            for (rig, payload) in [[1.0, 0.0, 0.0, 0.5], [0.0, 0.0, 1.0, 0.5]]
                .into_iter()
                .enumerate()
            {
                cx.scene.skinned_at(
                    ModelId(10),
                    Lod::Lod0,
                    RigId(rig as u32),
                    Affine3A::IDENTITY,
                    &Look::default(),
                    [payload, [0.0; 4]],
                );
            }
            cx.scene
                .mesh(ModelId(11), Affine3A::IDENTITY, &Look::default());
            cx.scene
                .mesh(self.faulty_asset, Affine3A::IDENTITY, &Look::default());
        }

        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn headless_display_matches_windowed_quality_and_default_setup() -> Result<(), Error> {
        use crate::settings::QualityPreset::{High, Low, Medium};

        struct Probe;
        impl Game for Probe {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        for (choice, preset, atlas, scale) in [
            (Some(Low), Preset::Medium, 1024, 1.0),
            (Some(Medium), Preset::High, 1024, 0.85),
            (Some(High), Preset::High, 2048, 1.0),
            (None, Preset::High, 2048, 1.0),
        ] {
            let cfg = HeadlessConfig {
                gpu: if cfg!(target_os = "linux") {
                    Gpu::Lavapipe
                } else {
                    Gpu::Any
                },
                size: [64, 64],
                ..Default::default()
            };
            let mut host = if let Some(choice) = choice {
                let mut display = DisplaySettings::default();
                display.set_preset(choice);
                Headless::new_with_display(cfg, display, |_| Ok(Probe))?
            } else {
                Headless::new(cfg, |_| Ok(Probe))?
            };
            let (_, renderer) = host.target.as_ref().unwrap();
            let (actual, shadows) = renderer.scene_settings().unwrap();
            assert_eq!((actual, shadows.atlas_size), (preset, atlas), "{choice:?}");
            assert_eq!(host.runtime.settings_mut().display.render_scale(), scale);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn game_reads_the_preset_and_shadow_settings_the_renderer_runs() -> Result<(), Error> {
        use crate::render::ShadowSettings;

        struct Reads(Option<(Preset, ShadowSettings)>);

        impl Game for Reads {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                self.0 = cx.render.preset().zip(cx.render.shadows());
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [64, 64],
                ..Default::default()
            },
            |cx| {
                cx.render.preset = Preset::Medium;
                cx.render.set_shadow_settings(
                    Preset::Medium,
                    ShadowSettings {
                        distance: 24.0,
                        ..ShadowSettings::for_preset(Preset::Medium)
                    },
                );
                Ok(Reads(None))
            },
        )?;
        client.step(1);
        let (preset, shadows) = client.game().0.expect("renderer settings published");
        assert_eq!(preset, Preset::Medium);
        assert_eq!((shadows.count, shadows.distance), (1, 24.0));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rendered_pixels_verify_camera_shadow_uniform_bc_and_skinned_depth() -> Result<(), Error> {
        use crate::render::{MaterialModule, MaterialPass, MaterialPhase, wgpu::BlendState};
        let cfg = HeadlessConfig {
            size: [64, 64],
            ..Default::default()
        };
        let size = cfg.size;
        let mut client = Headless::new(cfg, |cx| {
            cx.render.preset = Preset::Medium;
            cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
            cx.render.frame_inputs.clocks = Some([17.0, 19.0]);
            let mut model = scene_model();
            let texture = &mut model.textures[0];
            texture.format = TextureFormat::Bc1Srgb;
            texture.mips = [8u32, 4, 2, 1]
                .into_iter()
                .map(|edge| Mip {
                    width: edge,
                    height: edge,
                    bytes: [255, 255, 0, 0, 0, 0, 0, 0].repeat(edge.div_ceil(4).pow(2) as usize),
                })
                .collect();

            let mut pass =
                MaterialPass::new(MaterialPhase::Transparent, "mesh_vertex", Some("pixel"));
            pass.blend = Some(BlendState::ALPHA_BLENDING);
            pass.cull = None;
            cx.render.set_material_module(
                ModelId(10),
                MaterialModule {
                    label: "camera and blend probe".into(),
                    source: r#"
                    @group(0) @binding(2) var<uniform> globals: vec4<f32>;
                    @fragment fn pixel(v: Fragment) -> @location(0) vec4<f32> {
                        if abs(frame.eye.z - 8.0) > 0.01
                            || abs(frame.view[3].z + 8.0) > 0.01
                            || frame.shadow_clip[0][3].x != 1.0
                            || frame.size_time.z != 17.0 || frame.size_time.w != 19.0
                            || globals.x != 3.0
                            || textureDimensions(base_map).x != 8u {
                            return vec4(0.0, 1.0, 0.0, 1.0);
                        }
                        return v.payload_a;
                    }
                "#
                    .into(),
                    passes: vec![pass],
                    textures: vec![],
                },
            );
            cx.render.register_model(ModelId(10), model.clone());
            model.textures[0].mips.clear();
            cx.render.register_model(ModelId(11), model.clone());

            // The file is valid, but its only mip exceeds the requested device limit.
            let width = 4_096u32;
            model.textures[0].mips.push(Mip {
                width,
                height: 4,
                bytes: vec![0; width as usize / 4 * 8],
            });
            let faulty_asset = load_test_model(cx, &model, width)?;
            Ok(PixelWorkload { faulty_asset })
        })?;
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        descriptor.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        }))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_features: wgpu::Features::TEXTURE_COMPRESSION_BC,
                required_limits: wgpu::Limits {
                    max_texture_dimension_2d: 2048,
                    ..wgpu::Limits::downlevel_defaults()
                },
                ..Default::default()
            }))?;
        let offscreen = Offscreen::with_device(
            GpuDevice {
                compiler: crate::shell::gpu::Compiler::Other,
                adapter,
                device,
                queue,
                token: Default::default(),
                health: Default::default(),
                cache: None,
                cache_policy: None,
                instance,
            },
            size,
        )?;
        let renderer = crate::shell::gpu::Renderer::new(
            &offscreen.gpu,
            OFFSCREEN_FORMAT,
            client.render_setup(),
        )?;
        client.target = Some((offscreen, renderer));

        let mut palettes = crate::core::PaletteArena::new(2, 1);
        palettes.write_rig(RigId(0)).unwrap()[0] = Mat4::from_translation(Vec3::Z);
        palettes.write_rig(RigId(1)).unwrap()[0] = Mat4::from_translation(Vec3::NEG_Z);
        client.set_external_palettes(palettes);
        client.step(1);
        let image = client.screenshot();
        let center = (32 * 64 + 32) * 4;
        let [r, g, b, _] = image.rgba[center..center + 4].try_into().unwrap();
        assert!(r > b && b > 40 && g < 16, "center color: {r}, {g}, {b}");
        let faulty = client.runtime.game.faulty_asset;
        let (target, renderer) = client.target.as_mut().expect("real GPU");
        let before = allocations();
        renderer.prewarm_models(&target.gpu, client.runtime.assets(), &[faulty])?;
        assert_eq!(allocations() - before, 0, "failed revision was retried");
        client.step(1);
        assert!(
            client.screenshot() == image,
            "repeated rendering changed the frame"
        );

        // Rig 2 used slot 0 last frame. Rig 0 is submitted but has yet to publish.
        let mut recycled = crate::core::PaletteArena::new(2, 1);
        recycled.write_rig(RigId(2)).unwrap()[0] = Mat4::from_translation(Vec3::Z);
        recycled.begin_frame();
        recycled.write_rig(RigId(1)).unwrap()[0] = Mat4::from_translation(Vec3::NEG_Z);
        client.set_external_palettes(recycled);
        client.step(1);
        let [r, g, b, _] = client.screenshot().rgba[center..center + 4]
            .try_into()
            .unwrap();
        assert!(r < 16 && g < 16 && b > 40, "center color: {r}, {g}, {b}");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_device_ends_a_run_instead_of_giving_a_picture() -> Result<(), Error> {
        struct Empty;
        impl Game for Empty {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [16, 16],
                ..Default::default()
            },
            |_| Ok(Empty),
        )?;
        client.try_step()?;
        client.wait_gpu()?;
        client.try_screenshot()?;

        // Only the report changes. The device still works, so nothing else can fail here.
        let (target, _) = client.target.as_ref().expect("real GPU");
        target.gpu.health.lose_context();
        let reports = |result: Result<(), Error>| {
            let error = result.expect_err("a failed device is an error").to_string();
            assert!(error.contains("graphics device was lost"), "{error}");
        };
        reports(client.try_screenshot().map(drop));
        reports(client.wait_gpu());
        reports(client.render_timings().map(drop));
        reports(client.try_step());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn static_world_routes_instances_and_reuses_uploaded_textures_after_rebuild()
    -> Result<(), Error> {
        use std::sync::Arc;

        use crate::render::{
            InstanceFilter, MaterialModule, MaterialPass, MaterialPhase, StaticWorldDesc,
            StaticWorldId,
        };

        struct StaticWorld {
            world: StaticWorldId,
            alternate: bool,
        }

        impl Game for StaticWorld {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                let eye = Vec3::new(0.0, 0.4, 8.0);
                cx.camera.set_matrices(
                    rh::view::look_at_mat4(eye, Vec3::new(0.0, 0.4, 0.0), Vec3::Y),
                    rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 0.1, 20.0),
                );
                cx.scene.set_world(self.world);
                if self.alternate {
                    for index in [0, 2] {
                        cx.scene.set_world_look(
                            index,
                            Look {
                                flash: 1.0,
                                ..Look::default()
                            },
                        );
                    }
                }
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut model = scene_model();
        model.meshes[0].skinned = false;
        model.skin = None;
        let original = &model.textures[0];
        let packed = assets::encode_texture(original, 8, &assets::RustBlockEncoder)?;
        model.textures[0] = Texture::from_bytes("BC7 paint".into(), TextureUsage::Color, &packed)?;
        let shared = Arc::new(model.textures[0].clone());
        let cpu_data = Arc::downgrade(&shared);
        let size = [64, 64];
        let cfg = HeadlessConfig {
            gpu: Gpu::Lavapipe,
            size,
            trace_capacity: 3,
            ..Default::default()
        };
        let mut client = Headless::new(cfg, |cx| {
            cx.render.preset = Preset::Medium;
            let pass = |fragment, instance_filter| MaterialPass {
                cull: None,
                instance_filter: Some(instance_filter),
                ..MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some(fragment))
            };
            let id = ModelId(u32::MAX);
            cx.render.register_static_model(
                id,
                model,
                MaterialModule {
                    label: "static world paint".into(),
                    source: r"
                    @group(1) @binding(6) var shared_color: texture_2d<f32>;
                    @fragment fn paint(v: Fragment) -> @location(0) vec4<f32> {
                        return textureSample(base_map, surface_sampler, v.uv);
                    }
                    @fragment fn alternate(v: Fragment) -> @location(0) vec4<f32> {
                        return textureSample(shared_color, surface_sampler, v.uv).bgra;
                    }
                "
                    .into(),
                    passes: vec![
                        pass(
                            "paint",
                            InstanceFilter::LessThan {
                                row: 1,
                                component: 0,
                                threshold: 1,
                            },
                        ),
                        pass(
                            "alternate",
                            InstanceFilter::AtLeast {
                                row: 1,
                                component: 0,
                                threshold: 1,
                            },
                        ),
                    ],
                    textures: vec![],
                },
                vec![shared],
            );
            let meshes = [-0.75, -0.25, 0.25, 0.75].map(|x| {
                (
                    id,
                    Affine3A::from_scale_rotation_translation(
                        Vec3::new(0.5, 1.0, 1.0),
                        Quat::IDENTITY,
                        Vec3::X * x,
                    ),
                    Look::default(),
                )
            });
            let world = cx.render.build_static_world(&StaticWorldDesc {
                meshes: meshes.to_vec(),
            });
            Ok(StaticWorld {
                world,
                alternate: true,
            })
        })?;
        assert!(
            cpu_data.upgrade().is_none(),
            "uploaded model retained CPU pixels"
        );
        client.step(1);
        let image = client.screenshot();
        let pixel = |image: &Image, x| {
            let base = (32 * size[0] as usize + x) * 4;
            [image.rgba[base], image.rgba[base + 2]]
        };
        for x in [8, 40] {
            let [r, b] = pixel(&image, x);
            assert!(r > b, "overridden instance should select alternate pass");
        }
        for x in [24, 56] {
            let [r, b] = pixel(&image, x);
            assert!(b > r, "other instance should keep its base pass");
        }
        let interleaved_draws = client.traces().rows()[0].render.instanced_draws;
        let (target, renderer) = client.target.as_mut().expect("real GPU");
        *renderer = crate::shell::gpu::Renderer::new(
            &target.gpu,
            OFFSCREEN_FORMAT,
            client.runtime.render_setup(),
        )?;
        client.step(1);
        assert_eq!(
            client.screenshot().rgba,
            image.rgba,
            "rebuild lost static texture bindings"
        );
        client.game().alternate = false;
        client.step(1);
        let unfiltered_draws = client.traces().rows()[2].render.instanced_draws;
        assert!(unfiltered_draws > 0);
        assert_eq!(
            interleaved_draws,
            2 * unfiltered_draws,
            "each filtered pipeline draws its two props together"
        );
        assert_eq!(
            pixel(&client.screenshot(), 8),
            pixel(&image, 24),
            "override must expire each frame"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_world_built_replaced_and_dropped_after_init_draws_its_current_content() -> Result<(), Error>
    {
        use crate::render::{StaticWorldDesc, StaticWorldId};

        const WORLD_MODEL: ModelId = ModelId(0x00ff_ff01);

        struct Worlds {
            world: Option<StaticWorldId>,
        }

        impl Game for Worlds {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                let eye = Vec3::new(0.0, 0.4, 8.0);
                cx.camera.set_matrices(
                    rh::view::look_at_mat4(eye, Vec3::new(0.0, 0.4, 0.0), Vec3::Y),
                    rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 0.1, 20.0),
                );
                if let Some(world) = self.world {
                    cx.scene.set_world(world);
                }
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut model = scene_model();
        model.meshes[0].skinned = false;
        model.skin = None;
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [64, 64],
                ..Default::default()
            },
            move |cx| {
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.render.register_model(WORLD_MODEL, model);
                Ok(Worlds { world: None })
            },
        )?;

        let quad = |x: f32| {
            (
                WORLD_MODEL,
                Affine3A::from_scale_rotation_translation(
                    Vec3::new(0.5, 1.0, 1.0),
                    Quat::IDENTITY,
                    Vec3::new(x, 0.0, 0.0),
                ),
                Look::default(),
            )
        };

        client.step(1);
        let empty = client.screenshot();

        let id = client.build_static_world(&StaticWorldDesc {
            meshes: vec![quad(0.5)],
        });
        client.runtime.game.world = Some(id);
        client.step(1);
        let built = client.screenshot();
        assert!(built.rgba != empty.rgba, "a world built mid-run draws");

        assert!(client.replace_static_world(
            id,
            &StaticWorldDesc {
                meshes: vec![quad(-0.5)],
            },
        ));
        client.step(1);
        let replaced = client.screenshot();
        assert!(
            replaced.rgba != built.rgba,
            "a replaced world draws its new content"
        );
        assert!(replaced.rgba != empty.rgba);

        let stats = client.scene_stats();
        assert_eq!(client.scene().instance_count(), 0);
        assert!(client.drop_static_world(id));
        client.step(1);
        assert_eq!(
            client.screenshot().rgba,
            empty.rgba,
            "a dropped world draws nothing"
        );
        assert_eq!(
            client.scene_stats(),
            stats,
            "worlds do not count as scene instances"
        );
        assert!(!client.replace_static_world(
            id,
            &StaticWorldDesc {
                meshes: vec![quad(0.0)],
            },
        ));
        assert!(!client.drop_static_world(id));

        let next = client.build_static_world(&StaticWorldDesc {
            meshes: (0..64).map(|i| quad(-0.9 + i as f32 * 0.02)).collect(),
        });
        assert_ne!(next, id, "a dropped id is never reused");
        client.runtime.game.world = Some(next);
        client.step(1);
        assert_eq!(
            client.scene_stats(),
            stats,
            "world size does not count against the scene's instances"
        );
        assert_eq!(client.scene().instance_count(), 0);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_world_built_after_init_keeps_its_look_and_the_frame_look_override() -> Result<(), Error> {
        use crate::render::{
            MaterialModule, MaterialPass, MaterialPhase, StaticWorldDesc, StaticWorldId,
        };

        const WORLD_MODEL: ModelId = ModelId(0x00ff_ff02);

        struct Worlds {
            world: Option<StaticWorldId>,
            look: Option<Look>,
        }

        impl Game for Worlds {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                let eye = Vec3::new(0.0, 0.4, 8.0);
                cx.camera.set_matrices(
                    rh::view::look_at_mat4(eye, Vec3::new(0.0, 0.4, 0.0), Vec3::Y),
                    rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 0.1, 20.0),
                );
                if let Some(world) = self.world {
                    cx.scene.set_world(world);
                    if let Some(look) = self.look {
                        cx.scene.set_world_look(0, look);
                    }
                }
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut model = scene_model();
        model.meshes[0].skinned = false;
        model.skin = None;
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [64, 64],
                ..Default::default()
            },
            move |cx| {
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.render.register_static_model(
                    WORLD_MODEL,
                    model,
                    MaterialModule {
                        label: "world look".into(),
                        source: r"
                            @fragment fn paint(v: Fragment) -> @location(0) vec4<f32> {
                                return vec4(v.payload_a.rgb, 1.0);
                            }
                        "
                        .into(),
                        passes: vec![MaterialPass::new(
                            MaterialPhase::Opaque,
                            "mesh_vertex",
                            Some("paint"),
                        )],
                        textures: vec![],
                    },
                    vec![],
                );
                Ok(Worlds {
                    world: None,
                    look: None,
                })
            },
        )?;

        let red = Look {
            color: [1.0, 0.0, 0.0],
            ..Look::default()
        };
        let green = Look {
            color: [0.0, 1.0, 0.0],
            ..Look::default()
        };
        let id = client.build_static_world(&StaticWorldDesc {
            meshes: vec![(
                WORLD_MODEL,
                Affine3A::from_scale(Vec3::new(0.5, 1.0, 1.0)),
                red,
            )],
        });
        client.runtime.game.world = Some(id);
        client.step(1);
        let pixel = |image: &Image| {
            let at = (32 * 64 + 32) * 4;
            [image.rgba[at], image.rgba[at + 1], image.rgba[at + 2]]
        };
        let [r, g, _] = pixel(&client.screenshot());
        assert!(
            r > 200 && g < 40,
            "the built look reaches the shader: {r}, {g}"
        );

        client.runtime.game.look = Some(green);
        client.step(1);
        let [r, g, _] = pixel(&client.screenshot());
        assert!(
            g > 200 && r < 40,
            "a frame's look override reaches the built world: {r}, {g}"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "measures real time; run by hand on an idle host"]
    fn a_world_costs_less_per_frame_than_the_same_meshes_as_scene_instances() -> Result<(), Error> {
        use crate::render::{
            MaterialModule, MaterialPass, MaterialPhase, StaticWorldDesc, StaticWorldId,
            pipeline_stats::FrameStage,
        };

        const N: usize = 8000;
        const MODEL: ModelId = ModelId(0x00ff_ff03);

        fn bench_at(i: usize) -> Affine3A {
            let x = -0.99 + (i % 100) as f32 * 0.02;
            let y = -0.59 + (i / 100) as f32 * 0.014936;
            Affine3A::from_scale_rotation_translation(
                Vec3::splat(0.005),
                Quat::IDENTITY,
                Vec3::new(x, y, 0.0),
            )
        }

        #[derive(Clone, Copy)]
        enum Mode {
            Scene,
            World,
        }

        struct Submit {
            mode: Mode,
            world: Option<StaticWorldId>,
            mesh: (ModelId, Affine3A, Look),
        }

        impl Game for Submit {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}

            fn present(&mut self, cx: &mut PresentCx<'_>) {
                let eye = Vec3::new(0.0, 0.4, 8.0);
                cx.camera.set_matrices(
                    rh::view::look_at_mat4(eye, Vec3::new(0.0, 0.4, 0.0), Vec3::Y),
                    rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 0.1, 20.0),
                );
                match self.mode {
                    Mode::Scene => {
                        let (model, _, look) = self.mesh;
                        for i in 0..N {
                            cx.scene.mesh(model, bench_at(i), &look);
                        }
                    }
                    Mode::World => {
                        let (model, _, look) = self.mesh;
                        let world = *self.world.get_or_insert_with(|| {
                            cx.worlds.build(&StaticWorldDesc {
                                meshes: (0..N).map(|i| (model, bench_at(i), look)).collect(),
                            })
                        });
                        cx.scene.set_world(world);
                    }
                }
            }

            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut model = scene_model();
        model.meshes[0].skinned = false;
        model.skin = None;
        let make = |mode| {
            let model = model.clone();
            move |cx: &mut InitCx<'_>| {
                cx.render.preset = Preset::Medium;
                cx.render.set_clear_color([0.0, 0.0, 0.0, 1.0]);
                cx.render.register_static_model(
                    MODEL,
                    model,
                    MaterialModule {
                        label: "bench quad".into(),
                        source: r"
                            @fragment fn paint(v: Fragment) -> @location(0) vec4<f32> {
                                return vec4(v.payload_a.rgb, 1.0);
                            }
                        "
                        .into(),
                        passes: vec![MaterialPass::new(
                            MaterialPhase::Opaque,
                            "mesh_vertex",
                            Some("paint"),
                        )],
                        textures: vec![],
                    },
                    vec![],
                );
                Ok(Submit {
                    mode,
                    world: None,
                    mesh: (
                        MODEL,
                        Affine3A::from_scale(Vec3::splat(0.005)),
                        Look {
                            color: [1.0, 0.5, 0.25],
                            ..Look::default()
                        },
                    ),
                })
            }
        };
        let config = || HeadlessConfig {
            gpu: Gpu::Lavapipe,
            size: [256, 256],
            ..Default::default()
        };

        let measure = |client: &mut Headless<Submit>| -> (f64, f64) {
            client.step(5);
            let (mut prep, mut submit) = (0.0, 0.0);
            for _ in 0..20 {
                client.step(1);
                let stats = client.runtime.last_render();
                prep += stats.cpu_ms(FrameStage::Prep);
                submit += stats.cpu_ms(FrameStage::Finish) + stats.cpu_ms(FrameStage::Submit);
            }
            let stats = client.runtime.last_render();
            println!(
                "  last frame: {} jobs, {} draws, {} instanced draws, {} instance bytes",
                stats.jobs, stats.draws, stats.instanced_draws, stats.uploads.instance_bytes
            );
            (prep / 20.0, submit / 20.0)
        };

        let mut scene_client = Headless::new(config(), make(Mode::Scene))?;
        let (scene_prep, scene_submit) = measure(&mut scene_client);
        let mut world_client = Headless::new(config(), make(Mode::World))?;
        let (world_prep, world_submit) = measure(&mut world_client);
        println!(
            "{N} meshes as scene instances: prep+submit {:.3} ms ({:.3} prep, {:.3} submit)",
            scene_prep + scene_submit,
            scene_prep,
            scene_submit
        );
        println!(
            "{N} meshes as one static world: prep+submit {:.3} ms ({:.3} prep, {:.3} submit)",
            world_prep + world_submit,
            world_prep,
            world_submit
        );
        Ok(())
    }

    fn gpu_gate(selection: Gpu, backend: Backend, name: &str, frames: u32) -> Result<(), Error> {
        let [width, height] = [128, 96];
        let cfg = HeadlessConfig {
            gpu: selection,
            size: [width, height],
            trace_capacity: (300 + frames + 2) as usize,
            ..Default::default()
        };
        let mut client = Headless::new(cfg, Workload::new)?;
        let adapter = client.adapter_info().expect("GPU adapter");
        assert_eq!(adapter.backend, backend);
        if selection == Gpu::Lavapipe {
            assert!(
                adapter.name.to_ascii_lowercase().contains("llvmpipe"),
                "{}",
                adapter.name
            );
        }
        client.step(299);
        let instance = client
            .target
            .as_ref()
            .expect("real GPU")
            .0
            .gpu
            .instance
            .clone();
        let pipelines = || {
            instance
                .generate_report()
                .expect("native wgpu core")
                .hub
                .render_pipelines
                .num_kept_from_user
        };
        let before = pipelines();
        client.traces_mut().set_allocation_counter(allocations);
        client.step(1);
        let rows = client.traces().rows();
        assert!(
            rows[299].draws > rows[298].draws,
            "custom effect did not draw"
        );
        assert_eq!(
            pipelines(),
            before,
            "first custom effect draw created pipelines"
        );
        let first_effect = rows[299].allocations.expect("first effect frame");
        assert_eq!(first_effect[..7], [0; 7]);
        assert_eq!(first_effect[8], 0);
        assert_eq!(
            client.traces().rows()[0].model_uploads,
            0,
            "model prewarm missed first use"
        );
        let (target, _) = client.target.as_ref().expect("real GPU");
        let bc = wgpu::Features::TEXTURE_COMPRESSION_BC;
        assert_eq!(
            target.gpu.device.features().contains(bc),
            target.gpu.adapter.features().contains(bc)
        );
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let profile = std::env::var_os("AMPER_PHASE8_PROFILE")
            .filter(|_| selection == Gpu::Lavapipe)
            .map(PathBuf::from)
            .map(|path| allocation_profile::Profile::new(&path))
            .transpose()?;
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if let Some(mut profile) = profile {
            for _ in 0..frames {
                client.try_step()?;
                let row = client.traces().rows().last().expect("frame trace");
                profile.write_frame(row.allocations.expect("allocation sample")[7])?;
            }
            profile.finish()?;
        } else {
            client.step(frames);
        }
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        client.step(frames);
        let mut phase_eight = Vec::with_capacity(frames as usize);
        for row in &client.traces().rows()[300..] {
            let counts = row.allocations.expect("allocation sample");
            assert_eq!(counts[..7], [0; 7], "frame {}", row.frame);
            assert_eq!(counts[8], 0, "end of frame {}", row.frame);
            phase_eight.push(counts[7]);
            assert!(row.draws >= 5, "scene draws: {}", row.draws);
            assert!(row.ui_quads >= 2, "HUD quads: {}", row.ui_quads);
            assert!(row.vfx_instances > 0, "VFX absent on frame {}", row.frame);
            // Four rigs of a one-joint skin: the joints in use, not 255 a rig.
            assert_eq!(row.palette_bytes, 4 * size_of::<Mat4>());
        }

        let image = client.screenshot();
        let mask = client.screenshot_mask()?.expect("model class mask");
        assert!(
            ![0; 4].iter().enumerate().any(|(rig, _)| {
                let x = (mask.width as f32 / 8.0 * (1.75 + rig as f32 * 1.5)) as usize;
                !mask
                    .rgba
                    .chunks_exact(mask.width as usize * 4)
                    .skip(20)
                    .take(20)
                    .any(|row| row[x * 4..x * 4 + 4] == [255, 0, 0, 255])
            }),
            "all four posed units must appear in the class mask"
        );
        // The next frame toggles an unpublished rig submission. No model pixel may change.
        client.step(1);
        assert_eq!(client.screenshot_mask()?.expect("model class mask"), mask);

        let mut encoded = Vec::new();
        image.write_png(&mut encoded)?;
        let decoder = png::Decoder::new(std::io::Cursor::new(&encoded));
        let mut reader = decoder.read_info()?;
        let mut decoded = vec![0; reader.output_buffer_size().expect("bounded PNG")];
        let frame = reader.next_frame(&mut decoded)?;
        assert_eq!([frame.width, frame.height], [width, height]);
        assert_eq!(frame.color_type, png::ColorType::Rgba);
        assert_eq!(decoded, image.rgba);
        assert!(
            image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] > 130 && p[0] > p[2]),
            "HUD not drawn"
        );
        // `Z_CLIENT_SCREENSHOTS` is the deprecated pre-rename name; keep reading it for one
        // release so existing screenshot scripts keep working.
        if let Some(directory) = std::env::var_os("AMPER_CLIENT_SCREENSHOTS")
            .or_else(|| std::env::var_os("Z_CLIENT_SCREENSHOTS"))
            .map(PathBuf::from)
        {
            std::fs::create_dir_all(&directory)?;
            std::fs::write(directory.join(format!("{name}.png")), encoded)?;
            client.traces().save(&directory.join(name))?;
        }
        phase_eight.sort_unstable();
        let p99 = phase_eight[(phase_eight.len() * 99).div_ceil(100) - 1];
        let peak = phase_eight.last().unwrap();
        println!(
            "{name}: {} ({backend:?}), {width}x{height}, {frames} measured frames, phase-8 allocations p99 {p99}, peak {peak}, palette {} B/frame",
            adapter.name,
            4 * 255 * size_of::<Mat4>(),
        );
        if selection == Gpu::Lavapipe {
            // The phase-8 allocation profile attributes this steady-state
            // budget to wgpu 30 command recording, uploads and submission.
            assert!(p99 <= 186, "phase-8 p99: {p99}");
        }
        Ok(())
    }
}
