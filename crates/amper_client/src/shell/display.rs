//! Window surface configuration, acquisition and presentation.
#[cfg(not(target_arch = "wasm32"))]
use super::DisplayOutput;
#[cfg(not(target_arch = "wasm32"))]
use super::SurfaceStatus;
#[cfg(not(target_arch = "wasm32"))]
use super::placement::Place;
#[cfg(target_arch = "wasm32")]
use super::present_check::{
    PresentCheck, PresentOutcome, PresentResult, PresentStatus, present_status,
};
#[cfg(target_arch = "wasm32")]
use super::window::Wake;
use super::{
    DisplayStatus, PresentMode, WindowMode,
    gpu::{GpuDevice, Renderer},
    outputs::{self, Fitted},
};
#[cfg(not(target_arch = "wasm32"))]
use crate::settings::Resolution;
use crate::{
    Error,
    app::{FrameRender, RenderSample},
    render::wgpu,
    settings::{Backend, DisplaySettings},
};
use std::sync::Arc;
use wgpu::{
    Backends, CurrentSurfaceTexture, Instance, InstanceDescriptor, PresentMode as WgpuMode,
    Surface, SurfaceConfiguration, SurfaceTexture, TextureViewDescriptor,
};
#[cfg(target_arch = "wasm32")]
use winit::event_loop::EventLoopProxy;
use winit::{dpi::PhysicalSize, event_loop::ActiveEventLoop, window::Window};
#[cfg(not(target_arch = "wasm32"))]
use winit::{
    monitor::{MonitorHandle, VideoModeHandle},
    window::Fullscreen,
};

/// Concrete geometry behind automatic display choices at the start of a trial.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct WindowSnapshot {
    monitor: Option<MonitorHandle>,
    fullscreen: Option<Fullscreen>,
    position: Option<winit::dpi::PhysicalPosition<i32>>,
    size: PhysicalSize<u32>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WindowSnapshot {
    pub(super) fn capture(window: &Window) -> Self {
        Self {
            monitor: window.current_monitor(),
            fullscreen: window.fullscreen(),
            position: window.outer_position().ok(),
            size: window.inner_size(),
        }
    }

    /// Resolve both outputs from the same enumeration. A snapshot without a known
    /// monitor is not evidence that an output was disconnected.
    pub(super) fn fallback(&self, window: &Window) -> (Option<usize>, bool) {
        let primary = window.primary_monitor();
        let mut index = None;
        let mut missing = self.monitor.is_some();
        for (i, monitor) in window.available_monitors().enumerate() {
            if primary.as_ref() == Some(&monitor) {
                index = Some(i);
            }
            if self.monitor.as_ref() == Some(&monitor) {
                missing = false;
            }
        }
        (index, missing)
    }

    fn target(&self, monitors: &Monitors) -> Option<RollbackTarget> {
        let index = monitors
            .iter()
            .position(|(monitor, _)| Some(monitor) == self.monitor.as_ref())?;
        let mode = match &self.fullscreen {
            Some(Fullscreen::Exclusive(m)) => Some(Resolution {
                width: m.size().width,
                height: m.size().height,
                refresh_millihz: Some(m.refresh_rate_millihertz()).filter(|hz| *hz > 0),
            }),
            _ => None,
        };
        Some(RollbackTarget {
            index,
            size: self.size.into(),
            mode,
        })
    }
}

/// Physical choices for this rollback only. Never replace automatic preferences with them.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub(super) struct RollbackTarget {
    pub index: usize,
    pub size: [u32; 2],
    pub mode: Option<Resolution>,
}

#[cfg(not(target_arch = "wasm32"))]
impl RollbackTarget {
    pub(super) fn fit(self, confirmed: &DisplaySettings, status: &DisplayStatus) -> Fitted {
        let mut request = confirmed.clone();
        request.monitor = None;
        request.monitor_name = None;
        if confirmed.window_mode == WindowMode::Exclusive && self.mode.is_some() {
            request.resolution = self.mode;
        }
        let mut fitted = outputs::fit(
            &request,
            &status.outputs,
            Some(self.index),
            status.exclusive,
        );
        if fitted.fallback.is_none() || confirmed.window_mode == WindowMode::Windowed {
            fitted.display = confirmed.clone();
        }
        fitted
    }

    pub(super) fn window_size(self) -> Option<Resolution> {
        (!self.size.contains(&0)).then_some(Resolution {
            width: self.size[0],
            height: self.size[1],
            refresh_millihz: None,
        })
    }
}

impl PresentMode {
    /// Choose the first supported mode in the preference’s fallback order, defaulting to FIFO.
    pub fn resolve(self, supported: &[WgpuMode]) -> WgpuMode {
        use WgpuMode as W;
        let choices: &[W] = match self {
            Self::Fifo => &[W::Fifo],
            Self::FifoRelaxed => &[W::FifoRelaxed, W::Fifo],
            Self::Mailbox => &[W::Mailbox, W::Immediate, W::Fifo],
            Self::Immediate => &[W::Immediate, W::Mailbox, W::Fifo],
            Self::AutoVsync => &[W::FifoRelaxed, W::Fifo],
            Self::AutoNoVsync => &[W::Immediate, W::Mailbox, W::Fifo],
        };
        choices
            .iter()
            .find(|mode| supported.contains(mode))
            .copied()
            .unwrap_or(W::Fifo)
    }
}

/// The surface present mode as the setting that names it.
pub fn present_setting(mode: WgpuMode) -> PresentMode {
    match mode {
        WgpuMode::Fifo => PresentMode::Fifo,
        WgpuMode::FifoRelaxed => PresentMode::FifoRelaxed,
        WgpuMode::Mailbox => PresentMode::Mailbox,
        WgpuMode::Immediate => PresentMode::Immediate,
        WgpuMode::AutoVsync => PresentMode::AutoVsync,
        WgpuMode::AutoNoVsync => PresentMode::AutoNoVsync,
    }
}

/// Live monitors with their exclusive modes, in `DisplayStatus::outputs` order.
#[cfg(not(target_arch = "wasm32"))]
type Monitors = Vec<(MonitorHandle, Vec<VideoModeHandle>)>;

/// One output's position, size, refresh rate and scale, without its mode list. Each is a single
/// query of the window system; the modes are one query per mode on Windows.
#[cfg(not(target_arch = "wasm32"))]
fn describe(monitor: &MonitorHandle) -> DisplayOutput {
    DisplayOutput {
        name: monitor.name(),
        position: monitor.position().into(),
        size: monitor.size().into(),
        refresh_millihz: monitor.refresh_rate_millihertz(),
        scale: monitor.scale_factor(),
        modes: Vec::new(),
    }
}

/// Relists the outputs if they differ from the ones in `status`, for events that fire often
/// (focus, scale). winit 0.30 has no monitor-change event, so this compares each live output's
/// name, position, size, refresh rate and scale with the listed one and enumerates the modes
/// only on a difference. A driver that changes an output's mode list and nothing else is seen at
/// the next display change, which always lists afresh ([apply_window_mode]).
#[cfg(not(target_arch = "wasm32"))]
pub fn refresh_outputs(window: &Window, status: &mut DisplayStatus) {
    let live: Vec<DisplayOutput> = window
        .available_monitors()
        .map(|monitor| describe(&monitor))
        .collect();
    if !outputs::same_monitors(&status.outputs, &live) {
        list_outputs(window, status);
    }
}

/// Lists the outputs into `status` and returns their handles and the output holding the window.
#[cfg(not(target_arch = "wasm32"))]
fn list_outputs(window: &Window, status: &mut DisplayStatus) -> (Monitors, Option<usize>) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    // Wayland ignores exclusive fullscreen and window positions.
    let wayland = matches!(
        window.window_handle().map(|handle| handle.as_raw()),
        Ok(RawWindowHandle::Wayland(_))
    );
    status.exclusive = !wayland;
    status.placement = !wayland;
    let monitors: Monitors = window
        .available_monitors()
        .map(|monitor| {
            let modes = if wayland {
                Vec::new()
            } else {
                monitor.video_modes().collect()
            };
            (monitor, modes)
        })
        .collect();
    let current = window
        .current_monitor()
        .and_then(|current| monitors.iter().position(|(monitor, _)| *monitor == current));
    status.outputs = monitors
        .iter()
        .map(|(monitor, modes)| {
            let mut modes: Vec<Resolution> = modes
                .iter()
                .map(|mode| Resolution {
                    width: mode.size().width,
                    height: mode.size().height,
                    refresh_millihz: Some(mode.refresh_rate_millihertz()).filter(|&hz| hz > 0),
                })
                .collect();
            modes.sort_by_key(|mode| {
                std::cmp::Reverse((mode.width, mode.height, mode.refresh_millihz))
            });
            modes.dedup();
            DisplayOutput {
                modes,
                ..describe(monitor)
            }
        })
        .collect();
    (monitors, current)
}

/// How long the window system has to give a windowed size before the shell reports another one.
#[cfg(any(test, not(target_arch = "wasm32")))]
const WINDOW_SIZE_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// The size, in physical pixels, a windowed mode with a resolution asked for. It holds that size
/// across a scale-factor change and finds a window that ended at another one.
#[cfg(any(test, not(target_arch = "wasm32")))]
#[derive(Debug, Default)]
pub(crate) struct WindowSize {
    /// The size to keep while the mode is windowed with a resolution.
    held: Option<[u32; 2]>,
    /// When the latest request for `held` was made, until it is answered.
    asked: Option<crate::clock::Instant>,
    /// The size an opening window without a resolution was given. Moving it to its output can
    /// change the scale factor, which must not resize it.
    opened: Option<[u32; 2]>,
}

#[cfg(any(test, not(target_arch = "wasm32")))]
impl WindowSize {
    /// Records what `display` asks of the window. Only a windowed mode with a resolution has a size.
    pub fn request(&mut self, display: &DisplaySettings, now: crate::clock::Instant) {
        self.held = (display.window_mode == WindowMode::Windowed)
            .then_some(display.resolution)
            .flatten()
            .map(|mode| [mode.width, mode.height]);
        self.asked = self.held.map(|_| now);
        self.opened = None;
    }

    /// The window opens where the player left it, at `size` rather than the resolution of the
    /// settings. A maximized window has the size the window system picks.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn placed(&mut self, place: Option<&Place>) {
        let Some(place) = place else { return };
        match &mut self.held {
            Some(held) => *held = place.size,
            None => self.opened = Some(place.size),
        }
        if place.maximized {
            self.asked = None;
        }
    }

    /// The window has come to rest, so a later scale change is the player's own move.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn rested(&mut self) {
        self.opened = None;
    }

    /// Neither an exact rollback nor a primary fallback is a new player resize request.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn restored(&mut self, captured: Option<Resolution>) {
        self.asked = None;
        if let Some(size) = captured {
            self.resized([size.width, size.height]);
        }
    }

    /// True while a request waits for [refused](Self::refused) to answer it.
    pub fn waiting(&self) -> bool {
        self.asked.is_some()
    }

    /// The physical size to write back when the scale factor changes, so the window keeps its pixels.
    /// A maximized window gets the size of its new output instead, which is no refusal.
    pub fn scale_changed(
        &mut self,
        maximized: bool,
        now: crate::clock::Instant,
    ) -> Option<[u32; 2]> {
        if maximized {
            self.asked = None;
            return None;
        }
        self.asked = self.held.map(|_| now);
        self.held.or(self.opened)
    }

    /// A size the player dragged the window to. It is held from then on and is not a refusal.
    pub fn resized(&mut self, actual: [u32; 2]) {
        if self.asked.is_none() && self.held.is_some() && !actual.contains(&0) {
            self.held = Some(actual);
        }
    }

    /// Call once a frame, while [waiting](Self::waiting), with the window's inner size. Returns that size once the window system has
    /// had [WINDOW_SIZE_SETTLE] to answer a request and the window is still at another size.
    /// A size within one logical pixel of the request counts as given: a fractional scale rounds.
    pub fn refused(
        &mut self,
        actual: [u32; 2],
        scale: f64,
        now: crate::clock::Instant,
    ) -> Option<[u32; 2]> {
        let (wanted, asked) = self.held.zip(self.asked)?;
        if actual.contains(&0) {
            return None;
        }
        let slack = scale.max(1.0).ceil() as u32;
        if wanted[0].abs_diff(actual[0]) <= slack && wanted[1].abs_diff(actual[1]) <= slack {
            self.asked = None;
            return None;
        }
        if now.saturating_duration_since(asked) < WINDOW_SIZE_SETTLE {
            return None;
        }
        self.asked = None;
        self.held = Some(actual);
        Some(actual)
    }
}

/// Whether `display` asks for the window that `applied` already gave the player. They may have
/// dragged or maximized it since, or moved it to another output. The settings do not follow that,
/// so a change of any other field must leave the window alone.
pub(super) fn same_window(display: &DisplaySettings, applied: &DisplaySettings) -> bool {
    display.window_mode == WindowMode::Windowed
        && applied.window_mode == WindowMode::Windowed
        && display.resolution == applied.resolution
        && display.monitor == applied.monitor
        && display.monitor_name == applied.monitor_name
}

/// How long a window may get no image before its surface is configured again.
#[cfg(any(test, not(target_arch = "wasm32")))]
const NO_IMAGE_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Finds a window that gets no image although the GPU has nothing to do, as when images were lost.
#[cfg(any(test, not(target_arch = "wasm32")))]
#[derive(Debug, Default)]
struct Drought {
    /// The first and the latest of the timeouts in a row.
    timeouts: Option<(crate::clock::Instant, crate::clock::Instant)>,
    /// Set by a new configuration, and moved on by every timeout after it. A window that nobody
    /// sees can time out for good, so another one waits until images have come for the limit or the
    /// surface is a new one. Nothing resizes a hidden window again and again.
    renewed: Option<crate::clock::Instant>,
}

#[cfg(any(test, not(target_arch = "wasm32")))]
impl Drought {
    /// Call after each timeout. True when the surface should be configured again. `idle` tells
    /// whether the GPU has finished its work: a slow one still owes the window its images.
    fn timed_out(&mut self, now: crate::clock::Instant, idle: impl FnOnce() -> bool) -> bool {
        // Nothing was asked of the window for a while, so that time does not count.
        let first = self
            .timeouts
            .filter(|(_, last)| now.saturating_duration_since(*last) < NO_IMAGE_LIMIT)
            .map_or(now, |(first, _)| first);
        self.timeouts = Some((first, now));
        if let Some(renewed) = &mut self.renewed {
            *renewed = now;
            return false;
        }
        if now.saturating_duration_since(first) < NO_IMAGE_LIMIT || !idle() {
            return false;
        }
        self.renewed = Some(now);
        true
    }

    fn got_image(&mut self, now: crate::clock::Instant) {
        self.timeouts = None;
        self.renewed
            .take_if(|since| now.saturating_duration_since(*since) >= NO_IMAGE_LIMIT);
    }

    /// The window cannot get an image now, or its surface was configured.
    fn restart(&mut self) {
        self.timeouts = None;
    }
}

/// What [`apply_with_snapshot`] may do to the window.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WindowChange {
    /// The window has just been made. It goes where the player left it.
    Opening,
    /// The settings may ask for another mode, size or output.
    Asked,
    /// The settings ask for the window that is there: see [`same_window`].
    Kept,
}

#[cfg(not(target_arch = "wasm32"))]
impl WindowChange {
    /// A rollback without its snapshot needs a new place on the primary output.
    pub(super) fn edit(
        display: &DisplaySettings,
        applied: &DisplaySettings,
        fallback: bool,
    ) -> Self {
        if !fallback && same_window(display, applied) {
            Self::Kept
        } else {
            Self::Asked
        }
    }
}

/// Fits `display` to the live outputs, applies it to the window, and returns what it applied.
#[cfg(not(target_arch = "wasm32"))]
pub fn apply_window_mode(
    window: &Window,
    display: &DisplaySettings,
    status: &mut DisplayStatus,
    place: Option<&Place>,
) -> (Fitted, Option<Place>) {
    let (fitted, _, placed) =
        apply_with_snapshot(window, display, status, None, place, WindowChange::Opening);
    (fitted, placed)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn apply_with_snapshot(
    window: &Window,
    display: &DisplaySettings,
    status: &mut DisplayStatus,
    snapshot: Option<&WindowSnapshot>,
    place: Option<&Place>,
    change: WindowChange,
) -> (Fitted, Option<Resolution>, Option<Place>) {
    let (monitors, current) = list_outputs(window, status);
    let target = snapshot.and_then(|saved| saved.target(&monitors));
    let mut fitted = target.map_or_else(
        || outputs::fit(display, &status.outputs, current, status.exclusive),
        |saved| saved.fit(display, status),
    );
    let restored_size = target.and_then(RollbackTarget::window_size);
    if snapshot.is_some()
        && (restored_size.is_none()
            || fitted.display.window_mode != display.window_mode
            || target
                .and_then(|t| t.mode)
                .is_some_and(|m| Some(m) != fitted.mode))
    {
        return (fitted, None, None);
    }
    if change == WindowChange::Kept {
        // The fit may bound the size to the output the player moved the window to. Nothing is
        // asked of the window, so the settings keep the size they had.
        fitted.display.resolution = display.resolution;
        fitted
            .fallback
            .take_if(|fallback| *fallback == super::DisplayFallback::WindowBounded);
        return (fitted, restored_size, None);
    }
    let monitor = fitted.monitor.map(|index| monitors[index].0.clone());
    let fullscreen = match fitted.display.window_mode {
        WindowMode::Windowed => None,
        WindowMode::Borderless => Some(Fullscreen::Borderless(monitor)),
        WindowMode::Exclusive => {
            let mode = fitted.mode.zip(fitted.monitor).and_then(|(mode, index)| {
                monitors[index]
                    .1
                    .iter()
                    .filter(|handle| {
                        // Unknown refresh rates (0) are listed as `None`, as in `list_outputs`.
                        handle.size() == PhysicalSize::new(mode.width, mode.height)
                            && Some(handle.refresh_rate_millihertz()).filter(|&hz| hz > 0)
                                == mode.refresh_millihz
                    })
                    .max_by_key(|handle| handle.bit_depth())
                    .cloned()
            });
            Some(mode.map_or(Fullscreen::Borderless(monitor), Fullscreen::Exclusive))
        }
    };
    // Retain the exact bit depth as well as the refresh rate when the mode still exists.
    let fullscreen = match (target, snapshot.and_then(|s| s.fullscreen.as_ref())) {
        (Some(saved), Some(Fullscreen::Exclusive(mode)))
            if fitted.mode == saved.mode && monitors[saved.index].1.contains(mode) =>
        {
            Some(Fullscreen::Exclusive(mode.clone()))
        }
        _ => fullscreen,
    };
    // A window already on screen stays where the player has it.
    let returning = change == WindowChange::Opening || window.fullscreen().is_some();
    if window.fullscreen() != fullscreen {
        window.set_fullscreen(fullscreen);
    }
    let mut placed = None;
    if fitted.display.window_mode == WindowMode::Windowed {
        placed = place
            .filter(|_| returning && target.is_none())
            .and_then(|place| place.restore(&fitted.display, &status.outputs));
        let position = placed
            .as_ref()
            .and_then(|place| place.position)
            .filter(|_| status.placement);
        // Move first: the size is in physical pixels of the output the window ends up on.
        if let Some([x, y]) = position {
            window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
        }
        let placed_size = placed.as_ref().map(|place| Resolution {
            width: place.size[0],
            height: place.size[1],
            refresh_millihz: None,
        });
        let size = match restored_size.or(placed_size).or(fitted.display.resolution) {
            Some(mode) => {
                // The window system may answer later or with another size; [WindowSize] checks it.
                let _ = window.request_inner_size(PhysicalSize::new(mode.width, mode.height));
                [mode.width, mode.height]
            }
            None => window.outer_size().into(),
        };
        // Move the window only when the game chose an output other than the one holding it.
        if status.placement
            && target.is_some()
            && let Some(position) = snapshot.and_then(|s| s.position)
        {
            window.set_outer_position(position);
        } else if status.placement
            && position.is_none()
            && let Some([x, y]) =
                outputs::chosen_position(&fitted.display, &status.outputs, current, size)
        {
            window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
        }
    }
    (fitted, restored_size, placed)
}

/// Escape can leave fullscreen without changing the saved mode. Only opening the canvas
/// or switching modes should queue a request for the next gesture.
#[cfg(any(test, target_arch = "wasm32"))]
fn browser_fullscreen(applied: Option<&DisplaySettings>, fitted: &DisplaySettings) -> Option<bool> {
    let fullscreen = |display: &DisplaySettings| display.window_mode != WindowMode::Windowed;
    let wanted = fullscreen(fitted);
    (applied.map(fullscreen) != Some(wanted)).then_some(wanted)
}

/// Applies `display` to the canvas. The browser has no exclusive fullscreen or output list.
#[cfg(target_arch = "wasm32")]
pub fn apply_window_mode(
    window: &Window,
    display: &DisplaySettings,
    _status: &mut DisplayStatus,
    fullscreen: &std::rc::Rc<super::fullscreen::Fullscreen>,
    applied: Option<&DisplaySettings>,
) -> Fitted {
    use winit::platform::web::WindowExtWebSys;

    let fitted = outputs::fit(display, &[], None, false);
    if let Some(wanted) = browser_fullscreen(applied, &fitted.display)
        && let Some(canvas) = window.canvas()
    {
        fullscreen.apply(&canvas, wanted);
    }
    let kept = applied.is_some_and(|previous| same_window(display, previous));
    if !kept
        && fitted.display.window_mode == WindowMode::Windowed
        && let Some(mode) = fitted.display.resolution
    {
        let _ = window.request_inner_size(PhysicalSize::new(mode.width, mode.height));
    }
    fitted
}

pub(super) fn drawable_size(window: &Window) -> [u32; 2] {
    // On UIKit the Metal layer and touch coordinates span the whole view.
    #[cfg(target_os = "ios")]
    let size = window.outer_size();
    #[cfg(not(target_os = "ios"))]
    let size = window.inner_size();
    let size = size.into();
    #[cfg(target_arch = "wasm32")]
    let size = shrunk(size, canvas_shrink(size));
    size
}

/// The largest canvas side the browser's GPU can draw.
#[cfg(target_arch = "wasm32")]
pub(super) static CANVAS_LIMIT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(u32::MAX);

/// How much smaller than the page's pixels a canvas of `size` is drawn. The page scales it up.
/// The scale factor and pointer positions shrink with it, so layout and clicks stay in place.
#[cfg(target_arch = "wasm32")]
pub(super) fn canvas_shrink(size: [u32; 2]) -> f64 {
    shrink(
        size,
        CANVAS_LIMIT.load(std::sync::atomic::Ordering::Relaxed),
    )
}

#[cfg(target_arch = "wasm32")]
pub(super) fn window_scale(window: &Window) -> f64 {
    window.scale_factor() * canvas_shrink(window.inner_size().into())
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn window_scale(window: &Window) -> f64 {
    window.scale_factor()
}

#[cfg(any(target_arch = "wasm32", test))]
fn shrink(size: [u32; 2], limit: u32) -> f64 {
    let edge = size[0].max(size[1]);
    if edge > limit {
        f64::from(limit) / f64::from(edge)
    } else {
        1.0
    }
}

#[cfg(any(target_arch = "wasm32", test))]
pub(super) fn shrunk(size: [u32; 2], by: f64) -> [u32; 2] {
    size.map(|edge| {
        if by < 1.0 && edge > 0 {
            ((f64::from(edge) * by).round() as u32).max(1)
        } else {
            edge
        }
    })
}

#[cfg(test)]
#[test]
fn a_canvas_over_the_gpu_limit_is_drawn_smaller_in_the_same_shape() {
    for (size, limit, drawn) in [
        ([2560, 1440], 2048, [2048, 1152]),
        ([3840, 2160], 2048, [2048, 1152]),
        ([1440, 3840], 2048, [768, 2048]),
        ([3840, 2160], 16384, [3840, 2160]),
        ([0, 0], 2048, [0, 0]),
    ] {
        assert_eq!(
            shrunk(size, shrink(size, limit)),
            drawn,
            "{size:?} within {limit}"
        );
    }
}

/// Frames the surface may queue. The setting allows one or two, but Vulkan on Windows always gets
/// two under FIFO: with one, an NVIDIA driver can spin inside the second frame and never present
/// it again, while Windows still reports the window as responding.
fn frame_latency(setting: u32, mode: WgpuMode, backend: wgpu::Backend, windows: bool) -> u32 {
    let latency = setting.clamp(1, 2);
    let fifo = matches!(
        mode,
        WgpuMode::Fifo | WgpuMode::FifoRelaxed | WgpuMode::AutoVsync
    );
    if windows && backend == wgpu::Backend::Vulkan && fifo {
        2
    } else {
        latency
    }
}

fn presentation(
    requested: (PresentMode, u32),
    supported: &[WgpuMode],
    backend: wgpu::Backend,
) -> (WgpuMode, u32) {
    let mode = requested.0.resolve(supported);
    (
        mode,
        frame_latency(requested.1, mode, backend, cfg!(windows)),
    )
}

#[test]
fn replacement_surface_retries_mailbox() {
    let requested = (PresentMode::Mailbox, 1);
    let resolve = |modes: &[WgpuMode]| presentation(requested, modes, wgpu::Backend::Vulkan);
    assert_eq!(resolve(&[WgpuMode::Fifo]).0, WgpuMode::Fifo);
    assert_eq!(
        resolve(&[WgpuMode::Fifo, WgpuMode::Mailbox]),
        (WgpuMode::Mailbox, 1)
    );
}

/// A combined mask lets wgpu choose Vulkan first, so Windows needs separate requests.
fn auto_backends(windows: bool) -> Backends {
    if windows {
        Backends::DX12
    } else if cfg!(target_arch = "wasm32") {
        if cfg!(feature = "webgl2") {
            Backends::GL
        } else {
            Backends::BROWSER_WEBGPU
        }
    } else if cfg!(any(target_os = "macos", target_os = "ios")) {
        Backends::METAL
    } else if cfg!(target_os = "android") {
        Backends::VULKAN | Backends::GL
    } else {
        Backends::VULKAN
    }
}

fn backend_requests(
    backend: Backend,
    env: Option<Backends>,
    windows: bool,
) -> (Backends, Option<Backends>, &'static str) {
    match backend {
        Backend::Auto => match env {
            Some(mask) => (mask, None, "environment"),
            None => (
                auto_backends(windows),
                windows.then_some(Backends::VULKAN),
                "default",
            ),
        },
        Backend::D3d12 => (Backends::DX12, None, "saved"),
        Backend::Vulkan => (Backends::VULKAN, None, "saved"),
    }
}

/// Build a fresh descriptor for each backend or shader compiler attempt.
pub fn descriptor(event_loop: &ActiveEventLoop) -> impl Fn(Backends) -> InstanceDescriptor + use<> {
    let handle = event_loop.owned_display_handle();
    move |backends| {
        amper_client_core::heap_scope!(Wgpu);
        let mut desc =
            InstanceDescriptor::new_with_display_handle_from_env(Box::new(handle.clone()));
        // The x86_64 emulator Vulkan driver crashes in vkSetDebugUtilsObjectNameEXT
        // when naming a descriptor layout. Keep validation and Vulkan itself enabled.
        #[cfg(all(target_os = "android", target_arch = "x86_64"))]
        desc.flags.remove(wgpu::InstanceFlags::DEBUG);
        desc.backends = backends;
        #[cfg(all(target_arch = "wasm32", feature = "webgl2"))]
        {
            // WebGL copies upload slices during submit. Retire their Rust allocations
            // as soon as those calls return. The startup gate uses a real GL fence.
            desc.backend_options.gl.fence_behavior = wgpu::GlFenceBehavior::AutoFinish;
        }
        desc
    }
}

/// How many times in a row a lost surface is recreated before the loss is an error. A native
/// mode switch can lose the surface on consecutive frames; the browser gets one attempt.
const SURFACE_RECREATIONS: u8 = if cfg!(target_arch = "wasm32") { 1 } else { 3 };

/// Window surface, graphics device and active presentation configuration.
pub struct SurfaceGpu {
    #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
    pub(super) recording: Option<crate::capture::startup::Recording>,
    intro: Option<crate::intro::Player>,
    skip_intro: bool,
    #[cfg(not(target_arch = "wasm32"))]
    worker: Option<crate::intro::Worker>,
    #[cfg(not(target_arch = "wasm32"))]
    destroy_on_return: bool,
    /// A worker may report loss during suspend, before a window is available.
    #[cfg(not(target_arch = "wasm32"))]
    intro_lost: bool,
    #[cfg(not(target_arch = "wasm32"))]
    paused_at: Option<std::time::Instant>,
    #[cfg(not(target_arch = "wasm32"))]
    pause_duration: std::time::Duration,
    #[cfg(not(target_arch = "wasm32"))]
    intro_started: Option<std::time::Instant>,
    #[cfg(not(target_arch = "wasm32"))]
    dirty: bool,
    instance: Instance,
    /// Absent during a worker loan or when the platform takes the window away.
    surface: Option<Surface<'static>>,
    config: SurfaceConfiguration,
    supported: Vec<WgpuMode>,
    requested: (PresentMode, u32),
    /// An acquired image was dropped without being presented. Vulkan never gets it back, so the
    /// surface needs a new swapchain before the next acquire.
    image_dropped: bool,
    #[cfg(not(target_arch = "wasm32"))]
    drought: Drought,
    /// Device and queue used to render this window.
    pub gpu: GpuDevice,
    /// Current physical width and height, with zero dimensions suppressing acquisition.
    pub size: [u32; 2],
    /// Surface recreations since the last presented frame.
    recreated: u8,
    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
    first_present_marked: bool,
    #[cfg(target_arch = "wasm32")]
    check: PresentCheck,
    /// While a check is due: set once the browser has finished the last frame, how many frames
    /// in a row it had by the next one, and when the check became due.
    #[cfg(target_arch = "wasm32")]
    caught_up: Option<(Arc<std::sync::OnceLock<()>>, u32, crate::clock::Instant)>,
    #[cfg(target_arch = "wasm32")]
    notify: Option<EventLoopProxy<Wake>>,
    #[cfg(not(target_arch = "wasm32"))]
    status_sent: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pending_status: Option<SurfaceStatus>,
}

/// Surface texture ready for drawing, carrying any request to reconfigure after presentation.
pub struct Acquired {
    texture: SurfaceTexture,
    reconfigure: bool,
}

impl SurfaceGpu {
    pub(super) fn playing(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if self.worker.is_some() {
            return true;
        }
        self.intro.is_some()
    }

    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
    pub(super) fn resume_intro(&mut self) {
        if let Some(intro) = &mut self.intro {
            intro.resume();
        }
    }

    pub(super) fn update_intro_area(&mut self, area: crate::ui::SafeArea) {
        if let Some(intro) = &mut self.intro {
            intro.area = area;
        }
    }

    pub(super) fn skip(&mut self) {
        self.skip_intro = true;
        if let Some(player) = &mut self.intro {
            player.skip();
        }
    }

    pub(super) fn prepare_intro(
        &mut self,
        window: &Arc<Window>,
        area: crate::ui::SafeArea,
    ) -> Result<Option<Acquired>, Error> {
        let Some(frame) = self.acquire(window)? else {
            return Ok(None);
        };
        #[cfg(not(target_arch = "wasm32"))]
        super::timing::mark("intro-surface", "");
        // Until `intro_frame` has presented it: an error or a panic on the way drops the image.
        self.image_dropped = true;
        self.intro = Some(crate::intro::Player::new(&self.gpu, self.format(), area)?);
        Ok(Some(frame))
    }

    pub(super) fn intro_frame(&mut self, window: &Window, frame: Acquired) -> Result<(), Error> {
        // Until it is presented below: every error or panic before drops the image.
        self.image_dropped = true;
        let player = self.intro.as_mut().ok_or("intro unavailable")?;
        window.pre_present_notify();
        #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
        {
            player.recording = self.recording.clone();
        }
        let presented = crate::intro::guard(|| player.present(&self.gpu, frame.texture, || false))?;
        self.image_dropped = !presented;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.intro_started = Some(std::time::Instant::now());
            super::timing::mark("intro start", "");
        }
        self.recreated = 0;
        if frame.reconfigure {
            self.configure(window);
        }
        Ok(())
    }

    pub(super) fn abandon_intro(&mut self, error: &Error) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let elapsed = self
                .intro_started
                .take()
                .map_or(0., |start| start.elapsed().as_secs_f32());
            eprintln!("amper:intro abandon {error}");
            eprintln!("amper:intro end elapsed={elapsed:.3} reason=abandoned");
        }
        #[cfg(target_arch = "wasm32")]
        log::warn!("intro disabled: {error}");
        self.intro = None;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn animate(&mut self) -> Result<(), Error> {
        self.animate_for(cfg!(target_os = "android"))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn animate_for(&mut self, android: bool) -> Result<(), Error> {
        // Android destroys the native window when suspended returns. A
        // thread blocked in acquire cannot guarantee to return it in time.
        if android {
            return Ok(());
        }
        if let Some(player) = self.intro.take() {
            self.worker = Some(crate::intro::Worker::spawn(
                &mut self.surface,
                player,
                &self.gpu,
            )?);
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn collect_stopped(&mut self, window: &Arc<Window>) -> Result<(), Error> {
        if self.worker.as_ref().is_some_and(|worker| worker.retired()) {
            self.handoff(window)?;
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn reclaim(&mut self, suspend: bool) -> bool {
        let Some(worker) = &mut self.worker else {
            return true;
        };
        #[cfg(feature = "capture")]
        let recording = self.recording.is_some();
        #[cfg(not(feature = "capture"))]
        let recording = false;
        let returned = worker.finish(suspend, recording);
        match returned {
            Ok(None) => return false,
            Ok(Some((surface, result))) => {
                self.intro_lost = matches!(&result, Ok((_, crate::intro::Exit::Lost)));
                if !self.destroy_on_return && !self.intro_lost {
                    self.surface = Some(surface);
                }
                match result {
                    Ok((mut player, exit)) => {
                        self.dirty |= exit != crate::intro::Exit::Stopped;
                        player.exclude_pause(std::mem::take(&mut self.pause_duration));
                        eprintln!("amper:intro handoff elapsed={:.3}", player.elapsed());
                        self.intro = Some(player);
                    }
                    Err(error) => {
                        self.abandon_intro(&error.into());
                        self.dirty = true;
                    }
                }
            }
            Err(error) => {
                // Channel disconnection means the worker dropped its surface.
                self.abandon_intro(&error);
            }
        }
        self.destroy_on_return = false;
        self.worker = None;
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn handoff(&mut self, window: &Arc<Window>) -> Result<bool, Error> {
        if self.worker.is_none() {
            return Ok(true);
        }
        if !self.reclaim(false) {
            return Ok(false);
        }
        if self.surface.is_none() {
            self.restore(window)?;
        } else if std::mem::take(&mut self.dirty) {
            self.configure(window);
        }
        Ok(true)
    }

    fn overlay(&mut self, view: &wgpu::TextureView) {
        if self.skip_intro {
            self.skip();
        }
        let Some(intro) = &mut self.intro else {
            return;
        };
        match crate::intro::guard(|| {
            Ok(intro.paint(&self.gpu.device, &self.gpu.queue, view, self.size, true))
        }) {
            Ok(false) => (),
            Ok(true) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    intro.end();
                    self.intro_started = None;
                }
                self.intro = None;
            }
            Err(error) => self.abandon_intro(&error),
        }
    }

    /// Initialize a surface and compatible device for the window.
    ///
    /// # Errors
    ///
    /// Reports surface, adapter, device or configuration setup failures.
    pub async fn new(
        descriptor: impl Fn(Backends) -> InstanceDescriptor,
        window: Arc<Window>,
        display: &mut DisplaySettings,
        saved_display: bool,
        cache_policy: Option<super::gpu::CachePolicy>,
    ) -> Result<Self, Error> {
        let (primary, fallback, backend_source) = if cfg!(target_arch = "wasm32") {
            (auto_backends(false), None, "default")
        } else {
            backend_requests(display.backend, Backends::from_env(), cfg!(windows))
        };
        let select = async |backends| {
            crate::render::instance::create(
                || descriptor(backends),
                async |instance| {
                    let surface = instance.create_surface(Arc::clone(&window))?;
                    #[cfg(target_os = "ios")]
                    amper_platform::ios::fit_layers(&window);
                    let adapter = GpuDevice::select(instance, Some(&surface), false).await?;
                    Ok::<_, Error>((adapter, surface))
                },
            )
            .await
        };
        // Exhaust the D3D12 compiler retries before switching APIs. Device creation
        // and configuration failures below must still reach the caller.
        let crate::render::instance::Selected {
            instance,
            adapter,
            target: surface,
            dxc,
        } = match (select(primary).await, fallback) {
            (Err(error), Some(next)) => {
                super::warn(&format!(
                    "Amper: Auto found no compatible Direct3D 12 adapter ({error}), trying Vulkan"
                ));
                select(next).await?
            }
            (result, _) => result?,
        };
        if cfg!(windows) {
            let reason = match display.backend {
                Backend::Auto if fallback.is_some() => "Windows Auto",
                Backend::Auto => "WGPU_BACKEND",
                _ => "explicit setting",
            };
            super::warn(&format!(
                "Amper: backend {:?} ({reason})",
                adapter.get_info().backend
            ));
        }
        let gpu = GpuDevice::create(
            &instance,
            adapter,
            cache_policy,
            Some((display, saved_display, backend_source)),
            dxc,
        )
        .await?;
        let supported = surface.get_capabilities(&gpu.adapter).present_modes;
        let size: [u32; 2] = drawable_size(&window);
        let mut config = surface
            .get_default_config(&gpu.adapter, size[0].max(1), size[1].max(1))
            .ok_or("adapter has no compatible surface configuration")?;
        let requested = (display.present_mode, display.frame_latency);
        (config.present_mode, config.desired_maximum_frame_latency) =
            presentation(requested, &supported, gpu.adapter.get_info().backend);
        if !config.format.is_srgb() {
            config.view_formats.push(config.format.add_srgb_suffix());
        }
        #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
        if crate::capture::startup::enabled() {
            if !surface
                .get_capabilities(&gpu.adapter)
                .usages
                .contains(wgpu::TextureUsages::COPY_SRC)
            {
                return Err("surface cannot be read for startup recording".into());
            }
            config.usage |= wgpu::TextureUsages::COPY_SRC;
        }
        #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
        if amper_debug::agent::launched() {
            config.usage |=
                surface.get_capabilities(&gpu.adapter).usages & wgpu::TextureUsages::COPY_SRC;
        }
        surface.configure(&gpu.device, &config);
        #[cfg(target_arch = "wasm32")]
        super::marks::mark("amper:surface");
        Ok(Self {
            instance,
            surface: Some(surface),
            #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
            recording: None,
            intro: None,
            skip_intro: false,
            #[cfg(not(target_arch = "wasm32"))]
            worker: None,
            #[cfg(not(target_arch = "wasm32"))]
            destroy_on_return: false,
            #[cfg(not(target_arch = "wasm32"))]
            intro_lost: false,
            #[cfg(not(target_arch = "wasm32"))]
            paused_at: None,
            #[cfg(not(target_arch = "wasm32"))]
            pause_duration: std::time::Duration::ZERO,
            #[cfg(not(target_arch = "wasm32"))]
            intro_started: None,
            #[cfg(not(target_arch = "wasm32"))]
            dirty: false,
            config,
            supported,
            requested,
            image_dropped: false,
            #[cfg(not(target_arch = "wasm32"))]
            drought: Drought::default(),
            gpu,
            size,
            recreated: 0,
            #[cfg(any(target_arch = "wasm32", target_os = "android"))]
            first_present_marked: false,
            #[cfg(target_arch = "wasm32")]
            check: PresentCheck::default(),
            #[cfg(target_arch = "wasm32")]
            caught_up: None,
            #[cfg(target_arch = "wasm32")]
            notify: None,
            #[cfg(not(target_arch = "wasm32"))]
            status_sent: false,
            #[cfg(not(target_arch = "wasm32"))]
            pending_status: None,
        })
    }

    /// Takes the native surface status waiting to be delivered to the game.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn take_status(&mut self) -> Option<SurfaceStatus> {
        self.pending_status.take()
    }

    /// Sets the proxy that delivers a validated browser readback to the event loop.
    #[cfg(target_arch = "wasm32")]
    pub fn set_present_notifier(&mut self, proxy: EventLoopProxy<Wake>) {
        self.notify = Some(proxy);
    }

    /// Accepts a readback result only while its surface generation is still current.
    #[cfg(target_arch = "wasm32")]
    pub fn accept_present(&mut self, result: &PresentResult) -> bool {
        self.check.accept(result)
    }

    /// Texture view format used to render into the surface.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.config.format.add_srgb_suffix()
    }
    pub(super) fn video_caps(&self) -> crate::video::Capabilities {
        // Match the colour target and depth attachment chosen by the High renderer.
        use wgpu::{TextureFormat as F, TextureFormatFeatureFlags as Flags, TextureUsages};
        let depth = if self
            .gpu
            .device
            .features()
            .contains(wgpu::Features::DEPTH32FLOAT_STENCIL8)
        {
            F::Depth32FloatStencil8
        } else {
            F::Depth24PlusStencil8
        };
        let supports = |format, flags| {
            let features = self.gpu.adapter.get_texture_format_features(format);
            features
                .allowed_usages
                .contains(TextureUsages::RENDER_ATTACHMENT)
                && features.flags.contains(flags)
        };
        let hdr_msaa = supports(
            F::Rgba16Float,
            Flags::MULTISAMPLE_X4 | Flags::MULTISAMPLE_RESOLVE,
        ) && supports(depth, Flags::MULTISAMPLE_X4);
        crate::video::Capabilities {
            hdr_msaa,
            large_mobile: false,
            recovering: false,
            deferred: false,
            starting: false,
            edge: self.gpu.device.limits().max_texture_dimension_2d,
            gl: self.gpu.adapter.get_info().backend == wgpu::Backend::Gl,
            modes: self
                .supported
                .iter()
                .copied()
                .map(present_setting)
                .collect(),
        }
    }

    /// Resolved presentation mode used by the surface.
    pub fn present_mode(&self) -> WgpuMode {
        self.config.present_mode
    }
    /// Whether the configured FIFO mode paces presentation against display refresh.
    pub fn waits_for_display(&self) -> bool {
        matches!(
            self.config.present_mode,
            WgpuMode::Fifo | WgpuMode::FifoRelaxed
        )
    }

    /// Revoke presentation even when the window keeps its surface across suspend.
    pub(super) fn stop_presenting(&mut self, release: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.playing() {
            self.paused_at.get_or_insert_with(std::time::Instant::now);
            self.destroy_on_return = release;
            self.reclaim(true);
        }
        if release {
            self.surface = None;
        }
    }

    /// Creates the surface again for `window` (the same one on iOS and in the browser, a new one
    /// on Android) and configures it. The GPU device is reused, so a game does not re-initialise.
    pub fn restore(&mut self, window: &Arc<Window>) -> Result<(), Error> {
        self.size = drawable_size(window);
        // Every way on from here configures the surface, or a later resize from size zero does.
        self.image_dropped = false;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.drought = Drought::default();
            if let Some(start) = self.paused_at.take() {
                let pause = start.elapsed();
                if let Some(intro) = &mut self.intro {
                    intro.exclude_pause(pause);
                } else if self.worker.is_some() {
                    self.pause_duration += pause;
                }
            }
            // A slow acquire can outlive the lifecycle callback. The original
            // surface is still on loan. Never create a parallel Metal layer.
            if !self.reclaim(false) {
                self.dirty = true;
                return Ok(());
            }
            self.dirty = false;
            if self.intro_lost {
                self.check_recreation()?;
                self.intro_lost = false;
            }
        }
        if let Some(surface) = &self.surface {
            // A browser tab or UIKit view kept its surface.
            self.configure_window(surface, window);
            return Ok(());
        }
        let surface = self.instance.create_surface(Arc::clone(window))?;
        #[cfg(target_os = "ios")]
        amper_platform::ios::fit_layers(window);
        let capabilities = surface.get_capabilities(&self.gpu.adapter);
        // The renderer's pipelines were built for this format. A new window on the same adapter
        // reports it again; a different one would need a renderer rebuild, which is an error here
        // rather than a silently wrong draw.
        if !capabilities.formats.contains(&self.config.format) {
            return Err(format!(
                "the new window's surface does not support the renderer's {:?} format",
                self.config.format
            )
            .into());
        }
        self.supported = capabilities.present_modes;
        (
            self.config.present_mode,
            self.config.desired_maximum_frame_latency,
        ) = presentation(
            self.requested,
            &self.supported,
            self.gpu.adapter.get_info().backend,
        );
        #[cfg(target_os = "android")]
        {
            self.first_present_marked = false;
        }
        self.surface = Some(surface);
        if let Some(surface) = &self.surface {
            self.configure_window(surface, window);
        }
        Ok(())
    }

    /// Resolve the presentation mode and the queued frame latency before reconfiguring.
    pub fn apply(&mut self, display: &DisplaySettings, window: &Window) {
        self.requested = (display.present_mode, display.frame_latency);
        let (mode, latency) = presentation(
            self.requested,
            &self.supported,
            self.gpu.adapter.get_info().backend,
        );
        if self.config.present_mode != mode || self.config.desired_maximum_frame_latency != latency
        {
            self.config.present_mode = mode;
            self.config.desired_maximum_frame_latency = latency;
            self.configure(window);
        }
    }

    /// On a size change, update the pixel extent and reconfigure a live surface if both dimensions are nonzero.
    pub fn resize(&mut self, size: [u32; 2], window: &Window) {
        if self.size != size {
            self.size = size;
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.drought = Drought::default();
            }
            self.configure(window);
        }
    }

    /// Gives up an image that will not be drawn. The surface is configured with the next acquire
    /// and not here: the window may be minimized to nothing or suspended.
    pub(super) fn discard(&mut self, image: Option<Acquired>) {
        self.image_dropped |= image.is_some();
    }

    pub(super) fn configure(&mut self, window: &Window) {
        #[cfg(not(target_arch = "wasm32"))]
        self.drought.restart();
        // A window without a size is not configured below.
        self.image_dropped &= self.size.contains(&0);
        #[cfg(not(target_arch = "wasm32"))]
        if self.worker.is_some() {
            self.dirty = true;
        }
        if let Some(surface) = &self.surface {
            self.configure_window(surface, window);
        }
        #[cfg(target_arch = "wasm32")]
        if self.check.reconfigure() {
            super::status::set_window_status(window, "starting");
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _ = window;
    }

    fn configure_window(&self, surface: &Surface<'_>, _window: &Window) {
        if !self.size.contains(&0) {
            let mut config = self.config.clone();
            config.width = self.size[0];
            config.height = self.size[1];
            amper_client_core::heap_scope!(Wgpu, surface.configure(&self.gpu.device, &config));
        }
    }

    fn check_recreation(&mut self) -> Result<(), Error> {
        // Replacing a surface cannot revive a lost device.
        self.gpu.health.check()?;
        if self.recreated >= SURFACE_RECREATIONS {
            return Err("surface lost again before presenting".into());
        }
        self.recreated += 1;
        Ok(())
    }

    /// Acquire the next surface texture, yielding `None` when drawing should be skipped.
    ///
    /// # Errors
    ///
    /// Reports unrecoverable surface or device failures.
    pub fn acquire(&mut self, window: &Arc<Window>) -> Result<Option<Acquired>, Error> {
        if self.size.contains(&0) {
            #[cfg(not(target_arch = "wasm32"))]
            self.drought.restart();
            return Ok(None);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !self.handoff(window)? {
            return Ok(None);
        }
        if self.image_dropped {
            self.configure(window);
        }
        let Some(surface) = self.surface.as_ref() else {
            return Ok(None);
        };
        let acquire = || amper_client_core::heap_scope!(Wgpu, surface.get_current_texture());
        #[cfg(all(test, target_os = "linux"))]
        let current = super::window::menu_tests::ACQUIRE
            .take()
            .unwrap_or_else(acquire);
        #[cfg(not(all(test, target_os = "linux")))]
        let current = acquire();
        let (texture, reconfigure) = match current {
            CurrentSurfaceTexture::Success(texture) => (texture, false),
            CurrentSurfaceTexture::Suboptimal(texture) => (texture, true),
            CurrentSurfaceTexture::Timeout => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let idle = || {
                        let polled = self.gpu.device.poll(wgpu::PollType::Poll);
                        polled.is_ok_and(|status| status.is_queue_empty())
                    };
                    let unseen =
                        window.is_visible() == Some(false) || window.is_minimized() == Some(true);
                    if unseen {
                        self.drought.restart();
                    } else if self.drought.timed_out(crate::clock::Instant::now(), idle) {
                        log::warn!("the window got no image, configuring its surface again");
                        self.configure(window);
                    }
                }
                return Ok(None);
            }
            CurrentSurfaceTexture::Occluded => {
                #[cfg(not(target_arch = "wasm32"))]
                self.drought.restart();
                return Ok(None);
            }
            CurrentSurfaceTexture::Outdated => {
                self.configure(window);
                return Ok(None);
            }
            CurrentSurfaceTexture::Lost => {
                self.check_recreation()?;
                let surface = self.instance.create_surface(Arc::clone(window))?;
                #[cfg(target_os = "ios")]
                amper_platform::ios::fit_layers(window);
                self.surface = Some(surface);
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.drought = Drought::default();
                }
                #[cfg(target_arch = "wasm32")]
                self.check.recreate();
                self.configure(window);
                return Ok(None);
            }
            CurrentSurfaceTexture::Validation => return Err("surface validation failed".into()),
        };
        #[cfg(not(target_arch = "wasm32"))]
        self.drought.got_image(crate::clock::Instant::now());
        Ok(Some(Acquired {
            texture,
            reconfigure,
        }))
    }

    // A clear needs no shaders. Keep this out of scene timing and presentation counts.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn startup_placeholder(&mut self, window: &Arc<Window>) -> Result<(), Error> {
        let Some(frame) = self.acquire(window)? else {
            return Ok(());
        };
        let view = frame.texture.texture.create_view(&Default::default());
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.018,
                        g: 0.022,
                        b: 0.03,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        }));
        self.gpu.queue.submit([encoder.finish()]);
        window.pre_present_notify();
        #[cfg(feature = "capture")]
        if let Some(recording) = &self.recording {
            recording.write(&self.gpu, &frame.texture.texture)?;
        }
        self.gpu.queue.present(frame.texture);
        if frame.reconfigure {
            self.configure(window);
        }
        Ok(())
    }

    /// Draw and present the startup frame through the initial renderer path.
    ///
    /// # Errors
    ///
    /// Submission currently returns success. Check device health separately for asynchronous failures.
    pub fn draw_first_frame(
        &mut self,
        window: &Window,
        renderer: &mut Renderer,
        acquired: Acquired,
        frame: FrameRender<'_>,
    ) -> Result<RenderSample, Error> {
        let view = acquired
            .texture
            .texture
            .create_view(&TextureViewDescriptor {
                format: Some(self.format()),
                ..Default::default()
            });
        let sample = renderer.draw_first_frame(&self.gpu, &view, frame)?;
        self.overlay(&view);
        #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
        if let Some(recording) = &self.recording {
            recording.write(&self.gpu, &acquired.texture.texture)?;
        }
        Ok(self.finish_present(window, acquired, sample, renderer))
    }

    /// Draw and present the acquired frame, collecting render measurements.
    ///
    /// # Errors
    ///
    /// Propagates drawing failures.
    pub fn draw(
        &mut self,
        window: &Window,
        renderer: &mut Renderer,
        acquired: Acquired,
        frame: FrameRender<'_>,
        #[cfg(not(target_arch = "wasm32"))] before_present: impl FnOnce() -> Result<(), Error>,
    ) -> Result<RenderSample, Error> {
        let view = acquired
            .texture
            .texture
            .create_view(&TextureViewDescriptor {
                format: Some(self.format()),
                ..Default::default()
            });
        let sample = renderer.draw(&self.gpu, &view, self.size, frame)?;
        #[cfg(not(target_arch = "wasm32"))]
        before_present()?;
        #[cfg(target_arch = "wasm32")]
        if !self.first_present_marked {
            // A direct start submits the first scene here. A staged one first presents its UI.
            let counts = renderer.pipeline_collector().counts();
            super::marks::mark_counts("amper:pipelines-ready", counts);
            super::marks::mark_counts("amper:pipelines-warm", counts);
        }
        self.overlay(&view);
        #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
        if let Some(recording) = &self.recording {
            recording.write(&self.gpu, &acquired.texture.texture)?;
        }
        #[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
        if let Some(path) = amper_debug::agent::take_shot() {
            let saved =
                crate::capture::readback::save_surface(&self.gpu, &acquired.texture.texture, &path);
            amper_debug::agent::shot_done(saved.map(|()| path).map_err(|e| e.to_string()));
        }
        Ok(self.finish_present(window, acquired, sample, renderer))
    }

    fn finish_present(
        &mut self,
        window: &Window,
        acquired: Acquired,
        mut sample: RenderSample,
        renderer: &Renderer,
    ) -> RenderSample {
        window.pre_present_notify();
        amper_client_core::heap_scope!(Wgpu, self.gpu.queue.present(acquired.texture));
        let collector = renderer.pipeline_collector();
        collector.mark_presented();
        #[cfg(any(target_arch = "wasm32", target_os = "android"))]
        if !self.first_present_marked {
            self.first_present_marked = true;
            #[cfg(target_os = "android")]
            eprintln!("Amper presented on new surface");
            #[cfg(target_arch = "wasm32")]
            super::marks::mark_counts(
                "amper:first-present",
                collector.startup_stats().before_first_present,
            );
        }
        self.recreated = 0;
        sample.presented = true;
        #[cfg(target_arch = "wasm32")]
        self.check_presented(window, renderer.has_scene());
        #[cfg(not(target_arch = "wasm32"))]
        if !self.status_sent {
            self.status_sent = true;
            self.pending_status = Some(SurfaceStatus::Presenting);
        }
        if acquired.reconfigure {
            self.configure(window);
        }
        sample
    }
}

/// Frames in a row the browser must finish in time before the canvas readback.
#[cfg(target_arch = "wasm32")]
const CHECK_AFTER_QUIET_FRAMES: u32 = 10;

/// The readback goes ahead after this long anyway.
#[cfg(target_arch = "wasm32")]
const CHECK_AFTER: std::time::Duration = std::time::Duration::from_secs(15);

#[cfg(target_arch = "wasm32")]
impl SurfaceGpu {
    /// Starts one canvas readback after a few presented frames.
    fn check_presented(&mut self, window: &Window, scene: bool) {
        use winit::platform::web::WindowExtWebSys;

        let due = self.check.presented();
        let generation = self.check.generation();
        if due && self.gpu.adapter.get_info().backend != wgpu::Backend::BrowserWebGpu {
            self.send_result(PresentResult::new(generation, PresentOutcome::Unchecked));
            return;
        }
        let (quiet, since) = match self.caught_up.take() {
            Some((done, quiet, since)) if done.get().is_some() => (quiet + 1, since),
            Some((.., since)) => (0, since),
            None if due => (0, crate::clock::Instant::now()),
            None => return,
        };
        // The readback waits for all submitted work, seconds of it while a scene loads. Ask
        // once the scene is there and the browser keeps up with it, which a slow GPU may never.
        if (!scene || quiet < CHECK_AFTER_QUIET_FRAMES) && since.elapsed() < CHECK_AFTER {
            let done = Arc::new(std::sync::OnceLock::new());
            self.caught_up = Some((done.clone(), quiet, since));
            self.gpu.queue.on_submitted_work_done(move || {
                let _ = done.set(());
            });
            return;
        }
        let Some(canvas) = window.canvas() else {
            self.send_result(PresentResult::new(
                generation,
                PresentOutcome::Failed("missing application canvas".into()),
            ));
            return;
        };
        let (promise, sw, sh) = match bitmap_request(&canvas) {
            Ok(request) => request,
            Err(error) => {
                self.send_result(PresentResult::new(
                    generation,
                    PresentOutcome::Failed(error),
                ));
                return;
            }
        };
        let notify = self.notify.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let outcome = read_bitmap(promise, sw, sh).await;
            if let Some(notify) = notify {
                let _ = notify.send_event(Wake::Present(PresentResult::new(generation, outcome)));
            }
        });
    }

    fn send_result(&self, result: PresentResult) {
        let Some(notify) = &self.notify else {
            log::warn!("client shell: present check result dropped: no event loop proxy");
            return;
        };
        if notify.send_event(Wake::Present(result)).is_err() {
            log::warn!("client shell: present check result dropped: event loop closed");
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn bitmap_request(
    canvas: &web_sys::HtmlCanvasElement,
) -> Result<(js_sys::Promise, i32, i32), String> {
    let window = web_sys::window().ok_or("missing window")?;
    let width = canvas.width() as i32;
    let height = canvas.height() as i32;
    let sw = width.min(16);
    let sh = height.min(16);
    if sw < 1 || sh < 1 {
        return Err("canvas has no drawable size".into());
    }
    let sx = ((width - sw) / 2).max(0);
    let sy = ((height - sh) / 2).max(0);
    let promise = window
        .create_image_bitmap_with_html_canvas_element_and_a_sx_and_a_sy_and_a_sw_and_a_sh(
            canvas, sx, sy, sw, sh,
        )
        .map_err(|error| format!("requesting a canvas bitmap: {error:?}"))?;
    Ok((promise, sw, sh))
}

#[cfg(target_arch = "wasm32")]
async fn read_bitmap(promise: js_sys::Promise, sw: i32, sh: i32) -> PresentOutcome {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let bitmap = match JsFuture::from(promise).await {
        Ok(value) => match value.dyn_into::<web_sys::ImageBitmap>() {
            Ok(bitmap) => bitmap,
            Err(error) => {
                return PresentOutcome::Failed(format!("reading a canvas bitmap: {error:?}"));
            }
        },
        Err(error) => return PresentOutcome::Failed(format!("reading a canvas bitmap: {error:?}")),
    };
    let sampled = (|| -> Result<PresentStatus, JsValue> {
        let offscreen = web_sys::OffscreenCanvas::new(16, 16)?;
        let context = offscreen
            .get_context("2d")?
            .ok_or_else(|| JsValue::from_str("offscreen 2d context unavailable"))?
            .dyn_into::<web_sys::OffscreenCanvasRenderingContext2d>()?;
        context.draw_image_with_image_bitmap(&bitmap, 0.0, 0.0)?;
        let image = context.get_image_data(0, 0, sw, sh)?;
        Ok(present_status(&image.data().to_vec()))
    })();
    match sampled {
        Ok(status) => PresentOutcome::Decided(status),
        Err(error) => PresentOutcome::Failed(format!("sampling a canvas bitmap: {error:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{clock::Instant, settings::Resolution};
    use std::time::Duration;

    fn windowed(width: u32, height: u32) -> DisplaySettings {
        DisplaySettings {
            window_mode: WindowMode::Windowed,
            resolution: Some(Resolution {
                width,
                height,
                refresh_millihz: None,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn vulkan_on_windows_queues_two_frames_under_fifo() {
        use wgpu::Backend as B;
        assert_eq!(frame_latency(1, WgpuMode::Fifo, B::Vulkan, true), 2);
        assert_eq!(frame_latency(1, WgpuMode::FifoRelaxed, B::Vulkan, true), 2);
        assert_eq!(frame_latency(1, WgpuMode::Mailbox, B::Vulkan, true), 1);
        assert_eq!(frame_latency(1, WgpuMode::Fifo, B::Dx12, true), 1);
        assert_eq!(frame_latency(1, WgpuMode::Fifo, B::Vulkan, false), 1);
        assert_eq!(frame_latency(9, WgpuMode::Immediate, B::Dx12, true), 2);
        assert_eq!(frame_latency(0, WgpuMode::Fifo, B::Metal, false), 1);
    }

    #[test]
    fn windows_auto_starts_with_direct3d_only() {
        assert_eq!(auto_backends(true), Backends::DX12);
        assert_eq!(
            backend_requests(Backend::Auto, None, true),
            (Backends::DX12, Some(Backends::VULKAN), "default")
        );
    }

    #[test]
    fn windows_overrides_do_not_enable_automatic_fallback() {
        for (backend, env, expected) in [
            (Backend::Auto, Backends::DX12, Backends::DX12),
            (Backend::Auto, Backends::VULKAN, Backends::VULKAN),
            (Backend::D3d12, Backends::VULKAN, Backends::DX12),
            (Backend::Vulkan, Backends::DX12, Backends::VULKAN),
        ] {
            let (primary, fallback, _) = backend_requests(backend, Some(env), true);
            assert_eq!((primary, fallback), (expected, None));
        }
    }

    #[test]
    fn backend_source_follows_selection_precedence() {
        let env = Some(Backends::DX12);
        assert_eq!(backend_requests(Backend::Vulkan, env, false).2, "saved");
        assert_eq!(backend_requests(Backend::Auto, env, false).2, "environment");
        assert_eq!(backend_requests(Backend::Auto, None, false).2, "default");
    }

    #[test]
    fn the_auto_backend_matches_the_platform() {
        let expected = if cfg!(target_arch = "wasm32") {
            if cfg!(feature = "webgl2") {
                Backends::GL
            } else {
                Backends::BROWSER_WEBGPU
            }
        } else if cfg!(target_os = "windows") {
            Backends::DX12
        } else if cfg!(any(target_os = "macos", target_os = "ios")) {
            Backends::METAL
        } else if cfg!(target_os = "android") {
            Backends::VULKAN | Backends::GL
        } else {
            Backends::VULKAN
        };
        assert_eq!(auto_backends(cfg!(windows)), expected);
    }

    #[test]
    fn a_scale_change_keeps_the_windowed_size_in_physical_pixels() {
        // wall-clock: epoch, the base the test adds its own times to
        let now = Instant::now();
        let mut size = WindowSize::default();
        size.request(&windowed(1600, 900), now);
        assert!(size.waiting());
        // The compositor announces scale 2: the shell writes the same pixels back.
        assert_eq!(size.scale_changed(false, now), Some([1600, 900]));
        assert_eq!(size.refused([1600, 900], 2.0, now), None);
        // A size the player dragged to is the one a later scale change keeps.
        size.resized([1000, 700]);
        assert_eq!(size.scale_changed(false, now), Some([1000, 700]));
        // Borderless and a window without a resolution have no size to keep.
        size.request(&DisplaySettings::default(), now);
        assert_eq!(size.scale_changed(false, now), None);
        let mut free = windowed(1, 1);
        free.resolution = None;
        size.request(&free, now);
        assert_eq!(size.scale_changed(false, now), None);
    }

    #[test]
    fn a_light_edit_after_escape_does_not_request_browser_fullscreen_again() {
        let window = windowed(640, 360);
        let mut full = window.clone();
        full.window_mode = WindowMode::Borderless;
        assert_eq!(browser_fullscreen(None, &full), Some(true));
        let mut edited = full.clone();
        edited.quality.point_lights = 3;
        assert_eq!(browser_fullscreen(Some(&full), &edited), None);
        assert_eq!(browser_fullscreen(Some(&edited), &window), Some(false));
        assert_eq!(browser_fullscreen(Some(&window), &full), Some(true));
        assert_eq!(browser_fullscreen(Some(&window), &windowed(800, 600)), None);
    }

    #[test]
    fn only_a_window_setting_asks_the_window_for_anything() {
        let applied = windowed(1600, 900);
        let mut display = applied.clone();
        display.set_preset(crate::settings::QualityPreset::Low);
        display.quality.point_lights = 3;
        display.present_mode = PresentMode::Immediate;
        display.frame_cap = Some(77);
        display.frame_latency = 2;
        display.render_scale = Some(0.6);
        assert!(same_window(&display, &applied));
        #[cfg(not(target_arch = "wasm32"))]
        {
            assert_eq!(
                WindowChange::edit(&display, &applied, false),
                WindowChange::Kept
            );
            assert_eq!(
                WindowChange::edit(&display, &applied, true),
                WindowChange::Asked
            );
        }

        let changes: [fn(&mut DisplaySettings); 4] = [
            |display| display.resolution = windowed(1280, 720).resolution,
            |display| display.monitor = Some(1),
            |display| display.monitor_name = Some("DP-2".into()),
            |display| display.window_mode = WindowMode::Borderless,
        ];
        for change in changes {
            let mut other = display.clone();
            change(&mut other);
            assert!(!same_window(&other, &applied));
            assert!(!same_window(&applied, &other));
            #[cfg(not(target_arch = "wasm32"))]
            assert_eq!(
                WindowChange::edit(&other, &applied, false),
                WindowChange::Asked
            );
        }
    }

    #[test]
    fn a_window_that_ends_at_another_size_is_reported_once() {
        // wall-clock: epoch, the base the test adds its own times to
        let now = Instant::now();
        let late = now + WINDOW_SIZE_SETTLE;
        let mut size = WindowSize::default();
        size.request(&windowed(1600, 900), now);
        // The window system has time to answer, and a minimized window says nothing.
        assert_eq!(size.refused([3840, 1500], 2.0, now), None);
        assert_eq!(size.refused([0, 0], 2.0, late), None);
        assert_eq!(size.refused([3840, 1500], 2.0, late), Some([3840, 1500]));
        assert_eq!(
            size.refused([3840, 1500], 2.0, late + Duration::from_secs(1)),
            None
        );
        // The size it gave is the one held from then on.
        assert_eq!(size.scale_changed(false, late), Some([3840, 1500]));
        // Maximized on another output: the size there is held, and was never refused.
        assert_eq!(size.scale_changed(true, late), None);
        assert!(!size.waiting());
        size.resized([2560, 1380]);
        assert_eq!(size.scale_changed(false, late), Some([2560, 1380]));

        // A fractional scale rounds to the logical pixel: that is not a refusal.
        size.request(&windowed(1600, 900), now);
        assert_eq!(size.refused([1601, 900], 1.5, late), None);
        assert!(!size.waiting());
        // An answered request stays answered when the player resizes the window later.
        size.resized([800, 600]);
        assert_eq!(
            size.refused([800, 600], 1.5, late + Duration::from_secs(1)),
            None
        );
    }

    /// The seconds, out of `from..to`, at which a window that only times out is configured again.
    fn renewals(drought: &mut Drought, start: Instant, from: u64, to: u64) -> Vec<u64> {
        (from..to)
            .filter(|&s| drought.timed_out(start + Duration::from_secs(s), || true))
            .collect()
    }

    #[test]
    fn a_window_without_images_is_configured_again_once() {
        // wall-clock: epoch for the simulated image times
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut drought = Drought::default();
        assert_eq!(renewals(&mut drought, start, 0, 100), [2]);

        // Hidden, it takes the few images of the new surface and then gets none again.
        drought.got_image(at(100));
        assert!(renewals(&mut drought, start, 101, 200).is_empty());
        drought.got_image(at(200));
        assert!(renewals(&mut drought, start, 201, 300).is_empty());

        // Images keep coming, so the next loss is a new one.
        for s in 300..303 {
            drought.got_image(at(s));
        }
        assert_eq!(renewals(&mut drought, start, 303, 400), [305]);
    }

    #[test]
    fn only_an_idle_gpu_and_time_in_a_row_configure_a_window_again() {
        // wall-clock: epoch for the simulated GPU and image times
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        // A slow GPU still works on the frames that hold the images.
        let mut drought = Drought::default();
        assert!(!(0..100).any(|s| drought.timed_out(at(s), || false)));
        assert!(drought.timed_out(at(100), || true));

        // The GPU is not even asked before the limit.
        let mut drought = Drought::default();
        assert!(!drought.timed_out(at(0), || panic!("asked")));
        assert!(!drought.timed_out(at(1), || panic!("asked")));
        // An image, a new surface or a covered window starts the count again.
        drought.got_image(at(1));
        assert!(renewals(&mut drought, start, 2, 4).is_empty());
        drought.restart();
        assert!(renewals(&mut drought, start, 4, 6).is_empty());
        // So does the time a minimized window asked for nothing.
        assert!(renewals(&mut drought, start, 600, 602).is_empty());
        assert_eq!(renewals(&mut drought, start, 602, 603), [602]);
    }
}

/// Needs a window, and a process can have only one event loop, so the intro test calls it.
#[cfg(all(test, target_os = "linux", feature = "intro"))]
fn a_dragged_window_keeps_its_size(window: &Window) {
    let applied = DisplaySettings {
        window_mode: WindowMode::Windowed,
        resolution: Some(Resolution {
            width: 640,
            height: 360,
            refresh_millihz: None,
        }),
        ..Default::default()
    };
    let mut display = applied.clone();
    display.quality.bloom = !display.quality.bloom;
    // A tiling window manager can choose its own size. That size must also survive the edit.
    let dragged = PhysicalSize::new(500, 300);
    let _ = window.request_inner_size(dragged);
    // wall-clock: the window manager is another process
    std::thread::sleep(std::time::Duration::from_millis(100));
    let before = window.inner_size();
    let change = WindowChange::edit(&display, &applied, false);
    assert_eq!(change, WindowChange::Kept);
    let mut status = DisplayStatus::default();
    let (fitted, ..) = apply_with_snapshot(window, &display, &mut status, None, None, change);
    // wall-clock: as above
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(window.inner_size(), before);
    assert_eq!(fitted.display.resolution, applied.resolution);
}

/// Leaves the surface one image: the others are acquired and never presented.
#[cfg(all(test, target_os = "linux", feature = "intro"))]
fn leave_one_image(surface: &mut SurfaceGpu, window: &Window) {
    let taken = |surface: &SurfaceGpu| {
        let images = surface.surface.as_ref().unwrap();
        !matches!(images.get_current_texture(), CurrentSurfaceTexture::Timeout)
    };
    surface.configure(window);
    let images = (0..16).take_while(|_| taken(surface)).count();
    assert!((1..16).contains(&images), "{images} images");
    surface.configure(window);
    for _ in 1..images {
        assert!(taken(surface));
    }
}

/// Vulkan never gives a dropped image back. Needs a window too, see above.
#[cfg(all(test, target_os = "linux", feature = "intro"))]
fn a_lost_image_does_not_freeze_the_window(surface: &mut SurfaceGpu, window: &Arc<Window>) {
    use crate::{
        intro::{BETWEEN, Player},
        ui::SafeArea,
    };
    use std::{sync::mpsc, time::Duration};

    // The game takes over between the thread's acquire and its look at the stop signal.
    leave_one_image(surface, window);
    let (acquired, has_image) = mpsc::sync_channel(1);
    let (go, wait) = mpsc::sync_channel(1);
    *BETWEEN.lock().unwrap() = Some((acquired, wait));
    surface.animate().unwrap();
    has_image.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(!surface.handoff(window).unwrap(), "the thread still has it");
    go.send(()).unwrap();
    // wall-clock: the thread ends on its own time
    let released = std::time::Instant::now();
    while !surface.handoff(window).unwrap() {
        assert!(released.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(surface.intro.is_some());
    let image = surface.acquire(window).unwrap();
    assert!(image.is_some(), "frozen after the handover");
    surface.discard(image);

    // The picture's setup or its sound fails, so nothing presents the image.
    leave_one_image(surface, window);
    let image = surface.prepare_intro(window, SafeArea::ZERO).unwrap();
    assert!(image.is_some());
    drop(image);
    let image = surface.acquire(window).unwrap();
    assert!(image.is_some(), "frozen after a failed setup");
    surface.discard(image);

    // Drawing the picture fails.
    leave_one_image(surface, window);
    let image = surface.acquire(window).unwrap().unwrap();
    surface.intro = None;
    assert!(surface.intro_frame(window, image).is_err());
    let image = surface.acquire(window).unwrap();
    assert!(image.is_some(), "frozen after a failed picture");
    surface.discard(image);
    surface.intro = Some(Player::new(&surface.gpu, surface.format(), SafeArea::ZERO).unwrap());

    // Images are lost where nothing notices it.
    let lose_images = |surface: &mut SurfaceGpu| {
        leave_one_image(surface, window);
        drop(surface.acquire(window).unwrap().unwrap());
    };
    let recovers = |surface: &mut SurfaceGpu| {
        // wall-clock: each acquire without an image waits a second
        let lost = std::time::Instant::now();
        while lost.elapsed() < Duration::from_secs(8) {
            if let Some(image) = surface.acquire(window).unwrap() {
                surface.discard(Some(image));
                return true;
            }
        }
        false
    };
    lose_images(surface);
    assert!(recovers(surface), "frozen for good");
    // Another size makes the surface a new one, so losing its images at once is no hidden window.
    let size = surface.size;
    surface.resize([480, 270], window);
    surface.resize(size, window);
    lose_images(surface);
    assert!(recovers(surface), "frozen after a resize");
}

#[cfg(all(test, target_os = "linux"))]
#[test]
#[cfg(feature = "intro")]
fn intro_surface_retry_reconfigure_and_suspend() {
    use winit::{
        application::ApplicationHandler, event_loop::EventLoop,
        platform::x11::EventLoopBuilderExtX11,
    };
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    struct Probe(Option<Arc<Window>>);
    impl ApplicationHandler for Probe {
        fn window_event(
            &mut self,
            _: &ActiveEventLoop,
            _: winit::window::WindowId,
            _: winit::event::WindowEvent,
        ) {
        }
        fn resumed(&mut self, events: &ActiveEventLoop) {
            let window = events.create_window(
                Window::default_attributes()
                    .with_inner_size(winit::dpi::PhysicalSize::new(640, 360)),
            );
            self.0 = Some(Arc::new(window.unwrap()));
        }
        fn about_to_wait(&mut self, events: &ActiveEventLoop) {
            let Some(window) = self.0.take_if(|window| window.is_visible() == Some(true)) else {
                return;
            };
            let mut display = DisplaySettings::default();
            let mut surface = pollster::block_on(SurfaceGpu::new(
                descriptor(events),
                window.clone(),
                &mut display,
                false,
                None,
            ))
            .unwrap();
            for failure in [
                CurrentSurfaceTexture::Timeout,
                CurrentSurfaceTexture::Outdated,
                CurrentSurfaceTexture::Lost,
            ] {
                super::window::menu_tests::ACQUIRE.set(Some(failure));
                assert!(
                    surface
                        .prepare_intro(&window, crate::ui::SafeArea::ZERO)
                        .unwrap()
                        .is_none()
                );
                assert!(!surface.playing());
            }
            let original = surface.size;
            surface.resize([480, 270], &window);
            let frame = surface
                .prepare_intro(&window, crate::ui::SafeArea::ZERO)
                .unwrap()
                .unwrap();
            surface.intro_frame(&window, frame).unwrap();
            // Android must be able to destroy the window immediately, even
            // before the first game acquisition would retire a presenter.
            surface.animate_for(true).unwrap();
            assert!(surface.worker.is_none() && surface.surface.is_some());
            surface.stop_presenting(true);
            assert!(surface.worker.is_none() && surface.surface.is_none());
            surface.restore(&window).unwrap();
            assert!(surface.intro.is_some());
            surface.resize([480, 270], &window);
            surface.animate().unwrap();
            surface.resize(original, &window);
            assert!(surface.dirty);
            surface.handoff(&window).unwrap();
            assert!(!surface.dirty);
            assert!(surface.surface.is_some());
            surface.animate().unwrap();
            display.frame_latency = if surface.config.desired_maximum_frame_latency == 1 {
                2
            } else {
                1
            };
            surface.apply(&display, &window);
            assert!(surface.dirty);
            surface.handoff(&window).unwrap();
            assert!(!surface.dirty);
            // Stall the presenter beyond the callback budget. Resume cannot
            // manufacture a second surface while the original is outstanding.
            let (worker, release, done) = crate::intro::Worker::stalled(
                surface.surface.take().unwrap(),
                surface.intro.take().unwrap(),
                crate::intro::Exit::Stopped,
            );
            surface.worker = Some(worker);
            surface.stop_presenting(false);
            assert!(surface.surface.is_none() && surface.worker.is_some());
            surface.restore(&window).unwrap();
            assert!(surface.surface.is_none() && surface.worker.is_some());
            release.send(()).unwrap();
            done.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            assert!(surface.handoff(&window).unwrap());
            assert!(surface.surface.is_some() && surface.intro.is_some());
            assert_eq!(surface.recreated, 0);
            // Loss reported after resume still consumes a recreation attempt.
            let (worker, release, done) = crate::intro::Worker::stalled(
                surface.surface.take().unwrap(),
                surface.intro.take().unwrap(),
                crate::intro::Exit::Lost,
            );
            surface.worker = Some(worker);
            surface.stop_presenting(false);
            surface.restore(&window).unwrap();
            release.send(()).unwrap();
            done.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            assert!(surface.handoff(&window).unwrap());
            assert!(surface.surface.is_some() && surface.intro.is_some());
            assert_eq!(surface.recreated, 1);
            a_lost_image_does_not_freeze_the_window(&mut surface, &window);
            surface.animate().unwrap();
            surface.stop_presenting(false);
            assert!(surface.surface.is_some() && surface.worker.is_none());
            surface.restore(&window).unwrap();
            surface.animate().unwrap();
            surface.stop_presenting(true);
            assert!(surface.worker.is_none() && surface.surface.is_none());
            surface.restore(&window).unwrap();
            assert!(surface.surface.is_some());
            a_dragged_window_keeps_its_size(&window);
            // A window nobody sees is left as it is, however long it gets no image.
            surface.resize(window.inner_size().into(), &window);
            leave_one_image(&mut surface, &window);
            drop(surface.acquire(&window).unwrap().unwrap());
            window.set_visible(false);
            for _ in 0..5 {
                assert!(surface.acquire(&window).unwrap().is_none(), "configured");
            }
            events.exit();
        }
    }
    EventLoop::builder()
        .with_x11()
        .with_any_thread(true)
        .build()
        .unwrap()
        .run_app(&mut Probe(None))
        .unwrap();
}
