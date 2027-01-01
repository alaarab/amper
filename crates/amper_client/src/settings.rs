//! Client preferences and platform persistence.

use crate::{
    Error,
    input::{Binding, BindingSettings, BindingWarning, DeadZone, DeviceClass, Input},
    render::DebugView,
    shell::{PresentMode, Profile, WindowMode},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

/// Persisted client settings, grouped by area. The shell loads it at startup, applies display
/// changes live and saves it when the user confirms; `game` is free-form per-game storage.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Window, frame pacing and graphics preferences.
    pub display: DisplaySettings,
    /// Main-view diagnostic for this session.
    #[serde(skip)]
    pub debug_view: DebugView,
    /// Mixer gains and behavior on focus loss.
    pub audio: AudioSettings,
    /// Action mappings and stick calibration.
    pub input: InputSettings,
    /// Language and interface scaling preferences.
    pub ui: UiSettings,
    /// Motion, camera shake and flash preferences.
    pub accessibility: AccessibilitySettings,
    /// Game-owned JSON fields stored alongside engine preferences.
    pub game: serde_json::Map<String, serde_json::Value>,
    /// Native only: disables the persistent Vulkan pipeline and DX12 shader caches until restart.
    #[cfg(not(target_arch = "wasm32"))]
    pub disable_pipeline_cache: bool,
}

/// The part of the display settings that the outputs and the window system can overrule.
#[derive(Clone, Debug, PartialEq)]
struct WindowPart {
    monitor: (Option<usize>, Option<String>),
    /// One without the other would mean something else.
    mode: (WindowMode, Option<Resolution>),
}

impl WindowPart {
    fn of(display: &DisplaySettings) -> Self {
        Self {
            monitor: (display.monitor, display.monitor_name.clone()),
            mode: (display.window_mode, display.resolution),
        }
    }
}

// The event loop owns the session. A callback saving the same key can find it even
// after replacing its settings. A closed window leaves no preferences behind.
thread_local! {
    static WINDOW: RefCell<Weak<RefCell<WindowSession>>> = const { RefCell::new(Weak::new()) };
}

pub(crate) struct WindowSession {
    key: &'static str,
    pub(crate) confirmed: WindowChoice,
    trial: Option<WindowChoice>,
    /// The quality this start uses instead of the stored one, until it drew a picture. A save
    /// before that leaves the quality in the file alone.
    pub(crate) unproven: Option<Profile>,
}

impl WindowSession {
    pub(crate) fn open(
        key: &'static str,
        asked: &DisplaySettings,
        used: &DisplaySettings,
    ) -> Rc<RefCell<Self>> {
        let window = Rc::new(RefCell::new(Self {
            key,
            confirmed: WindowChoice::new(asked, used),
            trial: None,
            unproven: None,
        }));
        WINDOW.set(Rc::downgrade(&window));
        window
    }

    pub(crate) fn active() -> Option<Rc<RefCell<Self>>> {
        WINDOW.with_borrow(Weak::upgrade)
    }

    /// Whether a save of `display` under `key` leaves the quality in the file alone.
    fn leaves_quality(key: &str, display: &DisplaySettings) -> bool {
        Self::active().is_some_and(|window| {
            let window = window.borrow();
            window.key == key && window.unproven == Some(Profile::of(display))
        })
    }

    pub(crate) fn missing_monitor(&self) -> bool {
        self.confirmed.chosen.monitor.0.is_some() && self.confirmed.used.monitor.0.is_none()
    }

    // Cycling back to the live value is an explicit choice too.
    pub(crate) fn accept(&mut self, monitor: bool, mode: bool) -> bool {
        let mut choice = self.confirmed.clone();
        if monitor {
            choice.chosen.monitor.clone_from(&choice.used.monitor);
        }
        if mode {
            choice.chosen.mode = choice.used.mode;
        }
        if choice.chosen == self.confirmed.chosen {
            return false;
        }
        self.trial = Some(choice);
        true
    }

    pub(crate) fn preview(&mut self, asked: &DisplaySettings, used: &DisplaySettings) {
        self.trial
            .get_or_insert_with(|| self.confirmed.clone())
            .fitted(asked, used);
    }

    pub(crate) fn finish(&mut self, kept: bool) {
        if let Some(trial) = self.trial.take()
            && kept
        {
            self.confirmed = trial;
        }
    }
}

/// What the player chose and what is in use for it.
#[derive(Clone)]
pub(crate) struct WindowChoice {
    chosen: WindowPart,
    used: WindowPart,
}

impl WindowChoice {
    fn new(asked: &DisplaySettings, used: &DisplaySettings) -> Self {
        let mut chosen = WindowPart::of(asked);
        let used = WindowPart::of(used);
        if used.monitor.0.is_some() {
            chosen.monitor.0 = used.monitor.0;
            // Duplicate names need the index now, but the name can be unique next time.
            if used.monitor.1.is_some() {
                chosen.monitor.1.clone_from(&used.monitor.1);
            }
        }
        Self { chosen, used }
    }

    pub(crate) fn fitted(&mut self, asked: &DisplaySettings, used: &DisplaySettings) {
        *self = Self::new(&self.chosen_display(asked), used);
    }

    pub(crate) fn chosen_display(&self, display: &DisplaySettings) -> DisplaySettings {
        let mut saved = display.clone();
        let part = WindowPart::of(display);
        if part.monitor == self.used.monitor {
            (saved.monitor, saved.monitor_name) = self.chosen.monitor.clone();
        }
        if part.mode == self.used.mode {
            (saved.window_mode, saved.resolution) = self.chosen.mode;
        }
        saved
    }

    fn saved(&mut self, display: &DisplaySettings) {
        let part = WindowPart::of(display);
        if part.monitor != self.used.monitor {
            self.chosen.monitor.clone_from(&part.monitor);
            self.used.monitor = part.monitor;
        }
        if part.mode != self.used.mode {
            (self.chosen.mode, self.used.mode) = (part.mode, part.mode);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Graphics API preference for device creation.
pub enum Backend {
    #[default]
    /// Honor `WGPU_BACKEND` before native platform defaults. Windows tries Direct3D 12
    /// first and falls back to Vulkan if no compatible adapter is available.
    /// Browser builds use the backend selected at compile time.
    Auto,
    /// Request Direct3D 12.
    D3d12,
    /// Request the Vulkan backend.
    Vulkan,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
/// Named set of initial rendering options.
pub enum QualityPreset {
    #[default]
    /// Default profile with 2048-texel shadows and four samples per pixel.
    High,
    /// Four samples per pixel with smaller shadows and light budgets than High.
    Medium,
    /// Single-sample rendering with HDR and bloom disabled.
    Low,
    /// High with a 4096-texel shadow map and GTAO. Never chosen automatically, and
    /// not in the stock Video page's cycle: a game offers it in its own settings.
    Ultra,
    /// Phone and tablet quality: the renderer's
    /// [`Preset::Mobile`](crate::render::Preset::Mobile) values, chosen automatically on a
    /// mobile device and selectable like any other preset.
    Mobile,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Individual scene rendering options initialized by a quality preset.
pub struct Quality {
    /// Shadow map dimension in texels, at least eight.
    pub shadow_size: u32,
    /// Values of three or greater enable soft shadows in the render profile.
    pub shadow_filter: u8,
    /// Request one or four samples per pixel. Four selects the High render profile only
    /// with HDR enabled outside the Mobile preset.
    pub msaa: u32,
    /// Request HDR with four samples per pixel. A single sample still selects Medium
    /// unless the Mobile preset overrides profile selection.
    pub hdr: bool,
    /// Enable a glow pass for bright highlights.
    pub bloom: bool,
    /// None inherits the scene's algorithm and bounce settings.
    pub ao: Option<crate::render::Ao>,
    /// Overrides scene bounce only when `ao` is `Some(Ao::Gtao)`.
    pub ssgi: bool,
    /// Requested point light budget.
    pub point_lights: u32,
    /// Stored particle count preference. The client render profile does not enforce it.
    pub particles: u32,
    /// Ordered minimum and maximum render scale, each from 0.5 to 1.0.
    pub scale_range: [f32; 2],
}

impl Default for Quality {
    fn default() -> Self {
        QualityPreset::default().quality()
    }
}

impl QualityPreset {
    /// Expand the preset into independently editable rendering options.
    pub fn quality(self) -> Quality {
        match self {
            Self::Ultra => Quality {
                shadow_size: 4096,
                ao: Some(crate::render::Ao::Gtao),
                particles: 65536,
                ..Self::High.quality()
            },
            Self::High => Quality {
                shadow_size: 2048,
                shadow_filter: 3,
                msaa: 4,
                hdr: true,
                bloom: true,
                ao: None,
                ssgi: false,
                point_lights: 32,
                particles: 32768,
                scale_range: [0.6, 1.0],
            },
            Self::Medium => Quality {
                shadow_size: 1024,
                point_lights: 16,
                particles: 16384,
                scale_range: [0.5, 1.0],
                ..Self::High.quality()
            },
            Self::Low => Quality {
                shadow_filter: 2,
                msaa: 1,
                hdr: false,
                bloom: false,
                point_lights: 8,
                particles: 8192,
                ..Self::Medium.quality()
            },
            Self::Mobile => Quality {
                shadow_size: 512,
                shadow_filter: 1,
                msaa: 1,
                hdr: false,
                bloom: false,
                point_lights: 4,
                particles: 4096,
                ..Self::Medium.quality()
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
/// Requested display mode in pixels with an optional frequency.
pub struct Resolution {
    /// Positive horizontal pixel count.
    pub width: u32,
    /// Positive vertical pixel count.
    pub height: u32,
    /// Optional positive refresh frequency in thousandths of a hertz.
    pub refresh_millihz: Option<u32>,
}

impl Default for Resolution {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            refresh_millihz: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "SavedDisplay")]
/// Requested window, presentation and scene quality preferences.
///
/// While the game runs, the output, window mode and resolution are the ones in use. When the shell
/// has to use others than the player chose, for example because a monitor is missing, a save still
/// writes what the player chose.
pub struct DisplaySettings {
    /// Graphics API preference at device startup.
    pub backend: Backend,
    /// Choose a normal window or fullscreen mode.
    pub window_mode: WindowMode,
    /// Output index in `DisplayStatus::outputs`; `None` follows the window.
    pub monitor: Option<usize>,
    /// The chosen output's name, recorded by the shell to find it again after outputs reorder.
    pub monitor_name: Option<String>,
    /// Requested pixel dimensions and optional refresh rate.
    pub resolution: Option<Resolution>,
    /// Swapchain presentation and synchronization preference.
    pub present_mode: PresentMode,
    /// Frames per second to cap drawing at, or `None` for no cap. A phone or tablet starts at
    /// [`MOBILE_FRAME_CAP`](crate::mobile::MOBILE_FRAME_CAP); a desktop starts uncapped. The browser honours it by skipping animation frames, never by sleeping.
    pub frame_cap: Option<u32>,
    /// On a phone or tablet, draw at 30 frames per second while the device is hot, in battery
    /// saver or unable to hold `frame_cap`. On by default there; a desktop ignores it. A browser
    /// reports neither heat nor battery saver, so there only the measured rate counts.
    #[serde(skip_serializing_if = "desktop_default")]
    pub frame_cap_auto: bool,
    /// On native platforms, cap unfocused windows at 30 FPS or the configured cap, whichever is lower.
    pub cap_unfocused: bool,
    /// Desired maximum queued frame latency, one or two frames.
    pub frame_latency: u32,
    /// Optional scene resolution multiplier from 0.5 through 1.0, clamped to the quality range.
    pub render_scale: Option<f32>,
    /// Default scale before clamping is 1.0 for High and Low, 0.85 for Medium and 0.7 for
    /// Mobile. Mobile also forces the mobile render profile.
    pub preset: QualityPreset,
    /// Individual rendering options, which may override the preset.
    pub quality: Quality,
}

// Keep an omitted block distinct from a partial block, which uses Quality's
// own field defaults. Settings::parse_with handles legacy saves separately.
#[derive(Deserialize)]
#[serde(default, rename = "DisplaySettings")]
struct SavedDisplay {
    backend: Backend,
    window_mode: WindowMode,
    monitor: Option<usize>,
    monitor_name: Option<String>,
    resolution: Option<Resolution>,
    present_mode: PresentMode,
    frame_cap: Option<u32>,
    frame_cap_auto: bool,
    cap_unfocused: bool,
    frame_latency: u32,
    render_scale: Option<f32>,
    preset: QualityPreset,
    #[serde(deserialize_with = "present_quality")]
    quality: Option<Quality>,
}

fn present_quality<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Quality>, D::Error> {
    Quality::deserialize(d).map(Some)
}

impl Default for SavedDisplay {
    fn default() -> Self {
        use crate::platform::{Desktop, Platform};
        let deck = Desktop.is_steam_deck();
        let mobile = crate::mobile::detect();
        let preset = if mobile {
            QualityPreset::Mobile
        } else if cfg!(all(target_arch = "wasm32", feature = "webgl2")) {
            QualityPreset::Low
        } else if cfg!(target_arch = "wasm32") || deck {
            QualityPreset::Medium
        } else {
            QualityPreset::High
        };
        Self {
            backend: Backend::Auto,
            window_mode: WindowMode::default(),
            monitor: None,
            monitor_name: None,
            resolution: deck.then_some(Resolution {
                width: 1280,
                height: 800,
                refresh_millihz: Some(60_000),
            }),
            present_mode: PresentMode::default(),
            frame_cap: mobile.then_some(crate::mobile::MOBILE_FRAME_CAP),
            frame_cap_auto: mobile,
            cap_unfocused: true,
            frame_latency: 1,
            render_scale: None,
            preset,
            quality: None,
        }
    }
}

impl From<SavedDisplay> for DisplaySettings {
    fn from(saved: SavedDisplay) -> Self {
        Self {
            backend: saved.backend,
            window_mode: saved.window_mode,
            monitor: saved.monitor,
            monitor_name: saved.monitor_name,
            resolution: saved.resolution,
            present_mode: saved.present_mode,
            frame_cap: saved.frame_cap,
            frame_cap_auto: saved.frame_cap_auto,
            cap_unfocused: saved.cap_unfocused,
            frame_latency: saved.frame_latency,
            render_scale: saved.render_scale,
            preset: saved.preset,
            quality: saved.quality.unwrap_or_else(|| saved.preset.quality()),
        }
    }
}

impl Default for DisplaySettings {
    fn default() -> Self {
        SavedDisplay::default().into()
    }
}

// Phones always save the switch: a file without it was written when they started at 30.
fn desktop_default(auto: &bool) -> bool {
    !auto && !crate::mobile::detect()
}

fn raise_old_phone_cap(display: &serde_json::Value, target: &mut DisplaySettings) {
    if display.get("frame_cap_auto").is_none()
        && target.frame_cap == Some(crate::mobile::MOBILE_LOW_FRAME_CAP)
    {
        target.frame_cap = Some(crate::mobile::MOBILE_FRAME_CAP);
    }
}

impl DisplaySettings {
    /// Select a baseline and replace all individual quality values with its defaults.
    /// A Video manual scale returns to Auto.
    pub fn set_preset(&mut self, preset: QualityPreset) {
        if self.quality.scale_range[1] > 1. {
            self.render_scale = None;
        }
        self.preset = preset;
        self.quality = preset.quality();
    }

    pub(crate) fn render_profile(&self) -> (crate::render::Preset, crate::render::RenderQuality) {
        use crate::render::{Preset, RenderQuality};
        let quality = self.quality;
        let preset = if self.preset == QualityPreset::Mobile {
            Preset::Mobile
        } else if quality.hdr && quality.msaa == 4 {
            Preset::High
        } else {
            Preset::Medium
        };
        (
            preset,
            RenderQuality {
                shadow_size: quality.shadow_size,
                soft_shadows: quality.shadow_filter >= 3,
                point_lights: quality.point_lights as usize,
                bloom: quality.bloom,
                ao: quality.ao,
                ssgi: quality.ssgi,
            },
        )
    }

    /// Whether the renderer of `other` can draw this. The budget of point lights is the only
    /// part of the profile that a finished renderer can change.
    pub(crate) fn same_renderer(&self, other: &Self) -> bool {
        let fixed = |display: &Self| {
            let (preset, mut quality) = display.render_profile();
            quality.point_lights = 0;
            (preset, quality)
        };
        fixed(self) == fixed(other)
    }

    pub(crate) fn render_scale(&self) -> f32 {
        self.scale_with_ceiling(2.0)
    }

    pub(crate) fn legacy_scale(&self) -> f32 {
        self.scale_with_ceiling(1.0)
    }

    fn scale_with_ceiling(&self, ceiling: f32) -> f32 {
        // UI hooks can edit settings before the shell validates and applies them.
        let [min, max] = if valid_scale_range(self.quality.scale_range, ceiling) {
            self.quality.scale_range
        } else {
            self.preset.quality().scale_range
        };
        let default = match self.preset {
            QualityPreset::Ultra | QualityPreset::High | QualityPreset::Low => 1.0,
            QualityPreset::Medium => 0.85,
            QualityPreset::Mobile => crate::render::Preset::Mobile.scale(),
        };
        self.render_scale
            .filter(|scale| scale.is_finite())
            .unwrap_or(default)
            .clamp(min, max)
    }

    /// Check display preferences, including a frame cap of 1 to 1,000 Hz when set.
    ///
    /// # Errors
    ///
    /// Rejects invalid dimensions, refresh rates, frame caps, scale ranges, shadow sizes or sample
    /// counts, frame latency outside `1..=2` and render scale outside `0.5..=1.0`.
    pub fn validate(&self) -> Result<(), Error> {
        self.validate_submission(false)
    }

    pub(crate) fn same_scale(&self, other: &Self) -> bool {
        self.render_scale == other.render_scale
            && self.quality.scale_range == other.quality.scale_range
    }

    pub(crate) fn validate_submission(&self, video: bool) -> Result<(), Error> {
        let ceiling = if video { 2.0 } else { 1.0 };
        if self.quality.shadow_size < 8
            || !matches!(self.quality.msaa, 1 | 4)
            || !(1..=2).contains(&self.frame_latency)
            || self.frame_cap.is_some_and(|hz| !(1..=1_000).contains(&hz))
            || self
                .resolution
                .is_some_and(|r| r.width == 0 || r.height == 0 || r.refresh_millihz == Some(0))
            || self
                .render_scale
                .is_some_and(|scale| !(0.5..=ceiling).contains(&scale))
            || !valid_scale_range(self.quality.scale_range, ceiling)
        {
            return Err("invalid display settings".into());
        }
        Ok(())
    }
}

fn valid_scale_range([min, max]: [f32; 2], ceiling: f32) -> bool {
    (0.5..=1.0).contains(&min) && (min..=ceiling).contains(&max)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Mixer gains and focus policy saved with the game.
pub struct AudioSettings {
    /// Overall gain from zero to one.
    pub master: f32,
    /// Music bus gain from zero to one.
    pub music: f32,
    /// Sound effect bus gain from zero to one.
    pub sfx: f32,
    /// Voice bus gain from zero to one.
    pub voice: f32,
    /// Interface sound gain from zero to one.
    pub ui: f32,
    /// Silence output while the window lacks focus.
    pub mute_unfocused: bool,
}

impl AudioSettings {
    pub(crate) fn volumes(&self) -> crate::audio::BusVolumes {
        crate::audio::BusVolumes {
            master: self.master,
            music: self.music,
            sfx: self.sfx,
            ui: self.ui,
            voice: self.voice,
        }
    }
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            master: 1.0,
            music: 1.0,
            sfx: 1.0,
            voice: 1.0,
            ui: 1.0,
            mute_unfocused: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Legacy override for one action binding.
pub struct SavedBinding {
    /// Context that must exist to apply this override. The action is looked up independently by name.
    pub context: String,
    /// Name of the action to rebind.
    pub action: String,
    /// Zero-based slot to replace, or the current binding count to append a binding.
    pub slot: u8,
    /// Replacement control mapping.
    pub binding: Binding,
}

impl Default for SavedBinding {
    fn default() -> Self {
        Self {
            context: String::new(),
            action: String::new(),
            slot: 0,
            binding: Binding {
                device: DeviceClass::KeyboardMouse,
                control: String::new(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Saved action remapping and analog stick thresholds.
pub struct InputSettings {
    /// Legacy per-slot replacements used when overrides are absent.
    pub bindings: Vec<SavedBinding>,
    /// Binding configuration taking precedence over legacy replacements.
    pub overrides: Option<BindingSettings>,
    /// Inner dead zone radius, at least zero and below the outer threshold.
    pub stick_inner: f32,
    /// Full deflection threshold above the inner radius and at most one.
    pub stick_outer: f32,
}

impl Default for InputSettings {
    fn default() -> Self {
        Self {
            bindings: Vec::new(),
            overrides: None,
            stick_inner: 0.15,
            stick_outer: 0.95,
        }
    }
}

impl InputSettings {
    pub(crate) fn apply(&self, input: &mut Input) -> Vec<BindingWarning> {
        if let Some(mut overrides) = self.overrides.clone() {
            loop {
                match input.load_settings(|| Ok(Some(overrides.clone()))) {
                    Ok(warnings) => {
                        for warning in &warnings {
                            crate::shell::warn(&format!(
                                "dropped saved binding {} for {}: {}",
                                warning.binding.control, warning.action, warning.conflict
                            ));
                        }
                        return warnings;
                    }
                    Err(error) => log::warn!("could not apply saved input settings: {error}"),
                }
                // Dead zones out of range must not cost the player the bindings.
                if overrides.deadzones.take().is_none() {
                    return Vec::new();
                }
            }
        }
        // The original settings format stores individual replacement slots.
        for entry in &self.bindings {
            if input.context(&entry.context).is_some()
                && let Err(error) = input.rebind(
                    input.action(&entry.action),
                    entry.slot,
                    entry.binding.clone(),
                )
            {
                log::warn!(
                    "could not apply saved binding for {}: {error}",
                    entry.action
                );
            }
        }
        if (self.stick_inner, self.stick_outer) != (0.15, 0.95) {
            let stick = DeadZone {
                inner: self.stick_inner,
                outer: self.stick_outer,
            };
            let mut zones = input.deadzones();
            zones.left_stick = stick;
            zones.right_stick = stick;
            if let Err(error) = input.set_deadzones(zones) {
                log::warn!("could not apply saved deadzones: {error}");
            }
        }
        Vec::new()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Preferences for interface size and localization.
pub struct UiSettings {
    /// Positive finite multiplier for interface dimensions.
    pub scale: f32,
    /// Nonempty identifier for the desired language.
    pub language: String,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            scale: 1.0,
            language: "en".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Preferences for reducing motion and bright visual feedback.
pub struct AccessibilitySettings {
    /// Request reduced movement in presentation effects.
    pub reduce_motion: bool,
    /// Camera shake strength from zero to one.
    pub screen_shake: ScreenShake,
    /// Flash strength multiplier from zero to one.
    pub flash_intensity: f32,
}

pub use amper_ui::ScreenShake;

fn shake_default(reduced: bool) -> ScreenShake {
    if reduced {
        ScreenShake::Off
    } else {
        ScreenShake::Full
    }
}

/// The system preference for motion in visual effects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionPreference {
    /// The system requests less motion.
    Reduce,
    /// The system reports no preference.
    NoPreference,
    /// The preference is unavailable or the query failed.
    Unknown,
}

/// Read the system preference without loading or creating player settings.
/// On Linux the first query is cached for the process.
pub fn reduced_motion() -> MotionPreference {
    match query_reduced_motion() {
        Some(true) => MotionPreference::Reduce,
        Some(false) => MotionPreference::NoPreference,
        None => MotionPreference::Unknown,
    }
}

fn query_reduced_motion() -> Option<bool> {
    #[cfg(target_arch = "wasm32")]
    {
        let window = web_sys::window()?;
        for (query, reduced) in [
            ("(prefers-reduced-motion: reduce)", true),
            ("(prefers-reduced-motion: no-preference)", false),
        ] {
            if window.match_media(query).ok()??.matches() {
                return Some(reduced);
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        Some(objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion())
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
        };
        let mut enabled = 1i32;
        // SAFETY: the query writes one BOOL to this live, aligned buffer.
        #[allow(unsafe_code)]
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                std::ptr::addr_of_mut!(enabled).cast(),
                0,
            )
        };
        (ok != 0).then_some(enabled == 0)
    }
    #[cfg(target_os = "linux")]
    {
        static REDUCED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
        *REDUCED.get_or_init(|| {
            let output = std::process::Command::new("timeout")
                .args([
                    "0.3",
                    "gsettings",
                    "get",
                    "org.gnome.desktop.interface",
                    "enable-animations",
                ])
                .output()
                .ok()?;
            match output.stdout.as_slice() {
                b"false\n" if output.status.success() => Some(true),
                b"true\n" if output.status.success() => Some(false),
                _ => None,
            }
        })
    }
    #[cfg(not(any(
        target_arch = "wasm32",
        target_os = "linux",
        target_os = "macos",
        target_os = "windows"
    )))]
    {
        None
    }
}

#[test]
fn shake_preferences() {
    use ScreenShake::*;
    assert_eq!(shake_default(true), Off);
    assert_eq!(shake_default(false), Full);
    for (old, level, saved) in [
        (0., Off, 0.),
        (0.2, Low, 0.5),
        (0.5, Low, 0.5),
        (0.6, Full, 1.),
    ] {
        let data = serde_json::json!({"accessibility":{"screen_shake":old}});
        let s = Settings::parse(&data.to_string()).unwrap();
        assert_eq!(s.accessibility.screen_shake, level);
        assert_eq!(
            serde_json::to_value(s).unwrap()["accessibility"]["screen_shake"],
            saved
        );
    }
}

impl Default for AccessibilitySettings {
    fn default() -> Self {
        Self::from_motion_preference(reduced_motion())
    }
}

impl AccessibilitySettings {
    fn from_motion_preference(preference: MotionPreference) -> Self {
        let reduce_motion = preference == MotionPreference::Reduce;
        Self {
            reduce_motion,
            screen_shake: shake_default(reduce_motion),
            flash_intensity: 1.0,
        }
    }
}

#[test]
fn system_motion_sets_both_first_run_defaults() {
    use MotionPreference::*;
    for (preference, reduced, shake) in [
        (Reduce, true, ScreenShake::Off),
        (NoPreference, false, ScreenShake::Full),
        (Unknown, false, ScreenShake::Full),
    ] {
        let settings = AccessibilitySettings::from_motion_preference(preference);
        assert_eq!(
            (settings.reduce_motion, settings.screen_shake),
            (reduced, shake)
        );
    }
}

impl Settings {
    /// Read preferences for the game key, using defaults if no file exists.
    ///
    /// # Errors
    ///
    /// Reports invalid keys, storage failures and unreadable settings documents.
    pub fn load(key: &str) -> Result<Self, Error> {
        Self::load_with(key, |_, _| {})
    }

    /// Run the game's migration on the original document and the decoded preferences.
    /// A missing file returns defaults. Migrations should be idempotent across saves.
    pub fn load_with(
        key: &str,
        migrate: impl FnOnce(&serde_json::Value, &mut Self),
    ) -> Result<Self, Error> {
        let Some(data) = read(key, true)? else {
            return Ok(Self::default());
        };
        Self::parse_with(&data, migrate)
    }

    /// Load settings and report whether the save specified a preset or quality override
    /// or migration changed either one.
    pub(crate) fn load_for_window(
        key: &str,
        migrate: impl FnOnce(&serde_json::Value, &mut Self),
    ) -> Result<(Self, bool), Error> {
        let mut saved = false;
        let settings = Self::load_with(key, |raw, settings| {
            saved = saved_display(raw);
            let before = (settings.display.preset, settings.display.quality);
            migrate(raw, settings);
            saved |= before != (settings.display.preset, settings.display.quality);
        })?;
        Ok((settings, saved))
    }

    #[cfg(test)]
    pub(crate) fn parse(data: &str) -> Result<Self, Error> {
        Self::parse_with(data, |_, _| {})
    }

    fn parse_with(
        data: &str,
        migrate: impl FnOnce(&serde_json::Value, &mut Self),
    ) -> Result<Self, Error> {
        let values: serde_json::Value = serde_json::from_str(data)?;
        if !values.is_object() {
            return Err("settings must be a JSON object".into());
        }
        let mut settings = Self::default();
        // Deserialize fields independently so one stale enum or malformed value does
        // not discard unrelated preferences. Missing fields retain their defaults.
        macro_rules! field {
            ($source:expr, $target:expr, $name:ident) => {
                field!($source, $target, $name, |_| true);
            };
            ($source:expr, $target:expr, $name:ident, $valid:expr) => {
                if let Some(value) = $source.get(stringify!($name)).and_then(parse_field)
                    && ($valid)(&value)
                {
                    $target.$name = value;
                }
            };
        }
        let ratio = |value: &f32| (0.0..=1.0).contains(value);
        let display = &values["display"];
        let video = display["video"].as_u64() == Some(1);
        let scale_ceiling = if video { 2.0 } else { 1.0 };
        let target = &mut settings.display;
        field!(display, target, backend);
        field!(display, target, window_mode);
        field!(display, target, monitor);
        field!(display, target, monitor_name);
        field!(display, target, present_mode);
        field!(display, target, frame_cap, |v: &Option<u32>| v
            .is_none_or(|v| (1..=1_000).contains(&v)));
        field!(display, target, frame_cap_auto);
        if crate::mobile::detect() {
            raise_old_phone_cap(display, target);
        }
        field!(display, target, cap_unfocused);
        field!(display, target, frame_latency, |v| (1..=2).contains(v));
        field!(display, target, render_scale, |v: &Option<f32>| v
            .is_none_or(|v| (0.5..=scale_ceiling).contains(&v)));
        field!(display, target, preset);
        target.quality = target.preset.quality();
        let resolution = &display["resolution"];
        if resolution.is_null() && display.get("resolution").is_some() {
            target.resolution = None;
        } else if resolution.is_object() {
            let mut mode = target.resolution.unwrap_or_default();
            field!(resolution, mode, width, |v: &u32| *v > 0);
            field!(resolution, mode, height, |v: &u32| *v > 0);
            field!(resolution, mode, refresh_millihz, |v: &Option<u32>| *v
                != Some(0));
            target.resolution = Some(mode);
        }
        let quality = &display["quality"];
        let target = &mut target.quality;
        field!(quality, target, shadow_size, |v: &u32| *v >= 8);
        field!(quality, target, shadow_filter);
        field!(quality, target, msaa, |v: &u32| matches!(v, 1 | 4));
        field!(quality, target, hdr);
        field!(quality, target, bloom);
        // Released clients serialized these fields but did not apply them.
        if video {
            field!(quality, target, ao);
            field!(quality, target, ssgi);
        }
        field!(quality, target, point_lights);
        field!(quality, target, particles);
        if let Some(range) = quality
            .get("scale_range")
            .and_then(|v| v.as_array())
            .filter(|v| v.len() == 2)
        {
            let min = parse_field(&range[0]).filter(|v| (0.5..=1.0).contains(v));
            let max = parse_field(&range[1]).filter(|v| (0.5..=scale_ceiling).contains(v));
            if let (Some(min), Some(max)) = (min, max)
                && min <= max
            {
                target.scale_range = [min, max];
            } else if let Some(min) = min {
                target.scale_range = [min, target.scale_range[1].max(min)];
            } else if let Some(max) = max {
                target.scale_range = [target.scale_range[0].min(max), max];
            }
        }

        let audio = &values["audio"];
        let target = &mut settings.audio;
        field!(audio, target, master, ratio);
        field!(audio, target, music, ratio);
        field!(audio, target, sfx, ratio);
        field!(audio, target, voice, ratio);
        field!(audio, target, ui, ratio);
        field!(audio, target, mute_unfocused);

        let input = &values["input"];
        let target = &mut settings.input;
        let inner = input
            .get("stick_inner")
            .and_then(parse_field)
            .filter(|v| (0.0..1.0).contains(v));
        let outer = input
            .get("stick_outer")
            .and_then(parse_field)
            .filter(|v| (0.0..=1.0).contains(v) && *v > 0.0);
        match (inner, outer) {
            (Some(inner), Some(outer)) if inner < outer => {
                target.stick_inner = inner;
                target.stick_outer = outer;
            }
            (Some(inner), _) => {
                target.stick_inner = inner;
                if inner >= target.stick_outer {
                    target.stick_outer = 1.0;
                }
            }
            (None, Some(outer)) => {
                target.stick_outer = outer;
                if target.stick_inner >= outer {
                    target.stick_inner = 0.0;
                }
            }
            _ => {}
        }
        field!(input, target, overrides);
        if let Some(bindings) = input["bindings"].as_array() {
            target.bindings = bindings
                .iter()
                .filter_map(parse_field::<SavedBinding>)
                .filter(|binding| {
                    !binding.context.is_empty()
                        && !binding.action.is_empty()
                        && !binding.binding.control.is_empty()
                })
                .collect();
        }

        let ui = &values["ui"];
        let target = &mut settings.ui;
        field!(ui, target, scale, |v: &f32| v.is_finite() && *v > 0.0);
        field!(ui, target, language, |v: &String| !v.is_empty());
        let accessibility = &values["accessibility"];
        let target = &mut settings.accessibility;
        field!(accessibility, target, reduce_motion);
        field!(accessibility, target, screen_shake);
        field!(accessibility, target, flash_intensity, ratio);
        field!(values, settings, game);
        #[cfg(not(target_arch = "wasm32"))]
        field!(values, settings, disable_pipeline_cache);
        migrate(&values, &mut settings);
        Ok(settings)
    }

    /// Validate and persist preferences as formatted JSON for the game key.
    ///
    /// Save the live settings handed to your callback. Saving an older clone
    /// overwrites newer choices, including a display the player has since kept.
    /// An ordinary save preserves an existing Video marker. Only keeping a
    /// changed draft from the Video page creates the marker in an unmarked file.
    ///
    /// # Errors
    ///
    /// Reports invalid settings, key, serialization or storage failures.
    pub fn save(&self, key: &str) -> Result<(), Error> {
        let previous = read(key, false).ok().flatten();
        let marked = previous.as_deref().is_some_and(Self::video_marked);
        // An ordinary save can preserve an existing Video choice, but cannot
        // submit a different extended scale just because the key is marked.
        if marked
            && !WindowSession::leaves_quality(key, &self.display)
            && self.display.validate().is_err()
            && let Some(data) = previous
        {
            let saved = Self::parse_with(&data, |_, _| {})?.display;
            if !saved.same_scale(&self.display) {
                self.display.validate()?;
            }
        }
        self.persist(key, marked)
    }

    fn video_marked(data: &str) -> bool {
        serde_json::from_str::<serde_json::Value>(data)
            .is_ok_and(|value| value["display"]["video"].as_u64() == Some(1))
    }

    // A game callback may have saved a different preset during its countdown.
    // The shell already validated the confirmed scale, even if the file now differs.
    pub(crate) fn save_confirmed(&self, key: &str, video_kept: bool) -> Result<(), Error> {
        let marked = video_kept
            || read(key, false)
                .ok()
                .flatten()
                .as_deref()
                .is_some_and(Self::video_marked);
        self.persist(key, marked)
    }

    fn persist(&self, key: &str, marked: bool) -> Result<(), Error> {
        let Some(window) = WindowSession::active().filter(|w| w.borrow().key == key) else {
            return write(key, &self.encode(marked)?);
        };
        let mut saved = self.clone();
        saved.display = window.borrow().confirmed.chosen_display(&self.display);
        let text = if WindowSession::leaves_quality(key, &self.display) {
            saved.encode_without_quality()?
        } else {
            saved.encode(marked)?
        };
        write(key, &text)?;
        window.borrow_mut().confirmed.saved(&self.display);
        Ok(())
    }

    fn encode(&self, marked: bool) -> Result<String, Error> {
        self.validate_submission(marked)?;
        if !marked {
            return Ok(serde_json::to_string_pretty(self)?);
        }
        let mut document = serde_json::to_value(self)?;
        document["display"]["video"] = 1.into();
        Ok(serde_json::to_string_pretty(&document)?)
    }

    /// What a save leaves out stays as it is in the file.
    fn encode_without_quality(&self) -> Result<String, Error> {
        self.validate_submission(true)?;
        // Through text, which keeps the short form of the numbers.
        let mut document: serde_json::Value = serde_json::from_str(&serde_json::to_string(self)?)?;
        if let Some(display) = document["display"].as_object_mut() {
            for field in ["preset", "quality", "render_scale"] {
                display.remove(field);
            }
        }
        Ok(serde_json::to_string_pretty(&document)?)
    }

    /// The quality in the file, or the one a missing or unreadable file stands for.
    pub(crate) fn stored_quality(key: &str) -> Profile {
        Self::quality_in(read(key, false).ok().flatten().as_deref())
    }

    fn quality_in(data: Option<&str>) -> Profile {
        let settings = data.and_then(|data| Self::parse_with(data, |_, _| {}).ok());
        Profile::of(&settings.unwrap_or_default().display)
    }

    /// Replaces the quality in the file and nothing else. False when the file has another one
    /// than `stored` by now, which then stays.
    pub(crate) fn save_quality(
        key: &str,
        stored: &Profile,
        profile: &Profile,
    ) -> Result<bool, Error> {
        let data = read(key, false)?;
        Self::save_quality_after_read(key, stored, profile, data)
    }

    fn save_quality_after_read(
        key: &str,
        stored: &Profile,
        profile: &Profile,
        data: Option<String>,
    ) -> Result<bool, Error> {
        use serde_json::Value;
        if Self::quality_in(data.as_deref()) != *stored {
            return Ok(false);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let path = settings_path(key)?;
        #[cfg(not(target_arch = "wasm32"))]
        let _guard = lock_settings(&path)?;
        #[cfg(not(target_arch = "wasm32"))]
        let data = read(key, false)?;
        #[cfg(not(target_arch = "wasm32"))]
        if Self::quality_in(data.as_deref()) != *stored {
            return Ok(false);
        }
        let mut document = data
            .and_then(|data| serde_json::from_str(&data).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| serde_json::json!({}));
        let display = &mut document["display"];
        if !display.is_object() {
            *display = serde_json::json!({});
        }
        let quality: Value = serde_json::from_str(&serde_json::to_string(profile)?)?;
        for field in ["preset", "quality", "render_scale"] {
            display[field] = quality[field].clone();
        }
        if profile.needs_video() {
            display["video"] = 1.into();
        }
        // The write brings back unknown fields inside `quality`.
        let value = serde_json::to_string_pretty(&document)?;
        #[cfg(not(target_arch = "wasm32"))]
        write_locked(&path, &value, None)?;
        #[cfg(target_arch = "wasm32")]
        write(key, &value)?;
        Ok(true)
    }

    /// Check display, audio, accessibility, input and interface values together.
    ///
    /// # Errors
    ///
    /// Rejects invalid display settings, gains, intensity ratios, stick thresholds, scale or
    /// language.
    pub fn validate(&self) -> Result<(), Error> {
        self.validate_submission(false)
    }

    fn validate_submission(&self, video: bool) -> Result<(), Error> {
        self.display.validate_submission(video)?;
        let audio = &self.audio;
        if [
            audio.master,
            audio.music,
            audio.sfx,
            audio.voice,
            audio.ui,
            self.accessibility.flash_intensity,
        ]
        .into_iter()
        .any(|x| !(0.0..=1.0).contains(&x))
            || !(0.0..self.input.stick_outer).contains(&self.input.stick_inner)
            || !(0.0..=1.0).contains(&self.input.stick_outer)
            || !self.ui.scale.is_finite()
            || self.ui.scale <= 0.0
            || self.ui.language.is_empty()
        {
            return Err("invalid settings values".into());
        }
        Ok(())
    }
}

fn preserve_unknown_fields(previous: &str, current: &str) -> Result<String, Error> {
    use serde_json::Value;
    fn merge(old: &mut Value, new: Value) {
        match (old, new) {
            (Value::Object(old), Value::Object(new)) => {
                for (key, value) in new {
                    merge(old.entry(key).or_insert(Value::Null), value);
                }
            }
            (old, new) => *old = new,
        }
    }

    let Ok(mut old @ Value::Object(_)) = serde_json::from_str(previous) else {
        return Ok(current.into());
    };
    if let Some(input) = old.get_mut("input").and_then(Value::as_object_mut) {
        // Binding overrides are a complete snapshot of changed actions.
        input.remove("overrides");
    }
    old.as_object_mut().expect("settings object").remove("game");
    merge(&mut old, serde_json::from_str(current)?);
    Ok(serde_json::to_string_pretty(&old)?)
}

/// Where a save keeps the settings it replaces. Settings [`Settings::load`] cannot read are
/// kept apart as `bad`: later saves replace `bak` and never touch them.
fn backup_suffix(previous: &str) -> &'static str {
    match serde_json::from_str(previous) {
        Ok(serde_json::Value::Object(_)) => "bak",
        _ => "bad",
    }
}

fn saved_display(raw: &serde_json::Value) -> bool {
    let display = &raw["display"];
    parse_field::<QualityPreset>(&display["preset"]).is_some()
        || display["quality"]
            .as_object()
            .is_some_and(|fields| !fields.is_empty())
}

fn parse_field<T: serde::de::DeserializeOwned>(value: &serde_json::Value) -> Option<T> {
    T::deserialize(value).ok()
}

pub(crate) fn valid_key(key: &str) -> Result<&str, Error> {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Ok(key)
    } else {
        Err("settings key must contain only letters, numbers, hyphens and underscores".into())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
thread_local! {
    pub(crate) static TEST_CONFIG: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(not(target_arch = "wasm32"))]
fn settings_path(key: &str) -> Result<std::path::PathBuf, Error> {
    let key = valid_key(key)?;
    #[cfg(test)]
    if let Some(dir) = TEST_CONFIG.with_borrow(Clone::clone) {
        return Ok(dir.join(key).join("settings.json"));
    }
    let config = config_dir().ok_or("no platform configuration directory")?;
    Ok(config.join(key).join("settings.json"))
}

/// The environment variable that moves every player file Amper writes into one folder.
///
/// A boot check or a benchmark sets it to a throwaway folder so the player's own settings,
/// pipeline cache and saves stay untouched. On Windows the platform folders come from the
/// shell and ignore `APPDATA` and `LOCALAPPDATA`, so those variables cannot do this.
pub const PROFILE_DIR_ENV: &str = "AMPER_PROFILE_DIR";

#[cfg(not(target_arch = "wasm32"))]
fn profile_dir(sub: &str) -> Option<std::path::PathBuf> {
    std::env::var_os(PROFILE_DIR_ENV)
        .filter(|dir| !dir.is_empty())
        .map(|dir| std::path::PathBuf::from(dir).join(sub))
}

/// The folder for a game's settings and other roaming player files: `config` under
/// [`PROFILE_DIR_ENV`] when it is set, otherwise the platform configuration folder.
/// Games should use this, not `dirs::config_dir`, for their own files.
#[cfg(not(target_arch = "wasm32"))]
pub fn config_dir() -> Option<std::path::PathBuf> {
    if let Some(dir) = profile_dir("config") {
        return Some(dir);
    }
    #[cfg(target_os = "android")]
    return crate::app::ANDROID_FILES_DIR.get().cloned();
    #[cfg(not(target_os = "android"))]
    dirs::config_dir()
}

/// The folder for logs and other machine-local player files: `local` under
/// [`PROFILE_DIR_ENV`] when it is set, otherwise the platform local data folder. On iOS and
/// Android that folder is in the player's backup. Put what can be made again in [`cache_dir`].
/// Games should use this, not `dirs::data_local_dir`, for their own files.
#[cfg(not(target_arch = "wasm32"))]
pub fn data_local_dir() -> Option<std::path::PathBuf> {
    if let Some(dir) = profile_dir("local") {
        return Some(dir);
    }
    #[cfg(target_os = "android")]
    return crate::app::ANDROID_FILES_DIR.get().cloned();
    #[cfg(not(target_os = "android"))]
    dirs::data_local_dir()
}

/// The folder for files the engine or a game can make again, such as the pipeline cache. On iOS
/// it is the app's `Library/Caches`, which the system may empty. On Android it is the app's
/// private storage outside the player's backup: Android backs up nothing at all when the files in
/// the backup come to more than 25 MB, so a large cache beside the saves would keep them out as
/// well. Elsewhere it is [`data_local_dir`]. The folder may not exist yet.
#[cfg(not(target_arch = "wasm32"))]
pub fn cache_dir() -> Option<std::path::PathBuf> {
    if let Some(dir) = profile_dir("local") {
        return Some(dir);
    }
    #[cfg(target_os = "android")]
    return crate::app::ANDROID_FILES_DIR
        .get()
        .map(|files| beside_backup(files));
    #[cfg(target_os = "ios")]
    return dirs::cache_dir();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    data_local_dir()
}

/// Deletes the pipeline cache from `files`, the player's backup, where it lay up to 0.3.29.
#[cfg(target_os = "android")]
pub(crate) fn drop_backed_up_cache(files: &std::path::Path, key: &str) {
    if let Some(cache) = backed_up_cache(files, key, profile_dir("local").is_some()) {
        let _ = std::fs::remove_dir_all(cache);
    }
}

/// None with a `profile` of its own, since the player's files stay untouched then.
#[cfg(any(target_os = "android", all(test, not(target_arch = "wasm32"))))]
fn backed_up_cache(
    files: &std::path::Path,
    key: &str,
    profile: bool,
) -> Option<std::path::PathBuf> {
    let key = valid_key(key).ok().filter(|_| !profile)?;
    Some(files.join(key).join("pipeline-cache"))
}

/// What Android's `Context.getNoBackupFilesDir` names, from what `getFilesDir` does.
#[cfg(any(test, target_os = "android"))]
fn beside_backup(files: &std::path::Path) -> std::path::PathBuf {
    files.with_file_name("no_backup")
}

#[cfg(not(target_arch = "wasm32"))]
fn read(key: &str, repair: bool) -> Result<Option<String>, Error> {
    let path = settings_path(key)?;
    let data = match std::fs::read(&path) {
        Ok(value) => String::from_utf8(value),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // Save validation still needs the last valid Video profile if startup could not repair it.
    if !data
        .as_deref()
        .is_ok_and(|text| backup_suffix(text) == "bak")
        && let Ok(Some(backup)) = read_beside(key, "settings.json.bak")
        && backup_suffix(&backup) == "bak"
    {
        if repair {
            log::warn!("settings are damaged, using the save before them");
            let damaged = match &data {
                Ok(text) => text.as_bytes(),
                Err(error) => error.as_bytes(),
            };
            if let Err(error) = write_file_if(&path, &backup, Some(damaged)) {
                log::warn!("could not replace the damaged settings: {error}");
            }
        }
        return Ok(Some(backup));
    }
    Ok(Some(data?))
}

#[cfg(not(target_arch = "wasm32"))]
fn write(key: &str, value: &str) -> Result<(), Error> {
    write_file(&settings_path(key)?, value)
}

#[cfg(not(target_arch = "wasm32"))]
fn write_file(path: &std::path::Path, value: &str) -> Result<(), Error> {
    write_file_if(path, value, None)
}

#[cfg(not(target_arch = "wasm32"))]
fn write_file_if(path: &std::path::Path, value: &str, damaged: Option<&[u8]>) -> Result<(), Error> {
    let _guard = lock_settings(path)?;
    write_locked(path, value, damaged)
}

#[cfg(not(target_arch = "wasm32"))]
static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Keeps other threads, and other processes where the file system has locks, from writing.
#[cfg(not(target_arch = "wasm32"))]
struct SettingsLock {
    // Released before the threads' lock.
    _file: std::fs::File,
    _threads: std::sync::MutexGuard<'static, ()>,
}

// Keep a stable lock across atomic replacements of the settings file.
#[cfg(not(target_arch = "wasm32"))]
fn lock_settings(path: &std::path::Path) -> Result<SettingsLock, Error> {
    lock_settings_with(path, std::fs::File::try_lock)
}

#[cfg(not(target_arch = "wasm32"))]
fn lock_settings_with(
    path: &std::path::Path,
    try_lock: impl Fn(&std::fs::File) -> Result<(), std::fs::TryLockError>,
) -> Result<SettingsLock, Error> {
    let threads = WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::fs::create_dir_all(path.parent().expect("settings path has a parent"))?;
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("json.lock"))?;
    for _ in 0..200 {
        match try_lock(&file) {
            Ok(()) => {}
            // This file system has no locks; saving there works as long as one copy runs.
            // Linux says ENOLCK for some network drives.
            Err(std::fs::TryLockError::Error(error))
                if error.kind() == std::io::ErrorKind::Unsupported
                    || cfg!(target_os = "linux") && error.raw_os_error() == Some(37) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        return Ok(SettingsLock {
            _file: file,
            _threads: threads,
        });
    }
    Err("timed out waiting for the settings write lock".into())
}

#[cfg(not(target_arch = "wasm32"))]
fn write_locked(path: &std::path::Path, value: &str, damaged: Option<&[u8]>) -> Result<(), Error> {
    use std::{fs, io::ErrorKind};
    let previous = match fs::read(path) {
        Ok(bytes) if bytes == value.as_bytes() => return Ok(()),
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    // Another copy may have saved after we read the damaged file.
    if damaged.is_some() && previous.as_deref() != damaged {
        return Ok(());
    }
    if let Some(previous) = previous {
        let text = std::str::from_utf8(&previous).ok();
        let merged = text
            .map(|old| preserve_unknown_fields(old, value))
            .transpose()?;
        let value = merged.as_deref().unwrap_or(value);
        if previous == value.as_bytes() {
            return Ok(());
        }
        let suffix = text.map_or("bad", backup_suffix);
        replace_file(&path.with_extension(format!("json.{suffix}")), &previous)?;
        replace_file(path, value.as_bytes())
    } else {
        replace_file(path, value.as_bytes())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn replace_file(path: &std::path::Path, value: &[u8]) -> Result<(), Error> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let tmp = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = std::fs::File::create(&tmp)
        .and_then(|mut file| {
            std::io::Write::write_all(&mut file, value)?;
            // On the disk before it takes the old file's place, so a power cut leaves one of them.
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    Ok(result?)
}

/// Reads a small state file the shell keeps next to the settings.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_beside(key: &str, name: &str) -> Result<Option<String>, Error> {
    match std::fs::read_to_string(settings_path(key)?.with_file_name(name)) {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write_beside(key: &str, name: &str, value: &str) -> Result<(), Error> {
    let path = settings_path(key)?.with_file_name(name);
    std::fs::create_dir_all(path.parent().expect("settings path has a parent"))?;
    replace_file(&path, value.as_bytes())
}

#[cfg(target_arch = "wasm32")]
fn storage() -> Result<web_sys::Storage, Error> {
    web_sys::window()
        .ok_or("browser window unavailable")?
        .local_storage()
        .map_err(|error| format!("localStorage: {error:?}"))?
        .ok_or_else(|| "localStorage unavailable".into())
}

#[cfg(target_arch = "wasm32")]
fn read(key: &str, _repair: bool) -> Result<Option<String>, Error> {
    storage()?
        .get_item(valid_key(key)?)
        .map_err(|error| format!("reading localStorage: {error:?}").into())
}

#[cfg(target_arch = "wasm32")]
fn write(key: &str, value: &str) -> Result<(), Error> {
    let store = storage()?;
    let key = valid_key(key)?;
    let storage_error = |error| -> Error { format!("writing localStorage: {error:?}").into() };
    let previous = store.get_item(key).map_err(storage_error)?;
    if let Some(previous) = previous {
        let merged = preserve_unknown_fields(&previous, value)?;
        if previous == merged {
            return Ok(());
        }
        store
            .set_item(&format!("{key}.{}", backup_suffix(&previous)), &previous)
            .map_err(storage_error)?;
        store.set_item(key, &merged).map_err(storage_error)
    } else {
        store.set_item(key, value).map_err(storage_error)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    #[test]
    fn android_caches_stay_out_of_the_players_backup() {
        let files = std::path::Path::new("/data/user/0/org.example.game/files");
        assert_eq!(
            beside_backup(files),
            std::path::Path::new("/data/user/0/org.example.game/no_backup")
        );
    }

    #[test]
    fn a_throwaway_profile_leaves_the_players_old_cache_alone() {
        let files = std::path::Path::new("/data/user/0/org.example.game/files");
        assert_eq!(
            backed_up_cache(files, "game", false),
            Some(files.join("game").join("pipeline-cache"))
        );
        assert_eq!(backed_up_cache(files, "game", true), None);
        assert_eq!(backed_up_cache(files, "../other", false), None);
    }

    #[test]
    fn game_display_validation_and_save_keep_the_released_ceiling() -> Result<(), Error> {
        let mut settings = Settings::default();
        settings.display.render_scale = Some(1.5);
        for result in [
            settings.display.validate(),
            settings.validate(),
            settings.save(""),
        ] {
            assert_eq!(
                result.unwrap_err().to_string().as_bytes(),
                b"invalid display settings"
            );
        }
        settings.display.render_scale = None;
        settings.display.quality.scale_range = [0.5, 2.];
        assert_eq!(
            settings.validate().unwrap_err().to_string(),
            "invalid display settings"
        );
        settings.display.set_preset(QualityPreset::Medium);
        let saved = settings.encode(false)?;
        assert!(!saved.contains("\"video\""));
        assert_eq!(Settings::parse(&saved)?, settings);
        Ok(())
    }

    #[test]
    fn video_failed_backup_preserves_confirmed_file_then_retries() -> Result<(), Error> {
        use std::fs;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.scratch")
            .join(format!("video-save-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let path = dir.join("settings.json");
        let blocked = path.with_extension("json.bak");
        let mut settings = Settings::default();
        let before = settings.encode(false)?;
        write_file(&path, &before)?;
        use crate::{
            shell::{DisplayApplied, DisplayStatus, PresentMode, ShellRequests},
            ui::{LayerName, Ui, UiInput},
            video::{THEME, Video},
        };
        let mut ui = Ui::default();
        let mut page = Video::build(&mut ui, THEME, false, false)?;
        let mut shell = ShellRequests::default();
        let mut status = DisplayStatus::default();
        page.frame(&mut ui, &mut settings.display, &status, &mut shell);
        let screen = ui.top(LayerName::Modal).unwrap();
        // Auto -> 50%, then twenty 5% steps. Apply previews and the second press keeps.
        for key in std::iter::repeat_n("scale", 21).chain(["apply", "apply"]) {
            ui.layout([1280, 720]);
            ui.focus(ui.node(screen, key).unwrap());
            ui.input(UiInput::Accept);
            page.frame(&mut ui, &mut settings.display, &status, &mut shell);
            ui.clear_actions();
            if key == "apply" && status.confirm_remaining.is_none() {
                assert_eq!(settings.display.render_scale(), 1.5);
                assert!(!shell.confirm_display);
                status.confirm_remaining = Some(std::time::Duration::from_secs(15));
                status.applied = Some(DisplayApplied {
                    window_mode: settings.display.window_mode,
                    monitor: None,
                    mode: None,
                    framebuffer: [1280, 720],
                    present_mode: PresentMode::Fifo,
                    render_scale: 1.5,
                    presented: true,
                    fallback: None,
                });
                page.frame(&mut ui, &mut settings.display, &status, &mut shell);
            }
        }
        assert!(shell.confirm_display);
        assert!(settings.encode(false).is_err());
        let marked = settings.encode(shell.confirm_display)?;
        fs::create_dir(&blocked)?;
        assert!(write_file(&path, &marked).is_err());
        assert_eq!(fs::read(&path)?, before.as_bytes());
        fs::remove_dir(&blocked)?;
        write_file(&path, &marked)?;
        let stored = fs::read_to_string(&path)?;
        let raw: serde_json::Value = serde_json::from_str(&stored)?;
        assert_eq!(raw["display"]["video"], 1);
        assert_eq!(Settings::parse(&stored)?.display.render_scale(), 1.5);
        assert_eq!(fs::read(&blocked)?, before.as_bytes());
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn video_extended_scale_round_trips_only_after_opt_in() -> Result<(), Error> {
        let mut settings = Settings::parse(r#"{"display":{"preset":"low","render_scale":1.0}}"#)?;
        assert_eq!(settings.display.quality.scale_range, [0.5, 1.0]);
        settings.display.render_scale = Some(2.0);
        settings.display.quality.scale_range = [0.5, 2.0];
        settings.display.set_preset(QualityPreset::High);
        assert_eq!(
            settings.display.quality.scale_range,
            QualityPreset::High.quality().scale_range
        );
        settings.display.quality.scale_range = [0.5, 2.0];
        assert_eq!(settings.display.render_scale, None);
        settings.display.render_scale = Some(2.);
        let restored = Settings::parse(&settings.encode(true)?)?;
        assert_eq!(restored.display.render_scale(), 2.0);
        restored.display.validate_submission(true)
    }

    #[test]
    fn video_v030_round_trip() -> Result<(), Error> {
        let old = r#"{"display":{"window_mode":"exclusive","monitor":1,"monitor_name":"DP-1",
        "resolution":{"width":1920,"height":1080,"refresh_millihz":59940},
        "present_mode":"mailbox","frame_cap":117,"cap_unfocused":false,"frame_latency":2,
        "render_scale":0.75,"preset":"medium","quality":{"shadow_size":1024,"shadow_filter":3,
        "msaa":4,"hdr":true,"bloom":false,"ao":null,"ssgi":false,"point_lights":16,
        "particles":16384,"scale_range":[0.5,1.0]}},"game":{"subtitles":true}}"#;
        let loaded = Settings::parse(old)?;
        let encoded = serde_json::to_value(&loaded)?;
        let original: serde_json::Value = serde_json::from_str(old)?;
        for (k, v) in original["display"].as_object().unwrap() {
            assert_eq!(&encoded["display"][k], v, "{k}");
        }
        assert_eq!(encoded["game"], original["game"]);
        assert_eq!(
            serde_json::to_value(Settings::parse(&encoded.to_string())?)?,
            encoded
        );
        Ok(())
    }

    #[test]
    fn video_legacy_effective_profile_matches_031_without_a_marker() -> Result<(), Error> {
        use crate::render::{Preset, RenderQuality};
        let old = r#"{"display":{"backend":"vulkan","preset":"low","render_scale":1.5,
            "quality":{"scale_range":[0.65,2.0],"ao":"gtao","ssgi":true}},
            "game":{"subtitles":true}}"#;
        let loaded = Settings::parse(old)?;
        let d = &loaded.display;
        assert_eq!(d.backend, Backend::Vulkan);
        assert_eq!(d.render_scale, None);
        assert_eq!(d.quality.scale_range, [0.65, 1.0]);
        assert_eq!(d.render_scale(), 1.);
        let expected = (
            Preset::Medium,
            RenderQuality {
                shadow_size: 1024,
                soft_shadows: false,
                point_lights: 8,
                bloom: false,
                ao: None,
                ssgi: false,
            },
        );
        assert_eq!(d.render_profile(), expected);
        assert_eq!(d.render_scale().min(d.render_profile().0.scale()), 0.85);
        let saved = loaded.encode(false)?;
        assert!(!saved.contains("\"video\""));
        assert_eq!(Settings::parse(&saved)?, loaded);
        let marked = Settings::parse(&old.replace(r#""preset""#, r#""video":1,"preset""#))?;
        assert_eq!(marked.display.quality.ao, Some(crate::render::Ao::Gtao));
        assert!(marked.display.quality.ssgi);
        assert_eq!(marked.display.render_scale(), 1.5);
        assert_eq!(Settings::parse(&marked.encode(true)?)?, marked);
        Ok(())
    }
    use super::*;
    use crate::DataPath;

    #[test]
    fn saved_high_and_quality_overrides_are_explicit_choices() {
        use serde_json::json;
        assert!(saved_display(&json!({"display": {"preset": "high"}})));
        assert!(saved_display(
            &json!({"display": {"quality": {"hdr": false}}})
        ));
        assert!(!saved_display(&json!({"audio": {}})));
        assert!(!saved_display(&json!({"display": {"preset": "obsolete"}})));
    }

    #[test]
    fn older_settings_recover_fields_and_back_up_original_bytes() -> Result<(), Error> {
        use std::fs;
        let old = r#"{
            "display": {
                "backend": "vulkan",
                "window_mode": "borderless",
                "present_mode": "future_sync",
                "frame_latency": 9,
                "preset": "medium",
                "resolution": {"width": 1600, "height": 900},
                "quality": {"shadow_size": 1536, "bloom": false, "old_detail": 1024}
            },
            "audio": {"master": 0.4, "music": "loud", "voice": 0.7},
            "input": {
                "bindings": [
                    {"context": "match", "action": "cast", "slot": 0,
                     "binding": {"device": "keyboard_mouse", "control": "KeyF"}},
                    {"context": "match", "action": "cast", "slot": 1,
                     "binding": {"device": "future_device", "control": "KeyG"}}
                ],
                "stick_outer": 0.8
            },
            "ui": {"scale": 1.25, "language": "ja"},
            "game": {"camera": {"pitch": 35}},
            "future_field": {"version": 42}
        }"#;
        assert!(!Settings::parse(old)?.game.contains_key("detail"));
        let settings = Settings::parse_with(old, |raw, settings| {
            settings
                .game
                .entry("detail")
                .or_insert_with(|| raw["display"]["quality"]["old_detail"].clone());
        })?;
        assert_eq!(settings.game["detail"], 1024);
        assert_eq!(settings.display.backend, Backend::Vulkan);
        assert_eq!(settings.display.present_mode, PresentMode::default());
        assert_eq!(
            settings.display.frame_latency,
            DisplaySettings::default().frame_latency
        );
        assert_eq!(
            settings.display.resolution,
            Some(Resolution {
                width: 1600,
                height: 900,
                refresh_millihz: None
            })
        );
        assert_eq!(settings.display.quality.shadow_size, 1536);
        assert_eq!(settings.display.quality.point_lights, 16);
        assert!(!settings.display.quality.bloom);
        assert_eq!(settings.audio.master, 0.4);
        assert_eq!(settings.audio.voice, 0.7);
        assert_eq!(settings.audio.music, AudioSettings::default().music);
        assert_eq!(settings.input.bindings.len(), 1);
        assert_eq!(settings.input.bindings[0].binding.control, "KeyF");
        assert_eq!(settings.input.stick_outer, 0.8);
        assert_eq!(settings.ui.language, "ja");
        assert_eq!(settings.ui.scale, 1.25);
        assert_eq!(settings.game["camera"]["pitch"], 35);
        assert!(!settings.disable_pipeline_cache);
        settings.validate()?;

        let directory =
            std::env::temp_dir().join(format!("amper-settings-migration-{}", std::process::id()));
        fs::create_dir_all(&directory)?;
        let path = directory.join("settings.json");
        fs::write(&path, old)?;
        let serialized = serde_json::to_string_pretty(&settings)?;
        write_file(&path, &serialized)?;
        assert_eq!(fs::read(path.with_extension("json.bak"))?, old.as_bytes());
        let saved = fs::read_to_string(&path)?;
        assert_eq!(Settings::parse(&saved)?, settings);
        let saved: serde_json::Value = serde_json::from_str(&saved)?;
        assert_eq!(saved["display"]["quality"]["old_detail"], 1024);
        assert_eq!(saved["future_field"]["version"], 42);
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn repair_leaves_a_changed_primary_and_its_backup_alone() -> Result<(), Error> {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("settings-repair-{}", std::process::id()));
        let path = dir.join("settings.json");
        fs::create_dir_all(&dir)?;
        let backup = path.with_extension("json.bak");
        fs::write(&backup, "{}")?;
        let damaged = b"{";
        fs::write(&path, damaged)?;
        let newer = r#"{"audio":{"master":0.25}}"#;
        fs::write(&path, newer)?;
        write_file_if(&path, "{}", Some(damaged))?;
        assert_eq!(fs::read_to_string(&path)?, newer);
        assert_eq!(fs::read_to_string(backup)?, "{}");
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn damaged_settings_fall_back_to_the_save_before_them() -> Result<(), Error> {
        use std::fs;
        let config =
            std::env::temp_dir().join(format!("amper-settings-damaged-{}", std::process::id()));
        TEST_CONFIG.set(Some(config.clone()));
        let mut settings = Settings::default();
        settings.audio.master = 0.25;
        settings.save("game")?;
        settings.audio.master = 0.5;
        settings.save("game")?;
        let path = settings_path("game")?;
        for damaged in [
            &b""[..],
            b"{\"audio\": {\"mas",
            b"\0\0\0\0",
            b"\xff\xfe",
            b"{\"game\":{\"name\":\"bad\xff\"}}",
        ] {
            fs::write(&path, damaged)?;
            assert_eq!(Settings::load("game")?.audio.master, 0.25, "{damaged:?}");
            assert_eq!(fs::read(path.with_extension("json.bad"))?, damaged);
        }
        // Without a backup it is still reported.
        fs::write(&path, "")?;
        fs::remove_file(path.with_extension("json.bak"))?;
        assert!(Settings::load("game").is_err());
        TEST_CONFIG.set(None);
        fs::remove_dir_all(config)?;
        Ok(())
    }

    #[test]
    fn settings_from_a_backup_can_be_saved_with_a_render_scale_of_the_video_page()
    -> Result<(), Error> {
        use std::fs;
        let config =
            std::env::temp_dir().join(format!("amper-settings-scale-{}", std::process::id()));
        TEST_CONFIG.set(Some(config.clone()));
        let mut settings = Settings::default();
        settings.display.render_scale = Some(1.5);
        settings.display.quality.scale_range = [0.5, 2.0];
        settings.save_confirmed("game", true)?;
        settings.audio.master = 0.5;
        settings.save_confirmed("game", false)?;
        fs::write(settings_path("game")?, "")?;
        let mut settings = Settings::load("game")?;
        assert_eq!(settings.display.render_scale, Some(1.5));
        settings.audio.master = 0.25;
        settings.save_confirmed("game", false)?;
        assert_eq!(Settings::load("game")?, settings);
        TEST_CONFIG.set(None);
        fs::remove_dir_all(config)?;
        Ok(())
    }

    #[test]
    fn a_failed_repair_still_allows_saving_the_recovered_scale() -> Result<(), Error> {
        use std::fs;
        let config = std::env::temp_dir().join(format!("settings-retry-{}", std::process::id()));
        TEST_CONFIG.set(Some(config.clone()));
        let mut settings = Settings::default();
        settings.display.render_scale = Some(1.5);
        settings.display.quality.scale_range = [0.5, 2.0];
        for key in ["direct", "confirmed"] {
            settings.save_confirmed(key, true)?;
            let path = settings_path(key)?;
            fs::copy(&path, path.with_extension("json.bak"))?;
            fs::write(&path, "{")?;
            let blocked = path.with_extension("json.bad");
            fs::create_dir(&blocked)?;
            let mut recovered = Settings::load(key)?;
            assert_eq!(recovered, settings);
            assert_eq!(fs::read_to_string(&path)?, "{");
            fs::remove_dir(&blocked)?;
            recovered.audio.master = 0.25;
            if key == "direct" {
                recovered.display.render_scale = Some(1.75);
                assert!(recovered.save(key).is_err());
                recovered.display.render_scale = Some(1.5);
                recovered.save(key)?;
            } else {
                recovered.save_confirmed(key, false)?;
            }
            assert_eq!(Settings::load(key)?, recovered);
        }
        TEST_CONFIG.set(None);
        fs::remove_dir_all(config)?;
        Ok(())
    }

    #[test]
    fn replacing_settings_and_saving_directly_keep_the_latest_choice() -> Result<(), Error> {
        let config = std::env::temp_dir().join(format!("settings-choice-{}", std::process::id()));
        TEST_CONFIG.set(Some(config.clone()));
        let asked = DisplaySettings {
            window_mode: WindowMode::Exclusive,
            ..Default::default()
        };
        let used = DisplaySettings {
            window_mode: WindowMode::Borderless,
            ..Default::default()
        };
        let window = WindowSession::open("game", &asked, &used);
        let mut settings = Settings {
            display: used.clone(),
            debug_view: Default::default(),
            audio: Default::default(),
            input: Default::default(),
            ui: Default::default(),
            accessibility: Default::default(),
            game: Default::default(),
            disable_pipeline_cache: false,
        };
        settings.save_confirmed("game", false)?;
        assert_eq!(Settings::load("game")?.display, asked);
        settings.save("other")?;
        assert_eq!(Settings::load("other")?.display, used);
        for mode in [WindowMode::Windowed, WindowMode::Borderless] {
            settings.display.window_mode = mode;
            settings.save("game")?;
            assert_eq!(Settings::load("game")?.display.window_mode, mode);
        }
        drop(window);
        assert!(WindowSession::active().is_none());
        // A direct edit can also select the original request before returning to the fallback.
        let _window = WindowSession::open("game", &asked, &used);
        settings.display.clone_from(&asked);
        settings.save("game")?;
        settings.display.clone_from(&used);
        settings.save("game")?;
        assert_eq!(Settings::load("game")?.display, used);
        TEST_CONFIG.set(None);
        std::fs::remove_dir_all(config)?;
        Ok(())
    }

    #[test]
    fn a_monitor_trial_only_changes_the_saved_fit_on_keep() -> Result<(), Error> {
        let config = std::env::temp_dir().join(format!("settings-preview-{}", std::process::id()));
        TEST_CONFIG.set(Some(config.clone()));
        let windowed = |width, height, monitor| DisplaySettings {
            window_mode: WindowMode::Windowed,
            resolution: Some(Resolution {
                width,
                height,
                refresh_millihz: None,
            }),
            monitor,
            ..Default::default()
        };
        let chosen = windowed(2560, 1440, None);
        let mut settings = Settings {
            display: windowed(1920, 1080, None),
            ..Default::default()
        };
        let session = WindowSession::open("game", &chosen, &settings.display);
        let asked = windowed(1920, 1080, Some(1));
        let trial = windowed(1280, 720, Some(1));
        for keep in [false, true] {
            session.borrow_mut().preview(&asked, &trial);
            settings.save("game")?;
            assert_eq!(Settings::load("game")?.display, chosen);
            session.borrow_mut().finish(keep);
            if keep {
                settings.display.clone_from(&trial);
            }
            settings.save_confirmed("game", false)?;
            assert_eq!(
                Settings::load("game")?.display,
                windowed(2560, 1440, settings.display.monitor)
            );
        }
        TEST_CONFIG.set(None);
        std::fs::remove_dir_all(config)?;
        Ok(())
    }

    #[test]
    fn a_temporary_duplicate_keeps_the_saved_monitor_name() {
        use crate::shell::{DisplayOutput, outputs::fit};
        let panel = DisplayOutput {
            name: Some("Panel".into()),
            ..Default::default()
        };
        let chosen = DisplaySettings {
            monitor: Some(1),
            monitor_name: panel.name.clone(),
            ..Default::default()
        };
        let used = fit(&chosen, &[panel.clone(), panel.clone()], Some(0), true).display;
        let choice = WindowChoice::new(&chosen, &used);
        let saved = choice.chosen_display(&used);
        assert_eq!(saved, chosen);
        let later = [panel, DisplayOutput::default()];
        assert_eq!(fit(&saved, &later, Some(1), true).monitor, Some(0));
    }

    #[test]
    fn a_start_without_the_chosen_monitor_does_not_change_the_saved_choice() -> Result<(), Error> {
        use crate::shell::{DisplayOutput, outputs::fit};
        let output = |name: &str, x: i32, size: [u32; 2]| DisplayOutput {
            name: Some(name.into()),
            position: [x, 0],
            size,
            ..Default::default()
        };
        let laptop = [output("Laptop", 0, [1920, 1080])];
        let desk = [
            output("Desk", 0, [3840, 2160]),
            output("Laptop", 3840, [1920, 1080]),
        ];
        let size = |width, height| {
            Some(Resolution {
                width,
                height,
                refresh_millihz: None,
            })
        };
        let written =
            |settings: &Settings, choice: &WindowChoice| -> Result<DisplaySettings, Error> {
                let mut saved = settings.clone();
                saved.display = choice.chosen_display(&settings.display);
                Ok(Settings::parse(&saved.encode(false)?)?.display)
            };
        for (mode, resolution) in [
            (WindowMode::Windowed, size(2560, 1440)),
            // The outputs above list no modes, so exclusive fullscreen becomes borderless.
            (WindowMode::Exclusive, size(3840, 2160)),
        ] {
            let mut settings = Settings::default();
            let chosen = DisplaySettings {
                window_mode: mode,
                monitor: Some(1),
                monitor_name: Some("Desk".into()),
                resolution,
                ..Default::default()
            };
            let used = fit(&chosen, &laptop, Some(0), true).display;
            assert_eq!(used.monitor, None);
            let mut choice = WindowChoice::new(&chosen, &used);
            settings.display = used;
            // The volume, then another display setting.
            settings.audio.master = 0.5;
            assert_eq!(written(&settings, &choice)?, chosen);
            settings.display.frame_latency = 2;
            choice.saved(&settings.display);
            let kept = written(&settings, &choice)?;
            assert_eq!(kept.frame_latency, 2);
            assert_eq!(WindowPart::of(&kept), WindowPart::of(&chosen));

            // Back at the desk the output is found by its name, and the file gets its new index.
            let mut later = Settings::default();
            let found = fit(&kept, &desk, Some(1), true).display;
            assert_eq!(found.monitor, Some(0));
            let returned = WindowChoice::new(&kept, &found);
            later.display = found;
            assert_eq!(written(&later, &returned)?.monitor, Some(0));
            assert_eq!(written(&later, &returned)?.window_mode, mode);

            // A size the player picks on the laptop is saved. The output stays theirs.
            let asked = DisplaySettings {
                window_mode: WindowMode::Windowed,
                resolution: size(1280, 720),
                ..settings.display.clone()
            };
            let used = fit(&asked, &laptop, Some(0), true).display;
            choice.fitted(&asked, &used);
            settings.display = used;
            choice.saved(&settings.display);
            let kept = written(&settings, &choice)?;
            assert_eq!(kept.resolution, size(1280, 720));
            assert_eq!(kept.window_mode, WindowMode::Windowed);
            assert_eq!(kept.monitor_name.as_deref(), Some("Desk"));
            // Going back to what was in use before is a choice as well.
            settings.display.window_mode = WindowMode::Borderless;
            settings.display.resolution = None;
            choice.saved(&settings.display);
            assert_eq!(
                written(&settings, &choice)?.window_mode,
                WindowMode::Borderless
            );
        }
        Ok(())
    }

    #[test]
    fn a_size_the_window_system_gave_is_used_but_not_saved() -> Result<(), Error> {
        let mut settings = Settings::default();
        settings.display.resolution = Some(Resolution::default());
        let asked = settings.display.clone();
        let mut choice = WindowChoice::new(&asked, &asked);
        settings.display.resolution = Some(Resolution {
            width: 1900,
            height: 1000,
            refresh_millihz: None,
        });
        let given = settings.display.clone();
        choice.fitted(&asked, &given);
        choice.saved(&given);
        let mut persisted = settings.clone();
        persisted.display = choice.chosen_display(&given);
        let saved = Settings::parse(&persisted.encode(false)?)?.display;
        assert_eq!(saved.resolution, asked.resolution);
        assert_eq!(settings.display, given);
        Ok(())
    }

    #[test]
    fn settings_that_cannot_be_read_are_kept_aside_through_later_saves() -> Result<(), Error> {
        use std::fs;
        let directory =
            std::env::temp_dir().join(format!("amper-settings-unreadable-{}", std::process::id()));
        fs::create_dir_all(&directory)?;
        let path = directory.join("settings.json");
        let (bad, bak) = (
            path.with_extension("json.bad"),
            path.with_extension("json.bak"),
        );
        for truncated in [
            &br#"{"audio": {"master": 0.4"#[..],
            b"[1, 2]",
            b"\xff\xfe",
            b"{\"game\":{\"name\":\"bad\xff\"}}",
        ] {
            fs::write(&path, truncated)?;
            let _ = fs::remove_file(&bak);
            assert!(
                std::str::from_utf8(truncated)
                    .ok()
                    .and_then(|text| Settings::parse(text).ok())
                    .is_none()
            );
            let mut settings = Settings::default();
            write_file(&path, &serde_json::to_string_pretty(&settings)?)?;
            assert_eq!(fs::read(&bad)?, truncated);
            assert!(!bak.exists(), "a file nobody could read is not the backup");
            // The next change backs up the readable file and leaves the unreadable one.
            settings.audio.master = 0.25;
            write_file(&path, &serde_json::to_string_pretty(&settings)?)?;
            assert_eq!(fs::read(&bad)?, truncated);
            assert_eq!(
                Settings::parse(&fs::read_to_string(&bak)?)?.audio.master,
                1.0
            );
            assert_eq!(Settings::parse(&fs::read_to_string(&path)?)?, settings);
        }
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn pipeline_cache_opt_out_parses_and_defaults_to_enabled() -> Result<(), Error> {
        let enabled = Settings::parse("{}")?;
        assert!(!enabled.disable_pipeline_cache);

        let disabled = Settings::parse(r#"{"disable_pipeline_cache": true}"#)?;
        assert!(disabled.disable_pipeline_cache);

        let malformed = Settings::parse(r#"{"disable_pipeline_cache": "yes"}"#)?;
        assert!(!malformed.disable_pipeline_cache);
        Ok(())
    }

    #[test]
    fn pending_display_edits_use_a_valid_render_scale_until_confirmed() {
        let mut display = DisplaySettings::default();
        display.set_preset(QualityPreset::Medium);
        display.quality.scale_range = [1.0, 0.5];
        display.render_scale = Some(f32::NAN);
        assert!(display.validate().is_err());
        assert_eq!(display.render_scale(), 0.85);
    }

    #[test]
    fn presets_preserve_authored_occlusion() {
        use QualityPreset::*;
        let post = crate::render::PostProcess::default();
        assert_eq!(post.ao, crate::render::Ao::Ssao);
        assert!(post.ssao.is_none() && !post.ssgi);
        for preset in [High, Medium, Low, Mobile] {
            let quality = preset.quality();
            assert_eq!(quality.ao, None);
            assert!(!quality.ssgi);
        }
    }

    #[test]
    fn the_mobile_quality_preset_selects_the_mobile_tier() {
        use crate::render::Preset;

        let mut display = DisplaySettings::default();
        // The presets that already existed keep the renderer preset they had: the quality
        // fields, not the preset name, chose High or Medium until now.
        display.set_preset(QualityPreset::High);
        assert_eq!(display.render_profile().0, Preset::High);
        display.set_preset(QualityPreset::Medium);
        assert_eq!(display.render_profile().0, Preset::High);
        display.set_preset(QualityPreset::Low);
        assert_eq!(display.render_profile().0, Preset::Medium);

        display.set_preset(QualityPreset::Mobile);
        let (preset, quality) = display.render_profile();
        assert_eq!(preset, Preset::Mobile);
        assert_eq!(
            (
                quality.shadow_size,
                quality.soft_shadows,
                quality.point_lights,
                quality.bloom
            ),
            (512, false, 4, false)
        );
        assert_eq!(display.quality.msaa, 1);
        assert!(!display.quality.hdr);
        assert_eq!(display.render_scale(), 0.7);
    }

    #[test]
    fn a_desktop_stays_uncapped_and_off_the_mobile_tier_by_default() {
        let desktop = DisplaySettings::default();
        assert_eq!(
            desktop.frame_cap, None,
            "a desktop is not capped by default"
        );
        assert_ne!(desktop.preset, QualityPreset::Mobile);
        assert_ne!(desktop.render_profile().0, crate::render::Preset::Mobile);
    }

    #[test]
    fn only_missing_quality_inherits_the_preset() -> Result<(), Error> {
        let settings: Settings = serde_json::from_str(r#"{"display":{"preset":"low"}}"#)?;
        assert_eq!(settings.display.quality, QualityPreset::Low.quality());
        let display: DisplaySettings =
            serde_json::from_str(r#"{"preset":"low","quality":{"shadow_size":512}}"#)?;
        assert_eq!(
            display.quality,
            Quality {
                shadow_size: 512,
                ..Quality::default()
            }
        );
        Ok(())
    }

    #[test]
    fn every_preset_name_parses_including_the_ones_already_saved() {
        for (json, preset) in [
            ("\"high\"", QualityPreset::High),
            ("\"medium\"", QualityPreset::Medium),
            ("\"low\"", QualityPreset::Low),
            ("\"mobile\"", QualityPreset::Mobile),
        ] {
            let parsed: QualityPreset = serde_json::from_str(json).expect("a known preset");
            assert_eq!(parsed, preset, "{json}");
        }
        let settings = Settings::parse(r#"{"display": {"preset": "mobile"}}"#).expect("valid");
        assert_eq!(settings.display.preset, QualityPreset::Mobile);
        assert_eq!(settings.display.quality, QualityPreset::Mobile.quality());
        // The caps a phone uses are valid, saved settings too.
        assert_eq!(crate::mobile::MOBILE_FRAME_CAP, 60);
        let capped = Settings::parse(r#"{"display": {"frame_cap": 30}}"#).expect("valid");
        assert_eq!(
            capped.display.frame_cap,
            Some(crate::mobile::MOBILE_LOW_FRAME_CAP)
        );
    }

    #[test]
    fn an_old_phone_cap_rises_once_and_a_chosen_one_stays() {
        for (saved, expected) in [
            (serde_json::json!({"frame_cap": 30}), Some(60)),
            (serde_json::json!({"frame_cap": 45}), Some(45)),
            (
                serde_json::json!({"frame_cap": 30, "frame_cap_auto": false}),
                Some(30),
            ),
        ] {
            let mut display = DisplaySettings {
                frame_cap: saved["frame_cap"].as_u64().map(|v| v as u32),
                ..Default::default()
            };
            raise_old_phone_cap(&saved, &mut display);
            assert_eq!(display.frame_cap, expected, "{saved}");
        }
    }

    #[test]
    fn settings_store_round_trips_unbound_actions_and_deadzones() -> Result<(), Error> {
        let actions = DataPath::from_bytes(
            "actions.json",
            &br#"{"contexts":{"match":{"actions":{"cast":{"kind":"button","bindings":[
                {"device":"keyboard_mouse","control":"KeyA"}
            ]}}}}}"#[..],
            0,
        );
        let mut input = Input::default();
        input.load_actions(&actions)?;
        input.unbind(input.action("cast"), 0)?;
        let mut zones = input.deadzones();
        zones.right_stick.inner = 0.3;
        input.set_deadzones(zones)?;
        let mut settings = Settings::default();
        input.save_settings(|overrides| {
            settings.input.overrides = Some(overrides.clone());
            Ok(())
        })?;
        let restored = Settings::parse(&serde_json::to_string(&settings)?)?;
        input.load_actions(&actions)?;
        restored.input.apply(&mut input);
        assert_eq!(input.bindings(input.action("cast")), Some([].as_slice()));
        assert_eq!(input.deadzones(), zones);
        Ok(())
    }

    #[test]
    fn a_saved_dead_zone_out_of_range_costs_no_bindings() -> Result<(), Error> {
        let actions = DataPath::from_bytes(
            "actions.json",
            &br#"{"contexts":{"match":{"actions":{"cast":{"kind":"button","bindings":[
                {"device":"keyboard_mouse","control":"KeyA"}
            ]}}}}}"#[..],
            0,
        );
        let mut input = Input::default();
        input.load_actions(&actions)?;
        let zones = input.deadzones();
        let mut bad = zones;
        (bad.right_stick.inner, bad.right_stick.outer) = (0.9, 0.5);
        let settings = InputSettings {
            overrides: Some(BindingSettings {
                bindings: [("cast".to_owned(), Vec::new())].into_iter().collect(),
                deadzones: Some(bad),
            }),
            ..Default::default()
        };
        settings.apply(&mut input);
        assert_eq!(input.bindings(input.action("cast")), Some([].as_slice()));
        assert_eq!(input.deadzones(), zones);
        Ok(())
    }

    #[test]
    fn profile_dir_keeps_settings_and_local_files_out_of_the_player_folders() -> Result<(), Error> {
        // The variable is process-wide, so the check runs in a child of this test binary.
        const CHILD: &str = "AMPER_PROFILE_DIR_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let mut settings = Settings::default();
            settings.display.backend = Backend::Vulkan;
            settings.save("profile-check")?;
            assert_eq!(
                Settings::load("profile-check")?.display.backend,
                Backend::Vulkan
            );
            return Ok(());
        }
        let profile =
            std::env::temp_dir().join(format!("amper-profile-dir-{}", std::process::id()));
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "settings::tests::profile_dir_keeps_settings_and_local_files_out_of_the_player_folders",
            ])
            .env(CHILD, "1")
            .env(PROFILE_DIR_ENV, &profile)
            .status()?;
        assert!(status.success());
        let saved = std::fs::read_to_string(profile.join("config/profile-check/settings.json"))?;
        assert!(saved.contains("\"vulkan\""), "{saved}");
        std::fs::remove_dir_all(profile)?;
        Ok(())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn quality_recovery_preserves_concurrent_preferences() -> Result<(), Error> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("quality-race-{}", std::process::id()));
    let previous = TEST_CONFIG.replace(Some(dir.clone()));
    let key = "player";
    write(key, r#"{"language":"en"}"#)?;
    let snapshot = read(key, false)?;
    let stored = Settings::quality_in(snapshot.as_deref());
    write(key, r#"{"language":"fr"}"#)?;
    let mut display = DisplaySettings::default();
    display.set_preset(QualityPreset::Low);
    let wanted = Profile::of(&display);
    assert!(Settings::save_quality_after_read(
        key, &stored, &wanted, snapshot
    )?);
    let saved: serde_json::Value = serde_json::from_str(&read(key, false)?.unwrap())?;
    let actual = Settings::stored_quality(key);
    TEST_CONFIG.set(previous);
    std::fs::remove_dir_all(dir)?;
    assert_eq!(saved["language"], "fr");
    assert!(actual == wanted);
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn settings_save_on_a_file_system_without_locks() -> Result<(), Error> {
    use std::{fs::TryLockError, io};
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("settings-no-locks-{}", std::process::id()));
    let path = dir.join("settings.json");
    let mut answers: Vec<fn() -> io::Error> = vec![|| io::ErrorKind::Unsupported.into()];
    if cfg!(target_os = "linux") {
        answers.push(|| io::Error::from_raw_os_error(37));
    }
    for (volume, answer) in answers.into_iter().enumerate() {
        let guard = lock_settings_with(&path, |_| Err(TryLockError::Error(answer())))?;
        // The threads of this process still take turns.
        assert!(matches!(
            WRITE_LOCK.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        let value = format!(r#"{{"volume":{volume}}}"#);
        write_locked(&path, &value, None)?;
        drop(guard);
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        assert_eq!(saved["volume"], volume);
    }
    let refused = || Err(TryLockError::Error(io::ErrorKind::PermissionDenied.into()));
    assert!(lock_settings_with(&path, |_| refused()).is_err());
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
