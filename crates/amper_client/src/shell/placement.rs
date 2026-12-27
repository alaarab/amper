//! Where the player left a windowed game's window: its size, position and maximized state.
//!
//! The file sits next to the settings. `DisplaySettings` holds one resolution for every window
//! mode and belongs to the game, so a drag does not change it.
use super::DisplayOutput;
use crate::{Error, clock::Instant, settings::DisplaySettings};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// How long a window has to hold still before its place is saved.
const SETTLE: Duration = Duration::from_millis(500);
/// Logical pixels a window may hang over its output's edge. Windows counts an invisible resize
/// border as part of the window, so one snapped to the left edge has a negative position.
const OVERHANG: f64 = 16.0;
const FILE: &str = "window.json";

/// What the settings asked for when a place was recorded. A later choice in the settings wins
/// over the place.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Asked {
    size: Option<[u32; 2]>,
    /// The size the player chose, if the outputs or the window system gave another one.
    chosen: Option<[u32; 2]>,
    monitor: Option<usize>,
    monitor_name: Option<String>,
}

impl Asked {
    fn of(display: &DisplaySettings) -> Self {
        Self {
            size: display.resolution.map(|mode| [mode.width, mode.height]),
            chosen: None,
            monitor: display.monitor,
            monitor_name: display.monitor_name.clone(),
        }
    }

    /// Whether `size` is what the settings asked for then.
    fn wanted(&self, size: Option<[u32; 2]>) -> bool {
        size == self.size || size == self.chosen
    }

    fn same_monitor(&self, other: &Self) -> bool {
        match (&self.monitor_name, &other.monitor_name) {
            (Some(a), Some(b)) => a == b,
            _ => self.monitor == other.monitor,
        }
    }
}

/// A windowed window as the window system reports it, in physical pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Place {
    /// The drawable size, without the frame.
    pub size: [u32; 2],
    /// The outer top left corner. `None` where the window system does not tell, as on Wayland.
    #[serde(default)]
    pub position: Option<[i32; 2]>,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    asked: Asked,
}

impl Place {
    /// The place to open at for `display`, inside one of `outputs`. `None` when the settings now
    /// ask for another size, or when nothing about the place applies.
    pub fn restore(&self, display: &DisplaySettings, outputs: &[DisplayOutput]) -> Option<Self> {
        let asked = Asked::of(display);
        if self.size.contains(&0) || asked.size.is_some() && !self.asked.wanted(asked.size) {
            return None;
        }
        let known = |output: &&DisplayOutput| !output.size.contains(&0);
        let mut place = self.clone();
        let chosen = display.monitor.and_then(|index| outputs.get(index));
        let position = self
            .position
            .filter(|_| chosen.is_none() || asked.same_monitor(&self.asked));
        let holding = position.and_then(|at| {
            outputs
                .iter()
                .filter(known)
                .map(|output| (overlap(output, at, self.size), output))
                .filter(|(area, _)| *area > 0)
                .max_by_key(|(area, _)| *area)
                .map(|(_, output)| (at, output))
        });
        // The original size fits again. Only a later drag should take precedence over it. An
        // output with room for it stays, and its window system may give the same size as before.
        if let Some(size) = asked.size
            && self.asked.chosen == Some(size)
            && self.asked.size == Some(self.size)
        {
            place.size = size;
            place.position = holding
                .filter(|(_, output)| bounded(size, output) == size)
                .map(|(at, output)| inside(output, at, self.size));
            return Some(place);
        }
        place.position = None;
        if let Some((at, output)) = holding {
            place.size = bounded(self.size, output);
            place.position = Some(inside(output, at, place.size));
        } else if let Some(output) = chosen.or(outputs.first()).filter(known) {
            place.size = bounded(self.size, output);
            // The output it was on is gone, or the settings chose another one.
            if self.position.is_some() {
                place.position = Some(super::outputs::centered(output, place.size));
            }
        }
        Some(place)
    }
}

fn overlap(output: &DisplayOutput, at: [i32; 2], size: [u32; 2]) -> i64 {
    let along = |axis: usize| {
        let (start, end) = (
            i64::from(at[axis]),
            i64::from(at[axis]) + i64::from(size[axis]),
        );
        let first = i64::from(output.position[axis]);
        let last = first + i64::from(output.size[axis]);
        (end.min(last) - start.max(first)).max(0)
    };
    along(0) * along(1)
}

fn bounded(size: [u32; 2], output: &DisplayOutput) -> [u32; 2] {
    [0, 1].map(|axis| size[axis].min(output.size[axis]))
}

/// Moves a window onto `output`. The title bar never goes above the top edge.
fn inside(output: &DisplayOutput, at: [i32; 2], size: [u32; 2]) -> [i32; 2] {
    let hang = (OVERHANG * output.scale.max(1.0)) as i32;
    [0, 1].map(|axis| {
        let first = output.position[axis];
        let spare = output.size[axis].saturating_sub(size[axis]) as i32;
        let before = if axis == 0 { hang } else { 0 };
        at[axis].clamp(first - before, first + spare + hang)
    })
}

/// The remembered place and whether the window has moved since it was saved.
#[derive(Debug, Default)]
pub(crate) struct Placement {
    place: Option<Place>,
    changed: Option<Instant>,
    /// Set while the window is where the system put it instead of on the chosen output, which was
    /// not listed. Holds that position once the window has come to rest there.
    substitute: Option<Option<[i32; 2]>>,
}

impl Placement {
    /// Reads the place saved for the game with this settings key. A missing or broken file means none.
    pub fn load(key: &str) -> Self {
        let place = crate::settings::read_beside(key, FILE)
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok());
        Self {
            place,
            changed: None,
            substitute: None,
        }
    }

    /// Where the window was last, if that is known.
    pub fn place(&self) -> Option<&Place> {
        self.place.as_ref()
    }

    /// The window opened while its chosen output was not listed. Until the player moves it, its
    /// position is not theirs.
    pub fn opened_elsewhere(&mut self, now: Instant) {
        self.substitute = Some(None);
        self.touched(now);
    }

    /// The window moved, changed size or changed its maximized state.
    pub fn touched(&mut self, now: Instant) {
        self.changed = Some(now);
    }

    /// True once the window has held still long enough to save where it is.
    pub fn settled(&self, now: Instant) -> bool {
        self.changed
            .is_some_and(|at| now.saturating_duration_since(at) >= SETTLE)
    }

    /// True while a change waits to be taken in.
    pub fn pending(&self) -> bool {
        self.changed.is_some()
    }

    /// Forgets a change that says nothing about the windowed window, such as going fullscreen.
    pub fn skip(&mut self) {
        self.changed = None;
    }

    /// Takes in where the window is while `display` applies. Returns true when that is news.
    /// A maximized window keeps the size and position it returns to. `chosen` is the resolution of
    /// the player's choice, which `display` can differ from.
    pub fn record(
        &mut self,
        display: &DisplaySettings,
        chosen: Option<[u32; 2]>,
        size: [u32; 2],
        position: Option<[i32; 2]>,
        maximized: bool,
    ) -> bool {
        self.changed = None;
        if size.contains(&0) {
            return false;
        }
        let mut asked = Asked::of(display);
        asked.chosen = chosen.filter(|_| chosen != asked.size);
        let given = match (&mut self.substitute, position) {
            (Some(at_rest), Some(at)) => maximized || *at_rest.get_or_insert(at) == at,
            // No position tells us nothing about whether the player moved the window.
            (Some(_), None) => true,
            (None, _) => false,
        };
        let position = if given {
            let before = self.place.as_ref();
            before
                .filter(|place| place.asked.same_monitor(&asked))
                .and_then(|place| place.position)
        } else {
            self.substitute = None;
            position
        };
        let place = if maximized {
            let normal = self.place.as_ref();
            Place {
                size: normal
                    .map(|place| place.size)
                    .or(asked.size)
                    .unwrap_or([1280, 720]),
                // Keeps a window without a normal place on the output it was maximized on.
                position: normal.and_then(|place| place.position).or(position),
                maximized,
                asked,
            }
        } else {
            Place {
                size,
                position,
                maximized,
                asked,
            }
        };
        let news = self.place.as_ref() != Some(&place);
        self.place = Some(place);
        news
    }

    /// Writes the place next to the settings.
    pub fn save(&self, key: &str) -> Result<(), Error> {
        let Some(place) = &self.place else {
            return Ok(());
        };
        crate::settings::write_beside(key, FILE, &serde_json::to_string_pretty(place)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{settings::Resolution, shell::WindowMode};

    fn output(name: &str, position: [i32; 2], size: [u32; 2]) -> DisplayOutput {
        DisplayOutput {
            name: Some(name.into()),
            position,
            size,
            refresh_millihz: None,
            scale: 1.0,
            modes: Vec::new(),
        }
    }

    fn desk() -> [DisplayOutput; 2] {
        [
            output("Left", [0, 0], [1920, 1080]),
            output("Right", [1920, 0], [2560, 1440]),
        ]
    }

    fn windowed(size: Option<[u32; 2]>, monitor: Option<(usize, &str)>) -> DisplaySettings {
        DisplaySettings {
            window_mode: WindowMode::Windowed,
            resolution: size.map(|[width, height]| Resolution {
                width,
                height,
                refresh_millihz: None,
            }),
            monitor: monitor.map(|(index, _)| index),
            monitor_name: monitor.map(|(_, name)| name.into()),
            ..Default::default()
        }
    }

    fn left_at(display: &DisplaySettings, size: [u32; 2], at: [i32; 2]) -> Placement {
        let mut placement = Placement::default();
        assert!(placement.record(display, None, size, Some(at), false));
        placement
    }

    fn restored(
        placement: &Placement,
        display: &DisplaySettings,
        outputs: &[DisplayOutput],
    ) -> Option<([u32; 2], Option<[i32; 2]>)> {
        placement
            .place()?
            .restore(display, outputs)
            .map(|place| (place.size, place.position))
    }

    #[test]
    fn a_dragged_window_opens_where_it_was_left() {
        for display in [
            windowed(None, None),
            windowed(Some([1600, 900]), None),
            // Dragged off the output the settings name: the drag is the later choice.
            windowed(Some([1600, 900]), Some((0, "Left"))),
        ] {
            let placement = left_at(&display, [1411, 803], [2100, 77]);
            assert_eq!(
                restored(&placement, &display, &desk()),
                Some(([1411, 803], Some([2100, 77])))
            );
        }
        // Snapped to the left edge with the invisible border of Windows.
        let display = windowed(None, None);
        let placement = left_at(&display, [960, 1040], [-8, 0]);
        assert_eq!(
            restored(&placement, &display, &desk()),
            Some(([960, 1040], Some([-8, 0])))
        );
    }

    #[test]
    fn a_substitute_for_a_missing_output_is_not_the_players_place() {
        let display = windowed(Some([1600, 900]), Some((1, "Right")));
        let size = [1600, 900];
        let given = [100, 77];
        // Before: never opened, or left on the chosen output.
        for (before, expected) in [
            (Placement::default(), None),
            (left_at(&display, size, [2100, 200]), Some([2100, 200])),
        ] {
            let mut placement = before;
            // wall-clock: epoch for the substitute window placement
            placement.opened_elsewhere(Instant::now());
            assert!(
                placement.pending(),
                "its place is taken in though no event comes"
            );
            placement.record(&display, None, size, Some(given), false);
            assert_eq!(
                restored(&placement, &display, &desk()),
                Some((size, expected))
            );
            // Another size and the maximized state are the player's all the same.
            placement.record(&display, None, [1411, 803], Some(given), false);
            placement.record(&display, None, [1920, 1017], Some([-8, -8]), true);
            let place = placement.place().unwrap();
            assert_eq!((place.size, place.maximized), ([1411, 803], true));
            assert_eq!(place.position, expected);
            // Now the player moves it there on purpose, and back.
            for at in [[300, 90], given] {
                placement.record(&display, None, size, Some(at), false);
                assert_eq!(
                    restored(&placement, &display, &desk()),
                    Some((size, Some(at)))
                );
            }
        }
    }

    #[test]
    fn an_unknown_position_does_not_confirm_a_substitute() {
        let display = windowed(Some([1600, 900]), Some((1, "Right")));
        let size = [1600, 900];
        let saved = [2100, 200];
        let mut placement = left_at(&display, size, saved);
        // wall-clock: epoch for the substitute window placement
        placement.opened_elsewhere(Instant::now());
        for at in [None, Some([100, 77]), None, Some([100, 77])] {
            placement.record(&display, None, size, at, false);
            assert_eq!(placement.place().unwrap().position, Some(saved));
        }
        placement.record(&display, None, size, Some([300, 90]), false);
        assert_eq!(placement.place().unwrap().position, Some([300, 90]));
    }

    #[test]
    fn a_later_choice_in_the_settings_wins() {
        let before = windowed(Some([1600, 900]), Some((0, "Left")));
        let placement = left_at(&before, [1411, 803], [100, 77]);
        let resized = windowed(Some([1280, 720]), Some((0, "Left")));
        assert_eq!(restored(&placement, &resized, &desk()), None);
        // Another output: the size stays, centered there.
        let moved = windowed(Some([1600, 900]), Some((1, "Right")));
        assert_eq!(
            restored(&placement, &moved, &desk()),
            Some(([1411, 803], Some([2494, 318])))
        );
        // Outputs that only changed their order are the same choice.
        let [left, right] = desk();
        let reordered = windowed(Some([1600, 900]), Some((1, "Left")));
        assert_eq!(
            restored(&placement, &reordered, &[right, left]),
            Some(([1411, 803], Some([100, 77])))
        );
        // Back from fullscreen with no size asked for: the window's own size.
        assert_eq!(
            restored(&placement, &windowed(None, Some((0, "Left"))), &desk()),
            Some(([1411, 803], Some([100, 77])))
        );
    }

    #[test]
    fn a_bounded_window_grows_back_unless_the_player_resized_it() {
        let small = [1920, 1080];
        let large = [2560, 1440];
        let used = windowed(Some(small), None);
        let chosen = windowed(Some(large), Some((1, "Right")));
        let mut placement = Placement::default();
        for size in [small, [1400, 800]] {
            placement.record(&used, Some(large), size, Some([0, 0]), false);
            let reopened = restored(&placement, &used, &desk()[..1]).unwrap().0;
            assert_eq!(reopened, size);
            placement.record(&used, Some(large), reopened, Some([0, 0]), false);
            let expected = if size == small { large } else { size };
            assert_eq!(restored(&placement, &chosen, &desk()).unwrap().0, expected);
        }
    }

    #[test]
    fn a_size_the_window_system_changed_still_finds_its_place() {
        // The player chose 1920x1080, the taskbar left 1920x1017.
        let used = windowed(Some([1920, 1017]), None);
        let mut placement = Placement::default();
        placement.record(
            &used,
            Some([1920, 1080]),
            [1411, 803],
            Some([100, 77]),
            false,
        );
        for (size, found) in [
            ([1920, 1080], true),
            ([1920, 1017], true),
            ([1280, 720], false),
        ] {
            let display = windowed(Some(size), None);
            assert_eq!(restored(&placement, &display, &desk()).is_some(), found);
        }
    }

    #[test]
    fn a_window_that_was_given_another_size_reopens_where_it_was() {
        // A panel leaves less than the 1920x1080 the player chose, on each start.
        let given = windowed(Some([1920, 1017]), None);
        let chosen = windowed(Some([1920, 1080]), None);
        let mut placement = Placement::default();
        for (at, found) in [([2000, 40], Some([2000, 40])), ([100, 40], Some([16, 40]))] {
            placement.record(&given, Some([1920, 1080]), [1920, 1017], Some(at), false);
            assert_eq!(
                restored(&placement, &chosen, &desk()),
                Some(([1920, 1080], found))
            );
        }
        // The output it was on has no room for the size, so the window system picks the place.
        let chosen = windowed(Some([2560, 1440]), None);
        let small = windowed(Some([1920, 1080]), None);
        placement.record(
            &small,
            Some([2560, 1440]),
            [1920, 1080],
            Some([0, 0]),
            false,
        );
        assert_eq!(
            restored(&placement, &chosen, &desk()),
            Some(([2560, 1440], None))
        );
    }

    #[test]
    fn a_window_never_opens_off_screen() {
        let display = windowed(None, None);
        let [left, _] = desk();
        // Its output was unplugged.
        let placement = left_at(&display, [2200, 1300], [2000, 50]);
        assert_eq!(
            restored(&placement, &display, std::slice::from_ref(&left)),
            Some(([1920, 1080], Some([0, 0])))
        );
        // Mostly past an edge, and with its title bar above the top.
        for (at, inside) in [
            ([1800, 900], [656, 376]),
            ([-1200, 100], [-16, 100]),
            ([200, -300], [200, 0]),
        ] {
            let placement = left_at(&display, [1280, 720], at);
            assert_eq!(
                restored(&placement, &display, std::slice::from_ref(&left)),
                Some(([1280, 720], Some(inside)))
            );
        }
        // No output is known, or the window system keeps positions to itself.
        let placement = left_at(&display, [1280, 720], [9000, 9000]);
        assert_eq!(
            restored(&placement, &display, &[]),
            Some(([1280, 720], None))
        );
        let mut wayland = Placement::default();
        wayland.record(&display, None, [1411, 803], None, false);
        assert_eq!(
            restored(&wayland, &display, &desk()),
            Some(([1411, 803], None))
        );
    }

    #[test]
    fn a_maximized_window_keeps_the_place_it_returns_to() {
        let display = windowed(None, None);
        let mut placement = left_at(&display, [1411, 803], [100, 77]);
        assert!(placement.record(&display, None, [1920, 1017], Some([-8, -8]), true));
        let place = placement.place().unwrap();
        assert!(place.maximized);
        assert_eq!((place.size, place.position), ([1411, 803], Some([100, 77])));
        assert!(placement.record(&display, None, [1411, 803], Some([100, 77]), false));
        assert!(!placement.place().unwrap().maximized);
        assert!(!placement.record(&display, None, [1411, 803], Some([100, 77]), false));
    }

    #[test]
    fn a_drag_is_saved_once_it_stops() {
        // wall-clock: epoch the test passes in.
        let start = Instant::now();
        let mut placement = Placement::default();
        assert!(!placement.settled(start + SETTLE));
        placement.touched(start);
        placement.touched(start + SETTLE / 2);
        assert!(!placement.settled(start + SETTLE));
        assert!(placement.settled(start + SETTLE * 3 / 2));
        placement.skip();
        assert!(!placement.pending());
    }

    #[test]
    fn a_place_survives_the_file_and_a_broken_file_is_ignored() -> Result<(), Error> {
        use crate::settings::TEST_CONFIG;
        let dir = std::env::temp_dir().join(format!("amper-window-place-{}", std::process::id()));
        let previous = TEST_CONFIG.replace(Some(dir.clone()));
        let display = windowed(Some([1600, 900]), Some((1, "Right")));
        let placement = left_at(&display, [1411, 803], [2100, 77]);
        let saved = placement.save("player");
        let loaded = Placement::load("player");
        let broken = crate::settings::write_beside("player", FILE, "{\"size\":[1]}");
        let ignored = Placement::load("player");
        TEST_CONFIG.set(previous);
        std::fs::remove_dir_all(&dir)?;
        saved?;
        broken?;
        assert_eq!(loaded.place(), placement.place());
        assert!(ignored.place().is_none());
        Ok(())
    }
}
