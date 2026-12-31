//! Window requests and shell events shared with headless clients.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
/// How the window occupies its display.
pub enum WindowMode {
    /// Use an ordinary desktop window.
    Windowed,
    #[default]
    /// Fill the monitor without selecting an exclusive display mode.
    Borderless,
    /// Request fullscreen with an exclusive display mode.
    Exclusive,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
/// Preference for how completed frames reach the display.
pub enum PresentMode {
    #[default]
    /// Queue frames in order for synchronized display.
    Fifo,
    /// Allow late frames to present without waiting for another refresh.
    FifoRelaxed,
    /// Keep the newest pending frame for the next refresh.
    Mailbox,
    /// Present as soon as possible, allowing tearing.
    Immediate,
    /// Prefer relaxed FIFO and fall back to synchronized FIFO.
    AutoVsync,
    /// Prefer immediate presentation, then mailbox, then FIFO.
    AutoNoVsync,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Notification delivered to the game when host or display state changes.
pub enum ShellEvent {
    /// The platform overlay opened or closed.
    Overlay(
        /// True while the overlay is open.
        bool,
    ),
    /// Window input focus changed.
    Focused(
        /// True while the window has input focus.
        bool,
    ),
    /// The host requested that the game window close.
    CloseRequested,
    /// Changed display settings presented their first frame. `DisplayStatus::applied` has the result.
    SettingsApplied,
    /// The host changed whether the game is visible.
    Visibility(
        /// True when the game is visible.
        bool,
    ),
    /// Reports whether the surface reaches the display.
    Surface(
        /// Result of checking whether presentation reaches the display.
        SurfaceStatus,
    ),
}

/// How the window surface reaches the display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceStatus {
    /// The browser or native display shows presented frames.
    Presenting,
    /// The surface renders but the browser never presents it.
    NotPresenting,
    /// The present check could not decide.
    Unchecked,
}

#[derive(Default)]
/// Host operations queued by game callbacks and drained by the shell.
pub struct ShellRequests {
    /// Request a change between windowed and fullscreen operation.
    pub window_mode: Option<WindowMode>,
    /// Request a different frame presentation policy.
    pub present_mode: Option<PresentMode>,
    /// Ask the host to end the game loop.
    pub quit: bool,
    /// Keep the pending display change before its confirmation timeout.
    pub confirm_display: bool,
    /// Restore the previously confirmed display configuration.
    pub revert_display: bool,
    /// Save current preferences and live bindings with the last confirmed display settings.
    pub save_settings: bool,
    /// Asset IDs to upload after this frame, before first use in play.
    pub prewarm_models: Vec<crate::render::ModelId>,
}

mod confirm;
mod display;
// Browser frame skipping; the pure decision is unit-tested on the host too.
#[cfg(any(target_arch = "wasm32", test))]
mod frame_pacer;
#[cfg(any(test, target_arch = "wasm32"))]
mod fullscreen;
#[cfg(any(test, target_arch = "wasm32"))]
mod gesture;
pub(crate) mod gpu;
mod lifecycle;
#[cfg(not(target_arch = "wasm32"))]
mod limiter;
#[cfg(target_arch = "wasm32")]
mod marks;
// Growing a page's memory; the arithmetic is unit-tested on the host too.
#[cfg(any(target_arch = "wasm32", test))]
mod memory;
pub(crate) mod outputs;
mod phone_rate;
#[cfg(not(target_arch = "wasm32"))]
mod placement;
#[cfg(any(target_arch = "wasm32", test))]
mod present_check;
mod start_mark;
pub(crate) mod startup;
#[cfg(target_arch = "wasm32")]
mod status;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod timing;
mod window;

pub use outputs::{DisplayApplied, DisplayFallback, DisplayOutput, DisplayStatus};
pub(crate) use start_mark::Profile;
#[cfg(not(target_os = "android"))]
pub(crate) use window::run;
#[cfg(target_os = "android")]
pub(crate) use window::run_android;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn warn(message: &str) {
    eprintln!("{message}");
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn warn(message: &str) {
    web_sys::console::warn_1(&message.into());
}
