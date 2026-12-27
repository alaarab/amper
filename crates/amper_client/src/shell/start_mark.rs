//! Notices a start that ended before its first picture, and picks the quality of the next one.
//!
//! A start leaves a mark before it builds the graphics device and takes it away once the GPU has
//! finished the first picture of the scene. A mark without a running owner is a start that
//! crashed, was killed in the foreground or lost its device. A start that the player or the
//! system ends takes its own mark back, and so does one that goes to the background.
//!
//! The marks and the qualities that drew a picture belong to this computer. They stay out of the
//! settings folder, which can be shared between computers.
//!
//! A mark has two lines of JSON: the qualities that failed before this start, and the ones this
//! start tries. Cutting the file after the first line takes the mark back and keeps what earlier
//! starts found out. A signal handler can do that too.

use crate::settings::{DisplaySettings, Quality, QualityPreset};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};

#[cfg(not(target_arch = "wasm32"))]
mod ending;
#[cfg(not(target_arch = "wasm32"))]
#[path = "start_mark/files.rs"]
mod store;
#[cfg(target_arch = "wasm32")]
#[path = "start_mark/browser.rs"]
mod store;

#[cfg(target_os = "windows")]
pub(super) use ending::watch_window;
#[cfg(target_arch = "wasm32")]
pub(super) use store::panicked;

/// How many qualities that drew a picture are remembered.
const REMEMBERED: usize = 3;

/// The part of the display settings that a fallback replaces.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Profile {
    pub preset: QualityPreset,
    pub quality: Quality,
    pub render_scale: Option<f32>,
}

impl Profile {
    /// The part of `display` that a fallback replaces.
    pub fn of(display: &DisplaySettings) -> Self {
        Self {
            preset: display.preset,
            quality: display.quality,
            render_scale: display.render_scale,
        }
    }

    /// Replaces that part of `display`. Window, monitor and the rest stay.
    pub fn apply(self, display: &mut DisplaySettings) {
        display.preset = self.preset;
        display.quality = self.quality;
        display.render_scale = self.render_scale;
    }

    /// Whether a settings file only gives this back when it has the mark of the Video page.
    pub fn needs_video(&self) -> bool {
        let preset = self.preset.quality();
        self.quality.scale_range[1] > 1.
            || self.render_scale.is_some_and(|scale| scale > 1.)
            || self.quality.ao != preset.ao
            || self.quality.ssgi != preset.ssgi
    }

    /// The quality for a computer on which none ever drew a picture.
    fn lowest() -> Self {
        let preset = if crate::mobile::detect() {
            QualityPreset::Mobile
        } else {
            QualityPreset::Low
        };
        Self {
            preset,
            quality: preset.quality(),
            render_scale: None,
        }
    }

    fn valid(&self) -> bool {
        let mut display = DisplaySettings::default();
        self.apply(&mut display);
        display.validate_submission(true).is_ok()
    }
}

/// The two lines of a mark. `None` for a damaged one.
fn parse(text: &str) -> Option<(Vec<Profile>, Vec<Profile>)> {
    let mut lines = text.lines();
    let failed = serde_json::from_str(lines.next()?).ok()?;
    let tried = match lines.next() {
        Some(line) => serde_json::from_str(line).ok()?,
        None => Vec::new(),
    };
    Some((failed, tried))
}

fn line(profiles: &[Profile]) -> String {
    // Profiles hold only plain values, so this cannot fail.
    serde_json::to_string(profiles).unwrap_or_else(|_| "[]".into()) + "\n"
}

/// The first of the stored quality, the ones that drew a picture and the lowest one that is not
/// known to fail. A stored quality that drew before gets a second try, because one crash says
/// little about it. `None` when all fail: then the quality is not the reason.
fn choose(stored: Profile, drawn: &[Profile], failed: &[Profile]) -> Option<Profile> {
    let failures = |profile: &Profile| failed.iter().filter(|other| *other == profile).count();
    if failures(&stored) < if drawn.contains(&stored) { 2 } else { 1 } {
        return Some(stored);
    }
    drawn
        .iter()
        .copied()
        .chain([Profile::lowest()])
        .find(|profile| failures(profile) == 0)
}

/// A picture on its way through the GPU.
struct Proof {
    shown: Profile,
    done: Arc<OnceLock<()>>,
}

/// The mark of this start.
pub(super) struct Start {
    key: &'static str,
    /// The quality the player's settings asked for.
    stored: Profile,
    fallback: Option<Profile>,
    drawn: Vec<Profile>,
    failed: Vec<Profile>,
    tried: Vec<Profile>,
    /// What was tried before a new quality took the mark back.
    withdrawn: Vec<Profile>,
    mark: Option<store::Mark>,
    foreground: bool,
    /// The start drew its picture, was ended or failed. Nothing changes the mark after that.
    over: bool,
    proof: Option<Proof>,
}

impl Start {
    /// `display` is what the settings file asked for.
    pub fn new(key: &'static str, display: &DisplaySettings) -> Self {
        Self {
            key,
            stored: Profile::of(display),
            fallback: None,
            drawn: Vec::new(),
            failed: Vec::new(),
            tried: Vec::new(),
            withdrawn: Vec::new(),
            mark: None,
            foreground: true,
            over: false,
            proof: None,
        }
    }

    /// Reads what earlier starts left and chooses the quality of this one.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn begin(&mut self) {
        let found = store::take_dead(self.key);
        self.look_back(&found);
        if !self.failed.is_empty() {
            self.write();
        }
    }

    /// As on native platforms. The browser answers only later whether another tab still runs.
    #[cfg(target_arch = "wasm32")]
    pub async fn begin(start: &std::cell::RefCell<Self>) {
        let key = start.borrow().key;
        let (found, mut mark) = store::open(key).await;
        let mut start = start.borrow_mut();
        start.look_back(&found);
        if !start.failed.is_empty() {
            // Also for a page that is hidden or was closed in the meantime.
            let failed = line(&start.failed);
            store::write(&mut mark, key, &failed, failed.len() as u64);
        }
        if !start.over {
            start.mark = mark;
            let base = start.base();
            start.renderer(base);
        }
    }

    fn look_back(&mut self, found: &[String]) {
        self.drawn = store::read_drawn(self.key)
            .and_then(|text| serde_json::from_str::<Vec<Profile>>(&text).ok())
            .unwrap_or_default();
        self.drawn.retain(Profile::valid);
        for text in found {
            // A damaged mark says nothing.
            if let Some((failed, tried)) = parse(text) {
                self.failed.extend(failed);
                self.failed.extend(tried);
            }
        }
        match choose(self.stored, &self.drawn, &self.failed) {
            Some(profile) => self.fallback = (profile != self.stored).then_some(profile),
            None => self.failed.clear(),
        }
    }

    /// The quality to use instead of the stored one.
    pub fn fallback(&self) -> Option<Profile> {
        self.fallback
    }

    /// The fallback while it has not drawn a picture. A save must not store it yet.
    pub fn unproven(&self) -> Option<Profile> {
        self.fallback.filter(|_| !self.over)
    }

    /// The quality this start began with.
    pub fn base(&self) -> Profile {
        self.fallback.unwrap_or(self.stored)
    }

    /// What to tell the player when the renderer is built with `used`.
    pub fn message(&self, used: &Profile) -> Option<&'static str> {
        let fallback = self.fallback.filter(|fallback| fallback == used)?;
        Some(if self.drawn.contains(&fallback) {
            "The last start showed no picture. Using the last graphics quality that worked."
        } else {
            "The last start showed no picture. Using low graphics quality."
        })
    }

    /// Puts a stored quality that a game loaded again back to the fallback.
    pub fn insist(&self, display: &mut DisplaySettings) {
        if let Some(fallback) = self.fallback
            && Profile::of(display) == self.stored
        {
            fallback.apply(display);
        }
    }

    /// Marks this start before its device or renderer is built. The game or the adapter can turn
    /// the quality it began with into another one, and then both are to blame.
    pub fn renderer(&mut self, used: Profile) {
        let mut tried = vec![self.base()];
        if !tried.contains(&used) {
            tried.push(used);
        }
        self.trying(tried);
    }

    /// Marks this start for the renderer of a later choice, made while the first one warmed.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn replaced(&mut self, used: Profile) {
        self.trying(vec![used]);
    }

    fn trying(&mut self, tried: Vec<Profile>) {
        if !self.over && self.tried != tried {
            self.tried = tried;
            self.write();
        }
    }

    /// The system may end an app in the background at any time, which says nothing about it.
    pub fn set_foreground(&mut self, foreground: bool) {
        if !self.over && self.foreground != foreground {
            self.foreground = foreground;
            self.write();
        }
    }

    fn write(&mut self) {
        let failed = line(&self.failed);
        let kept = failed.len() as u64;
        if self.foreground && !self.tried.is_empty() {
            let text = failed + &line(&self.tried);
            store::write(&mut self.mark, self.key, &text, kept);
        } else if let Some(mark) = &mut self.mark {
            mark.cut();
        } else if !self.failed.is_empty() {
            store::write(&mut self.mark, self.key, &failed, kept);
        }
    }

    /// Notes that a picture with `shown` was presented. Returns the callback for the moment the
    /// GPU has finished it, unless that is known already.
    pub fn presented(&mut self, shown: Profile) -> Option<impl FnOnce() + Send + 'static> {
        if self.proof.is_some() || self.over && self.drawn.first() == Some(&shown) {
            return None;
        }
        let done = Arc::new(OnceLock::new());
        self.proof = Some(Proof {
            shown,
            done: Arc::clone(&done),
        });
        Some(move || {
            let _ = done.set(());
        })
    }

    /// Whether a presented picture is not known to be finished yet.
    pub fn waiting(&self) -> bool {
        self.proof.is_some()
    }

    /// Takes the mark back for a new quality right after the first picture. That one is saved
    /// only once it drew, so the next start does not use it anyway.
    pub fn changing(&mut self) {
        if self.proof.is_some() && !self.over && !self.tried.is_empty() {
            self.withdrawn = std::mem::take(&mut self.tried);
            self.write();
        }
    }

    /// Whether the new quality was applied. If not, the start goes on with the one it had.
    pub fn changed(&mut self, changed: bool) {
        let before = std::mem::take(&mut self.withdrawn);
        if !changed && !before.is_empty() {
            self.trying(before);
        }
    }

    /// Ends the start once the GPU finished its first picture. Call this only while the device
    /// works. `save` writes the fallback to the player's settings. If it fails, the next start
    /// has to know what this one knew. True when this ended the start.
    pub fn finished(&mut self, save: impl FnOnce(Profile) -> bool) -> bool {
        let Some(proof) = self.proof.take_if(|proof| proof.done.get().is_some()) else {
            return false;
        };
        let shown = proof.shown;
        if self.drawn.first() != Some(&shown) {
            // Another copy may have written in the meantime. The last one wins.
            self.drawn.retain(|other| *other != shown);
            self.drawn.insert(0, shown);
            self.drawn.truncate(REMEMBERED);
            store::write_drawn(self.key, line(&self.drawn).trim_end());
        }
        if self.over {
            return false;
        }
        if self.fallback != Some(shown) || save(shown) {
            self.failed.clear();
        }
        self.end();
        true
    }

    /// The player, the game or the system ended the start, or an error that has nothing to do
    /// with the device.
    pub fn end(&mut self) {
        if std::mem::replace(&mut self.over, true) {
            return;
        }
        if let Some(mut mark) = self.mark.take() {
            if self.failed.is_empty() {
                mark.remove();
            } else {
                mark.cut();
            }
        }
    }

    /// The device failed. The mark stays for the next start, also when this copy stays open.
    pub fn fail(&mut self) {
        self.over = true;
        self.mark = None;
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
