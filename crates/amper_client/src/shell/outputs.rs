//! Display outputs, display change results, and the rules that fit settings to live outputs.

use super::{PresentMode, WindowMode};
use crate::settings::{DisplaySettings, Resolution};

/// One display output the window system reports.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayOutput {
    /// The window system's name for the output, if it reports one.
    pub name: Option<String>,
    /// Top-left corner on the desktop, in physical pixels.
    pub position: [i32; 2],
    /// Desktop size in physical pixels.
    pub size: [u32; 2],
    /// Current refresh rate in thousandths of a hertz when reported.
    pub refresh_millihz: Option<u32>,
    /// Physical pixels per logical unit on this output.
    pub scale: f64,
    /// Exclusive fullscreen modes, largest and fastest first. Empty without exclusive fullscreen.
    pub modes: Vec<Resolution>,
}

/// Why the shell changed a display request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayFallback {
    /// The chosen output is gone, so the window stays on a visible one.
    OutputRemoved,
    /// The output has no exclusive mode at the requested size, so the shell uses borderless.
    ModeUnavailable,
    /// The window system has no exclusive fullscreen, so the shell uses borderless.
    ExclusiveUnsupported,
    /// The requested window was larger than the output, so the shell bounded it.
    WindowBounded,
    /// The window system gave the window another size. The resolution holds the size it gave.
    WindowSizeRefused,
}

/// What the shell applied for the current display settings.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayApplied {
    /// Window mode selected after display fitting.
    pub window_mode: WindowMode,
    /// Index in `DisplayStatus::outputs`, when the window system lists outputs.
    pub monitor: Option<usize>,
    /// The exclusive mode in use; `None` when windowed or borderless.
    pub mode: Option<Resolution>,
    /// Surface size in physical pixels at the latest presented frame.
    pub framebuffer: [u32; 2],
    /// The present mode the surface uses.
    pub present_mode: PresentMode,
    /// Scene resolution multiplier relative to the framebuffer.
    pub render_scale: f32,
    /// True once a frame has presented with these settings. Offer Keep only after this.
    pub presented: bool,
    /// Why the shell changed the request. The settings the game sees hold the changed values.
    pub fallback: Option<DisplayFallback>,
}

/// Native outputs and the result of the latest display change. Empty in the browser and headless.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayStatus {
    /// Outputs in `DisplaySettings::monitor` index order.
    pub outputs: Vec<DisplayOutput>,
    /// Whether the window system has exclusive fullscreen. False on Wayland and in the browser.
    pub exclusive: bool,
    /// Whether the shell can move the window to another output. False on Wayland and in the browser.
    pub placement: bool,
    /// Most recent applied display configuration and its presentation result, if available.
    pub applied: Option<DisplayApplied>,
    /// Why the latest display change was rejected. The settings went back to `applied`.
    /// Also says when the game started with another graphics quality than the stored one, because
    /// the start before showed no picture. It stays until the next display change.
    pub error: Option<String>,
    /// Time left to keep a display change with `ShellRequests::confirm_display` before the shell
    /// reverts it. `None` when no change is waiting. The shell updates it once a frame on its own
    /// clock; a change deferred while the renderer warms holds the full time until it applies.
    /// `None` while a new quality waits to stand still, and until a picture was drawn with it.
    pub confirm_remaining: Option<std::time::Duration>,
}

impl DisplayApplied {
    pub(crate) fn new(fitted: &Fitted, present_mode: PresentMode, framebuffer: [u32; 2]) -> Self {
        Self {
            window_mode: fitted.display.window_mode,
            monitor: fitted.monitor,
            mode: fitted.mode,
            framebuffer,
            present_mode,
            render_scale: fitted.display.render_scale(),
            presented: false,
            fallback: fitted.fallback,
        }
    }
}

/// Display settings fitted to the live outputs.
#[derive(Debug, PartialEq)]
pub(crate) struct Fitted {
    pub display: DisplaySettings,
    /// The output that shows the window.
    pub monitor: Option<usize>,
    /// The exclusive mode to request.
    pub mode: Option<Resolution>,
    pub fallback: Option<DisplayFallback>,
}

/// True when `live` is the outputs in `listed`, in the same order. Mode lists are not compared:
/// `live` comes without them, so the shell can skip enumerating modes while nothing else changed.
#[cfg(any(test, not(target_arch = "wasm32")))]
pub(crate) fn same_monitors(listed: &[DisplayOutput], live: &[DisplayOutput]) -> bool {
    listed.len() == live.len()
        && listed.iter().zip(live).all(|(listed, live)| {
            (
                &listed.name,
                listed.position,
                listed.size,
                listed.refresh_millihz,
                listed.scale,
            ) == (
                &live.name,
                live.position,
                live.size,
                live.refresh_millihz,
                live.scale,
            )
        })
}

/// Drops the recorded output name when the game picked another output index.
pub(crate) fn forget_stale_name(display: &mut DisplaySettings, applied: &DisplaySettings) {
    if display.monitor != applied.monitor && display.monitor_name == applied.monitor_name {
        display.monitor_name = None;
    }
}

/// Fits `display` to `outputs`. `current` is the output that holds the window.
pub(crate) fn fit(
    display: &DisplaySettings,
    outputs: &[DisplayOutput],
    current: Option<usize>,
    exclusive: bool,
) -> Fitted {
    let mut display = display.clone();
    let mut fallback = None;
    let visible = current
        .filter(|&index| index < outputs.len())
        .or((!outputs.is_empty()).then_some(0));
    // The name finds the chosen output after the list reorders or loses an earlier entry.
    let chosen = match (display.monitor, &display.monitor_name) {
        (None, _) => None,
        (Some(index), Some(name)) => Some(
            if outputs
                .get(index)
                .is_some_and(|o| o.name.as_ref() == Some(name))
            {
                Some(index)
            } else {
                outputs.iter().position(|o| o.name.as_ref() == Some(name))
            },
        ),
        (Some(index), None) => Some((index < outputs.len()).then_some(index)),
    };
    let monitor = match chosen {
        Some(Some(index)) => {
            display.monitor = Some(index);
            display.monitor_name = outputs[index].name.clone().filter(|name| {
                outputs
                    .iter()
                    .filter(|o| o.name.as_ref() == Some(name))
                    .count()
                    == 1
            });
            Some(index)
        }
        Some(None) if !outputs.is_empty() => {
            fallback = Some(DisplayFallback::OutputRemoved);
            display.monitor = None;
            display.monitor_name = None;
            visible
        }
        _ => {
            if display.monitor.is_none() {
                display.monitor_name = None;
            }
            visible
        }
    };
    let output = monitor.map(|index| &outputs[index]);
    let mut mode = None;
    match display.window_mode {
        WindowMode::Windowed => {
            if let (Some(size), Some(output)) = (&mut display.resolution, output)
                && !output.size.contains(&0)
                && (size.width > output.size[0] || size.height > output.size[1])
            {
                size.width = size.width.min(output.size[0]);
                size.height = size.height.min(output.size[1]);
                fallback.get_or_insert(DisplayFallback::WindowBounded);
            }
        }
        WindowMode::Borderless => {}
        WindowMode::Exclusive => {
            mode = output
                .filter(|_| exclusive)
                .and_then(|output| exclusive_mode(output, display.resolution));
            match (mode, &mut display.resolution) {
                (Some(found), Some(requested)) if requested.refresh_millihz.is_some() => {
                    requested.refresh_millihz = found.refresh_millihz;
                }
                (Some(_), _) => {}
                (None, _) => {
                    display.window_mode = WindowMode::Borderless;
                    display.resolution = None;
                    fallback.get_or_insert(if exclusive {
                        DisplayFallback::ModeUnavailable
                    } else {
                        DisplayFallback::ExclusiveUnsupported
                    });
                }
            }
        }
    }
    Fitted {
        display,
        monitor,
        mode,
        fallback,
    }
}

/// The output's mode at the requested size, or at its desktop size, nearest the requested refresh.
fn exclusive_mode(output: &DisplayOutput, requested: Option<Resolution>) -> Option<Resolution> {
    let size = requested.map_or(output.size, |mode| [mode.width, mode.height]);
    let refresh = requested.and_then(|mode| mode.refresh_millihz);
    output
        .modes
        .iter()
        .filter(|mode| [mode.width, mode.height] == size)
        .max_by_key(|mode| {
            let rate = mode.refresh_millihz.unwrap_or(0);
            (
                refresh.map_or(0, |desired| u32::MAX - desired.abs_diff(rate)),
                rate,
            )
        })
        .copied()
}

/// The window position that centers a window of `size` on `output`.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) fn centered(output: &DisplayOutput, size: [u32; 2]) -> [i32; 2] {
    let offset = |axis: usize| {
        let spare = (i64::from(output.size[axis]) - i64::from(size[axis])).max(0) / 2;
        output.position[axis].saturating_add(i32::try_from(spare).unwrap_or(i32::MAX))
    };
    [offset(0), offset(1)]
}

/// Where a window of `size` goes when the settings choose another output than the one holding it.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) fn chosen_position(
    display: &DisplaySettings,
    outputs: &[DisplayOutput],
    current: Option<usize>,
    size: [u32; 2],
) -> Option<[i32; 2]> {
    let index = display.monitor.filter(|&index| Some(index) != current)?;
    // `fit` keeps the choice while no output is listed.
    Some(centered(outputs.get(index)?, size))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u32, height: u32, hz: u32) -> Resolution {
        Resolution {
            width,
            height,
            refresh_millihz: Some(hz * 1_000),
        }
    }

    fn output(name: &str, x: i32) -> DisplayOutput {
        DisplayOutput {
            name: Some(name.into()),
            position: [x, 0],
            size: [1920, 1080],
            refresh_millihz: Some(60_000),
            scale: 1.0,
            modes: vec![
                mode(1920, 1080, 144),
                mode(1920, 1080, 60),
                mode(1280, 720, 60),
            ],
        }
    }

    fn on(monitor: usize, name: &str, window_mode: WindowMode) -> DisplaySettings {
        DisplaySettings {
            window_mode,
            monitor: Some(monitor),
            monitor_name: Some(name.into()),
            ..Default::default()
        }
    }

    #[test]
    fn video_duplicate_monitor_names_keep_the_selected_index() {
        let outputs = [output("Panel", 0), output("Panel", 1920)];
        let selected = on(1, "Panel", WindowMode::Borderless);
        let first = fit(&selected, &outputs, Some(0), true);
        assert_eq!(first.display.monitor_name, None);
        assert_eq!(first.monitor, Some(1));
        let unique = [output("Panel", 0), output("Other", 1920)];
        assert_eq!(fit(&selected, &unique, Some(1), true).monitor, Some(0));
        assert_eq!(
            fit(&first.display, &outputs, Some(0), true).monitor,
            Some(1)
        );
    }

    #[test]
    fn modes_are_listed_again_only_when_an_output_changes() {
        let listed = [output("DP-1", 0), output("DP-2", 1920)];
        // The window system's answer without the mode enumeration.
        let live: Vec<DisplayOutput> = listed
            .iter()
            .map(|output| DisplayOutput {
                modes: Vec::new(),
                ..output.clone()
            })
            .collect();
        assert!(same_monitors(&listed, &live));
        assert!(same_monitors(&[], &[]));

        let changed = |change: fn(&mut Vec<DisplayOutput>)| {
            let mut live = live.clone();
            change(&mut live);
            !same_monitors(&listed, &live)
        };
        assert!(changed(|live| live.truncate(1)), "unplugged");
        assert!(
            changed(|live| live.push(output("DP-3", 3840))),
            "plugged in"
        );
        assert!(changed(|live| live.swap(0, 1)), "reordered");
        assert!(
            changed(|live| live[1].name = Some("HDMI-1".into())),
            "swapped"
        );
        assert!(changed(|live| live[1].position = [0, 1080]), "moved");
        assert!(changed(|live| live[0].size = [2560, 1440]), "resized");
        assert!(
            changed(|live| live[0].refresh_millihz = Some(144_000)),
            "refresh"
        );
        assert!(changed(|live| live[0].scale = 1.5), "scale");
    }

    #[test]
    fn removed_output_falls_back_to_the_visible_output() {
        let saved = on(1, "DP-2", WindowMode::Exclusive);
        let fitted = fit(&saved, &[output("HDMI-1", 0)], Some(0), true);
        assert_eq!(fitted.fallback, Some(DisplayFallback::OutputRemoved));
        assert_eq!(fitted.monitor, Some(0));
        assert_eq!(
            (fitted.display.monitor, fitted.display.monitor_name),
            (None, None)
        );
        // The recovery keeps the exclusive request on the output that remains.
        assert_eq!(fitted.display.window_mode, WindowMode::Exclusive);
        assert_eq!(fitted.mode, Some(mode(1920, 1080, 144)));
    }

    #[test]
    fn reordered_outputs_keep_the_chosen_output() {
        let saved = on(1, "DP-2", WindowMode::Borderless);
        let outputs = [output("DP-2", 0), output("HDMI-1", 1920)];
        let fitted = fit(&saved, &outputs, Some(1), true);
        assert_eq!(fitted.fallback, None);
        assert_eq!(fitted.monitor, Some(0));
        assert_eq!(fitted.display.monitor, Some(0));
    }

    #[test]
    fn missing_monitor_index_reports_the_output_it_used() {
        let mut saved = DisplaySettings {
            monitor: Some(5),
            ..Default::default()
        };
        let outputs = [output("DP-1", 0), output("DP-2", 1920)];
        let fitted = fit(&saved, &outputs, Some(1), true);
        assert_eq!(fitted.fallback, Some(DisplayFallback::OutputRemoved));
        assert_eq!(fitted.monitor, Some(1));
        assert_eq!(fitted.display.monitor, None);

        // A valid index records the output's name for the next launch.
        saved.monitor = Some(0);
        let fitted = fit(&saved, &outputs, Some(1), true);
        assert_eq!(fitted.fallback, None);
        assert_eq!(fitted.monitor, Some(0));
        assert_eq!(fitted.display.monitor_name.as_deref(), Some("DP-1"));
    }

    #[test]
    fn unsupported_saved_mode_uses_borderless_on_the_same_output() {
        let mut saved = on(0, "DP-1", WindowMode::Exclusive);
        saved.resolution = Some(mode(2560, 1440, 165));
        let fitted = fit(&saved, &[output("DP-1", 0)], Some(0), true);
        assert_eq!(fitted.fallback, Some(DisplayFallback::ModeUnavailable));
        assert_eq!(fitted.monitor, Some(0));
        assert_eq!(fitted.mode, None);
        assert_eq!(fitted.display.window_mode, WindowMode::Borderless);
        assert_eq!(fitted.display.resolution, None);
        assert_eq!(fitted.display.monitor, Some(0));
    }

    #[test]
    fn exclusive_resolution_matches_a_listed_mode() {
        let mut request = on(0, "DP-1", WindowMode::Exclusive);
        request.resolution = Some(mode(1920, 1080, 120));
        let fitted = fit(&request, &[output("DP-1", 0)], Some(0), true);
        assert_eq!(fitted.fallback, None);
        assert_eq!(fitted.mode, Some(mode(1920, 1080, 144)));
        assert_eq!(fitted.display.resolution, Some(mode(1920, 1080, 144)));

        // Without exclusive fullscreen the request becomes borderless and says why.
        let fitted = fit(&request, &[output("DP-1", 0)], Some(0), false);
        assert_eq!(fitted.fallback, Some(DisplayFallback::ExclusiveUnsupported));
        assert_eq!(fitted.display.window_mode, WindowMode::Borderless);
        assert_eq!(fitted.mode, None);
    }

    #[test]
    fn rollback_target_resolves_against_current_outputs() {
        let confirmed = on(0, "DP-2", WindowMode::Exclusive);
        let preview = on(1, "HDMI-1", WindowMode::Borderless);

        // DP-2 moved to index 1 while the preview ran; the rollback follows its name.
        let mut target = confirmed.clone();
        forget_stale_name(&mut target, &preview);
        let outputs = [output("HDMI-1", 0), output("DP-2", 1920)];
        let fitted = fit(&target, &outputs, Some(0), true);
        assert_eq!(fitted.fallback, None);
        assert_eq!(fitted.monitor, Some(1));
        assert_eq!(fitted.display.window_mode, WindowMode::Exclusive);

        // DP-2 was unplugged; the rollback stays visible on the output holding the window.
        let fitted = fit(&target, &[output("HDMI-1", 0)], Some(0), true);
        assert_eq!(fitted.fallback, Some(DisplayFallback::OutputRemoved));
        assert_eq!(fitted.monitor, Some(0));
    }

    #[test]
    fn picking_another_index_replaces_the_recorded_name() {
        let applied = on(0, "DP-1", WindowMode::Windowed);
        let mut request = applied.clone();
        request.monitor = Some(1);
        forget_stale_name(&mut request, &applied);
        let outputs = [output("DP-1", 0), output("DP-2", 1920)];
        let fitted = fit(&request, &outputs, Some(0), true);
        assert_eq!(fitted.monitor, Some(1));
        assert_eq!(fitted.display.monitor_name.as_deref(), Some("DP-2"));
    }

    #[test]
    fn a_chosen_output_without_any_listed_leaves_the_window_in_place() {
        let request = on(0, "DP-1", WindowMode::Windowed);
        let fitted = fit(&request, &[], None, true);
        // The choice stays saved for when the output is listed again.
        assert_eq!(fitted.display.monitor, Some(0));
        let size = [1280, 720];
        assert_eq!(chosen_position(&fitted.display, &[], None, size), None);

        let outputs = [output("DP-1", 0), output("DP-2", 1920)];
        let chosen = on(1, "DP-2", WindowMode::Windowed);
        let position = |current| chosen_position(&chosen, &outputs, current, size);
        assert_eq!(position(Some(0)), Some([2240, 180]));
        assert_eq!(position(Some(1)), None);
    }

    #[test]
    fn oversized_window_is_bounded_and_centered_on_its_output() {
        let mut request = on(1, "DP-2", WindowMode::Windowed);
        request.resolution = Some(mode(3840, 2160, 60));
        let outputs = [output("DP-1", 0), output("DP-2", 1920)];
        let fitted = fit(&request, &outputs, Some(0), true);
        assert_eq!(fitted.fallback, Some(DisplayFallback::WindowBounded));
        assert_eq!(fitted.display.resolution, Some(mode(1920, 1080, 60)));
        assert_eq!(centered(&outputs[1], [1280, 720]), [2240, 180]);
        assert_eq!(centered(&outputs[1], [1920, 1080]), [1920, 0]);
    }
}
