//! The game's phase hooks and shared frame driver.

pub use crate::intro::Intro;
pub use crate::shell::{DisplayStatus, ShellEvent, ShellRequests};
pub use crate::{Capacities, DataRoot};
use crate::{
    Error,
    anim::{Anim, PoseHooks},
    assets::{AssetEvent, Assets, Model as AssetModel, ModelId},
    audio::{Audio, BusVolumes},
    camera::Camera,
    capture::trace::{FrameRow, Traces, phase},
    clock::Clock,
    core::{AnimEvent, FrameTime, PaletteArena, Sockets, Timelines},
    headless::ScriptedInput,
    input::{BindingWarning, CursorImages, CursorState, Input},
    platform::{Platform, PlatformEvent},
    render::{RenderSetup, Scene, SceneStats, StaticWorlds, TargetId, TargetView},
    render_status::RenderStatus,
    settings::{DisplaySettings, Settings},
    shell::gpu::{GpuDevice, Renderer},
    testing::Recorder,
    ui::{KeyStroke, NativeIme, Ui, WorldUi},
    vfx::Vfx,
};

use std::collections::{BTreeMap, btree_map::Entry};
#[cfg(target_os = "android")]
pub use winit::platform::android::activity::AndroidApp;

#[cfg(target_os = "android")]
pub(crate) static ANDROID_FILES_DIR: std::sync::OnceLock<std::path::PathBuf> =
    std::sync::OnceLock::new();

/// Everything the shell needs before the window exists: a title, the content roots, a settings
/// key, an optional Steam app id and canvas id, an optional fixed clock and capacities.
#[derive(Clone, Debug)]
pub struct AppConfig {
    /// Optional publisher animation before the first game frame.
    pub intro: Intro,
    /// Initial window caption.
    pub title: &'static str,
    /// Game data root, defaulting to `data`.
    pub data: DataRoot,
    /// Root used by the asset loader, defaulting to `assets`.
    pub assets: DataRoot,
    /// Nonempty preferences key made of ASCII letters, digits, hyphens and underscores.
    pub settings_key: &'static str,
    /// Steam application ID for platform integration.
    pub steam_app_id: Option<u32>,
    /// DOM identifier for the browser canvas. Without one the shell uses the first canvas.
    pub canvas_id: Option<&'static str>,
    /// The window shell's frame clock; `None` follows real time. A game that replays a recorded match
    /// (a browser benchmark) sets a fixed or scripted clock so animation, VFX and camera stay on the
    /// replay's integer ticks. The frame trace keeps the real redraw time (`start_ms`) next to the
    /// logical time (`time_s`) in `frames.csv`.
    pub clock: Option<Clock>,
    /// Initial reservations for rigs, scene instances and other subsystems.
    pub capacities: Capacities,
    /// Keeps CPU texture pixels and mesh buffers after upload for games that read them.
    /// With `Headless`'s `Gpu::None`, the CPU upload data is always available.
    pub keep_model_pixels: bool,
    /// Keeps the loaded copy of every clip's keyframes, on by default. The animation system
    /// holds its own copy, so a game that does not read
    /// `Assets::model(..).clips[..].tracks` saves that memory by turning this off: the tracks
    /// go empty once the model is animated and uploaded. Clip names, lengths and sample
    /// counts stay.
    pub keep_model_clips: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            title: "Client",
            intro: Intro::None,
            data: DataRoot::new("data"),
            assets: DataRoot::new("assets"),
            settings_key: "amper_client",
            steam_app_id: None,
            canvas_id: None,
            clock: None,
            capacities: Capacities::default(),
            keep_model_pixels: false,
            keep_model_clips: true,
        }
    }
}

impl AppConfig {
    /// Takes relative content roots from `folder` instead of the working directory.
    #[cfg(any(test, target_os = "ios"))]
    pub(crate) fn rooted_at(mut self, folder: &std::path::Path) -> Self {
        for root in [&mut self.data, &mut self.assets] {
            *root = DataRoot::new(folder.join(root.path("").as_path()));
        }
        self
    }
}

/// Create the window, graphics device and shell, then run `game` until the window closes.
/// On native this blocks; in a browser it returns after installing the frame callback.
#[cfg(not(target_os = "android"))]
pub fn run<G: Game>(
    config: AppConfig,
    make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static,
) {
    crate::shell::run(config, make);
}

/// Runs the game on the NativeActivity's Rust thread until the event loop stops.
/// Call this from the game's exported `android_main` with the activity passed to it.
#[cfg(target_os = "android")]
pub fn run_android<G: Game>(
    app: AndroidApp,
    config: AppConfig,
    make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static,
) -> Result<(), Error> {
    crate::shell::run_android(app, config, make)
}

/// A file from the app's package for a loader, e.g. `models/tree.zpak`, without keeping its bytes
/// in memory: they are copied to private storage once for each installed version of the app, see
/// [`unpack_asset`](amper_platform::android::unpack_asset). If the storage is full, the path
/// carries the bytes instead, and the next start tries again.
///
/// Call it for large files from a thread of the game's own, with a clone of `app`. Android waits
/// for the thread that runs `android_main`, and reports an app that does not answer for seconds.
///
/// # Errors
///
/// Fails if the file is not packaged or cannot be read.
#[cfg(target_os = "android")]
pub fn android_asset(app: &AndroidApp, path: &str) -> Result<crate::DataPath, Error> {
    match amper_platform::android::unpack_asset(app, path) {
        Ok(copy) => Ok(crate::DataPath::new(copy)),
        Err(error) => {
            // A missing file fails here, too.
            let bytes = amper_platform::android::read_asset(app, path)?;
            log::warn!("{path} stays in memory, it could not be copied: {error}");
            Ok(crate::DataPath::from_bytes(path, bytes, 0))
        }
    }
}

/// The game hooks the shell calls each frame. Only `simulate`, `present` and `ui` are
/// required; the others default to no-ops.
pub trait Game: 'static {
    /// Supply stable game entity IDs and JSON components. None uses the draw list.
    fn debug_tree(&self) -> Option<Vec<amper_debug::Node>> {
        None
    }
    /// Supply script stack frames, innermost first, with name, source and locals.
    fn debug_stack(&self) -> Vec<serde_json::Value> {
        Vec::new()
    }
    /// Read-only rules for the script panel. Return `self.rules.inspect().into()`
    /// for Koob. Called only on a debugger diagnostics request.
    fn debug_rules(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
    /// Optional cheap per-frame count between snapshots.
    fn debug_entity_count(&self) -> Option<usize> {
        None
    }
    /// Validate a remote edit and apply it to the live game.
    fn debug_edit(&mut self, _edit: amper_debug::Edit) -> Result<(), String> {
        Err("read only".into())
    }

    /// Game state for `amper agent`, as JSON.
    fn agent_state(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
    /// Named goals for the agent's playtester, each with whether it has been reached.
    fn agent_goals(&self) -> Vec<(String, bool)> {
        Vec::new()
    }
    /// Moves that are legal now, in a stable order, for the agent's playtester.
    fn agent_actions(&self) -> Vec<String> {
        Vec::new()
    }
    /// Plays one move from [`Self::agent_actions`].
    fn agent_act(&mut self, _action: &str) -> Result<(), String> {
        Err("this game offers no agent moves".into())
    }
    /// Takes in rules or scripts that changed on disk, and goes on with the same state. Returns
    /// what happened, for the agent. After an error the old rules stay in use.
    fn agent_reload(&mut self) -> Result<String, String> {
        Err("this game has no rules that it can reload".into())
    }

    /// Return false to defer a native close request until the game requests quit.
    fn allow_close(&mut self) -> bool {
        true
    }
    /// Import old game preferences before initialization. Existing files can contain
    /// unknown fields from earlier saves. Prefer current keys when both exist.
    fn migrate_settings(_raw: &serde_json::Value, _settings: &mut Settings)
    where
        Self: Sized,
    {
    }

    /// Request windowed cursor confinement while Input::set_in_match is active.
    fn lock_cursor(&self, _settings: &Settings) -> bool {
        false
    }

    /// Whether a phone may draw a still menu at 30 frames per second. On by default.
    ///
    /// It does so only outside a match ([`Input::set_in_match`]), while no scene, target or
    /// effect is drawn, nothing loads, no controller is in use and the interface has not changed
    /// for two seconds. The first touch or change brings the full rate back. Return false to keep
    /// the full rate.
    fn slow_still_menus(&self) -> bool {
        true
    }

    /// Developer shortcuts and inspector text entry before normal keyboard handling.
    #[cfg(feature = "dev")]
    fn dev_key(&mut self, _key: &KeyStroke) -> bool {
        false
    }

    /// Raw motion for developer cameras that need continuous turns.
    #[cfg(feature = "dev")]
    fn dev_motion(&mut self, _delta: glam::Vec2) {}

    #[cfg(feature = "dev")]
    /// Request a hidden, confined cursor for developer camera control.
    fn dev_freelook(&self) -> bool {
        false
    }

    /// Return Editor::active to reserve frame and tick actions for the overlay.
    #[cfg(feature = "dev")]
    fn dev_capture(&self) -> bool {
        false
    }

    /// Advance the simulation for this frame. In a networked game this is where a
    /// `net::MatchLink` polls snapshots and predicts.
    fn simulate(&mut self, cx: &mut SimCx<'_>);
    /// Submit the scene, camera and animation changes after simulation and before pose
    /// evaluation.
    fn present(&mut self, cx: &mut PresentCx<'_>);
    /// Borrows optional animation hooks for the frame after `present` and before
    /// `after_anim`. The latter observes the resulting poses through its sockets.
    fn pose_hooks(&mut self) -> Option<&mut dyn PoseHooks> {
        None
    }
    /// React to animation events and socket transforms before drawing.
    fn after_anim(&mut self, _cx: &mut AfterAnimCx<'_>) {}
    /// Compose the interface after animation callbacks.
    fn ui(&mut self, cx: &mut UiCx<'_>);
    /// A subscribed data file changed. Validate into a temporary before replacing live state.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    fn reload_data(&mut self, _path: &std::path::Path, _bytes: &[u8]) -> Result<(), Error> {
        Ok(())
    }
    /// The restart key of the [time controls](crate::time_controls::TimeControls). Start the
    /// scene again from the same seed. Called between frames.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    fn restart(&mut self) {}
    /// How many moments worth stopping at have passed, such as hits and casts. The time
    /// controls can run to the next one.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    fn moments(&self) -> u64 {
        0
    }
    /// Handle a host event and queue requests through [`ShellCx`].
    fn shell_event(&mut self, _ev: &ShellEvent, _cx: &mut ShellCx<'_>) {}
    /// The shell is stopping on an error it cannot recover from, such as a lost graphics
    /// device. Nothing more is drawn, so show `error` outside the window or record it.
    /// Called once. A native process then exits with a failure status and a browser page keeps the
    /// message. iOS does not let an app exit: the client shows an alert with `error` over the last
    /// picture, and [`Game::suspended`] still comes when the player leaves.
    fn shell_failed(&mut self, _error: &Error) {}
    /// The host needs memory now. Release optional resources synchronously.
    /// A settings save requested here finishes before the shell returns to the host.
    fn memory_warning(&mut self, _cx: &mut ShellCx<'_>) {}
    /// The host is sending the app to the background: a phone returning to its home screen, a
    /// page entering the back/forward cache, or a page that closes. A hidden browser tab is not a
    /// suspend: it sends [`ShellEvent::Visibility`], and a save asked for there is done at once too.
    /// The shell has already stopped
    /// the frame loop, dropped the window surface where the platform takes it away, and silenced
    /// audio. Pause your game's network session, save its state, and release anything the host
    /// may reclaim here. No frame runs until
    /// [`Game::resumed`], and a redundant background event calls this once. Default: nothing.
    fn suspended(&mut self, _cx: &mut ShellCx<'_>) {}
    /// The app is in the foreground again: the surface has been recreated where it was dropped,
    /// audio and the frame clock are running, and the next frame follows this call. The game was
    /// not re-initialised, so its state is the one it saved in [`Game::suspended`]. Default:
    /// nothing.
    fn resumed(&mut self, _cx: &mut ShellCx<'_>) {}
}

/// The startup context: register models, load screens and banks, and read the settings and
/// platform chosen for this run. It is handed to the constructor once, before the first frame.
pub struct InitCx<'a> {
    pub(crate) menu_first: bool,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    time_controls: &'a mut Option<crate::time_controls::Running>,
    cues: &'a mut crate::cues::Cues,
    feel: &'a mut crate::feel::Feel,
    /// Load content relative to the configured asset root.
    pub assets: &'a mut Assets,
    /// Register rigs and clips for animated instances.
    pub anim: &'a mut Anim,
    /// Register effects for gameplay to spawn.
    pub vfx: &'a mut Vfx,
    /// Set up sounds before the first frame.
    pub audio: &'a mut Audio,
    /// Prepare fonts and interface resources.
    pub ui: &'a mut Ui,
    /// Configure gameplay actions and bindings.
    pub input: &'a mut Input,
    /// Register models and rendering resources.
    pub render: &'a mut RenderSetup,
    /// Inspect or adjust startup preferences.
    pub settings: &'a mut Settings,
    /// Access host services during startup.
    pub platform: &'a mut dyn Platform,
    /// Register images for custom pointers.
    pub cursor_images: &'a mut CursorImages,
}

impl InitCx<'_> {
    /// Show the game's UI while the Vulkan, Metal or D3D12 renderer builds, on desktop and iOS.
    ///
    /// Off by default. Other backends, Android and headless runs keep their startup policy.
    /// Simulation, input, audio and asset loading run from the first frame. Until
    /// [`RenderStatus::pipelines_warm`] returns true, drawing includes the clear, any
    /// diagnostic triangle and both UI layers. Scene targets are unavailable to UI.
    /// Submit the scene anew on the first warm frame. The last submission of each target waits
    /// for it.
    pub fn menu_first(&mut self) {
        self.menu_first = true;
    }

    /// Give this run keys to pause, step, slow down and restart. See
    /// [`TimeControls`](crate::time_controls::TimeControls) for the keys. Ordinary play
    /// should not turn this on: the keys no longer reach the game.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub fn time_controls(&mut self, controls: crate::time_controls::TimeControls) {
        *self.time_controls = Some(controls.into());
    }

    /// Load JSON cue variants after registering the VFX recipes and sound bank.
    pub fn load_cues(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.cues.load(bytes, self.vfx, self.audio, self.feel)
    }

    /// Load and follow a cue file under the directory passed to watch_assets.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub fn watch_cues(&mut self, path: impl AsRef<std::path::Path>) -> Result<(), Error> {
        let path = std::path::absolute(path)?;
        self.assets.watch_data(&path)?;
        self.load_cues(&std::fs::read(&path)?)?;
        self.cues.watched = Some(path);
        Ok(())
    }

    /// Load JSON impact presets after registering the VFX recipes and sound bank.
    pub fn load_feel(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.feel.load(bytes, self.vfx, self.audio, self.cues)
    }

    /// Load and follow a preset file under the directory passed to watch_assets.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub fn watch_feel(&mut self, path: impl AsRef<std::path::Path>) -> Result<(), Error> {
        let path = std::path::absolute(path)?;
        self.assets.watch_data(&path)?;
        self.load_feel(&std::fs::read(&path)?)?;
        self.feel.watched = Some(path);
        Ok(())
    }

    /// Registers a code-built skinned model with both the animation runtime and the
    /// renderer, which keep separate copies under the same id. Use this instead of calling
    /// [`Anim::register_model`] and [`RenderSetup::register_model`] separately, so a model
    /// cannot end up known to only one side. A model without a skin is rejected here.
    pub fn register_skinned_model(&mut self, id: ModelId, model: AssetModel) -> Result<(), Error> {
        self.anim.register_model(id, &model)?;
        self.render.register_model(id, model);
        Ok(())
    }

    /// Enable recursive hot reload in native debug builds with `dev`. The watcher
    /// waits for 100 ms of quiet per path. UI screens use [Self::watch_ui] separately.
    /// Watches models, their dependencies, graphs and recipes. Subscribe to
    /// additional tuning files with `cx.assets.watch_data(path)?`.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub fn watch_assets(&mut self, dir: impl AsRef<std::path::Path>) -> Result<(), Error> {
        self.assets.watch_assets(dir)
    }

    /// Rebuilds screens in place when their files are saved: turns on
    /// [`Ui::set_live_reload`] and watches `dir` with the asset watcher. Each frame the shell
    /// reloads the screens whose screen, fragment, theme or strings files changed and have
    /// been quiet for [`RELOAD_QUIET`](crate::ui::RELOAD_QUIET) seconds, and logs what it
    /// did. Call it before loading the screens, from the directory they are loaded from.
    /// `dev` feature, native only.
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub fn watch_ui(&mut self, dir: impl AsRef<std::path::Path>) -> Result<(), Error> {
        self.ui.set_live_reload(true);
        self.assets.watch(dir)
    }
}

/// The simulation context: frame time, input, the platform and the previous frame's trace
/// row. Built by the engine; a [`Game`] that wraps another starts from [`SimCx::reborrow`].
#[non_exhaustive]
pub struct SimCx<'a> {
    /// Clock sample for this update, including elapsed time and frame index.
    pub time: FrameTime,
    /// Consume actions sampled for this update.
    pub input: &'a mut Input,
    /// Read host services during simulation.
    pub platform: &'a dyn Platform,
    /// Startup pipeline readiness. Read-only and never blocks.
    pub render: &'a RenderStatus,
    /// The previous frame's trace row (per-phase CPU time, draws, instances) while frame tracing is on: the
    /// window shell's `--trace`, `AMPER_TRACE` or `?trace`, or a headless `trace_capacity`. `None` when tracing is off.
    pub previous: Option<&'a FrameRow>,
}

#[cfg(feature = "dev")]
pub(crate) struct EditorInput {
    pub actions: crate::input::ActionState,
    pub wheel: f32,
    pub cursor: Option<glam::Vec2>,
}

/// The presentation context: submit the scene, render targets, VFX, UI and camera for this
/// frame. Assets are polled by the shell, not while presenting.
pub struct PresentCx<'a> {
    /// Current accessibility preference for presentation effects.
    pub reduce_motion: bool,
    /// Fire named effects or associate cues with animation markers.
    pub cues: &'a mut crate::cues::Cues,
    /// Submit impacts for coordinated feedback.
    pub feel: &'a mut crate::feel::Feel,
    /// Clock sample shared with simulation.
    pub time: FrameTime,
    /// Frame width and height in physical pixels.
    pub size: [u32; 2],
    /// Startup pipeline readiness. Read-only and never blocks.
    pub render: &'a RenderStatus,
    /// Starts reserved models and requests plain files (`Assets::reserve_path`, `Assets::load`,
    /// `Assets::request_file`) when the game needs them. Asset polling belongs to the runtime:
    /// `Assets::poll` is ignored while presenting.
    pub assets: &'a mut Assets,
    /// Update rig playback before pose evaluation.
    pub anim: &'a mut Anim,
    /// Spawn effects in the scene.
    pub vfx: &'a mut Vfx,
    /// Schedule sounds for the current game state.
    pub audio: &'a mut Audio,
    /// Set the main view and apply camera impulses.
    pub camera: &'a mut Camera,
    /// Submit visible instances for the main view.
    pub scene: &'a mut Scene,
    /// Builds, replaces and drops static worlds for the next draw.
    pub worlds: &'a mut StaticWorlds,
    /// Control playback rates and hit stop.
    pub timelines: &'a mut Timelines,
    /// Submit interface elements anchored in the world.
    pub world_ui: &'a mut WorldUi,
    /// Inspect input sampled for simulation.
    pub input: &'a Input,
    #[cfg(feature = "dev")]
    pub(crate) editor_input: Option<EditorInput>,
    #[cfg(feature = "dev")]
    pub(crate) clipboard: &'a mut dyn crate::ui::Clipboard,
    /// Queue operations for the host window.
    pub shell: &'a mut ShellRequests,
    safe_area: crate::ui::SafeArea,
    scale_factor: f32,
    targets: &'a mut BTreeMap<TargetId, TargetSubmission>,
    target_generation: &'a mut u64,
    scene_capacity: usize,
    /// The quality tier's soft instance budget, copied into every scene this frame touches.
    scene_budget: Option<usize>,
}

impl PresentCx<'_> {
    /// Physical pixels per logical display unit.
    pub fn display_scale(&self) -> f32 {
        self.scale_factor
    }
    /// Insets of the usable screen, in logical pixels; zero on a desktop window.
    pub fn safe_area(&self) -> crate::ui::SafeArea {
        self.safe_area
    }

    /// The rectangle the UI lays out in: the window less the safe area, in physical pixels.
    /// Use [`SafeArea::rect`](crate::ui::SafeArea::rect) for a render target of another size.
    pub fn safe_rect(&self) -> crate::ui::Rect {
        let size = crate::glam::Vec2::new(self.size[0] as f32, self.size[1] as f32);
        self.safe_area.physical(self.scale_factor).rect(size)
    }

    /// Which way round the window is, from its pixel size.
    pub fn orientation(&self) -> crate::ui::Orientation {
        crate::ui::Orientation::of(self.size)
    }

    /// Selects the diagnostic for this frame, overriding the session setting.
    pub fn set_debug_view(&mut self, view: amper_render::DebugView) {
        self.scene.set_debug_view(view);
    }

    /// Submits a view at the requested pixel size and returns its scene to fill this frame.
    ///
    /// One submission is enough for a picture that stays. If this frame is not drawn, because
    /// the window is hidden or the renderer is not ready, the view waits for the next frame
    /// that is, unless the target is submitted again or removed before. A view that waits is
    /// drawn as the game then is: a rig in its pose of that frame, and without the models whose
    /// rig was removed or is not seen. Keep them until [`Self::render_target_waits`] is false.
    pub fn render_target(&mut self, id: TargetId, size: [u32; 2], view: TargetView) -> &mut Scene {
        amper_client_core::heap_scope!(Render);
        let target = match self.targets.entry(id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                *self.target_generation = self.target_generation.wrapping_add(1);
                entry.insert(TargetSubmission {
                    pending: None,
                    waiting: false,
                    generation: *self.target_generation,
                    scene: Scene::with_capacity(self.scene_capacity),
                })
            }
        };
        // A new submission replaces the one that no frame has drawn.
        if core::mem::take(&mut target.waiting) {
            target.clear();
        }
        target.scene.set_instance_budget(self.scene_budget);
        target.pending = Some((size, view));
        &mut target.scene
    }

    /// Whether the target's last submission is not drawn yet.
    pub fn render_target_waits(&self, id: TargetId) -> bool {
        self.targets
            .get(&id)
            .is_some_and(|target| target.pending.is_some())
    }

    /// Removes the target and releases its retained image.
    pub fn remove_render_target(&mut self, id: TargetId) {
        if self.targets.remove(&id).is_some() {
            *self.target_generation = self.target_generation.wrapping_add(1);
        }
    }
}

pub(crate) struct TargetSubmission {
    pub pending: Option<([u32; 2], TargetView)>,
    // `pending` is from an earlier frame that was not drawn.
    waiting: bool,
    // Distinguishes this target lifetime from an earlier one with the same ID.
    pub generation: u64,
    pub scene: Scene,
}

impl TargetSubmission {
    fn clear(&mut self) {
        self.pending = None;
        self.scene.clear();
        self.scene.clear_world();
    }
}

/// The post-animation context: final sockets, animation events and mutable VFX, audio, camera
/// and timelines. Use it to place effects and sounds on the pose that will be drawn.
pub struct AfterAnimCx<'a> {
    /// Frame interval shared with simulation.
    pub time: FrameTime,
    /// Markers and contacts emitted during this animation update.
    pub events: &'a [AnimEvent],
    /// Look up attachment transforms on the final pose.
    pub sockets: &'a dyn Sockets,
    /// Spawn effects at newly evaluated sockets.
    pub vfx: &'a mut Vfx,
    /// Play sounds synchronized with the pose.
    pub audio: &'a mut Audio,
    /// Adjust playback or request hit stop in response to pose events.
    pub timelines: &'a mut Timelines,
    /// Apply camera impulses triggered by animation events.
    pub camera: &'a mut Camera,
}

/// The UI context: the screen runtime, input, settings, display status and platform. Built by
/// the engine; a [`Game`] that wraps another starts from [`UiCx::reborrow`].
#[non_exhaustive]
pub struct UiCx<'a> {
    /// Clock sample for timing interface interactions.
    pub time: FrameTime,
    /// Compose the interface over the scene.
    pub ui: &'a mut Ui,
    /// Startup pipeline readiness. Read-only and never blocks.
    pub render: &'a RenderStatus,
    /// Consume input while handling interface interactions.
    pub input: &'a mut Input,
    /// Edit live preferences from controls such as volume sliders.
    pub settings: &'a mut Settings,
    /// Live outputs and the result of the latest display change.
    pub display: &'a DisplayStatus,
    /// Use host services from interface callbacks.
    pub platform: &'a mut dyn Platform,
    /// Play interface feedback sounds.
    pub audio: &'a mut Audio,
    /// Queue display changes requested by controls.
    pub shell: &'a mut ShellRequests,
    /// Saved bindings rejected at startup, available to the settings screen.
    pub binding_warnings: &'a [BindingWarning],
    pub(crate) video_requests: &'a mut ShellRequests,
    pub(crate) video_live: &'a mut Option<DisplaySettings>,
    pub(crate) video_pending: &'a mut Option<DisplaySettings>,
    pub(crate) video_save_failed: bool,
    pub(crate) video_bloom: bool,
    pub(crate) video_caps: &'a crate::video::Capabilities,
}

/// The shell-event context: settings, live display outputs and requests to the window shell.
/// Built by the engine; a test that calls [`Game::shell_event`] itself uses
/// [`ShellCx::detached`].
#[non_exhaustive]
pub struct ShellCx<'a> {
    /// Live preferences available during host events.
    pub settings: &'a mut Settings,
    /// Live outputs and the result of the latest display change.
    pub display: &'a DisplayStatus,
    /// Queue host operations in response to the event.
    pub shell: &'a mut ShellRequests,
}

// A game that builds a context itself (a test, or a `Game` that wraps another) uses these
// instead of a struct literal, which stops compiling when a context gains a field.

impl SimCx<'_> {
    /// This context, borrowed for a shorter time. A `Game` that wraps another replaces the
    /// fields it means to (`cx.render = &status`) and passes the rest on.
    pub fn reborrow(&mut self) -> SimCx<'_> {
        SimCx {
            time: self.time,
            input: &mut *self.input,
            platform: self.platform,
            render: self.render,
            previous: self.previous,
        }
    }
}

impl UiCx<'_> {
    /// Insets of the usable screen, in logical pixels; zero on a desktop window. The same
    /// value [`Ui::safe_area`] reports and the UI lays out inside.
    pub fn safe_area(&self) -> crate::ui::SafeArea {
        self.ui.safe_area()
    }

    /// Which way round the window is, from the size the shell recorded this frame.
    pub fn orientation(&self) -> crate::ui::Orientation {
        self.ui.orientation()
    }

    /// True on the frame the window rotated, so a layout can switch between its portrait and
    /// landscape arrangement.
    pub fn orientation_changed(&self) -> bool {
        self.ui.orientation_changed()
    }

    /// This context, borrowed for a shorter time. A `Game` that wraps another replaces the
    /// fields it means to (`cx.render = &status`) and passes the rest on.
    pub fn reborrow(&mut self) -> UiCx<'_> {
        UiCx {
            time: self.time,
            ui: &mut *self.ui,
            render: self.render,
            input: &mut *self.input,
            settings: &mut *self.settings,
            display: self.display,
            platform: &mut *self.platform,
            audio: &mut *self.audio,
            shell: &mut *self.shell,
            binding_warnings: self.binding_warnings,
            video_bloom: self.video_bloom,
            video_requests: &mut *self.video_requests,
            video_live: &mut *self.video_live,
            video_pending: &mut *self.video_pending,
            video_save_failed: self.video_save_failed,
            video_caps: self.video_caps,
        }
    }
}

impl<'a> ShellCx<'a> {
    /// A context with no shell behind it, for a test that calls `Game::shell_event` itself.
    /// `display` is what a headless run sees: no outputs and no display change.
    pub fn detached(settings: &'a mut Settings, shell: &'a mut ShellRequests) -> Self {
        static NO_DISPLAY: DisplayStatus = DisplayStatus {
            outputs: Vec::new(),
            exclusive: false,
            placement: false,
            applied: None,
            error: None,
            confirm_remaining: None,
        };
        Self {
            settings,
            display: &NO_DISPLAY,
            shell,
        }
    }

    /// This context, borrowed for a shorter time.
    pub fn reborrow(&mut self) -> ShellCx<'_> {
        ShellCx {
            settings: &mut *self.settings,
            display: self.display,
            shell: &mut *self.shell,
        }
    }
}

pub(crate) struct FrameOptions<'a> {
    /// The display driving the live renderer. Headless frames have no window shell.
    pub applied_display: Option<&'a DisplaySettings>,
    pub script: Option<&'a ScriptedInput>,
    pub recorder: Option<&'a Recorder>,
    pub ui_format: crate::render::wgpu::TextureFormat,
    pub minimized: bool,
    pub focused: bool,
    pub size: [u32; 2],
    /// Physical pixels per logical pixel, as the window reports them.
    pub scale_factor: f32,
    /// Insets of the usable screen, in logical pixels; zero on a desktop window.
    pub safe_area: crate::ui::SafeArea,
    pub draw_ui: bool,
    pub native_resolution: bool,
}

pub(crate) struct FrameRender<'a> {
    pub time: FrameTime,
    pub scene: &'a Scene,
    /// World changes the frame made, applied by the renderer before it draws.
    pub worlds: &'a mut StaticWorlds,
    pub targets: &'a BTreeMap<TargetId, TargetSubmission>,
    pub assets: &'a Assets,
    pub palettes: &'a PaletteArena,
    pub view_projection: crate::glam::Mat4,
    pub view: Option<crate::glam::Mat4>,
    pub eye: Option<crate::glam::Vec3>,
    pub render_scale: f32,
    pub manual_scale: Option<f32>,
    /// Bytes of models the scene's draws may upload, `None` for no limit.
    pub model_upload_budget: Option<usize>,
    pub vfx: &'a mut Vfx,
    pub ui: Option<&'a mut Ui>,
}

#[derive(Default)]
pub(crate) struct RenderSample {
    pub render: crate::render::pipeline_stats::FrameStats,
    pub presented: bool,
    pub palette_bytes: usize,
    pub model_uploads: usize,
    /// The submitted render targets need no later frame.
    pub targets_done: bool,
}

/// The public settings are the pending value. Keep only the renderer's
/// startup profile and the target of an early game Revert.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct MenuDisplay {
    initial: DisplaySettings,
    pub(crate) kept: DisplaySettings,
}

#[cfg(not(target_arch = "wasm32"))]
impl MenuDisplay {
    fn update(&mut self, pending: &mut DisplaySettings, requests: &mut ShellRequests) {
        if let Some(mode) = requests.window_mode.take() {
            pending.window_mode = mode;
        }
        if let Some(mode) = requests.present_mode.take() {
            pending.present_mode = mode;
        }
        let keep = std::mem::take(&mut requests.confirm_display);
        if std::mem::take(&mut requests.revert_display) {
            pending.clone_from(&self.kept);
        } else if keep {
            self.kept.clone_from(pending);
        }
    }
}

pub(crate) struct Runtime<G> {
    pub game: Box<G>,
    debug: Option<amper_debug::Session>,
    debug_draws: Vec<amper_debug::Node>,
    #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
    agent_input: Vec<amper_debug::agent::Op>,
    debug_entities: Option<usize>,
    held: bool,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    time_controls: Option<crate::time_controls::Running>,
    assets: Assets,
    anim: Anim,
    vfx: Vfx,
    #[cfg(not(target_arch = "wasm32"))]
    audio: Audio,
    #[cfg(target_arch = "wasm32")]
    audio: std::rc::Rc<std::cell::RefCell<Audio>>,
    audio_volumes: BusVolumes,
    /// The device has played in a frame, which the start marks report once.
    #[cfg(not(target_arch = "wasm32"))]
    audio_played: bool,
    pub(crate) ui: Ui,
    /// Routes window keys and IME events to the field being edited, ahead of `input`.
    text: NativeIme,
    /// On iOS a UIKit field holds the keyboard instead, for paste and password AutoFill.
    #[cfg(target_os = "ios")]
    ios_text: crate::ios_text::IosText,
    clipboard: crate::clipboard::HostClipboard,
    pub(crate) input: Input,
    binding_warnings: Vec<BindingWarning>,
    render: RenderSetup,
    settings: Settings,
    display: DisplayStatus,
    pub(crate) video_requests: ShellRequests,
    // The shell can fit a preview or recover to a different window. Never
    // lend those preferences to game callbacks, even for the Apply frame.
    video_live: Option<DisplaySettings>,
    pub(crate) video_pending: Option<DisplaySettings>,
    pub(crate) video_kept: bool,
    initial_scale: Option<f32>,
    pub(crate) video_save_failed: bool,
    pub(crate) video_caps: crate::video::Capabilities,
    platform: Box<dyn Platform>,
    pub cursor_images: CursorImages,
    visible: bool,
    pub(crate) audio_focused: bool,
    platform_events: Vec<PlatformEvent>,
    scene: Scene,
    targets: BTreeMap<TargetId, TargetSubmission>,
    target_generation: u64,
    scene_capacity: usize,
    cues: crate::cues::Cues,
    feel: crate::feel::Feel,
    timelines: Timelines,
    palettes: PaletteArena,
    external_palettes: Option<PaletteArena>,
    camera: Camera,
    shell: ShellRequests,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) menu_display: Option<Box<MenuDisplay>>,
    render_status: RenderStatus,
    keep_model_clips: bool,
    /// What the renderer recorded for the latest frame; zero for a frame that drew nothing.
    last_render: crate::render::pipeline_stats::FrameStats,
    /// Whether to look for still menus at all. Only a phone with the automatic cap does.
    watch_still: bool,
    /// Whether the last frame showed a still menu, see [`Game::slow_still_menus`].
    still_menu: bool,
    /// Whether the last frame drew a Mobile scene above the usual size with nothing else going on
    /// that could slow it, and whether this device proved too slow for that size.
    large_scene: bool,
    usual_size: bool,
    last_background: Option<crate::core::Rgb>,
    /// Set when the scene first grew past `scene_capacity`, so the log line is printed once.
    scene_growth_reported: bool,
    /// The UI reload failures last logged, so the same failure is not logged on every retry.
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    ui_failures: Vec<(String, String)>,
    /// Times the wait for a saved UI file, which also ends while the game's time is paused.
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    ui_clock: crate::clock::Instant,
}

// Keep the game factory's by-value result out of the runtime constructor's frame.
fn boxed_game<G>(
    make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error>,
    cx: &mut InitCx<'_>,
) -> Result<Box<G>, Error> {
    amper_client_core::heap_scope!(Game, make(cx).map(Box::new))
}

impl<G: Game> Runtime<G> {
    /// Initialize client subsystems and construct the game through `make`. Interactive mode
    /// attempts to enable audio output.
    ///
    /// # Errors
    ///
    /// Propagates game initialization failures.
    pub fn new(
        config: &AppConfig,
        settings: Settings,
        platform: Box<dyn Platform>,
        recorder: Option<&Recorder>,
        interactive: bool,
        make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error>,
    ) -> Result<Self, Error> {
        Self::new_with_status(
            config,
            settings,
            platform,
            recorder,
            interactive,
            None,
            #[cfg(not(target_arch = "wasm32"))]
            None,
            make,
        )
        .map(|runtime| *runtime)
    }

    /// Boxed, so startup never moves the runtime by value: the iOS main thread has 1 MB.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_status(
        config: &AppConfig,
        mut settings: Settings,
        mut platform: Box<dyn Platform>,
        recorder: Option<&Recorder>,
        interactive: bool,
        render_status: Option<RenderStatus>,
        #[cfg(not(target_arch = "wasm32"))] opening: Option<crate::audio::OpeningOutput>,
        make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error>,
    ) -> Result<Box<Self>, Error> {
        let c = config.capacities;
        let mut assets = Assets::new(config.assets.clone());
        #[cfg(target_arch = "wasm32")]
        if render_status.is_some() && !config.keep_model_pixels {
            assets.discard_stream_pixels();
        }
        let mut anim = Anim::with_capacity(c.rigs);
        let mut vfx = Vfx::with_capacity(c.vfx_instances);
        let mut audio = Audio::with_capacity(c.voices);
        let mut audio_volumes = settings.audio.volumes();
        audio.set_bus_volumes(audio_volumes);
        #[cfg(target_arch = "wasm32")]
        let enable = Audio::enable_output;
        #[cfg(not(target_arch = "wasm32"))]
        let enable = |audio: &mut Audio| match opening {
            Some(opening) => audio.enable_opened_output(opening),
            #[cfg(target_os = "ios")]
            None => audio.enable_output_after(|| {
                if let Err(error) = amper_platform::ios::default_audio_session() {
                    log::warn!("could not set the audio session: {error}");
                }
            }),
            #[cfg(not(target_os = "ios"))]
            None => audio.enable_output(),
        };
        if interactive {
            match enable(&mut audio) {
                #[cfg(not(target_arch = "wasm32"))]
                Ok(()) => crate::shell::timing::mark("audio", ""),
                #[cfg(target_arch = "wasm32")]
                Ok(()) => {}
                Err(error) => log::warn!("could not enable audio output: {error}"),
            }
        }
        let mut ui = Ui::default();
        let mut input = Input::with_capacity(c.actions);
        let mut render = RenderSetup::default();
        let mut cursor_images = CursorImages::default();
        let mut camera = Camera::default();
        let mut scene = Scene::with_capacity(c.scene_instances);
        scene.set_instance_budget(settings.display.render_profile().0.instance_budget());
        let mut timelines = Timelines::new(c.rigs);

        if let Some(rec) = recorder {
            anim.observer = rec.observer();
            vfx.observer = rec.observer();
            audio.observer = rec.observer();
            ui.world().observer = rec.observer();
            camera.observer = rec.observer();
            scene.observer = rec.observer();
            timelines.observer = rec.observer();
        }
        let mut cues = crate::cues::Cues::default();
        let mut feel = crate::feel::Feel::default();
        let initial_scale = settings.display.render_scale;
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        let mut time_controls = None;
        let game = boxed_game(
            make,
            &mut InitCx {
                menu_first: false,
                #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
                time_controls: &mut time_controls,
                cues: &mut cues,
                feel: &mut feel,
                assets: &mut assets,
                anim: &mut anim,
                vfx: &mut vfx,
                audio: &mut audio,
                ui: &mut ui,
                input: &mut input,
                render: &mut render,
                settings: &mut settings,
                platform: &mut *platform,
                cursor_images: &mut cursor_images,
            },
        )?;
        let binding_warnings = settings.input.apply(&mut input);
        apply_audio_volumes(&mut audio, &mut audio_volumes, settings.audio.volumes());
        #[cfg(target_arch = "wasm32")]
        let audio = std::rc::Rc::new(std::cell::RefCell::new(audio));
        let max_uniform = crate::render::wgpu::Limits::default().max_uniform_buffer_binding_size;
        scene.reserve_game_uniform(render.game_uniform_size.min(max_uniform) as usize);
        Ok(Box::new(Self {
            debug: amper_debug::Session::connect(),
            #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
            agent_input: Vec::new(),
            debug_draws: vec![],
            debug_entities: None,
            held: false,
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            time_controls,
            game,
            assets,
            anim,
            vfx,
            audio,
            audio_volumes,
            #[cfg(not(target_arch = "wasm32"))]
            audio_played: false,
            ui,
            text: NativeIme::default(),
            #[cfg(target_os = "ios")]
            ios_text: Default::default(),
            // Scripted runtimes keep their own clipboard and never touch the system's.
            clipboard: if interactive {
                crate::clipboard::HostClipboard::window()
            } else {
                crate::clipboard::HostClipboard::Memory(None)
            },
            input,
            binding_warnings,
            render,
            settings,
            display: DisplayStatus::default(),
            video_requests: ShellRequests::default(),
            video_live: None,
            video_pending: None,
            video_kept: false,
            initial_scale,
            video_save_failed: false,
            video_caps: Default::default(),
            platform,
            cursor_images,
            visible: true,
            audio_focused: true,
            camera,
            cues,
            feel,
            scene,
            targets: BTreeMap::new(),
            target_generation: 0,
            scene_capacity: c.scene_instances,
            timelines,
            platform_events: Vec::with_capacity(16),
            palettes: amper_client_core::heap_scope!(
                Anim,
                PaletteArena::new(c.rigs, c.joints_per_rig)
            ),
            external_palettes: None,
            shell: ShellRequests::default(),
            #[cfg(not(target_arch = "wasm32"))]
            menu_display: None,
            render_status: render_status.unwrap_or_default(),
            keep_model_clips: config.keep_model_clips,
            last_render: Default::default(),
            watch_still: false,
            still_menu: false,
            large_scene: false,
            usual_size: false,
            last_background: None,
            scene_growth_reported: false,
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            ui_failures: Vec::new(),
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            ui_clock: crate::clock::Instant::now(),
        }))
    }

    /// Drive one frame through rendering, forwarding asset events to the target.
    ///
    /// # Errors
    ///
    /// Propagates frame processing and render callback failures.
    pub fn frame<T>(
        &mut self,
        clock: &mut Clock,
        traces: &mut Traces,
        options: FrameOptions<'_>,
        target: &mut T,
        mut on_asset: impl FnMut(&mut T, AssetEvent),
        render: impl FnOnce(&mut T, FrameRender<'_>) -> Result<RenderSample, Error>,
    ) -> Result<(), Error> {
        self.still_menu = false;
        #[cfg(not(target_arch = "wasm32"))]
        self.render_status.begin_frame();
        let mut stepping = false;
        if let Some(debug) = &mut self.debug {
            let action = debug.begin(|edit| self.game.debug_edit(edit));
            #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
            for (seq, op) in debug.agent_ops() {
                let result = agent_op(
                    op,
                    &mut *self.game,
                    &mut self.ui,
                    &self.input,
                    &mut self.agent_input,
                );
                debug.agent_reply(seq, result);
            }
            debug.diagnostics(|| {
                serde_json::json!({
                    "stack": self.game.debug_stack(),
                    "memory": self.render_status.gpu_memory(64),
                    "rules": self.game.debug_rules(),
                })
            });
            if action == amper_debug::Action::Hold {
                clock.set_paused(true);
                self.held = true;
                if debug.refresh() {
                    let tree = self.game.debug_tree();
                    debug.finish(
                        tree.as_deref().unwrap_or(&self.debug_draws),
                        Default::default(),
                    );
                }
                return Ok(());
            }
            if self.held {
                clock.set_paused(false);
                self.held = false;
            }
            stepping = action == amper_debug::Action::Step;
            if !debug.connected() {
                self.debug = None;
                self.debug_draws.clear();
            }
        }
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        if let Some(controls) = &mut self.time_controls {
            if controls.begin(clock, self.game.moments()) {
                self.game.restart();
            }
            self.ui.set_reload_note(controls.note());
        }
        let mut span = traces.start();
        self.poll_platform(clock);
        #[cfg(target_os = "ios")]
        if let Some(callbacks) = self.audio.output_callbacks() {
            amper_platform::ios::poll_audio(callbacks);
            self.audio
                .set_interrupted(amper_platform::ios::audio_interrupted());
        }
        let time = if stepping {
            clock.debug_step()
        } else {
            clock.begin()
        };
        let minimized = options.minimized || !self.visible;
        // The game's UI pass reads the window before it lays anything out, so a rotation,
        // a change of device pixel ratio or a new safe area is current on the frame it
        // happens.
        self.ui.set_viewport(options.size);
        self.ui.set_scale_factor(options.scale_factor);
        self.input.set_scale_factor(options.scale_factor);
        self.ui.set_safe_area(options.safe_area);
        if let Some(span) = &mut span {
            span.row.frame = time.index;
            span.row.time_s = time.now;
        }
        if let Some(recorder) = options.recorder {
            recorder.begin_frame(time.index);
        }

        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        let watching = self.assets.watching_assets();
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        let (mut changed, mut data) = (Vec::new(), Vec::new());
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        let ui_now = self.ui_clock.elapsed().as_secs_f64();
        let forward = |event: AssetEvent| {
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            match &event {
                AssetEvent::FileChanged(path) if watching => {
                    changed.push(path.clone());
                }
                AssetEvent::DataChanged(path) => data.push(path.clone()),
                AssetEvent::WatchError(error) => log::warn!("asset watcher: {error}"),
                _ => {}
            }
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            if let AssetEvent::FileChanged(path) = &event {
                self.ui.file_changed(path, ui_now);
                // The renderer also watches file-backed material textures.
                #[cfg(debug_assertions)]
                if !watching {
                    return;
                }
            }
            if let AssetEvent::Failed { id, error } = &event {
                log::warn!("asset {}: {error}", id.0);
            }
            on_asset(target, event);
        };
        #[cfg(not(all(debug_assertions, feature = "dev", not(target_arch = "wasm32"))))]
        self.assets.poll(forward);
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        {
            self.assets.poll_checked(forward, |id, old, next| {
                if watching && (old.skin.is_some() || next.skin.is_some()) {
                    self.anim.register_model(id, next)?;
                }
                Ok(())
            });
            for path in &changed {
                if let Err(error) = self.anim.reload_graphs(path) {
                    log::warn!("graph {}: {error}", path.display());
                }
                if let Err(error) = self.vfx.reload_recipes(path) {
                    log::warn!("recipes {}: {error}", path.display());
                }
            }
            self.reload_data(&data);
        }
        self.anim.sync_assets(&self.assets, |id, error| {
            log::warn!("animation model {}: {error}", id.0);
        });
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        self.reload_ui(ui_now);
        self.timelines.begin_at(time.now);
        phase(&mut span, 1);
        if options.script.is_none() {
            self.input
                .poll_gamepads_with(options.focused, |set, frame| {
                    self.platform.poll_gamepad_actions(set, frame)
                });
        }
        self.input.sample(time);
        if self.platform.overlay_active() {
            // Window events received before the overlay notification may have
            // queued a press. Publish a neutral frame and tick snapshot.
            self.input.tick_latch().consume();
            self.input.sample(time);
        } else if let Some(script) = options.script {
            script.apply(time.index, &mut self.input, |pixels| {
                self.camera.screen_to_ground(pixels, options.size)
            });
        } else {
            let ground = self
                .input
                .cursor_pixels()
                .and_then(|p| self.camera.screen_to_ground(p, options.size));
            self.input.set_cursor_ground(ground);
        }
        #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
        for op in std::mem::take(&mut self.agent_input) {
            self.agent_input(op, options.size);
        }
        #[cfg(feature = "dev")]
        let editor_input = self.game.dev_capture().then(|| EditorInput {
            wheel: self.input.wheel_pixels(),
            cursor: self.input.cursor_pixels(),
            actions: self.input.capture_actions(),
        });
        if let Some(span) = &mut span {
            span.input();
        }
        let preset = self.render_status.preset().unwrap_or_else(|| {
            options
                .applied_display
                .unwrap_or(&self.settings.display)
                .render_profile()
                .0
        });
        #[cfg(not(target_arch = "wasm32"))]
        let audio = &mut self.audio;
        #[cfg(target_arch = "wasm32")]
        let audio = &mut *self.audio.borrow_mut();
        apply_audio_volumes(
            audio,
            &mut self.audio_volumes,
            self.settings.audio.volumes(),
        );
        self.audio_focused = options.focused;
        audio.set_muted(
            (!self.visible || !self.audio_focused) && self.settings.audio.mute_unfocused,
        );
        phase(&mut span, 2);
        let simulate = amper_debug::scope("simulate");
        amper_client_core::heap_scope!(
            Game,
            self.game.simulate(&mut SimCx {
                time,
                input: &mut self.input,
                platform: &*self.platform,
                render: &self.render_status,
                previous: traces
                    .rows()
                    .last()
                    .filter(|row| row.frame + 1 == time.index),
            })
        );
        drop(simulate);
        phase(&mut span, 3);
        let present = amper_debug::scope("present");
        audio.begin_frame(time);
        #[cfg(not(target_arch = "wasm32"))]
        if !self.audio_played && audio.has_output() {
            self.audio_played = true;
            crate::shell::timing::mark("audio-plays", "");
        }
        self.scene.set_debug_view(self.settings.debug_view);
        self.scene.set_instance_budget(preset.instance_budget());
        if let Some(settings) = self.render.effect_light_settings(preset) {
            self.vfx.set_effect_light_settings(settings);
        }
        self.cues.begin(time.now);
        self.feel.begin(time.now);
        self.assets.set_presenting(true);
        amper_client_core::heap_scope!(
            Game,
            self.game.present(&mut PresentCx {
                reduce_motion: self.settings.accessibility.reduce_motion,
                cues: &mut self.cues,
                feel: &mut self.feel,
                time,
                size: options.size,
                render: &self.render_status,
                assets: &mut self.assets,
                anim: &mut self.anim,
                vfx: &mut self.vfx,
                audio,
                camera: &mut self.camera,
                scene: &mut self.scene,
                worlds: self.render.worlds_mut(),
                targets: &mut self.targets,
                target_generation: &mut self.target_generation,
                scene_capacity: self.scene_capacity,
                scene_budget: preset.instance_budget(),
                timelines: &mut self.timelines,
                world_ui: self.ui.world(),
                input: &self.input,
                #[cfg(feature = "dev")]
                editor_input,
                #[cfg(feature = "dev")]
                clipboard: &mut self.clipboard,
                shell: &mut self.shell,
                safe_area: options.safe_area,
                scale_factor: options.scale_factor,
            })
        );
        drop(present);
        // UI in this frame must see requests made in present.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(menu) = &mut self.menu_display {
            menu.update(&mut self.settings.display, &mut self.shell);
        }
        self.feel.play(
            &self.settings.accessibility,
            &mut self.timelines,
            &mut self.camera,
            &mut self.vfx,
            audio,
        );
        self.assets.set_presenting(false);
        if self.assets.take_blocked_poll() {
            const MESSAGE: &str =
                "Assets::poll was called while presenting; asset polling belongs to the runtime";
            log::warn!("{MESSAGE}");
            #[cfg(target_arch = "wasm32")]
            crate::shell::warn(MESSAGE);
        }
        phase(&mut span, 4);

        if !minimized {
            let hooks = amper_client_core::heap_scope!(Game, self.game.pose_hooks());
            if let Some(span) = &mut span {
                span.row.anim =
                    self.anim
                        .update_profiled(time, &self.timelines, &mut self.palettes, hooks);
            } else {
                self.anim
                    .update_with_hooks(time, &self.timelines, &mut self.palettes, hooks);
            }
            self.cues.markers(&self.anim);
        }
        self.cues.play(
            &self.anim,
            &self.settings.accessibility,
            &mut self.vfx,
            audio,
            &mut self.feel,
        );
        self.feel.after_pose(
            &self.settings.accessibility,
            &mut self.camera,
            &mut self.vfx,
            audio,
        );
        let result = if minimized {
            audio.end_minimized_frame();
            self.vfx.update(time, &self.timelines, &self.anim);
            self.vfx.discard_immediate();
            self.ui.world().discard_immediate();
            Ok(RenderSample::default())
        } else {
            self.anim.report_clipped_skins(|id, error| {
                log::warn!("animation model {}: {error}", id.0);
            });
            self.anim.report_refused_rigs(|error| log::warn!("{error}"));
            let stats = self.scene.stats();
            if stats.peak > stats.reserved && !self.scene_growth_reported {
                self.scene_growth_reported = true;
                log::info!(
                    "the scene held {} instances, past its {} reservation; \
                     raise Capacities::scene_instances to at least {} to avoid the reallocation",
                    stats.peak,
                    stats.reserved,
                    stats.peak,
                );
            }
            self.scene.resolve_sockets(&self.anim);
            for target in self
                .targets
                .values_mut()
                .filter(|target| target.pending.is_some())
            {
                target.scene.resolve_sockets(&self.anim);
            }
            phase(&mut span, 5);
            amper_client_core::heap_scope!(
                Game,
                self.game.after_anim(&mut AfterAnimCx {
                    time,
                    events: self.anim.events(),
                    sockets: &self.anim,
                    vfx: &mut self.vfx,
                    audio,
                    timelines: &mut self.timelines,
                    camera: &mut self.camera,
                })
            );
            phase(&mut span, 6);
            self.camera.update(time, &self.timelines);
            self.vfx
                .set_effect_light_view(self.camera.view_projection());
            self.vfx.update(time, &self.timelines, &self.anim);
            self.vfx.submit_scene(&mut self.scene);
            audio.update_spatial(
                time,
                self.camera.listener().into(),
                &self.anim,
                self.anim.events(),
            );
            amper_client_core::heap_scope!(
                Game,
                self.game.ui(&mut UiCx {
                    time,
                    ui: &mut self.ui,
                    render: &self.render_status,
                    input: &mut self.input,
                    settings: &mut self.settings,
                    display: &self.display,
                    platform: &mut *self.platform,
                    audio,
                    shell: &mut self.shell,
                    binding_warnings: &self.binding_warnings,
                    video_bloom: self.render.post.bloom.is_some(),
                    video_requests: &mut self.video_requests,
                    video_live: &mut self.video_live,
                    video_pending: &mut self.video_pending,
                    video_save_failed: self.video_save_failed,
                    video_caps: &self.video_caps,
                })
            );
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(menu) = &mut self.menu_display {
                menu.update(&mut self.settings.display, &mut self.shell);
            }
            self.ui.drain_sounds(time.now, |name, volume, pitch, seed| {
                if let Some(sound) = audio.sound(name) {
                    audio.play(
                        sound,
                        amper_audio::Emit::Ui,
                        &amper_audio::PlayParams {
                            volume,
                            pitch,
                            seed,
                        },
                    );
                }
            });
            self.text.take_keyboard(&self.ui, &mut self.input);
            apply_audio_volumes(
                audio,
                &mut self.audio_volumes,
                self.settings.audio.volumes(),
            );
            self.ui
                .set_screen_shake(self.settings.accessibility.screen_shake);
            self.ui
                .update(time, &self.anim, self.camera.view_projection());
            if options.draw_ui {
                self.ui.set_target_format(options.ui_format);
                self.ui.set_scale(self.settings.ui.scale);
                self.ui
                    .set_reduce_motion(self.settings.accessibility.reduce_motion);
                self.ui.compose(options.size, self.camera.view_projection());
            } else {
                // Nothing draws, but node rects and hit-testing still follow the frame size.
                self.ui.set_scale(self.settings.ui.scale);
                self.ui.layout(options.size);
                self.ui.discard_immediate();
            }
            if let Some(span) = &mut span {
                span.row.vfx_instances = self.vfx.active_count();
                span.row.ui_quads = if options.draw_ui {
                    self.ui.stats().quads
                } else {
                    0
                };
            }
            phase(&mut span, 7);
            let visible = options
                .applied_display
                .or(self.video_live.as_ref())
                .unwrap_or(&self.settings.display);
            let manual_scale = visible
                .render_scale
                .filter(|scale| {
                    (options.applied_display.is_some() || Some(*scale) == self.initial_scale)
                        && visible.quality.scale_range[1] > 1.
                        && !options.native_resolution
                        && scale.is_finite()
                })
                .map(|scale| scale.clamp(0.5, self.video_caps.scale_limit(options.size)))
                .or_else(|| {
                    // The game's own choice, where the player's settings leave the scene whole.
                    let full = visible.render_profile().0.is_high()
                        && !options.native_resolution
                        && visible.legacy_scale() == 1.0;
                    let scale = self
                        .render_status
                        .supersampling()
                        .min(self.video_caps.scale_limit(options.size));
                    (full && scale > 1.0).then_some(scale)
                });
            let render_scale = if let Some(scale) = manual_scale {
                scale
            } else if options.native_resolution {
                1.0
            } else {
                visible.legacy_scale()
            };
            let usual = crate::render::Preset::Mobile.scale();
            // WebGL2 keeps one sample, and with it the usual size.
            self.video_caps.large_mobile =
                self.render.mobile_msaa && !self.video_caps.gl && !self.usual_size;
            let above = visible.preset == crate::settings::QualityPreset::Mobile
                && manual_scale.is_none()
                && render_scale > usual;
            let render_scale = if above && self.usual_size {
                usual
            } else {
                render_scale
            };
            self.large_scene = above
                && self.video_caps.large_mobile
                && self.render_status.pipelines_warm()
                && !self.render_status.preparing()
                && !self.assets.is_loading();
            let quiet = self.watch_still
                && options.draw_ui
                && self.input.last_device() != crate::input::DeviceClass::Gamepad
                && !self.input.in_match()
                && self.game.slow_still_menus()
                && self.scene.is_empty()
                && self.vfx.is_idle()
                && self.targets.values().all(|target| target.pending.is_none())
                && self.render_status.pipelines_warm()
                && !self.render_status.preparing()
                && !self.assets.is_loading()
                && self.last_background == self.scene.background();
            self.last_background = self.scene.background();
            let render_scope = amper_debug::scope("render");
            let result = render(
                target,
                FrameRender {
                    time,
                    scene: &self.scene,
                    worlds: self.render.worlds_mut(),
                    targets: &self.targets,
                    assets: &self.assets,
                    palettes: self.external_palettes.as_ref().unwrap_or(&self.palettes),
                    view_projection: self.camera.view_projection(),
                    view: self.camera.view(),
                    eye: self.camera.eye(),
                    render_scale,
                    manual_scale,
                    model_upload_budget: self.render_status.draw_budget(),
                    vfx: &mut self.vfx,
                    ui: options.draw_ui.then_some(&mut self.ui),
                },
            );
            self.still_menu = quiet
                && self.ui.is_still()
                && result
                    .as_ref()
                    .is_ok_and(|sample| sample.presented && sample.model_uploads == 0);
            if let Some(scope) = &render_scope
                && let Ok(sample) = &result
            {
                scope.children(&crate::capture::trace::RENDER_STAGES.map(|(name, stage)| {
                    (
                        name,
                        (sample.render.cpu_ms(stage) * 1_000_000.0).round() as u64,
                    )
                }));
            }
            if let (Some(span), Ok(sample)) = (&mut span, &result) {
                span.row.render = sample.render;
                span.row.draws = sample.render.draws;
                span.row.palette_bytes = sample.palette_bytes;
                span.row.model_uploads = sample.model_uploads;
                span.row.instances = self.scene.instance_count();
                span.row.render_scale = render_scale;
                if sample.presented {
                    span.presented();
                }
            }
            phase(&mut span, 8);
            result
        };
        self.assets.finish_stream_frame(
            self.render_status.pipelines_warm()
                && result.as_ref().is_ok_and(|sample| sample.presented),
        );
        self.last_render = result
            .as_ref()
            .map_or_else(|_| Default::default(), |sample| sample.render);

        if let Some(debug) = &mut self.debug {
            let tree = if debug.refresh() {
                let nodes = self.game.debug_tree();
                self.debug_entities = nodes.as_ref().map(Vec::len);
                self.debug_draws = nodes.unwrap_or_else(|| self.scene.debug_nodes());
                Some(self.debug_draws.as_slice())
            } else {
                None
            };
            let entities = self
                .game
                .debug_entity_count()
                .or(self.debug_entities)
                .unwrap_or_else(|| self.scene.instance_count());
            #[cfg(feature = "heap-scopes")]
            let memory = {
                let bytes = amper_client_core::heap::snapshot().total;
                (
                    Some(bytes.live_bytes),
                    Some(bytes.peak_bytes),
                    Some(amper_client_core::heap::allocations()),
                )
            };
            #[cfg(not(feature = "heap-scopes"))]
            let memory = (None, None, None);
            debug.sample(
                tree,
                amper_debug::Monitors {
                    draws: self.last_render.draws,
                    entities,
                    live_bytes: memory.0,
                    allocations: memory.2,
                    peak_bytes: memory.1,
                    ..Default::default()
                },
            );
        }
        self.scene.clear();
        // A frame that failed is not repeated: it could fail each time.
        let targets_wait = matches!(&result, Ok(sample) if !sample.targets_done);
        for target in self.targets.values_mut() {
            if target.pending.is_none() {
                continue;
            }
            if targets_wait {
                target.scene.unresolve_sockets();
                target.waiting = true;
            } else {
                target.clear();
            }
        }
        self.timelines.end_frame();
        // Rigs can be removed by the game via Anim; retire their hit-stop histories too.
        self.timelines
            .retain_rigs(|rig| self.anim.root(rig).is_some());
        if let Some(mut span) = span {
            span.phase(9);
            traces.finish(span);
        }
        result.map(|_| ())
    }

    /// Loads the data files saved since the last frame. It runs after the recipes, which cues and
    /// impact presets name.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    fn reload_data(&mut self, paths: &[std::path::PathBuf]) {
        let mut results: Vec<_> = paths.iter().map(|path| self.reload_file(path)).collect();
        // Cues and impact presets name each other, and either file can come first.
        for (path, result) in paths.iter().zip(&mut results) {
            let named = [&self.cues.watched, &self.feel.watched].map(|file| file.as_ref());
            if result.is_err() && named.contains(&Some(path)) {
                *result = self.reload_file(path);
            }
        }
        for (path, result) in paths.iter().zip(results) {
            if let Err(error) = &result {
                log::warn!("data {}: {error}", path.display());
            }
            let name = path.file_name().unwrap_or(path.as_os_str());
            self.ui.data_reloaded(
                &name.to_string_lossy(),
                result.err().map(|error| error.to_string()),
            );
        }
    }

    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    fn reload_file(&mut self, path: &std::path::Path) -> Result<(), Error> {
        let bytes = std::fs::read(path)?;
        if self.cues.watched.as_deref() == Some(path) {
            self.cues.load(&bytes, &self.vfx, &self.audio, &self.feel)
        } else if self.feel.watched.as_deref() == Some(path) {
            self.feel.load(&bytes, &self.vfx, &self.audio, &self.cues)
        } else {
            self.game.reload_data(path, &bytes)
        }
    }

    /// Rebuilds the screens whose files changed and settled, and logs the outcome: a failure
    /// again only when its text changed, since a broken screen is tried on every save.
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    fn reload_ui(&mut self, now: f64) {
        let report = self.ui.reload_settled(now);
        // A UI file that reads cleanly again can mend with nothing reported.
        if report.is_empty() && self.ui_failures.is_empty() {
            return;
        }
        for (_, screen) in &report.reloaded {
            log::info!("reloaded UI screen {screen}");
        }
        let errors = self.ui.reload_errors();
        for (screen, error) in unlogged_failures(&mut self.ui_failures, &report.failed, errors) {
            log::warn!("UI screen {screen} did not reload: {error}");
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn debug_connected(&self) -> bool {
        self.debug.is_some()
    }
    /// Applies queued agent input where scripted input goes, after the frame's own sampling.
    #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
    fn agent_input(&mut self, op: amper_debug::agent::Op, size: [u32; 2]) {
        let amper_debug::agent::Op::Input {
            actions,
            cursor,
            text,
        } = op
        else {
            return;
        };
        for action in actions {
            let id = self.input.action(&action.name);
            self.input.set_action(id, action.held, action.axis.into());
        }
        if let Some(pixels) = cursor {
            self.input.queue_cursor(pixels.into());
            let ground = self.camera.screen_to_ground(pixels.into(), size);
            self.input.set_cursor_ground(ground);
        }
        for character in text.iter().flat_map(|text| text.chars()) {
            for key in crate::ui::KeyStroke::typed(character) {
                self.key(&key);
            }
        }
    }
    /// Frames left in the agent's or debugger's current step.
    #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
    pub(crate) fn debug_steps_left(&self) -> u32 {
        self.debug.as_ref().map_or(0, |debug| debug.steps_left())
    }
    pub(crate) fn debug_held(&self) -> bool {
        self.held
    }
    pub(crate) fn poll_platform(&mut self, clock: &mut Clock) {
        self.platform_events.clear();
        self.platform.poll(&mut self.platform_events);
        self.input
            .set_gameplay_suspended(self.platform.overlay_active());
        for index in 0..self.platform_events.len() {
            let event = match self.platform_events[index] {
                PlatformEvent::Overlay(open) => ShellEvent::Overlay(open),
                PlatformEvent::Visibility(visible) => {
                    self.visible = visible;
                    self.apply_audio_focus(self.audio_focused);
                    clock.set_paused(!visible);
                    ShellEvent::Visibility(visible)
                }
                PlatformEvent::JoinRequested => continue,
            };
            self.shell_event(event);
        }
    }

    pub(crate) fn cursor_state(&self, fullscreen: bool) -> CursorState {
        #[cfg(feature = "dev")]
        if self.game.dev_freelook() && self.input.cursor_state(true, false).confined {
            return CursorState {
                confined: true,
                visible: false,
                ..Default::default()
            };
        }
        self.input
            .cursor_state(fullscreen, self.game.lock_cursor(&self.settings))
    }

    pub(crate) fn save_settings(&self, key: &str, display: DisplaySettings) -> Result<(), Error> {
        let mut settings = self.settings.clone();
        settings.display = display;
        self.input.save_settings(|bindings| {
            settings.input.overrides = Some(bindings.clone());
            settings.save_confirmed(key, self.video_kept)
        })
    }

    pub(crate) fn shell_failed(&mut self, error: &Error) {
        amper_client_core::heap_scope!(Game, self.game.shell_failed(error));
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn intro_audio_focus(&mut self, focused: bool, playing: bool) {
        if playing {
            self.apply_audio_focus(focused);
        }
    }

    // A hidden page may receive no more animation frames.
    pub(crate) fn apply_audio_focus(&mut self, focused: bool) {
        self.audio_focused = focused;
        let mute = (!self.visible || !focused) && self.settings.audio.mute_unfocused;
        #[cfg(not(target_arch = "wasm32"))]
        self.audio.set_muted(mute);
        #[cfg(target_arch = "wasm32")]
        self.audio.borrow_mut().set_muted(mute);
    }

    /// Silences the mixer without touching the game's mute setting, or restores it.
    pub(crate) fn set_audio_suspended(&mut self, suspended: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        self.audio.set_suspended(suspended);
        #[cfg(target_arch = "wasm32")]
        self.audio.borrow_mut().set_suspended(suspended);
        #[cfg(target_os = "ios")]
        if !suspended {
            amper_platform::ios::resume_audio();
        }
    }

    /// Frees graphics memory at once: in the background no frame follows to do it.
    pub(crate) fn release_graphics_memory(&mut self, gpu: &GpuDevice, renderer: &mut Renderer) {
        renderer.release_memory(gpu, &mut self.vfx);
    }

    /// Replaces `renderer` with the one `build` makes, for another quality. The old view's
    /// buffers go first, so a device never holds both. If the build fails, the old renderer
    /// stays, and makes its buffers again with the next frame.
    pub(crate) fn rebuild_renderer(
        &mut self,
        gpu: &GpuDevice,
        renderer: &mut Renderer,
        build: impl FnOnce(&mut Self) -> Result<Renderer, Error>,
    ) -> Result<(), Error> {
        self.release_graphics_memory(gpu, renderer);
        let mut next = build(self)?;
        next.take_models(gpu, renderer);
        if let Err(error) = self.prewarm_renderer_models(gpu, &mut next) {
            renderer.take_models(gpu, &mut next);
            next.retire(gpu);
            return Err(error);
        }
        std::mem::replace(renderer, next).retire(gpu);
        Ok(())
    }

    pub(crate) fn memory_warning(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.audio.release_idle_samples();
        #[cfg(target_arch = "wasm32")]
        self.audio.borrow_mut().release_idle_samples();
        self.shell_callback(|game, cx| game.memory_warning(cx));
    }

    /// Tells the game the app is going to the background. The shell has already released the
    /// surface and stopped the clock, so this must not expect to draw.
    pub(crate) fn game_suspended(&mut self) {
        // The platform can take the window without an end for the touches and keys held on it.
        self.input.set_gameplay_suspended(true);
        self.shell_callback(|game, cx| game.suspended(cx));
    }

    /// Tells the game the app is in the foreground again, after the surface and audio came back.
    pub(crate) fn game_resumed(&mut self) {
        self.input
            .set_gameplay_suspended(self.platform.overlay_active());
        self.shell_callback(|game, cx| game.resumed(cx));
    }

    /// Deliver a host event to the game with access to settings and pending requests.
    pub fn shell_event(&mut self, event: ShellEvent) {
        self.shell_callback(|game, cx| game.shell_event(&event, cx));
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn start_menu_display(&mut self, initial: &DisplaySettings) {
        self.video_caps.starting = true;
        self.menu_display = Some(Box::new(MenuDisplay {
            initial: initial.clone(),
            kept: initial.clone(),
        }));
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn finish_menu_display(&mut self) {
        let Some(menu) = self.menu_display.take() else {
            return;
        };
        self.video_caps.starting = false;
        self.shell.confirm_display =
            self.settings.display != menu.initial && self.settings.display == menu.kept;
    }

    pub(crate) fn shell_callback(&mut self, callback: impl FnOnce(&mut G, &mut ShellCx<'_>)) {
        amper_client_core::heap_scope!(
            Game,
            callback(
                &mut self.game,
                &mut ShellCx {
                    settings: &mut self.settings,
                    display: &self.display,
                    shell: &mut self.shell,
                },
            )
        );
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(menu) = &mut self.menu_display {
            menu.update(&mut self.settings.display, &mut self.shell);
        }
    }

    /// The mixer, for a headless run that renders it offline.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn audio_mut(&mut self) -> &mut Audio {
        &mut self.audio
    }

    #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
    pub(crate) fn set_capture_camera(
        &mut self,
        camera: Option<(crate::glam::Mat4, crate::glam::Mat4)>,
    ) {
        self.camera.capture_camera = camera;
    }
    pub(crate) fn video_owned(&self) -> bool {
        self.video_live.is_some()
    }

    pub(crate) fn release_video(&mut self) {
        self.video_live = None;
        self.video_pending = None;
        self.video_caps.recovering = false;
    }

    pub(crate) fn requested_display(&mut self) -> &mut DisplaySettings {
        self.video_live
            .as_mut()
            .unwrap_or(&mut self.settings.display)
    }

    pub(crate) fn publish_confirmed(
        &mut self,
        confirmed: &DisplaySettings,
        fallback: Option<&DisplaySettings>,
        retain_preview: bool,
    ) {
        if self.video_live.is_none() {
            self.video_live = fallback.cloned();
        }
        if let Some(visible) = &self.video_live {
            if &self.settings.display != confirmed {
                self.settings.display.clone_from(confirmed);
            }
            if !retain_preview && visible == confirmed {
                self.video_live = None;
            }
        }
    }

    /// Edit live preferences shared with the game.
    pub fn settings_mut(&mut self) -> &mut Settings {
        &mut self.settings
    }
    pub(crate) fn display(&self) -> &DisplayStatus {
        &self.display
    }
    pub(crate) fn display_mut(&mut self) -> &mut DisplayStatus {
        &mut self.display
    }
    /// Drain pending host operations, leaving an empty request set.
    pub fn shell_requests(&mut self) -> ShellRequests {
        std::mem::take(&mut self.shell)
    }

    /// Takes only the request to save, leaving the others for the next frame.
    pub(crate) fn take_save_request(&mut self) -> bool {
        std::mem::take(&mut self.shell.save_settings)
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn audio_for_gestures(&self) -> std::rc::Weak<std::cell::RefCell<Audio>> {
        std::rc::Rc::downgrade(&self.audio)
    }

    pub(crate) fn set_touch_scale(&mut self, scale: f32) {
        self.input.set_scale_factor(scale);
    }

    /// Text entry sees each window event first; a key it types into the field being edited
    /// does not reach the game's actions.
    pub fn window_event(&mut self, event: &winit::event::WindowEvent) {
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        if let winit::event::WindowEvent::KeyboardInput { event, .. } = event
            && self.time_key(event.physical_key, event.state.is_pressed())
        {
            return;
        }
        #[cfg(feature = "dev")]
        if let winit::event::WindowEvent::KeyboardInput { event, .. } = event
            && self.game.dev_key(&KeyStroke::from_event(event))
            && event.state.is_pressed()
        {
            return;
        }
        if !self
            .ui
            .host_input(|ui| self.text.event(ui, event, &mut self.clipboard))
        {
            self.input.queue_window_event(event);
        }
    }

    /// Whether the time controls took this key. Typing into a field comes first.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    fn time_key(&mut self, key: winit::keyboard::PhysicalKey, pressed: bool) -> bool {
        !self.ui.is_editing()
            && self
                .time_controls
                .as_mut()
                .is_some_and(|controls| controls.key(key, pressed))
    }

    /// A scripted key, routed as `window_event` routes a window's key.
    pub(crate) fn key(&mut self, key: &KeyStroke) {
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        if self.time_key(key.physical, key.pressed) {
            return;
        }
        #[cfg(feature = "dev")]
        if self.game.dev_key(key) && key.pressed {
            return;
        }
        if !self
            .ui
            .host_input(|ui| self.text.key(ui, key, &mut self.clipboard))
            && !key.repeat
            && let winit::keyboard::PhysicalKey::Code(code) = key.physical
        {
            self.input.queue_key(code, key.pressed);
        }
    }

    /// The scripted clipboard's text, set by a test or copied from a field.
    pub(crate) fn clipboard_text(&self) -> Option<&str> {
        match &self.clipboard {
            crate::clipboard::HostClipboard::Memory(text) => text.as_deref(),
            #[cfg(any(
                target_arch = "wasm32",
                target_os = "windows",
                target_os = "macos",
                target_os = "linux",
                target_os = "ios"
            ))]
            _ => None,
        }
    }

    pub(crate) fn set_clipboard_text(&mut self, text: &str) {
        self.clipboard = crate::clipboard::HostClipboard::Memory(Some(text.to_owned()));
    }

    /// Allows the window's IME while a field is edited and places it at the caret.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn sync_ime(&mut self, window: &winit::window::Window) {
        #[cfg(target_os = "ios")]
        if self.ios_text.sync(window, &mut self.ui, &mut self.input) {
            return;
        }
        self.text.sync(window, &self.ui);
    }

    #[cfg(target_os = "ios")]
    pub(crate) fn begin_ios_input(&mut self) {
        self.ios_text.begin_frame(&mut self.ui, &mut self.input);
    }

    /// The app is in the background now.
    #[cfg(target_os = "ios")]
    pub(crate) fn leave_ios_input(&mut self) {
        self.ios_text.leave(&mut self.ui, &mut self.input);
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn begin_web_input(&mut self, ime: &mut crate::ui::WebIme) {
        ime.begin_frame(&mut self.ui, &mut self.input);
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn sync_web_ime(&mut self, ime: &mut crate::ui::WebIme) {
        if let Err(error) = ime.sync(&mut self.ui, &mut self.input) {
            log::debug!("web text input: {error:?}");
        }
    }

    /// Use these skinning matrices instead of the animation system’s palettes when rendering.
    pub fn set_external_palettes(&mut self, palettes: PaletteArena) {
        self.external_palettes = Some(palettes);
    }

    /// Inspect the asset store shared with game callbacks.
    pub fn assets(&self) -> &Assets {
        &self.assets
    }

    /// The main scene's high-water mark, starting reservation and refusals.
    pub(crate) fn scene_stats(&self) -> SceneStats {
        self.scene.stats()
    }

    /// The main scene as the game last submitted it, read-only.
    pub(crate) fn scene(&self) -> &Scene {
        &self.scene
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn assets_mut(&mut self) -> &mut Assets {
        &mut self.assets
    }

    /// Prewarm models and visual effects on the selected device.
    ///
    /// # Errors
    ///
    /// Propagates model or effect preparation failures.
    pub fn prepare_renderer(
        &mut self,
        gpu: &GpuDevice,
        renderer: &mut Renderer,
    ) -> Result<(), Error> {
        self.prewarm_renderer_models(gpu, renderer)?;
        self.warmup_renderer_vfx(gpu, renderer)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn submit_startup_vfx(
        &mut self,
        gpu: &GpuDevice,
        renderer: &mut Renderer,
    ) -> Result<bool, Error> {
        renderer.submit_startup_vfx(gpu, &mut self.vfx)
    }

    /// Runs the VFX warmup, the fallible half of preparing a rebuilt renderer.
    pub(crate) fn warmup_renderer_vfx(
        &mut self,
        gpu: &GpuDevice,
        renderer: &mut Renderer,
    ) -> Result<(), Error> {
        renderer.warmup_vfx(gpu, &mut self.vfx)
    }

    /// Uploads the asset models a rebuilt renderer needs before its first frame.
    pub(crate) fn prewarm_renderer_models(
        &self,
        gpu: &GpuDevice,
        renderer: &mut Renderer,
    ) -> Result<(), Error> {
        // A new renderer reports its uploads again, including those it took over.
        self.render_status.clear_uploaded();
        renderer.prewarm_models(gpu, &self.assets, self.render.models_to_prewarm())?;
        // Every renderer passes here before it draws, so the game reads what this one runs.
        self.render_status.set_scene(renderer.scene_settings());
        self.render_status
            .set_pipelines(renderer.pipeline_collector());
        self.render_status
            .set_retained_textures(self.render.retained_textures());
        #[cfg(not(target_arch = "wasm32"))]
        self.render_status.set_device(&gpu.device);
        Ok(())
    }

    pub(crate) fn set_draw_uploads(&self, draws: crate::render_status::DrawUploads) {
        self.render_status.set_draw_uploads(draws);
    }

    /// Finishes a frame's model work: uploads asked for ahead of a draw, then the pixels
    /// that uploads no longer need.
    pub(crate) fn finish_models(
        &mut self,
        gpu: &GpuDevice,
        renderer: &mut Renderer,
        keep_pixels: bool,
    ) {
        if let Err(error) = self
            .render_status
            .upload_ahead(|queue, budget| renderer.upload_ahead(gpu, &self.assets, queue, budget))
        {
            log::warn!("could not upload a model ahead of its first draw: {error}");
        }
        self.sync_model_pixels(renderer, keep_pixels);
    }

    /// Tells the renderer which models the game waits for, lets it go on with the materials
    /// behind the first scene, and tells the game which models still wait. Returns how many
    /// materials do.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn prepare_later(&self, gpu: &GpuDevice, renderer: &mut Renderer) -> usize {
        let waiting = renderer.materials_left() > 0;
        if waiting {
            renderer.want_models(&self.render_status.asked_models());
            renderer.prepare_later(gpu);
        }
        // A frame that drew the last materials early finished them itself.
        if waiting || self.render_status.materials_left() > 0 {
            self.report_materials(renderer);
        }
        renderer.materials_left()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn report_materials(&self, renderer: &Renderer) {
        self.render_status
            .set_materials(renderer.materials_left(), renderer.waiting_models());
    }

    /// The models the game asked to have ready, for a renderer that takes over.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn asked_models(&self) -> Vec<crate::render::ModelId> {
        self.render_status.asked_models()
    }

    pub(crate) fn sync_model_pixels(&mut self, renderer: &mut Renderer, keep_pixels: bool) {
        for id in renderer.take_reload_requests() {
            if let Err(error) = self.assets.reload_released(id) {
                log::warn!("could not restore upload data for model {}: {error}", id.0);
                renderer.reload_failed(id);
            }
        }
        for (id, revision, error) in renderer.take_failed_uploads() {
            self.render_status.set_upload_error(id, revision, error);
        }
        for (id, revision, texture) in renderer.take_texture_uploads() {
            if !keep_pixels {
                self.assets.release_texture(id, revision, texture);
            }
        }
        for (id, revision) in renderer.take_uploads() {
            self.render_status.set_uploaded(id, revision);
            if !keep_pixels {
                self.assets.release_uploaded(id, revision);
            }
            if !self.keep_model_clips && self.anim.holds_clips(id, revision) {
                self.assets.release_clips(id, revision);
            }
        }
    }

    pub(crate) fn last_render(&self) -> crate::render::pipeline_stats::FrameStats {
        self.last_render
    }

    /// Turns the search for still menus on or off. Off, it costs nothing.
    pub(crate) fn watch_still_menu(&mut self, watch: bool) {
        self.watch_still = watch;
    }

    /// Whether the last frame shows what a Mobile scene above the usual size costs this device.
    pub(crate) fn large_scene(&self) -> bool {
        self.large_scene
    }

    /// Holds a Mobile scene to the usual size from now on.
    pub(crate) fn keep_usual_size(&mut self) {
        self.usual_size = true;
    }

    /// Whether the last frame showed a menu in which nothing moves.
    pub(crate) fn still_menu(&self) -> bool {
        self.still_menu
    }

    /// Inspect resources registered for rendering during startup.
    pub fn render_setup(&self) -> &RenderSetup {
        &self.render
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn setup_for_startup(&mut self) -> &mut RenderSetup {
        &mut self.render
    }

    pub(crate) fn worlds_mut(&mut self) -> &mut StaticWorlds {
        self.render.worlds_mut()
    }

    /// Test hook: overrides startup pipeline readiness for a run with no startup stage.
    pub(crate) fn set_pipelines_warm(&mut self, warm: bool) {
        self.render_status.set_warm(warm);
    }
}

fn apply_audio_volumes(audio: &mut Audio, applied: &mut BusVolumes, next: BusVolumes) {
    if *applied != next {
        audio.set_bus_volumes(next);
        *applied = next;
    }
}

/// The failures of a reload to log: those not logged before with the same text. `logged` holds
/// what was logged, and keeps only what is still broken after the reload (`standing`, from
/// `Ui::reload_errors`): a screen that mended, or whose file now names another screen, logs
/// its next failure again.
#[cfg(any(test, all(feature = "dev", not(target_arch = "wasm32"))))]
fn unlogged_failures(
    logged: &mut Vec<(String, String)>,
    failed: &[(String, String)],
    standing: &[(String, String)],
) -> Vec<(String, String)> {
    let fresh: Vec<(String, String)> = failed
        .iter()
        .filter(|failure| !logged.contains(failure))
        .cloned()
        .collect();
    logged.extend(fresh.iter().cloned());
    logged.retain(|failure| standing.contains(failure));
    fresh
}

/// Answers one agent request. Input is checked here and applied on the next frame.
#[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
fn agent_op(
    op: amper_debug::agent::Op,
    game: &mut impl Game,
    ui: &mut crate::ui::Ui,
    input: &crate::input::Input,
    queued: &mut Vec<amper_debug::agent::Op>,
) -> Result<serde_json::Value, String> {
    use amper_debug::agent::Op;
    match &op {
        Op::Input { actions, .. } => {
            for action in actions {
                if input.action(&action.name).0 == u32::MAX {
                    return Err(format!("no action named {}", action.name));
                }
            }
            queued.push(op);
            Ok(serde_json::Value::Null)
        }
        Op::Ui => Ok(ui.accessibility_json()),
        Op::Click { node } => {
            let node = node.parse().map_err(|_| "bad control id")?;
            if ui.request_click(node) {
                Ok(serde_json::Value::Null)
            } else {
                Err("no control with that id takes a focus press now; use `input` with a cursor and your pointer action".into())
            }
        }
        Op::State => Ok(serde_json::json!({
            "state": game.agent_state(),
            "goals": game.agent_goals().into_iter().collect::<std::collections::BTreeMap<_, _>>(),
            "actions": game.agent_actions(),
        })),
        Op::Act { action } => {
            if !game.agent_actions().contains(action) {
                return Err(format!("{action} is not a legal move now"));
            }
            game.agent_act(action).map(|()| serde_json::Value::Null)
        }
        Op::Reload => game.agent_reload().map(serde_json::Value::String),
        Op::Step { .. } => Err("the session answers steps".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        DataPath,
        core::Handle,
        glam::Vec3,
        input::{ActionId, ActionValue},
        platform::PlatformKind,
        render::wgpu::Color,
        vfx::{Anchor, RecipeId, SpawnParams},
    };

    #[test]
    fn a_ui_failure_is_logged_once_until_its_screen_mends_or_its_file_names_another() {
        let failure = |text: &str| vec![("menu".to_owned(), format!("menu.json: {text}"))];
        let mut logged = Vec::new();
        // Each step: what the reload failed and what stays broken after it.
        let mut step = |failed: &[(String, String)], standing: &[(String, String)]| {
            unlogged_failures(&mut logged, failed, standing)
        };
        let broken = failure("line 1");
        assert_eq!(step(&broken, &broken), broken, "it fails");
        assert!(step(&broken, &broken).is_empty(), "the same text again");
        let other = failure("line 2");
        assert_eq!(step(&other, &other), other, "another text");
        assert!(step(&[], &[]).is_empty(), "it mends");
        assert_eq!(step(&broken, &broken), broken, "it fails again");
        // Mended and renamed in one save: the report names only the new screen, and nothing
        // stands under the old name.
        assert!(step(&[], &[]).is_empty(), "renamed away");
        assert_eq!(step(&broken, &broken), broken, "named back, broken again");
    }

    struct PlatformEvents {
        frame: usize,
        overlay: bool,
    }

    impl Platform for PlatformEvents {
        fn kind(&self) -> PlatformKind {
            PlatformKind::Desktop
        }

        fn poll(&mut self, events: &mut Vec<PlatformEvent>) {
            self.frame += 1;
            match self.frame {
                2 | 3 => {
                    self.overlay = self.frame == 2;
                    events.push(PlatformEvent::Overlay(self.overlay));
                }
                4 | 5 => events.push(PlatformEvent::Visibility(self.frame == 5)),
                _ => (),
            }
        }

        fn overlay_active(&self) -> bool {
            self.overlay
        }
    }

    #[derive(Default)]
    struct TestGame {
        action: ActionId,
        frame: ActionValue,
        tick: ActionValue,
        last_event: Option<ShellEvent>,
        spawn_failures: usize,
        suspended: u32,
        resumed: u32,
        /// World bars to submit in each frame.
        bars: usize,
        /// Whether to draw a quad in each frame.
        quad: bool,
    }

    impl Game for TestGame {
        fn lock_cursor(&self, settings: &Settings) -> bool {
            settings
                .game
                .get("confine")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        }

        fn simulate(&mut self, cx: &mut SimCx<'_>) {
            self.frame = cx.input.state().get(self.action);
            self.tick = cx.input.tick_latch().consume().state().get(self.action);
        }

        fn present(&mut self, cx: &mut PresentCx<'_>) {
            if cx.vfx.spawn(
                RecipeId(0),
                Anchor::Point(Vec3::ZERO),
                &SpawnParams::default(),
            ) == Handle::INVALID
            {
                self.spawn_failures += 1;
            }
            let bar = crate::ui::Bar {
                fill: 1.0,
                trail: 1.0,
                overlay: 0.0,
                color: [0.2, 0.9, 0.4],
            };
            for _ in 0..self.bars {
                cx.world_ui.bar(Vec3::new(0.0, 0.0, 0.5), &bar);
            }
        }

        fn ui(&mut self, cx: &mut UiCx<'_>) {
            if self.quad {
                cx.ui.immediate().quads.push(crate::ui::Quad {
                    at: crate::glam::Vec2::ZERO,
                    size: crate::glam::Vec2::ONE,
                    color: [1.0; 3],
                });
            }
        }

        fn shell_event(&mut self, event: &ShellEvent, _: &mut ShellCx<'_>) {
            self.last_event = Some(*event);
        }

        fn memory_warning(&mut self, cx: &mut ShellCx<'_>) {
            cx.shell.save_settings = true;
        }

        fn suspended(&mut self, _: &mut ShellCx<'_>) {
            self.suspended += 1;
        }

        fn resumed(&mut self, _: &mut ShellCx<'_>) {
            self.resumed += 1;
        }
    }

    fn frame_options(minimized: bool) -> FrameOptions<'static> {
        FrameOptions {
            applied_display: None,
            script: None,
            recorder: None,
            ui_format: crate::render::wgpu::TextureFormat::Rgba8UnormSrgb,
            minimized,
            focused: true,
            size: [128, 96],
            scale_factor: 1.0,
            safe_area: crate::ui::SafeArea::ZERO,
            draw_ui: false,
            native_resolution: true,
        }
    }

    #[test]
    fn frames_keep_the_applied_scale_while_a_preset_waits() -> Result<(), Error> {
        use crate::settings::QualityPreset::{High, Medium};

        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| Ok(TestGame::default()),
        )?;
        runtime.settings.display.set_preset(Medium);
        let mut applied = DisplaySettings::default();
        applied.set_preset(High);
        let mut clock = Clock::fixed(0.016);
        let mut traces = Traces::default();
        let mut draw = |display: &DisplaySettings| -> Result<_, Error> {
            let mut scales = None;
            runtime.frame(
                &mut clock,
                &mut traces,
                FrameOptions {
                    applied_display: Some(display),
                    native_resolution: false,
                    ..frame_options(false)
                },
                &mut (),
                |(), _| (),
                |(), frame| {
                    scales = Some((frame.render_scale, frame.manual_scale));
                    Ok(RenderSample::default())
                },
            )?;
            Ok(scales.expect("frame drawn"))
        };
        assert_eq!(draw(&applied)?, (1., None));
        applied.render_scale = Some(1.25);
        applied.quality.scale_range = [0.5, 1.5];
        assert_eq!(draw(&applied)?, (1.25, Some(1.25)));
        applied.set_preset(Medium);
        assert_eq!(draw(&applied)?, (0.85, None));
        Ok(())
    }

    #[test]
    fn a_game_supersamples_only_a_whole_high_scene() -> Result<(), Error> {
        use crate::settings::QualityPreset::{High, Low, Medium, Mobile};

        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| Ok(TestGame::default()),
        )?;
        let mut clock = Clock::fixed(0.016);
        let mut traces = Traces::default();
        let mut draw = |runtime: &mut Runtime<TestGame>,
                        display: &DisplaySettings,
                        size,
                        gl,
                        wish: f32|
         -> Result<_, Error> {
            runtime.render_status.set_supersampling(wish);
            runtime.video_caps.gl = gl;
            let mut scales = None;
            runtime.frame(
                &mut clock,
                &mut traces,
                FrameOptions {
                    applied_display: Some(display),
                    native_resolution: false,
                    size,
                    ..frame_options(false)
                },
                &mut (),
                |(), _| (),
                |(), frame| {
                    scales = Some((frame.render_scale, frame.manual_scale));
                    Ok(RenderSample::default())
                },
            )?;
            Ok(scales.expect("frame drawn"))
        };
        let hd = [1920, 1080];
        let mut display = DisplaySettings::default();
        display.set_preset(High);
        assert_eq!(draw(&mut runtime, &display, hd, false, 1.0)?, (1., None));
        assert_eq!(
            draw(&mut runtime, &display, hd, false, 1.5)?,
            (1.5, Some(1.5))
        );
        assert_eq!(
            draw(&mut runtime, &display, hd, false, 9.0)?,
            (1.5, Some(1.5))
        );
        for wrong in [0.2, f32::NAN, f32::INFINITY] {
            assert_eq!(draw(&mut runtime, &display, hd, false, wrong)?, (1., None));
        }
        assert_eq!(
            draw(&mut runtime, &display, hd, true, 1.5)?,
            (1., None),
            "WebGL"
        );
        let (large, _) = draw(&mut runtime, &display, [3840, 2160], false, 1.5)?;
        assert!((1.0..1.5).contains(&large), "{large}");
        for preset in [Low, Medium, Mobile] {
            display.set_preset(preset);
            assert!(
                draw(&mut runtime, &display, hd, false, 1.5)?.1.is_none(),
                "{preset:?}"
            );
        }
        // A phone draws as large as asked, until it proves too slow for that.
        display.render_scale = Some(0.85);
        for (msaa, gl, large) in [
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            runtime.render.mobile_msaa = msaa;
            assert_eq!(draw(&mut runtime, &display, hd, gl, 1.)?, (0.85, None));
            assert_eq!(runtime.large_scene(), large, "samples {msaa}, WebGL2 {gl}");
        }
        // A frame that something else may slow says nothing about the scene.
        runtime.set_pipelines_warm(false);
        draw(&mut runtime, &display, hd, false, 1.)?;
        assert!(!runtime.large_scene(), "warming up");
        runtime.set_pipelines_warm(true);
        runtime.keep_usual_size();
        assert_eq!(draw(&mut runtime, &display, hd, false, 1.)?, (0.7, None));
        assert!(!runtime.large_scene());
        // A smaller choice stays.
        display.render_scale = Some(0.6);
        assert_eq!(draw(&mut runtime, &display, hd, false, 1.)?, (0.6, None));
        display.render_scale = None;
        // The player's choice wins, below and above the full size.
        display.set_preset(High);
        display.render_scale = Some(0.75);
        assert_eq!(draw(&mut runtime, &display, hd, false, 1.5)?, (0.75, None));
        display.render_scale = Some(1.0);
        display.quality.scale_range = [0.5, 2.0];
        assert_eq!(
            draw(&mut runtime, &display, hd, false, 1.5)?,
            (1.0, Some(1.0))
        );
        Ok(())
    }

    #[test]
    fn live_debug_runtime() -> Result<(), Error> {
        use amper_debug::{Edit, Node};
        use serde_json::{Value, json};
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
            time::Duration,
        };
        struct Counter(u64);
        impl Game for Counter {
            fn simulate(&mut self, _: &mut SimCx<'_>) {
                self.0 += 1;
                let _outer = amper_debug::scope("outer");
                let _inner = amper_debug::scope("inner");
            }
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, _: &mut UiCx<'_>) {}
            fn debug_tree(&self) -> Option<Vec<Node>> {
                Some(vec![Node {
                    id: "a".into(),
                    name: "Counter".into(),
                    parent: None,
                    components: json!({"x":self.0}),
                }])
            }
            fn debug_edit(&mut self, e: Edit) -> Result<(), String> {
                if e.id != "a" || e.path != "/x" {
                    return Err("unknown".into());
                }
                self.0 = e.value.as_u64().ok_or("expected integer")?;
                Ok(())
            }
        }
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| Ok(Counter(0)),
        )?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        runtime.debug = amper_debug::Session::connect_to(listener.local_addr()?.port());
        let panel = std::thread::spawn(move || {
            let mut socket = (0..2000)
                .find_map(|_| {
                    let result = listener.accept().ok();
                    if result.is_none() {
                        // wall-clock: poll backoff until the game connects.
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    result
                })
                .expect("accept timeout")
                .0;
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut lines = BufReader::new(socket.try_clone().unwrap()).lines();
            let mut read = |kind: &str| -> Value {
                for _ in 0..500 {
                    let line = lines.next().unwrap().unwrap();
                    let p: Value = serde_json::from_str(&line).unwrap();
                    if p["type"] == kind {
                        eprintln!("{line}");
                        return p;
                    }
                }
                panic!("missing {kind}");
            };
            let f = read("frame");
            assert_eq!(f["tree"][0]["id"], "a");
            assert!(
                f["data"]["scopes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s["name"] == "inner")
            );
            let scopes = f["data"]["scopes"].as_array().unwrap();
            // Tests that run beside this one add scopes of their own threads.
            let thread = &scopes.iter().find(|s| s["name"] == "inner").unwrap()["thread"];
            let find = |name: &str| {
                scopes
                    .iter()
                    .find(|s| s["name"] == name && s["thread"] == *thread)
                    .unwrap()
            };
            let render = find("render");
            let start = render["start_ns"].as_u64().unwrap();
            for (name, offset, ns) in [("shadow", 0, 2), ("submit", 2, 3)] {
                let child = find(name);
                assert_eq!(child["depth"], render["depth"].as_u64().unwrap() + 1);
                assert_eq!(child["start_ns"], start + offset);
                assert_eq!(child["ns"], ns);
            }
            assert!(
                !scopes
                    .iter()
                    .any(|s| s["name"] == "opaque" && s["thread"] == *thread)
            );
            for (command, fail) in [
                (json!({"op":"pause"}), false),
                (json!({"op":"edit","id":"bad","path":"/x","value":20}), true),
                (json!({"op":"edit","id":"a","path":"/x","value":20}), false),
            ] {
                writeln!(socket, "{command}").unwrap();
                assert_eq!(read("reply")["error"].is_string(), fail);
                let tree = read("scene");
                assert_eq!(tree["tree"][0]["id"], "a");
            }
            writeln!(socket, "{{\"op\":\"step\"}}").unwrap();
            let step = read("frame");
            assert_eq!(step["paused"], true);
            assert_eq!(step["tree"][0]["components"]["x"], 21);
            writeln!(socket, "{{\"op\":\"resume\"}}").unwrap();
            let next = read("frame");
            assert_eq!(next["paused"], false);
            assert_eq!(next["tree"][0]["components"]["x"], 22);
        });
        let mut clock = Clock::fixed(0.016);
        let mut traces = Traces::default();
        for _ in 0..10000 {
            if panel.is_finished() {
                break;
            }
            runtime.frame(
                &mut clock,
                &mut traces,
                frame_options(false),
                &mut (),
                |(), _| (),
                |(), _| {
                    use crate::render::pipeline_stats::FrameStage;
                    let mut sample = RenderSample::default();
                    sample
                        .render
                        .record_cpu(FrameStage::Shadow, Duration::from_nanos(2));
                    sample
                        .render
                        .record_cpu(FrameStage::Submit, Duration::from_nanos(3));
                    Ok(sample)
                },
            )?;
            // wall-clock: poll backoff for the loopback panel.
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(panel.is_finished(), "panel timeout");
        panel.join().unwrap();
        Ok(())
    }

    #[test]
    fn a_target_submitted_once_waits_for_a_frame_that_is_drawn() -> Result<(), Error> {
        struct Portraits {
            submit: Vec<(u32, usize)>,
            waits: bool,
        }

        impl Game for Portraits {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                self.waits = cx.render_target_waits(TargetId(0));
                for (width, meshes) in self.submit.drain(..) {
                    let scene = cx.render_target(
                        TargetId(0),
                        [width, 8],
                        TargetView {
                            view: crate::glam::Mat4::IDENTITY,
                            projection: crate::glam::Mat4::IDENTITY,
                            eye: Vec3::ZERO,
                            clear: Color::BLACK,
                            lighting: None,
                        },
                    );
                    for _ in 0..meshes {
                        scene.mesh(
                            crate::render::ModelId(0),
                            crate::glam::Affine3A::IDENTITY,
                            &crate::render::Look::default(),
                        );
                    }
                }
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| {
                Ok(Portraits {
                    submit: Vec::new(),
                    waits: false,
                })
            },
        )?;
        let mut clock = Clock::fixed(0.016);
        let mut traces = Traces::default();
        // Runs one frame and returns what a renderer is given: the width and the instances.
        let mut frame =
            |runtime: &mut Runtime<Portraits>, submit: &[(u32, usize)], hidden, done| {
                let mut given = None;
                runtime.game.submit = submit.to_vec();
                runtime.frame(
                    &mut clock,
                    &mut traces,
                    frame_options(hidden),
                    &mut (),
                    |(), _| (),
                    |(), frame| {
                        given = frame.targets.get(&TargetId(0)).and_then(|target| {
                            let (size, _) = target.pending?;
                            Some((size[0], target.scene.instance_count()))
                        });
                        Ok(RenderSample {
                            targets_done: done,
                            ..Default::default()
                        })
                    },
                )?;
                Ok::<_, Error>(given)
            };

        // Hidden, then without a surface image, then drawn, and then not again.
        assert_eq!(frame(&mut runtime, &[(8, 3)], true, false)?, None);
        assert_eq!(frame(&mut runtime, &[], false, false)?, Some((8, 3)));
        assert!(runtime.game.waits);
        assert_eq!(frame(&mut runtime, &[], false, true)?, Some((8, 3)));
        assert_eq!(frame(&mut runtime, &[], false, true)?, None);
        assert!(!runtime.game.waits);

        // Submitted each frame while hidden, only the last one is kept.
        for meshes in 1..5 {
            assert_eq!(frame(&mut runtime, &[(16, meshes)], true, false)?, None);
            let held = &runtime.targets[&TargetId(0)].scene;
            assert_eq!(held.instance_count(), meshes);
        }
        assert_eq!(
            frame(&mut runtime, &[(32, 1), (32, 1)], false, true)?,
            Some((32, 2)),
            "a new submission replaces the waiting one, and two of one frame add up"
        );
        assert_eq!(frame(&mut runtime, &[], false, true)?, None);
        Ok(())
    }

    #[test]
    fn only_a_successful_playable_scene_dispatches_secondary_files() -> Result<(), Error> {
        use crate::assets::{FileId, FileState, StreamPack};
        struct Streaming(StreamPack, FileId);

        impl Game for Streaming {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                assert!(cx.assets.mark_playable(self.0));
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |cx| {
                let first = cx
                    .assets
                    .request_file(DataPath::from_bytes("first", &b"first"[..], 0));
                let pack = cx.assets.stream_pack(&[], &[first]);
                let audio =
                    cx.assets
                        .defer_file(pack, DataPath::from_bytes("audio", &b"cue"[..], 0), 1)?;
                Ok(Streaming(pack, audio))
            },
        )?;
        let mut clock = Clock::fixed(0.016);
        let mut traces = Traces::default();
        let audio = runtime.game.1;
        for (warm, presented) in [(false, true), (true, false), (true, true)] {
            runtime.render_status.set_warm(warm);
            runtime.frame(
                &mut clock,
                &mut traces,
                frame_options(false),
                &mut (),
                |(), _| (),
                |(), frame| {
                    assert!(matches!(frame.assets.file(audio), FileState::Loading));
                    Ok(RenderSample {
                        presented,
                        ..Default::default()
                    })
                },
            )?;
            assert_eq!(
                matches!(runtime.assets.file(audio), FileState::Ready(_)),
                warm && presented
            );
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[cfg(feature = "intro")]
    fn intro_inherits_saved_gains_before_make() -> Result<(), Error> {
        use crate::{audio::Bus, intro};
        let render = |master: f32, ui: f32| -> Result<f32, Error> {
            let settings = Settings::parse(&format!(
                r#"{{"audio":{{"master":{master},"ui":{ui},"sfx":0}}}}"#
            ))?;
            let mut peak = 0_f32;
            Runtime::new(
                &AppConfig {
                    intro: intro::Intro::Amperhall,
                    ..Default::default()
                },
                settings,
                Box::new(crate::platform::Desktop),
                None,
                false,
                |cx| {
                    cx.audio.enable_offline_output()?;
                    assert_eq!(cx.audio.bus_volume(Bus::Master), master);
                    assert_eq!(cx.audio.bus_volume(Bus::Ui), ui);
                    assert!(intro::prepare(cx.audio, true)?.is_none());
                    let sound = intro::prepare(cx.audio, false)?;
                    assert_eq!(sound.is_some(), master * ui > 0.);
                    if sound.is_some() {
                        assert!(intro::play(cx.audio, sound)?.is_some());
                        assert_eq!(cx.audio.active_voices(Bus::Ui), 1);
                        let mut block = [[0.; 2]; 128];
                        // Compare the swell before the 850 ms transient. The
                        // master limiter compresses the full-volume strike.
                        for _ in 0..300 {
                            assert!(cx.audio.render_offline(&mut block));
                            for sample in block.as_flattened() {
                                peak = peak.max(sample.abs());
                            }
                        }
                    }
                    Ok(TestGame::default())
                },
            )?;
            Ok(peak)
        };
        assert_eq!(render(0., 1.)?, 0.);
        assert_eq!(render(1., 0.)?, 0.);
        let full = render(1., 1.)?;
        assert!(full > 0.01);
        let ratio = render(0.5, 0.4)? / full;
        assert!((ratio - 0.2).abs() < 0.002, "{ratio} at {full}");
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn intro_focus_mutes_before_first_frame() -> Result<(), Error> {
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| Ok(TestGame::default()),
        )?;
        runtime.intro_audio_focus(false, false);
        assert_eq!(runtime.audio.bus_volume(crate::audio::Bus::Master), 1.);
        runtime.intro_audio_focus(false, true);
        assert_eq!(runtime.audio.bus_volume(crate::audio::Bus::Master), 0.);
        runtime.intro_audio_focus(true, true);
        assert_eq!(runtime.audio.bus_volume(crate::audio::Bus::Master), 1.);
        runtime.settings.audio.mute_unfocused = false;
        runtime.intro_audio_focus(false, true);
        assert_eq!(runtime.audio.bus_volume(crate::audio::Bus::Master), 1.);
        Ok(())
    }
    #[test]
    fn a_packaged_app_finds_relative_content_roots_in_its_folder() {
        let bundle = std::path::Path::new("/container/Game.app");
        let config = AppConfig {
            data: DataRoot::new("/elsewhere/data"),
            ..AppConfig::default()
        }
        .rooted_at(bundle);
        let model = config.assets.path("models/crate.glb");
        assert_eq!(model.as_path(), bundle.join("assets/models/crate.glb"));
        let absolute = config.data.path("units.json");
        assert_eq!(
            absolute.as_path(),
            std::path::Path::new("/elsewhere/data/units.json")
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn page_visibility_and_focus_mute_without_a_frame() -> Result<(), Error> {
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(PlatformEvents {
                frame: 3,
                overlay: false,
            }),
            None,
            false,
            |_| Ok(TestGame::default()),
        )?;
        let mut clock = Clock::fixed(0.016);
        let gain = |r: &Runtime<TestGame>| r.audio.bus_volume(crate::audio::Bus::Master);
        runtime.poll_platform(&mut clock);
        assert_eq!(gain(&runtime), 0.);
        runtime.apply_audio_focus(true);
        assert_eq!(gain(&runtime), 0., "still hidden");
        runtime.apply_audio_focus(false);
        runtime.poll_platform(&mut clock);
        assert_eq!(gain(&runtime), 0., "visible but unfocused");
        runtime.apply_audio_focus(true);
        assert_eq!(gain(&runtime), 1.);
        runtime.apply_audio_focus(false);
        assert_eq!(gain(&runtime), 0.);
        runtime.settings.audio.mute_unfocused = false;
        runtime.apply_audio_focus(false);
        assert_eq!(gain(&runtime), 1.);
        Ok(())
    }

    #[test]
    fn memory_warning_reaches_the_game_without_a_frame_or_suspend() -> Result<(), Error> {
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| Ok(TestGame::default()),
        )?;
        assert!(!runtime.take_save_request());
        runtime.memory_warning();
        assert!(runtime.take_save_request());
        assert_eq!((runtime.game.suspended, runtime.game.resumed), (0, 0));
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_suspend_lets_go_of_a_finger_that_never_lifts() -> Result<(), Error> {
        use crate::input::TouchPhase;
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| Ok(TestGame::default()),
        )?;
        let down = |runtime: &mut Runtime<TestGame>, id| {
            let at = crate::glam::Vec2::splat(9.);
            runtime.input.queue_touch(id, TouchPhase::Started, at);
        };
        down(&mut runtime, 1);
        assert_eq!(runtime.input.touches().count(), 1);
        runtime.game_suspended();
        assert_eq!(runtime.input.touches().count(), 0, "still held");
        runtime.game_resumed();
        // Before the first frame.
        down(&mut runtime, 2);
        assert_eq!(runtime.input.touches().count(), 1);
        Ok(())
    }

    #[test]
    fn a_suspend_silences_the_mixer_and_reaches_the_game_hooks() -> Result<(), Error> {
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_cx| Ok(TestGame::default()),
        )?;
        let mixer = |runtime: &Runtime<TestGame>| {
            #[cfg(target_arch = "wasm32")]
            let audio = runtime.audio.borrow();
            #[cfg(not(target_arch = "wasm32"))]
            let audio = &runtime.audio;
            (
                audio.is_suspended(),
                audio.bus_volume(amper_audio::Bus::Master),
            )
        };
        // The shell drives the mixer and the hooks; the game only sees the two hooks.
        runtime.set_audio_suspended(true);
        runtime.game_suspended();
        assert_eq!(mixer(&runtime), (true, 0.0));
        assert_eq!((runtime.game.suspended, runtime.game.resumed), (1, 0));

        runtime.set_audio_suspended(false);
        runtime.game_resumed();
        assert_eq!(mixer(&runtime), (false, 1.0));
        assert_eq!((runtime.game.suspended, runtime.game.resumed), (1, 1));
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn only_a_menu_in_which_nothing_moves_counts_as_still() -> Result<(), Error> {
        use crate::{
            input::{PadControl, PadEvent, PadId},
            render::{GpuCx, wgpu},
        };

        struct Menu {
            in_match: bool,
            slow: bool,
            scene: bool,
            effect: bool,
            target: bool,
            load: bool,
            background: f32,
            quad: f32,
        }

        impl Game for Menu {
            fn slow_still_menus(&self) -> bool {
                self.slow
            }
            fn simulate(&mut self, cx: &mut SimCx<'_>) {
                cx.input.set_in_match(self.in_match);
            }
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.scene.set_background([self.background; 3]);
                if self.scene {
                    cx.scene.mesh(
                        crate::assets::ModelId(0),
                        crate::glam::Affine3A::IDENTITY,
                        &Default::default(),
                    );
                }
                if self.effect {
                    cx.vfx.spawn(
                        RecipeId(0),
                        Anchor::Point(Vec3::ZERO),
                        &SpawnParams::default(),
                    );
                }
                if self.target {
                    let view = TargetView {
                        view: crate::glam::Mat4::IDENTITY,
                        projection: crate::glam::Mat4::IDENTITY,
                        eye: Vec3::ZERO,
                        clear: wgpu::Color::BLACK,
                        lighting: None,
                    };
                    cx.render_target(TargetId(0), [8, 8], view);
                }
                if self.load {
                    // Only the next frame asks whether it arrived.
                    let late = DataPath::from_bytes("late.glb", &b""[..], 0);
                    cx.assets.request_path(late, None, false).unwrap();
                }
            }
            fn ui(&mut self, cx: &mut UiCx<'_>) {
                cx.ui.immediate().quads.push(crate::ui::Quad {
                    at: crate::glam::Vec2::new(self.quad, 0.0),
                    size: crate::glam::Vec2::splat(8.0),
                    color: [1.0; 3],
                });
            }
        }

        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |cx| {
                cx.vfx.load_recipes(&DataPath::from_bytes(
                    "short.json",
                    &br#"{"recipe":"short","anchor":"event","clock":"world","life":0.05,"priority":"minor","layers":[{"quad":{"shape":"glow"}}]}"#[..],
                    0,
                ))?;
                Ok(Menu {
                    in_match: false,
                    slow: true,
                    scene: false,
                    effect: false,
                    target: false,
                    load: false,
                    background: 0.0,
                    quad: 0.0,
                })
            },
        )?;
        runtime.render_status.set_warm(true);
        let mut clock = Clock::fixed(0.016);
        let mut traces = Traces::default();
        let mut step = |runtime: &mut Runtime<Menu>, presented: bool| -> Result<bool, Error> {
            runtime.frame(
                &mut clock,
                &mut traces,
                FrameOptions {
                    draw_ui: true,
                    ..frame_options(false)
                },
                &mut (),
                |(), _| (),
                |(), frame| {
                    frame.ui.unwrap().upload(&GpuCx::new(&device, &queue));
                    Ok(RenderSample {
                        presented,
                        targets_done: true,
                        ..Default::default()
                    })
                },
            )?;
            Ok(runtime.still_menu())
        };

        step(&mut runtime, true)?;
        assert!(!step(&mut runtime, true)?, "nobody asked");
        runtime.watch_still_menu(true);
        assert!(step(&mut runtime, true)?);
        runtime.game.background = 0.5;
        assert!(!step(&mut runtime, true)?, "the background changed");
        assert!(step(&mut runtime, true)?);
        runtime.game.quad = 1.0;
        assert!(!step(&mut runtime, true)?, "the interface moved");
        assert!(step(&mut runtime, true)?);
        runtime.game.in_match = true;
        assert!(!step(&mut runtime, true)?, "a match runs");
        runtime.game.in_match = false;
        assert!(step(&mut runtime, true)?);
        runtime.game.slow = false;
        assert!(!step(&mut runtime, true)?, "the game keeps the full rate");
        runtime.game.slow = true;
        runtime.game.scene = true;
        assert!(!step(&mut runtime, true)?, "a scene is drawn");
        runtime.game.scene = false;
        assert!(step(&mut runtime, true)?);
        runtime.game.effect = true;
        assert!(!step(&mut runtime, true)?, "an effect is alive");
        runtime.game.effect = false;
        for _ in 0..8 {
            step(&mut runtime, true)?;
        }
        assert!(step(&mut runtime, true)?, "the effect ended");
        runtime.game.target = true;
        assert!(!step(&mut runtime, true)?, "a target is drawn");
        runtime.game.target = false;
        assert!(step(&mut runtime, true)?);
        let pad = PadId(1);
        runtime.input.replay_pad_events(&[
            PadEvent::Connected(pad),
            PadEvent::Button {
                pad,
                control: PadControl::South,
                pressed: true,
            },
        ]);
        assert!(!step(&mut runtime, true)?, "a controller is in use");
        runtime.input.queue_cursor(crate::glam::Vec2::ONE);
        assert!(step(&mut runtime, true)?);
        assert!(!step(&mut runtime, false)?, "nothing was presented");
        runtime.render_status.set_warm(false);
        assert!(!step(&mut runtime, true)?, "the renderer still builds");
        runtime.render_status.set_warm(true);
        assert!(step(&mut runtime, true)?);
        runtime.game.load = true;
        assert!(!step(&mut runtime, true)?, "a model is on its way");
        Ok(())
    }

    #[test]
    fn settings_screen_receives_rejected_input_bindings() -> Result<(), Error> {
        use crate::input::{Binding, BindingSettings, Conflict, DeviceClass};

        struct SettingsScreen(bool);

        impl Game for SettingsScreen {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}

            fn ui(&mut self, cx: &mut UiCx<'_>) {
                let [warning] = cx.binding_warnings else {
                    panic!("expected one rejected saved binding");
                };
                assert_eq!(warning.action, "cast");
                assert_eq!(warning.binding.control, "KeyB");
                assert_eq!(
                    warning.conflict,
                    Conflict::AlreadyBound(cx.input.action("dash"))
                );
                let bindings = cx.input.bindings(cx.input.action("cast")).unwrap();
                assert_eq!(bindings.len(), 1);
                assert_eq!(bindings[0].control, "KeyC");
                self.0 = true;
            }
        }

        let mut client = crate::headless::Headless::new(Default::default(), |cx| {
            cx.input.load_actions(&DataPath::from_bytes(
                "actions.json",
                &br#"{"contexts":{"match":{"actions":{
                    "cast":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"KeyA"}]},
                    "dash":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"KeyB"}]}
                }}}}"#[..],
                0,
            ))?;
            let key = |control: &str| Binding {
                device: DeviceClass::KeyboardMouse,
                control: control.into(),
            };
            cx.settings.input.overrides = Some(BindingSettings {
                bindings: [("cast".into(), vec![key("KeyB"), key("KeyC")])].into(),
                deadzones: None,
            });
            Ok(SettingsScreen(false))
        })?;
        client.try_step()?;
        assert!(client.game().0);
        Ok(())
    }

    #[cfg(feature = "dev")]
    #[test]
    fn freelook_releases_the_cursor_on_focus_loss_or_overlay() -> Result<(), Error> {
        struct Freelook;
        impl Game for Freelook {
            fn dev_freelook(&self) -> bool {
                true
            }
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }

        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| Ok(Freelook),
        )?;
        let cursor = runtime.cursor_state(false);
        assert!(cursor.confined && !cursor.visible);
        runtime.input.set_focused(false);
        let cursor = runtime.cursor_state(false);
        assert!(cursor.visible && !cursor.confined);
        runtime.input.set_gameplay_suspended(true);
        runtime.input.set_focused(true);
        let cursor = runtime.cursor_state(true);
        assert!(cursor.visible && !cursor.confined);
        runtime.input.set_gameplay_suspended(false);
        let cursor = runtime.cursor_state(false);
        assert!(cursor.confined && !cursor.visible);
        Ok(())
    }

    #[test]
    fn platform_overlay_suspends_commands_before_sampling_and_keeps_rendering() -> Result<(), Error>
    {
        use winit::keyboard::KeyCode;
        let platform = PlatformEvents {
            frame: 0,
            overlay: false,
        };
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(platform),
            None,
            false,
            |cx| {
                cx.input.load_actions(&DataPath::from_bytes(
                    "actions.json",
                    &br#"{"contexts":{"match":{"actions":{"cast":{"kind":"button","bindings":[
                    {"device":"keyboard_mouse","control":"KeyA"}
                ]}}}}}"#[..],
                    0,
                ))?;
                Ok(TestGame {
                    action: cx.input.action("cast"),
                    ..Default::default()
                })
            },
        )?;
        let mut clock = Clock::fixed(0.016);
        let mut traces = Traces::default();
        for frame in 0..3 {
            runtime.input.queue_key(KeyCode::KeyA, true);
            let mut drawn = false;
            runtime.frame(
                &mut clock,
                &mut traces,
                frame_options(false),
                &mut (),
                |(), _| (),
                |(), _| {
                    drawn = true;
                    Ok(RenderSample::default())
                },
            )?;
            assert!(drawn);
            if frame == 1 {
                assert_eq!(runtime.game.last_event, Some(ShellEvent::Overlay(true)));
                assert_eq!(runtime.game.frame, ActionValue::default());
                assert_eq!(runtime.game.tick, ActionValue::default());
                let cursor = runtime.cursor_state(true);
                assert!(cursor.visible && !cursor.confined);
            } else {
                runtime.input.queue_key(KeyCode::KeyA, false);
            }
            if frame == 0 {
                assert!(runtime.game.frame.held && runtime.game.tick.held);
            }
        }

        // A browser event can dispatch visibility while the frame loop is idle.
        runtime.poll_platform(&mut clock);
        assert_eq!(runtime.game.last_event, Some(ShellEvent::Visibility(false)));
        runtime.poll_platform(&mut clock);
        assert_eq!(runtime.game.last_event, Some(ShellEvent::Visibility(true)));
        assert!(runtime.cursor_state(true).confined);
        runtime.input.set_in_match(true);
        assert!(!runtime.cursor_state(false).confined);
        runtime.settings.game.insert("confine".into(), true.into());
        assert!(runtime.cursor_state(false).confined);
        runtime.input.set_in_match(false);
        assert!(!runtime.cursor_state(false).confined);
        Ok(())
    }

    #[test]
    fn minimized_frames_age_vfx_and_keep_capacity_available() -> Result<(), Error> {
        let mut runtime = Runtime::new(
            &AppConfig {
                capacities: Capacities {
                    vfx_instances: 4,
                    ..Default::default()
                },
                ..Default::default()
            },
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |cx| {
                cx.vfx.load_recipes(&DataPath::from_bytes("short.json",
                &br#"{"recipe":"short","anchor":"event","clock":"world","life":0.01,"priority":"minor","layers":[{"quad":{"shape":"glow"}}]}"#[..], 0))?;
                Ok(TestGame::default())
            },
        )?;
        let mut clock = Clock::fixed(1.0 / 60.0);
        let mut traces = Traces::default();
        for _ in 0..20 {
            runtime.frame(
                &mut clock,
                &mut traces,
                frame_options(true),
                &mut (),
                |(), _| (),
                |(), _| panic!("minimized frame drew"),
            )?;
        }
        runtime.frame(
            &mut clock,
            &mut traces,
            frame_options(false),
            &mut (),
            |(), _| (),
            |(), frame| {
                assert!(frame.vfx.active_count() <= 2);
                Ok(RenderSample::default())
            },
        )?;
        assert_eq!(runtime.game.spawn_failures, 0);
        Ok(())
    }

    #[test]
    fn minimized_frames_keep_no_world_ui_for_the_next_visible_one() -> Result<(), Error> {
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| {
                Ok(TestGame {
                    bars: 10,
                    ..Default::default()
                })
            },
        )?;
        let mut clock = Clock::fixed(1.0 / 60.0);
        let mut traces = Traces::default();
        let mut frame = |minimized| -> Result<usize, Error> {
            runtime.frame(
                &mut clock,
                &mut traces,
                FrameOptions {
                    draw_ui: true,
                    ..frame_options(minimized)
                },
                &mut (),
                |(), _| (),
                |(), _| Ok(RenderSample::default()),
            )?;
            Ok(runtime.ui.stats().quads)
        };
        let ten_bars = frame(false)?;
        assert!(ten_bars > 0);
        for _ in 0..200 {
            frame(true)?;
        }
        assert_eq!(frame(false)?, ten_bars);
        Ok(())
    }

    #[test]
    fn frames_without_ui_drawing_keep_no_quads() -> Result<(), Error> {
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| {
                Ok(TestGame {
                    quad: true,
                    ..Default::default()
                })
            },
        )?;
        let mut clock = Clock::fixed(1.0 / 60.0);
        for _ in 0..3 {
            runtime.frame(
                &mut clock,
                &mut Traces::default(),
                frame_options(false),
                &mut (),
                |(), _| (),
                |(), _| Ok(RenderSample::default()),
            )?;
        }
        assert_eq!(runtime.ui.immediate().quads.len(), 0);
        Ok(())
    }

    /// What a game's wrapper `Game` does: pass its inner game the context with one field of its own.
    fn inner_contexts<'a>(
        sim: &'a mut SimCx<'_>,
        ui: &'a mut UiCx<'_>,
        status: &'a RenderStatus,
    ) -> (SimCx<'a>, UiCx<'a>) {
        let (mut sim, mut ui) = (sim.reborrow(), ui.reborrow());
        sim.render = status;
        ui.render = status;
        (sim, ui)
    }

    #[test]
    fn a_game_builds_contexts_without_naming_their_fields() {
        // The wrapper compiles; nothing in a unit test owns a whole `SimCx` or `UiCx` to call it with.
        let _ = inner_contexts;

        let mut settings = Settings::default();
        let mut requests = ShellRequests::default();
        let mut cx = ShellCx::detached(&mut settings, &mut requests);
        assert_eq!(cx.display, &DisplayStatus::default());
        let inner = cx.reborrow();
        inner.shell.quit = true;
        cx.settings.display = DisplaySettings::default();
        assert!(requests.quit);
    }

    #[test]
    fn registering_a_skinned_model_reaches_the_animation_runtime() -> Result<(), Error> {
        use crate::assets::{Bone, Joint, Skin, Trs};

        let id = ModelId(0x8000_0000);
        let _runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |cx| {
                let rest = Trs {
                    translation: Vec3::ZERO,
                    rotation: crate::glam::Quat::IDENTITY,
                    scale: Vec3::ONE,
                };
                let skinned = AssetModel {
                    skin: Some(Skin {
                        bones: vec![Bone {
                            name: "root".into(),
                            parent: None,
                            rest,
                        }],
                        joints: vec![Joint {
                            bone: 0,
                            inverse_bind: crate::glam::Mat4::IDENTITY,
                        }],
                        sockets: Vec::new(),
                    }),
                    ..Default::default()
                };
                cx.register_skinned_model(id, skinned)?;
                assert_eq!(cx.anim.bone_name(id, 0), Some("root"));

                // A model with no skin is rejected before either side keeps a copy.
                let unskinned = AssetModel::default();
                assert!(cx.register_skinned_model(id, unskinned).is_err());
                Ok(TestGame::default())
            },
        )?;
        Ok(())
    }
}
