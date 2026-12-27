//! The display change rules: apply, defer while the renderer warms, keep, and revert on timeout.

use crate::{
    Error,
    clock::Instant,
    settings::{DisplaySettings, WindowSession},
};
use std::time::Duration;

/// How long an applied display change waits for the player to keep it.
pub(crate) const DISPLAY_CONFIRMATION: Duration = Duration::from_secs(15);

/// How long a game leaves a setting alone before the renderer is rebuilt for it. A slider sends a
/// new value every frame, and each rebuild stops the picture.
const REBUILD_SETTLE: Duration = Duration::from_millis(250);

/// What the display rules need from the shell that owns the window and renderer.
pub(crate) trait DisplayHost {
    /// Only the exact draft submitted by Video may use its extended scale range.
    fn video_submission(&self, display: &DisplaySettings) -> bool;
    /// See [`REBUILD_SETTLE`]. Tests of the other rules do not wait.
    fn rebuild_settle(&self) -> Duration {
        REBUILD_SETTLE
    }
    /// Read the clock after both renderer and window application completed.
    fn preview_ready_at(&self, started: Instant) -> Instant {
        started
    }
    /// Whether the applied display has been on screen and the device still works.
    fn drew(&self) -> bool;
    /// Whether nothing can be drawn now, because the window is minimized or covered.
    fn hidden(&self) -> bool {
        false
    }
    /// Called only when the state machine chose rollback. True for an exact snapshot.
    fn begin_revert(&mut self) -> bool {
        false
    }
    /// Switch back to the public settings after unwinding a private trial.
    fn release_video(&mut self);
    /// The current owner's requested settings.
    fn requested(&mut self) -> &mut DisplaySettings;
    /// False while the renderer warms. A change waits until this turns true.
    fn rebuild_allowed(&self) -> bool;
    /// Change only the window and presentation settings, without touching the renderer.
    fn window(
        &mut self,
        display: DisplaySettings,
        applied: &DisplaySettings,
    ) -> Result<DisplaySettings, Error>;
    /// Concrete output from the fit, even when the stored preference is Auto.
    #[cfg(not(target_arch = "wasm32"))]
    fn fitted_output(&mut self) -> Option<(usize, &[super::DisplayOutput])>;
    /// Select the primary output and report whether the snapshot's monitor disappeared.
    fn primary(&mut self) -> (Option<usize>, bool);
    /// On failure the previous renderer remains usable.
    fn rebuild(
        &mut self,
        display: &DisplaySettings,
        applied: &DisplaySettings,
    ) -> Result<(), Error>;
    /// Holds `display` until the renderer can rebuild.
    fn defer(&mut self, display: DisplaySettings);
    fn clear_deferred(&mut self);
    /// Tells the game why a change was rejected. The requested settings are already restored.
    fn rejected(&mut self, message: String);
}

/// A page action and a public confirmation are independent even on the same frame.
pub(super) enum DisplayRequest {
    Video {
        keep: bool,
        revert: bool,
    },
    Game {
        keep: bool,
        revert: bool,
        takeover: bool,
    },
}

/// The result of one apply attempt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Applied {
    /// The display changed.
    pub ok: bool,
    /// The confirmed display changed and must be saved.
    pub save: bool,
}

/// Which display is on screen, which one the player kept, and when an unkept one reverts.
#[derive(Debug, Default)]
pub(crate) struct DisplayConfirm {
    applied: DisplaySettings,
    confirmed: DisplaySettings,
    until: Option<Instant>,
    /// The player kept `confirmed` while it was still deferred, so it has not been applied.
    kept_deferred: bool,
    /// The player kept this change before it applied, because it had to stand still or the
    /// renderer was not ready. It counts once the change has
    /// been on screen, because a quality can take the device down.
    kept_early: Option<DisplaySettings>,
    /// The applied change was kept before it applied. A picture drawn with it confirms it. A
    /// later edit that needs no new renderer can already be applied on top of it.
    kept_trial: Option<DisplaySettings>,
    /// A deferred change the player has not kept yet. Its deadline starts when it applies.
    waiting: bool,
    /// The change still waits to stand still, so there is nothing to keep yet.
    settling: bool,
    recovering: bool,
    #[cfg(not(target_arch = "wasm32"))]
    trial_output: Option<(usize, Option<String>)>,
    missing_since: Option<Instant>,
    /// A replacement window can be the next rollback target without being a disk preference.
    fallback: Option<DisplaySettings>,
    /// The latest waiting request and when it first asked for this renderer.
    moving: Option<(DisplaySettings, Instant)>,
    /// Whether a request was handled. The first one was chosen in the start-up menu, so it has
    /// been still.
    started: bool,
}

impl DisplayConfirm {
    pub(super) fn initial(
        mut confirmed: DisplaySettings,
        initial: &DisplaySettings,
    ) -> DisplaySettings {
        // Only a loaded Video profile may carry an extended scale into the
        // baseline. Leave a new extended request for normal game validation.
        if (initial.quality.scale_range[1] > 1. || initial.render_scale.is_some_and(|v| v > 1.))
            && !initial.same_scale(&confirmed)
        {
            return confirmed;
        }
        // 0.3.2 starts a trial for a scale-only edit. A Video preset reset
        // also replaces the stored manual scale when adopting its new range.
        if confirmed.quality.scale_range[1] > 1. {
            confirmed.render_scale = initial.render_scale;
        }
        confirmed.preset = initial.preset;
        confirmed.quality = initial.quality;
        confirmed
    }

    /// Start with the supplied display configuration both applied and confirmed.
    pub fn new(display: DisplaySettings) -> Self {
        Self {
            applied: display.clone(),
            confirmed: display,
            ..Default::default()
        }
    }

    /// Give a newly visible trial its full interval. The original deadline protects
    /// against a surface that never presents.
    pub(super) fn presented(&mut self, now: Instant) {
        if self.until.is_some_and(|deadline| now < deadline) {
            self.until = Some(now + DISPLAY_CONFIRMATION);
        }
    }

    /// The app is in front again. A kept change that has not been drawn gets its full time.
    pub(super) fn shown_again(&mut self, now: Instant) {
        if self.kept_trial.is_some() && self.until.is_some() {
            self.until = Some(now + DISPLAY_CONFIRMATION);
        }
    }

    /// A game-owned deadline starts at apply, even while a resize is outstanding.
    pub(super) fn accept_frame(
        &mut self,
        page: bool,
        resizing: bool,
        first: bool,
        now: Instant,
    ) -> bool {
        if page && resizing {
            return false;
        }
        if page && first {
            self.presented(now);
        }
        true
    }

    /// The display on screen.
    pub fn applied(&self) -> &DisplaySettings {
        &self.applied
    }

    /// The display the player kept. This is the one saved to disk.
    pub fn confirmed(&self) -> &DisplaySettings {
        &self.confirmed
    }

    /// Time left to keep the pending change. A deferred change holds the full time until it applies.
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        // A game may save its settings itself as soon as it sees the countdown.
        if self.settling || self.kept_early.is_some() || self.kept_trial.is_some() {
            return None;
        }
        match self.until {
            Some(deadline) => Some(
                deadline
                    .saturating_duration_since(now)
                    .min(DISPLAY_CONFIRMATION),
            ),
            None => self.waiting.then_some(DISPLAY_CONFIRMATION),
        }
    }

    /// Whether the applied display is not kept for good yet, also while no countdown shows.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn on_trial(&self) -> bool {
        self.until.is_some()
    }

    pub(super) fn recovering(&self) -> bool {
        self.recovering
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn track(&mut self, index: usize, outputs: &[super::DisplayOutput]) {
        // Fall back to the fitted index for unnamed and duplicate-name outputs.
        let name = outputs[index].name.as_ref().filter(|name| {
            outputs
                .iter()
                .filter(|o| o.name.as_ref() == Some(*name))
                .count()
                == 1
        });
        self.trial_output = Some((index, name.cloned()));
        self.missing_since = None;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn outputs_refreshed(&mut self, outputs: &[super::DisplayOutput], now: Instant) {
        let Some((index, name)) = &self.trial_output else {
            return;
        };
        let missing = name.as_ref().map_or_else(
            || *index >= outputs.len(),
            |name| !outputs.iter().any(|o| o.name.as_ref() == Some(name)),
        );
        if missing {
            self.missing_since.get_or_insert(now);
        } else {
            self.missing_since = None;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn moved_to(&mut self, index: usize, outputs: &[super::DisplayOutput]) {
        if self.until.is_some()
            && self.trial_output.is_some()
            && self.applied.monitor.is_none()
            && self.applied.monitor_name.is_none()
            && index < outputs.len()
        {
            self.track(index, outputs);
        }
    }

    pub(super) fn prepare<G: crate::app::Game>(
        &mut self,
        runtime: &mut crate::app::Runtime<G>,
        game: &super::ShellRequests,
        given: Option<[u32; 2]>,
    ) -> (DisplayRequest, bool) {
        // A same-frame mode edit must protect the requested geometry from a late refusal.
        let request = self.request(runtime, game);
        #[cfg(not(target_arch = "wasm32"))]
        let save = given.is_some_and(|size| {
            let asked = self.applied.clone();
            let save = self.size_refused(runtime.requested_display(), size);
            if let Some(window) = WindowSession::active() {
                let mut window = window.borrow_mut();
                if save {
                    window.confirmed.fitted(&asked, &self.applied);
                } else {
                    window.preview(&asked, &self.applied);
                }
            }
            save
        });
        #[cfg(target_arch = "wasm32")]
        let save = {
            let _ = given;
            false
        };
        (request, save)
    }

    pub(super) fn request<G: crate::app::Game>(
        &self,
        runtime: &mut crate::app::Runtime<G>,
        game: &super::ShellRequests,
    ) -> DisplayRequest {
        let page = std::mem::take(&mut runtime.video_requests);
        let private = runtime.video_owned();
        let public = &mut runtime.settings_mut().display;
        if let Some(mode) = game.window_mode {
            public.window_mode = mode;
        }
        if let Some(mode) = game.present_mode {
            public.present_mode = mode;
        }
        if private
            && *public == self.confirmed
            && game.window_mode.is_none()
            && game.present_mode.is_none()
        {
            return DisplayRequest::Video {
                keep: page.confirm_display,
                revert: page.revert_display,
            };
        }
        DisplayRequest::Game {
            keep: game.confirm_display,
            revert: game.revert_display,
            takeover: private,
        }
    }

    pub(super) fn dispatch(
        &mut self,
        host: &mut impl DisplayHost,
        request: DisplayRequest,
        now: Instant,
    ) -> bool {
        if matches!(request, DisplayRequest::Game { takeover: true, .. }) {
            // Restore privately before releasing the game's pending edit.
            if self.until.is_some() || self.waiting || self.recovering {
                self.advance(
                    host,
                    DisplayRequest::Video {
                        keep: false,
                        revert: true,
                    },
                    now,
                );
            }
            // Recovery still owns the applied profile. Publishing will return
            // confirmed settings to the game without accepting its Keep.
            if self.recovering {
                return false;
            }
            host.release_video();
            if let Some(window) = WindowSession::active() {
                window.borrow_mut().finish(false);
            }
            self.missing_since = None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let game = matches!(request, DisplayRequest::Game { .. });
        let save = self.advance(host, request, now);
        #[cfg(not(target_arch = "wasm32"))]
        if game {
            self.trial_output = None;
        }
        save
    }

    pub(super) fn publish<G: crate::app::Game>(
        &self,
        runtime: &mut crate::app::Runtime<G>,
        kept: bool,
    ) {
        if self.until.is_none() && !self.waiting {
            if let Some(window) = WindowSession::active() {
                window.borrow_mut().finish(kept);
            }
            if runtime.video_pending.take().is_some() && kept {
                runtime.video_kept = true;
            }
        }
        runtime.publish_confirmed(
            &self.confirmed,
            self.fallback.as_ref(),
            self.recovering || self.fallback.is_some() || self.until.is_some() || self.waiting,
        );
    }

    fn baseline(&self) -> &DisplaySettings {
        self.fallback.as_ref().unwrap_or(&self.confirmed)
    }

    // Put the window back before any fallible GPU work. A partial rollback has no
    // deadline and never changes confirmed preferences, even on a later save.
    fn restore(&mut self, host: &mut impl DisplayHost) {
        self.until = None;
        self.kept_trial = None;
        self.waiting = false;
        host.clear_deferred();
        let mut visible = self.baseline().clone();
        visible.preset = self.applied.preset;
        visible.quality = self.applied.quality;
        visible.render_scale = self.applied.render_scale;
        let result = host.window(visible.clone(), &self.applied);
        let fallback = result.is_err();
        let mut missing = false;
        let result = result.or_else(|_| {
            visible.window_mode = super::WindowMode::Windowed;
            (visible.monitor, missing) = host.primary();
            visible.monitor_name = None;
            visible.resolution = Some(Default::default());
            host.window(visible, &self.applied)
        });
        self.recovering = true;
        let Ok(mut visible) = result else {
            host.rejected("Window restore failed. Select Apply to retry.".into());
            return;
        };
        let mut restored = visible.clone();
        restored.preset = self.confirmed.preset;
        restored.quality = self.confirmed.quality;
        restored.render_scale = self.confirmed.render_scale;
        let result = host.rebuild(&restored, &visible);
        if result.is_ok() {
            visible = restored;
            self.recovering = fallback && !missing;
            if missing {
                self.fallback = Some(visible.clone());
            }
        }
        self.applied = visible;
        host.requested().clone_from(&self.applied);
        if let Err(error) = result {
            let prefix = if fallback {
                "Using a default window on the primary display. "
            } else {
                ""
            };
            host.rejected(format!(
                "{prefix}Renderer restore failed. Apply or Reset to retry. {error}"
            ));
        } else if missing {
            host.rejected(
                "Previous display unavailable. Using a window on the primary display.".into(),
            );
        } else if fallback {
            host.rejected("Window restore failed. Using a default window on the primary display. Apply or Reset to retry.".into());
        }
    }

    #[cfg(test)]
    fn step(
        &mut self,
        host: &mut impl DisplayHost,
        confirm: bool,
        revert: bool,
        now: Instant,
    ) -> bool {
        self.advance(
            host,
            DisplayRequest::Game {
                keep: confirm,
                revert,
                takeover: false,
            },
            now,
        )
    }

    /// Returns true when the shell should save the confirmed display.
    fn advance(
        &mut self,
        host: &mut impl DisplayHost,
        request: DisplayRequest,
        now: Instant,
    ) -> bool {
        let game = matches!(request, DisplayRequest::Game { .. });
        // The page submits once, and a takeover ends a trial that must not come back.
        let may_wait = matches!(
            request,
            DisplayRequest::Game {
                takeover: false,
                ..
            }
        );
        let (confirm, revert, previous_fallback) = match request {
            DisplayRequest::Video { keep, revert } => (keep, revert, None),
            DisplayRequest::Game {
                keep,
                revert,
                takeover,
            } => (
                keep,
                revert,
                if takeover { self.fallback.take() } else { None },
            ),
        };
        if host.hidden() {
            self.shown_again(now);
        }
        let expired = self.until.is_some_and(|deadline| now >= deadline);
        let lost = self.until.is_some()
            && self.missing_since.is_some_and(|since| {
                now.saturating_duration_since(since) >= Duration::from_secs(1)
            });
        let kept_early = self.kept_early.take();
        self.settling = false;
        let kept_trial =
            (self.kept_trial.take()).filter(|_| self.until.is_some() && !revert && !lost);
        let drew = kept_trial.is_some() && host.drew();
        if drew && let Some(kept) = kept_trial {
            // An edit on top of the kept change still needs its own answer.
            self.until = (self.applied != kept).then(|| now + DISPLAY_CONFIRMATION);
            self.confirmed = kept;
            self.fallback = None;
        } else if !expired {
            self.kept_trial = kept_trial;
        }
        let reverting = revert || lost || expired && !drew;
        let pending = self.moving.take();
        let exact = reverting && host.begin_revert();
        if exact && (self.until.is_some() || self.recovering) {
            self.restore(host);
            return false;
        }
        if self.recovering {
            host.requested().clone_from(&self.applied);
            return false;
        }
        let requested = host.requested();
        if reverting {
            requested.clone_from(self.baseline());
        }
        // Only a game edit may mean “select this preset” by name alone.
        // A rollback or page draft already contains the exact quality to use.
        let previous = pending.as_ref().map_or(&self.applied, |(last, _)| last);
        if game
            && !reverting
            && requested.preset != previous.preset
            && requested.quality == previous.quality
        {
            requested.set_preset(requested.preset);
        }
        let mut save = drew;
        let mut deferred = false;
        // Kept, but not on screen yet. Nothing is saved until it is.
        let mut untried = self.kept_trial.is_some();
        self.waiting = false;
        if *requested == self.applied {
            // A change reverted before handoff must not be applied later.
            host.clear_deferred();
            // Returning to the visible display can itself undo a change kept during the wait.
            if self.applied != *self.baseline() && self.until.is_none() {
                self.until = Some(now + DISPLAY_CONFIRMATION);
            }
            if game
                && confirm
                && !reverting
                && self.until.is_some()
                && (self.kept_trial.is_some()
                    || !host.drew() && !self.applied.same_renderer(&self.confirmed))
            {
                // Kept while the quality has no picture yet. The last Keep counts.
                self.kept_trial = Some(self.applied.clone());
                untried = true;
            }
        } else {
            let display = requested.clone();
            let warm = host.rebuild_allowed();
            let had_waited = pending.is_some();
            // An edit to a live setting changes the request without restarting the wait.
            let since = match pending {
                Some((last, since)) if last.same_renderer(&display) => since,
                _ => now,
            };
            let still = reverting
                || !may_wait
                || !self.started
                || display.same_renderer(&self.applied)
                || now.saturating_duration_since(since) >= host.rebuild_settle();
            if warm && still {
                // The very first change does not wait, but its Keep needs a picture too.
                let waited = game
                    && !reverting
                    && (had_waited || confirm)
                    && !display.same_renderer(&self.applied);
                self.kept_early = if confirm {
                    Some(display.clone())
                } else {
                    kept_early
                }
                .filter(|_| waited);
                let undrawn = (self.kept_trial.take())
                    .filter(|_| !reverting && display.same_renderer(&self.applied));
                let applied = self.apply(host, display, now);
                if let Some(earlier) = undrawn
                    && self.until.is_some()
                {
                    // Lights, scale or VSync changed before the kept quality was drawn.
                    self.kept_trial = Some(if applied.ok && confirm {
                        self.applied.clone()
                    } else {
                        earlier
                    });
                }
                if !applied.ok && previous_fallback.is_some() {
                    // A rejected takeover leaves the private window on screen.
                    // Never interpret the game's Keep as accepting that window.
                    self.fallback = previous_fallback;
                    return false;
                }
                save |= applied.save;
                if waited && (!applied.ok || self.until.is_some()) {
                    untried = true;
                }
                // The rollback target was fitted to the current outputs. Keep that as confirmed.
                if applied.ok
                    && reverting
                    && self.fallback.is_none()
                    && self.applied != self.confirmed
                {
                    self.confirmed.clone_from(&self.applied);
                    save = true;
                }
            } else if confirm
                && !reverting
                && let Err(error) = display.validate_submission(
                    host.video_submission(&display) || display.same_scale(&self.confirmed),
                )
            {
                // A deferred change is checked when the player keeps it, not 15 s later.
                host.clear_deferred();
                self.reject(host, &error);
            } else {
                self.waiting = display != *self.baseline();
                // A change to the quality counts only once a picture was drawn with it.
                if self.waiting && (warm || !display.same_renderer(&self.applied)) {
                    self.settling = warm;
                    untried = warm || confirm;
                    self.kept_early = if confirm {
                        Some(display.clone())
                    } else {
                        kept_early.filter(|kept| kept.same_renderer(&display))
                    };
                } else if confirm && !reverting {
                    // The player kept a change that waits for the first renderer.
                    self.confirmed.clone_from(&display);
                    self.kept_deferred = true;
                    self.waiting = display != *self.baseline();
                }
                deferred = true;
                if !warm {
                    host.defer(display.clone());
                } else if self.until.is_some() {
                    // The player still edits. As with each change that applies, the time to
                    // answer starts over.
                    self.until = Some(now + DISPLAY_CONFIRMATION);
                }
                self.moving = Some((display, since));
            }
        }
        if confirm && !reverting && !untried {
            self.fallback = None;
            if !deferred {
                self.confirmed.clone_from(&self.applied);
                self.kept_deferred = false;
            }
            self.until = None;
            save = true;
        }
        if reverting {
            self.until = None;
        }
        self.started = true;
        save
    }

    /// Validates and applies `display`, then starts the deadline unless the player already kept it.
    pub fn apply(
        &mut self,
        host: &mut impl DisplayHost,
        display: DisplaySettings,
        now: Instant,
    ) -> Applied {
        self.moving = None;
        self.waiting = false;
        self.kept_trial = None;
        let early = (self.kept_early.take()).filter(|early| early.same_renderer(&display));
        let whole = early.as_ref() == Some(&display);
        let kept = self.kept_deferred && display == self.confirmed;
        let video = host.video_submission(&display);
        let fitted = display
            .validate_submission(video || display.same_scale(&self.confirmed))
            .and_then(|()| host.rebuild(&display, &self.applied))
            .and_then(|()| host.window(display, &self.applied));
        match fitted {
            Ok(fitted) => {
                let mut save = false;
                if kept {
                    // The player kept this display before it applied. A fallback the outputs
                    // forced is part of what they kept.
                    self.kept_deferred = false;
                    if fitted != self.confirmed {
                        self.confirmed.clone_from(&fitted);
                        save = true;
                    }
                }
                self.missing_since = None;
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.trial_output = None;
                    if let Some((index, outputs)) = host.fitted_output()
                        && index < outputs.len()
                    {
                        self.track(index, outputs);
                    }
                }
                self.until = (fitted != *self.baseline()).then(|| {
                    let start = if video {
                        host.preview_ready_at(now)
                    } else {
                        now
                    };
                    start + DISPLAY_CONFIRMATION
                });
                self.applied = fitted;
                if self.until.is_some() {
                    self.kept_trial =
                        early.map(|early| if whole { self.applied.clone() } else { early });
                }
                Applied { ok: true, save }
            }
            Err(error) => {
                self.reject(host, &error);
                // A kept display that cannot be applied is not the confirmed one any more.
                if kept {
                    self.kept_deferred = false;
                    self.confirmed.clone_from(&self.applied);
                }
                Applied {
                    ok: false,
                    save: kept,
                }
            }
        }
    }

    /// Records that the window system gave the applied windowed mode the size `given` instead of
    /// its resolution. The game's settings follow unless it has edited them since. Returns true
    /// when the confirmed display changed and must be saved.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub fn size_refused(&mut self, requested: &mut DisplaySettings, given: [u32; 2]) -> bool {
        let mut fitted = self.applied.clone();
        let refresh_millihz = fitted.resolution.and_then(|mode| mode.refresh_millihz);
        fitted.resolution = Some(crate::settings::Resolution {
            width: given[0],
            height: given[1],
            refresh_millihz,
        });
        if *requested == self.applied {
            requested.clone_from(&fitted);
        }
        if let Some(kept) = &mut self.kept_trial
            && kept.resolution == self.applied.resolution
        {
            kept.resolution = fitted.resolution;
        }
        // A fallback can coincide with the saved resolution. Its resize is still
        // recovery geometry, even after a disconnected snapshot was released.
        let save = !self.recovering
            && self.fallback.is_none()
            && self.until.is_none()
            && self.confirmed == self.applied;
        if !self.recovering
            && self.until.is_none()
            && let Some(fallback) = &mut self.fallback
        {
            fallback.clone_from(&fitted);
        }
        if save {
            self.confirmed.clone_from(&fitted);
        }
        self.applied = fitted;
        save
    }

    /// Keeps the applied settings after a rejected change and tells the game why.
    fn reject(&mut self, host: &mut impl DisplayHost, error: &Error) {
        host.requested().clone_from(&self.applied);
        host.rejected(error.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{
        DisplayOutput, WindowMode,
        outputs::{self, fit},
    };

    /// A shell with no window: it fits to `outputs` and defers while `warm` is false.
    struct Host {
        requested: DisplaySettings,
        current: usize,
        target: Option<super::super::display::RollbackTarget>,
        restored: Option<crate::settings::Resolution>,
        reverting: bool,
        submitted: Option<DisplaySettings>,
        failures: u32,
        persistent_failure: bool,
        window_failure: bool,
        reject_game_rebuild: bool,
        rebuilds: u32,
        rebuild_time: Duration,
        drew: bool,
        hidden: bool,
        settle: Duration,
        warm: bool,
        outputs: Vec<DisplayOutput>,
        deferred: Option<DisplaySettings>,
        applies: u32,
        error: Option<String>,
    }

    impl DisplayHost for Host {
        fn rebuild_settle(&self) -> Duration {
            self.settle
        }
        fn drew(&self) -> bool {
            self.drew
        }
        fn hidden(&self) -> bool {
            self.hidden
        }
        fn preview_ready_at(&self, started: Instant) -> Instant {
            started + self.rebuild_time
        }
        fn video_submission(&self, display: &DisplaySettings) -> bool {
            self.submitted.as_ref() == Some(display)
        }
        fn begin_revert(&mut self) -> bool {
            self.reverting = true;
            self.target.is_some()
        }
        fn release_video(&mut self) {
            self.submitted = None;
            self.target = None;
            self.reverting = false;
        }
        fn requested(&mut self) -> &mut DisplaySettings {
            &mut self.requested
        }
        fn rebuild_allowed(&self) -> bool {
            self.warm
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn fitted_output(&mut self) -> Option<(usize, &[DisplayOutput])> {
            Some((self.current, &self.outputs))
        }
        fn primary(&mut self) -> (Option<usize>, bool) {
            self.reverting = false;
            (
                Some(0),
                self.target.is_some_and(|t| t.index >= self.outputs.len()),
            )
        }
        fn rebuild(
            &mut self,
            display: &DisplaySettings,
            applied: &DisplaySettings,
        ) -> Result<(), Error> {
            if !display.same_renderer(applied) {
                self.rebuilds += 1;
                if self.persistent_failure {
                    return Err("persistent renderer failure".into());
                }
                if self.failures > 0 {
                    self.failures -= 1;
                    return Err("GPU unavailable".into());
                }
            }
            Ok(())
        }
        fn window(
            &mut self,
            mut display: DisplaySettings,
            applied: &DisplaySettings,
        ) -> Result<DisplaySettings, Error> {
            if self.reverting
                && (self.window_failure
                    || self.target.is_some_and(|t| t.index >= self.outputs.len()))
            {
                return Err("output lost".into());
            }
            outputs::forget_stale_name(&mut display, applied);
            let fitted = if self.reverting
                && let Some(target) = self.target
            {
                self.restored = target.window_size();
                target.fit(
                    &display,
                    &crate::shell::DisplayStatus {
                        outputs: self.outputs.clone(),
                        exclusive: true,
                        ..Default::default()
                    },
                )
            } else {
                fit(&display, &self.outputs, Some(self.current), true)
            };
            self.current = fitted.monitor.unwrap_or(0);
            let fitted = fitted.display;
            self.applies += 1;
            self.error = None;
            self.requested = fitted.clone();
            Ok(fitted)
        }
        fn defer(&mut self, display: DisplaySettings) {
            self.deferred = Some(display);
        }
        fn clear_deferred(&mut self) {
            self.deferred = None;
        }
        fn rejected(&mut self, message: String) {
            self.error = Some(message);
        }
    }

    fn output(name: &str, x: i32) -> DisplayOutput {
        DisplayOutput {
            name: Some(name.into()),
            position: [x, 0],
            size: [1920, 1080],
            refresh_millihz: Some(60_000),
            scale: 1.0,
            modes: Vec::new(),
        }
    }

    #[test]
    fn video_rollback_fits_original_monitor_before_saving_even_on_expired_keep() {
        use crate::settings::{Resolution, Settings};
        let original = Resolution {
            width: 1920,
            height: 1080,
            refresh_millihz: Some(144000),
        };
        let smaller = Resolution {
            width: 1280,
            height: 720,
            refresh_millihz: Some(60000),
        };
        for mode in [WindowMode::Windowed, WindowMode::Exclusive] {
            for expired_keep in [false, true] {
                let (_, mut host, now) = start(true);
                host.outputs[0].modes.push(original);
                host.outputs.push(DisplayOutput {
                    size: [1280, 720],
                    modes: vec![smaller],
                    ..output("B", 1920)
                });
                let confirmed = DisplaySettings {
                    window_mode: mode,
                    resolution: Some(original),
                    ..Default::default()
                };
                let bytes = |display: &DisplaySettings| {
                    serde_json::to_vec_pretty(&Settings {
                        display: display.clone(),
                        ..Default::default()
                    })
                    .unwrap()
                };
                let before = bytes(&confirmed);
                let mut state = DisplayConfirm::new(confirmed.clone());
                host.target = Some(super::super::display::RollbackTarget {
                    index: 0,
                    size: [1800, 990],
                    mode: (mode == WindowMode::Exclusive).then_some(original),
                });
                host.requested = DisplaySettings {
                    monitor: Some(1),
                    resolution: Some(smaller),
                    ..confirmed
                };
                assert!(!state.step(&mut host, false, false, now));
                assert_eq!(host.current, 1);
                let time = if expired_keep {
                    now + DISPLAY_CONFIRMATION
                } else {
                    now
                };
                assert!(!state.step(&mut host, expired_keep, !expired_keep, time));
                assert_eq!(host.current, 0);
                assert_eq!(state.applied(), state.confirmed());
                assert_eq!(bytes(state.confirmed()), before);
                if mode == WindowMode::Windowed {
                    let size = host.restored.unwrap();
                    assert_eq!([size.width, size.height], [1800, 990]);
                }
            }
        }
    }

    fn failed_restore(failures: u32, window_failure: bool) -> (DisplayConfirm, Host, Instant) {
        let (mut state, mut host, now) = start(true);
        host.outputs.push(output("trial", 1920));
        host.requested.monitor = Some(1);
        host.requested.quality.bloom = !host.requested.quality.bloom;
        let trial = host.requested.render_profile();
        state.step(&mut host, false, false, now);
        assert_eq!(host.current, 1);
        host.target = Some(super::super::display::RollbackTarget {
            index: 0,
            size: [1600, 900],
            mode: None,
        });
        host.failures = failures;
        host.window_failure = window_failure;
        assert!(!state.step(&mut host, false, true, now));
        assert!(state.recovering());
        assert_eq!(state.remaining(now), None);
        assert_eq!(host.current, 0);
        assert_eq!(state.confirmed(), &DisplaySettings::default());
        if failures > 0 {
            assert_eq!(state.applied().render_profile(), trial);
            assert_eq!(state.applied().window_mode, state.confirmed().window_mode);
            assert!(host.error.as_ref().unwrap().contains("GPU unavailable"));
        }
        let attempts = (host.applies, host.rebuilds);
        assert!(!state.step(&mut host, false, false, now + SECOND));
        assert_eq!((host.applies, host.rebuilds), attempts);
        (state, host, now)
    }

    #[test]
    fn game_scale_is_rejected_but_the_video_draft_can_be_kept() {
        let (mut state, mut host, now) = start(true);
        let before = state.confirmed().clone();
        host.requested.render_scale = Some(1.5);
        assert!(!state.step(&mut host, false, false, now));
        assert_eq!(host.error.as_deref(), Some("invalid display settings"));
        assert_eq!(state.remaining(now), None);
        assert_eq!(host.requested, before);
        assert_eq!(state.confirmed(), &before);
        host.requested.quality.scale_range = [0.5, 2.];
        host.requested.render_scale = Some(1.5);
        host.submitted = Some(host.requested.clone());
        assert!(!state.step(&mut host, false, false, now));
        assert!(host.error.is_none());
        assert_eq!(state.remaining(now), Some(DISPLAY_CONFIRMATION));
        assert!(state.step(&mut host, true, false, now));
        assert_eq!(state.confirmed().render_scale(), 1.5);
    }

    #[cfg(not(target_arch = "wasm32"))]
    mod direct_saves;

    #[cfg(not(target_arch = "wasm32"))]
    fn check_recovery_saves(
        state: &mut DisplayConfirm,
        host: &mut Host,
        now: Instant,
        saved: &DisplaySettings,
    ) {
        use crate::{
            app::{AppConfig, Game, PresentCx, Runtime, ShellCx, SimCx, UiCx},
            settings::{Settings, TEST_CONFIG},
            shell::ShellEvent,
        };
        use std::fs;
        struct SaveGame;
        impl Game for SaveGame {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, _: &mut UiCx<'_>) {}
            fn shell_event(&mut self, event: &ShellEvent, cx: &mut ShellCx<'_>) {
                if matches!(
                    event,
                    ShellEvent::Focused(false) | ShellEvent::CloseRequested
                ) {
                    cx.shell.save_settings = true;
                }
            }
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.scratch")
            .join(format!(
                "video-recovery-{}-{}",
                std::process::id(),
                state.recovering()
            ));
        let previous = TEST_CONFIG.replace(Some(dir.clone()));
        let key = "preferences";
        let path = dir.join(key).join("settings.json");
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Settings::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| Ok(SaveGame),
        )
        .unwrap();
        runtime.save_settings(key, saved.clone()).unwrap();
        let before = fs::read(&path).unwrap();
        runtime.settings_mut().display.clone_from(&host.requested);
        for (frame, event) in [
            (0, ShellEvent::Focused(false)),
            (1, ShellEvent::CloseRequested),
        ] {
            runtime.shell_event(event);
            let requests = runtime.shell_requests();
            assert!(requests.save_settings);
            host.requested.clone_from(&runtime.settings_mut().display);
            assert!(!state.step(
                host,
                requests.confirm_display,
                requests.revert_display,
                now + frame * SECOND
            ));
            runtime
                .save_settings(key, state.confirmed().clone())
                .unwrap();
            assert_eq!(fs::read(&path).unwrap(), before);
            assert_eq!(Settings::load(key).unwrap().display, *saved);
        }
        TEST_CONFIG.set(previous);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn video_missing_snapshot_releases_controls_and_reverts_the_next_trial_to_the_fallback() {
        let (_, mut host, now) = start(true);
        host.outputs.push(output("removed", 1920));
        host.current = 1;
        let saved = DisplaySettings {
            monitor: Some(1),
            monitor_name: Some("removed".into()),
            ..Default::default()
        };
        let mut state = DisplayConfirm::new(saved.clone());
        host.requested.monitor = Some(0);
        state.step(&mut host, false, false, now);
        host.target = Some(super::super::display::RollbackTarget {
            index: 1,
            size: [1920, 1080],
            mode: None,
        });
        host.outputs.pop();
        assert!(!state.step(&mut host, false, true, now));
        let fallback = state.applied().clone();
        assert!(!state.recovering());
        assert_eq!(fallback.window_mode, WindowMode::Windowed);
        assert_eq!(host.current, 0);
        assert!(host.error.take().unwrap().contains("unavailable"));
        for frame in 1..=3 {
            assert!(!state.step(&mut host, false, false, now + frame * SECOND));
            assert!(host.error.is_none());
            assert_eq!(state.confirmed(), &saved);
        }
        #[cfg(not(target_arch = "wasm32"))]
        check_recovery_saves(&mut state, &mut host, now + 3 * SECOND, &saved);
        host.requested.frame_cap = Some(60);
        assert!(!state.step(&mut host, false, false, now + 4 * SECOND));
        assert!(state.remaining(now + 4 * SECOND).is_some());
        host.target = Some(super::super::display::RollbackTarget {
            index: 0,
            size: [1280, 720],
            mode: None,
        });
        assert!(!state.step(&mut host, false, true, now + 5 * SECOND));
        assert_eq!(state.applied(), &fallback);
        assert_eq!(state.confirmed(), &saved);
        host.reverting = false;
        host.requested.frame_cap = Some(120);
        state.step(&mut host, false, false, now + 6 * SECOND);
        assert!(state.step(&mut host, true, false, now + 7 * SECOND));
        assert_eq!(state.confirmed().frame_cap, Some(120));
        assert!(state.fallback.is_none());
    }

    #[test]
    fn video_refused_fallback_never_overwrites_an_identical_confirmed_window() {
        use crate::shell::display::{RollbackTarget, WindowSize};
        let (_, mut host, now) = start(true);
        let saved = DisplaySettings {
            monitor: Some(0),
            monitor_name: Some("DP-1".into()),
            resolution: Some(Default::default()),
            ..windowed()
        };
        let mut state = DisplayConfirm::new(saved.clone());
        host.requested = saved.clone();
        host.requested.frame_cap = Some(60);
        state.step(&mut host, false, false, now);
        host.target = Some(RollbackTarget {
            index: 0,
            size: [1280, 720],
            mode: None,
        });
        host.window_failure = true;
        assert!(!state.step(&mut host, false, true, now + SECOND));
        assert!(state.recovering());
        assert_eq!(state.applied(), &saved);
        let mut tracker = WindowSize::default();
        tracker.request(state.applied(), now + SECOND);
        tracker.restored(None);
        assert!(!tracker.waiting());
        assert_eq!(tracker.refused([960, 540], 1., now + 2 * SECOND), None);
        // A later scale-factor event can independently rearm the size tracker.
        tracker.scale_changed(false, now + 3 * SECOND);
        let given = tracker.refused([960, 540], 1., now + 4 * SECOND).unwrap();
        assert!(!state.size_refused(&mut host.requested, given));
        assert_eq!(state.applied().resolution.unwrap().width, 960);
        for frame in 5..=7 {
            assert!(!state.step(&mut host, false, false, now + frame * SECOND));
            assert_eq!(state.confirmed(), &saved);
            assert!(state.recovering());
        }
        #[cfg(not(target_arch = "wasm32"))]
        check_recovery_saves(&mut state, &mut host, now + 8 * SECOND, &saved);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn missing_output_requires_one_continuous_second_and_beats_keep() {
        for reset in [false, true] {
            let (mut state, mut host, now) = start(true);
            host.outputs.push(output("trial", 1920));
            host.requested.monitor = Some(1);
            state.step(&mut host, false, false, now);
            host.target = Some(super::super::display::RollbackTarget {
                index: 0,
                size: [1280, 720],
                mode: None,
            });
            state.outputs_refreshed(&host.outputs[..1], now);
            state.outputs_refreshed(&host.outputs[..1], now + SECOND / 10);
            let mut since = now;
            if reset {
                state.outputs_refreshed(&host.outputs, now + SECOND / 2);
                assert!(!state.step(&mut host, false, false, now + SECOND));
                assert_eq!(host.current, 1);
                since += SECOND;
                state.outputs_refreshed(&host.outputs[..1], since);
            }
            assert!(!state.step(&mut host, false, false, since + Duration::from_millis(999)));
            assert_eq!(host.current, 1);
            assert!(!state.step(&mut host, true, false, since + SECOND));
            assert_eq!(host.current, 0);
            assert_eq!(state.applied(), state.confirmed());
        }
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn placement_reports_never_cancel_a_trial() {
        let (mut state, mut host, now) = start(true);
        host.outputs.push(output("target", 1920));
        host.requested.monitor = Some(1);
        state.step(&mut host, false, false, now);
        for frame in 1..=4 {
            state.moved_to(0, &host.outputs);
            state.step(&mut host, false, false, now + frame * SECOND);
            assert_eq!(state.applied().monitor, Some(1));
        }
        state.step(&mut host, false, false, now + DISPLAY_CONFIRMATION);
        assert_eq!(state.applied(), state.confirmed());
        assert_eq!(state.applied().monitor, None);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn auto_follows_placement_without_changing_preferences() {
        let (mut state, mut host, now) = start(true);
        host.outputs.push(output("automatic", 1920));
        host.current = 1;
        host.requested.frame_cap = Some(60);
        state.step(&mut host, false, false, now);
        assert_eq!(state.trial_output, Some((1, Some("automatic".into()))));
        state.moved_to(0, &host.outputs);
        state.outputs_refreshed(&host.outputs[..1], now);
        state.step(&mut host, false, false, now + SECOND);
        assert_eq!(state.applied().frame_cap, Some(60));
        assert_eq!(state.applied().monitor, None);
        state.outputs_refreshed(&[], now + SECOND);
        state.step(&mut host, false, false, now + 2 * SECOND);
        assert_eq!(state.applied(), state.confirmed());
        assert_eq!(state.confirmed().monitor, None);
    }

    #[test]
    fn slow_rebuild_gives_only_video_a_full_interval_and_expires_without_presentation() {
        for video in [true, false] {
            let (mut state, mut host, start) = start(true);
            host.requested
                .set_preset(crate::settings::QualityPreset::Low);
            let request = if video {
                host.submitted = Some(host.requested.clone());
                DisplayRequest::Video {
                    keep: false,
                    revert: false,
                }
            } else {
                DisplayRequest::Game {
                    keep: false,
                    revert: false,
                    takeover: false,
                }
            };
            host.rebuild_time = 20 * SECOND;
            state.dispatch(&mut host, request, start);
            assert_eq!(host.rebuilds, 1);
            assert_eq!(state.remaining(start), Some(DISPLAY_CONFIRMATION));
            let visible = start + host.rebuild_time;
            assert_eq!(
                state.remaining(visible),
                Some(if video {
                    DISPLAY_CONFIRMATION
                } else {
                    Duration::ZERO
                })
            );
            let pending = if video {
                DisplayRequest::Video {
                    keep: false,
                    revert: false,
                }
            } else {
                DisplayRequest::Game {
                    keep: false,
                    revert: false,
                    takeover: false,
                }
            };
            state.dispatch(&mut host, pending, visible + DISPLAY_CONFIRMATION);
            assert_eq!(state.applied(), &DisplaySettings::default());
            assert_eq!(state.remaining(visible + DISPLAY_CONFIRMATION), None);
        }
    }

    #[test]
    fn a_late_first_frame_cannot_revive_an_expired_preview() {
        for delay in [DISPLAY_CONFIRMATION, DISPLAY_CONFIRMATION + SECOND] {
            let (mut state, mut host, now) = start(true);
            host.requested.frame_cap = Some(60);
            state.step(&mut host, false, false, now);
            state.accept_frame(true, false, true, now + delay);
            assert!(!state.step(&mut host, true, false, now + delay));
            assert_eq!(state.applied(), &DisplaySettings::default());
        }
    }

    #[test]
    fn video_retries_failed_renderer_only_on_request() {
        let (mut state, mut host, now) = failed_restore(1, false);
        assert!(!state.step(&mut host, false, true, now + SECOND));
        assert!(!state.recovering());
        assert_eq!(state.applied(), state.confirmed());
        assert!(host.error.is_none());
    }

    #[test]
    fn video_permanent_renderer_failure_never_confirms_the_trial() {
        let (mut state, mut host, now) = failed_restore(u32::MAX, false);
        assert!(!state.step(&mut host, false, true, now + SECOND));
        assert!(state.recovering());
        assert_ne!(
            state.applied().render_profile(),
            state.confirmed().render_profile()
        );
        assert_eq!(state.confirmed(), &DisplaySettings::default());
    }

    #[test]
    fn video_failed_window_uses_primary_at_default_size() {
        let (mut state, mut host, now) = failed_restore(0, true);
        assert_eq!(state.applied().window_mode, WindowMode::Windowed);
        assert_eq!(state.applied().resolution, Some(Default::default()));
        assert!(host.error.as_ref().unwrap().contains("primary"));
        host.window_failure = false;
        assert!(!state.step(&mut host, false, true, now + SECOND));
        assert_eq!(state.applied(), state.confirmed());
        assert!(!state.recovering());
    }

    #[test]
    fn video_trial_counts_from_first_present() {
        let (mut confirm, mut host, now) = start(true);
        host.requested.window_mode = WindowMode::Windowed;
        confirm.step(&mut host, false, false, now);
        let visible = now + Duration::from_secs(10);
        confirm.presented(visible);
        assert_eq!(confirm.remaining(visible), Some(DISPLAY_CONFIRMATION));
        confirm.step(&mut host, false, false, visible + DISPLAY_CONFIRMATION);
        assert_eq!(confirm.applied(), confirm.confirmed());
    }

    #[test]
    fn video_page_applies_keeps_and_reverts_window_modes() -> Result<(), Error> {
        use crate::{
            settings::Resolution,
            shell::{DisplayApplied, DisplayStatus, PresentMode, ShellRequests},
            ui::{Ui, UiInput},
            video::{THEME, Video},
        };
        use WindowMode::*;
        let (_, mut host, now) = start(true);
        host.outputs[0].modes.push(Resolution {
            width: 1920,
            height: 1080,
            refresh_millihz: Some(59940),
        });
        host.requested.window_mode = Windowed;
        let mut confirm = DisplayConfirm::new(host.requested.clone());
        let mut status = DisplayStatus {
            outputs: host.outputs.clone(),
            exclusive: true,
            placement: true,
            ..Default::default()
        };
        let mut ui = Ui::default();
        let mut page = Video::build(&mut ui, THEME, false, false)?;
        let mut requests = ShellRequests::default();
        page.frame(&mut ui, &mut host.requested, &status, &mut requests);
        for (target, keep) in [
            (Borderless, true),
            (Exclusive, false),
            (Exclusive, true),
            (Windowed, false),
            (Windowed, true),
        ] {
            let before = confirm.confirmed().clone();
            for key in ["window", "apply", if keep { "apply" } else { "revert" }] {
                ui.layout([1280, 720]);
                let id = ui.top(crate::ui::LayerName::Modal).unwrap();
                ui.focus(ui.node(id, key).unwrap());
                ui.input(UiInput::Accept);
                assert_eq!(
                    ui.action_name(ui.actions()[0].name),
                    Some(format!("video.{key}").as_str())
                );
                page.frame(&mut ui, &mut host.requested, &status, &mut requests);
                ui.clear_actions();
                let saved = confirm.step(
                    &mut host,
                    requests.confirm_display,
                    requests.revert_display,
                    now,
                );
                if requests.confirm_display || requests.revert_display {
                    assert_eq!(saved, keep);
                }
                requests = ShellRequests::default();
                status.confirm_remaining = confirm.remaining(now);
                let fitted = fit(confirm.applied(), &host.outputs, Some(0), true);
                let mut applied = DisplayApplied::new(&fitted, PresentMode::Fifo, [1920, 1080]);
                applied.presented = true;
                status.applied = Some(applied);
                if status.confirm_remaining.is_some() {
                    assert_eq!(confirm.applied().window_mode, target);
                }
                page.frame(&mut ui, &mut host.requested, &status, &mut requests);
            }
            assert_eq!(
                confirm.applied().window_mode,
                if keep { target } else { before.window_mode }
            );
            assert_eq!(confirm.confirmed(), confirm.applied());
        }
        Ok(())
    }
    fn start(warm: bool) -> (DisplayConfirm, Host, Instant) {
        let display = DisplaySettings::default();
        let host = Host {
            requested: display.clone(),
            current: 0,
            target: None,
            restored: None,
            reverting: false,
            submitted: None,
            failures: 0,
            persistent_failure: false,
            window_failure: false,
            reject_game_rebuild: false,
            rebuilds: 0,
            rebuild_time: Duration::ZERO,
            drew: true,
            hidden: false,
            settle: Duration::ZERO,
            warm,
            outputs: vec![output("DP-1", 0)],
            deferred: None,
            applies: 0,
            error: None,
        };
        // wall-clock: epoch, the base the tests add their own times to
        (DisplayConfirm::new(display), host, Instant::now())
    }

    #[test]
    fn a_game_takeover_discards_the_pages_pending_mode_choice() {
        let (mut state, mut host, now) = start(true);
        let chosen = DisplaySettings {
            window_mode: WindowMode::Exclusive,
            ..Default::default()
        };
        let session = WindowSession::open("game", &chosen, state.confirmed());
        assert!(session.borrow_mut().accept(false, true));
        let game = DisplayRequest::Game {
            keep: true,
            revert: false,
            takeover: true,
        };
        assert!(state.dispatch(&mut host, game, now));
        session.borrow_mut().finish(true);
        assert_eq!(
            session.borrow().confirmed.chosen_display(state.confirmed()),
            chosen
        );
    }

    /// A display that differs from the default one, which is borderless.
    fn windowed() -> DisplaySettings {
        DisplaySettings {
            window_mode: WindowMode::Windowed,
            ..Default::default()
        }
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn a_change_applies_and_waits_for_the_player_to_keep_it() {
        let (mut confirm, mut host, now) = start(true);
        assert_eq!(confirm.remaining(now), None);

        host.requested = windowed();
        assert!(!confirm.step(&mut host, false, false, now));
        assert_eq!(host.applies, 1);
        assert_eq!(confirm.applied(), &windowed());
        assert_eq!(confirm.confirmed(), &DisplaySettings::default());
        assert_eq!(confirm.remaining(now), Some(DISPLAY_CONFIRMATION));
        assert_eq!(confirm.remaining(now + 4 * SECOND), Some(11 * SECOND));

        // An unchanged request does not apply again or move the deadline.
        assert!(!confirm.step(&mut host, false, false, now + 4 * SECOND));
        assert_eq!(host.applies, 1);
        assert_eq!(confirm.remaining(now + 4 * SECOND), Some(11 * SECOND));
    }

    /// A game that edits its settings live, once the first frame has passed.
    fn playing() -> (DisplayConfirm, Host, Instant) {
        let (mut confirm, mut host, now) = start(true);
        host.settle = REBUILD_SETTLE;
        confirm.step(&mut host, false, false, now);
        (confirm, host, now)
    }

    const FRAME: Duration = Duration::from_millis(16);

    #[test]
    fn returning_to_the_visible_quality_takes_a_kept_change_back() {
        let (mut confirm, mut host, now) = playing();
        let visible = host.requested.clone();
        host.requested.quality.bloom = !visible.quality.bloom;
        assert!(!confirm.step(&mut host, true, false, now));
        assert_eq!(confirm.confirmed(), &visible);

        host.requested = visible.clone();
        for frame in 1..40 {
            assert!(!confirm.step(&mut host, false, false, now + frame * FRAME));
            assert_eq!(confirm.remaining(now + frame * FRAME), None);
        }
        assert_eq!(host.rebuilds, 0);
        assert_eq!(confirm.applied(), &visible);
        assert_eq!(confirm.confirmed(), &visible);
    }

    #[test]
    fn preset_edits_follow_the_latest_waiting_quality() {
        use crate::settings::QualityPreset::{High, Low, Medium};

        let (_, mut host, now) = start(true);
        host.requested.set_preset(High);
        let mut confirm = DisplayConfirm::new(host.requested.clone());
        host.settle = REBUILD_SETTLE;
        confirm.step(&mut host, false, false, now);
        host.requested.preset = Low;
        confirm.step(&mut host, false, false, now + FRAME);
        assert_eq!(host.requested.quality, Low.quality());
        // A live budget edit becomes part of the request the next preset replaces.
        host.requested.quality.point_lights = 3;
        confirm.step(&mut host, false, false, now + 2 * FRAME);
        host.requested.preset = Medium;
        let last = now + 3 * FRAME;
        confirm.step(&mut host, false, false, last);
        assert_eq!(host.requested.quality, Medium.quality());
        confirm.step(&mut host, false, false, now + FRAME + REBUILD_SETTLE);
        assert_eq!(host.rebuilds, 0);
        confirm.step(&mut host, false, false, last + REBUILD_SETTLE);
        assert_eq!(host.rebuilds, 1);
        assert_eq!(confirm.applied().preset, Medium);
        assert_eq!(confirm.applied().quality, Medium.quality());
    }

    #[test]
    fn a_dragged_quality_rebuilds_once_when_it_is_still() {
        for keep in [false, true] {
            let (mut confirm, mut host, mut now) = playing();
            for shadow_size in 1000..1100 {
                now += FRAME;
                host.requested.quality.shadow_size = shadow_size;
                // A game may keep every step of its slider. None was on screen yet.
                assert!(!confirm.step(&mut host, keep, false, now));
                assert_eq!(confirm.confirmed(), &DisplaySettings::default());
                assert_eq!(confirm.remaining(now), None);
            }
            let edited = now;
            while now + FRAME < edited + REBUILD_SETTLE {
                now += FRAME;
                // What needs no rebuild does not start the wait over.
                host.requested.frame_cap = Some(30 + u32::from(now == edited + FRAME));
                assert!(!confirm.step(&mut host, false, false, now));
            }
            assert_eq!((host.rebuilds, host.applies), (0, 0));
            now += FRAME;
            confirm.step(&mut host, false, false, now);
            assert_eq!((host.rebuilds, host.applies), (1, 1));
            assert_eq!(confirm.applied().quality.shadow_size, 1099);
            assert_eq!(host.requested, *confirm.applied());
            assert_eq!(host.deferred, None);
        }
    }

    /// The display a new start of the game reads from its file, when `saved` was the last save.
    fn next_start(saved: &DisplaySettings) -> DisplaySettings {
        use crate::settings::Settings;
        let file = serde_json::to_vec(&Settings {
            display: saved.clone(),
            ..Default::default()
        })
        .unwrap();
        serde_json::from_slice::<Settings>(&file).unwrap().display
    }

    #[test]
    fn a_kept_quality_that_cannot_be_applied_never_reaches_the_settings_file() {
        // A quality that takes the device down must not be the one the next start builds. So this
        // holds for every failure, a lost device included.
        for keep_again in [false, true] {
            let (mut confirm, mut host, now) = playing();
            let old = host.requested.clone();
            let mut file = old.clone();
            host.requested.quality.shadow_size = 1000;
            host.failures = 1;
            let applying = now + REBUILD_SETTLE;
            for (keep, at) in [
                (true, now),
                (keep_again, applying),
                (false, applying + FRAME),
            ] {
                if confirm.step(&mut host, keep, false, at) {
                    file.clone_from(confirm.confirmed());
                }
                assert_eq!(next_start(&file), old);
                assert_eq!(confirm.confirmed(), &old);
            }
            assert_eq!(host.rebuilds, 1);
            assert!(host.error.is_some());
            assert_eq!(confirm.applied(), &old);
            assert_eq!(host.requested, old);
            assert_eq!(confirm.remaining(applying), None);
        }
    }

    #[test]
    fn a_kept_quality_is_saved_once_it_was_on_screen() {
        // Some games keep every change as soon as they see the countdown, others keep once.
        for always in [false, true] {
            let (mut confirm, mut host, now) = playing();
            let old = host.requested.clone();
            host.requested.quality.shadow_size = 1000;
            let new = host.requested.clone();
            host.drew = false;
            let mut at = now;
            confirm.step(&mut host, false, false, at);
            assert_eq!(confirm.remaining(at), None);
            let mut keep = true;
            // The rebuild reports success, but the device may be gone: nothing was drawn.
            while at < now + REBUILD_SETTLE + 10 * FRAME {
                at += FRAME;
                assert!(!confirm.step(&mut host, keep, false, at));
                assert_eq!(next_start(confirm.confirmed()), old);
                assert_eq!(confirm.remaining(at), None);
                keep = always;
            }
            assert_eq!(host.rebuilds, 1);
            assert_eq!(confirm.applied(), &new);
            host.drew = true;
            assert!(confirm.step(&mut host, false, false, at + FRAME));
            assert_eq!(next_start(confirm.confirmed()), new);
            assert_eq!(confirm.remaining(at + FRAME), None);
            assert!(!confirm.step(&mut host, false, false, at + DISPLAY_CONFIRMATION * 2));
            assert_eq!(confirm.applied(), &new);
        }
    }

    #[test]
    fn the_countdown_starts_when_the_quality_applies() {
        // A game that writes its own file when it sees the countdown must not write an untried
        // quality.
        let (mut confirm, mut host, now) = playing();
        host.requested.quality.shadow_size = 1000;
        for wait in [Duration::ZERO, FRAME, REBUILD_SETTLE - FRAME] {
            confirm.step(&mut host, false, false, now + wait);
            assert_eq!(confirm.remaining(now + wait), None);
        }
        let applying = now + REBUILD_SETTLE;
        confirm.step(&mut host, false, false, applying);
        assert_eq!(host.rebuilds, 1);
        assert_eq!(confirm.remaining(applying), Some(DISPLAY_CONFIRMATION));
    }

    #[test]
    fn a_keep_in_the_frame_that_applies_the_quality_counts_after_a_picture() {
        let (mut confirm, mut host, now) = playing();
        let old = host.requested.clone();
        host.requested.quality.shadow_size = 1000;
        confirm.step(&mut host, false, false, now);
        let applying = now + REBUILD_SETTLE;
        assert!(!confirm.step(&mut host, true, false, applying));
        assert_eq!(host.rebuilds, 1);
        assert_eq!(confirm.confirmed(), &old);
        assert!(confirm.step(&mut host, false, false, applying + FRAME));
        assert_eq!(confirm.confirmed(), confirm.applied());
    }

    #[test]
    fn a_kept_quality_that_never_draws_goes_back() {
        let (mut confirm, mut host, now) = playing();
        let old = host.requested.clone();
        host.requested.quality.shadow_size = 1000;
        host.drew = false;
        confirm.step(&mut host, true, false, now);
        let applying = now + REBUILD_SETTLE;
        confirm.step(&mut host, true, false, applying);
        assert!(!confirm.step(&mut host, false, false, applying + DISPLAY_CONFIRMATION));
        assert_eq!(confirm.applied(), &old);
        assert_eq!(confirm.confirmed(), &old);
    }

    #[test]
    fn a_quality_kept_in_the_first_frame_counts_after_a_picture() {
        let (mut confirm, mut host, now) = start(true);
        let old = host.requested.clone();
        host.requested.quality.shadow_size = 1000;
        let new = host.requested.clone();
        host.drew = false;
        assert!(!confirm.step(&mut host, true, false, now));
        assert_eq!(confirm.applied(), &new);
        assert_eq!(confirm.confirmed(), &old);
        host.drew = true;
        assert!(confirm.step(&mut host, false, false, now + FRAME));
        assert_eq!(confirm.confirmed(), &new);
        assert_eq!(confirm.remaining(now + FRAME), None);
    }

    /// A quality that was kept and applied, but not drawn yet, with the time it was applied.
    fn kept_undrawn() -> (DisplayConfirm, Host, Instant) {
        let (mut confirm, mut host, now) = playing();
        host.requested.quality.shadow_size = 1000;
        host.drew = false;
        confirm.step(&mut host, true, false, now);
        let applying = now + REBUILD_SETTLE;
        assert!(!confirm.step(&mut host, false, false, applying));
        assert_eq!(host.rebuilds, 1);
        (confirm, host, applying)
    }

    #[test]
    fn a_kept_quality_waits_while_the_window_is_hidden() {
        let (mut confirm, mut host, applying) = kept_undrawn();
        let new = host.requested.clone();
        host.hidden = true;
        let mut at = applying;
        while at < applying + DISPLAY_CONFIRMATION * 3 {
            at += Duration::from_secs(1);
            assert!(!confirm.step(&mut host, false, false, at));
            assert_eq!(confirm.applied(), &new);
        }
        // Back in sight it has its full time again, and the picture confirms it.
        host.hidden = false;
        at += DISPLAY_CONFIRMATION - FRAME;
        assert!(!confirm.step(&mut host, false, false, at));
        host.drew = true;
        assert!(confirm.step(&mut host, false, false, at + FRAME));
        assert_eq!(confirm.confirmed(), &new);
    }

    #[test]
    fn a_kept_quality_survives_a_time_without_frames() {
        // A phone in the background and a hidden browser tab run no frames at all.
        let (mut confirm, mut host, applying) = kept_undrawn();
        let new = host.requested.clone();
        let back = applying + DISPLAY_CONFIRMATION * 3;
        confirm.shown_again(back);
        assert!(!confirm.step(&mut host, false, false, back));
        assert_eq!(confirm.applied(), &new);
        host.drew = true;
        assert!(confirm.step(&mut host, false, false, back + FRAME));
        assert_eq!(confirm.confirmed(), &new);
    }

    #[test]
    fn an_edit_before_the_first_picture_does_not_lose_the_keep() {
        type Edit = fn(&mut DisplaySettings);
        let edits: [Edit; 3] = [
            |display| display.quality.point_lights = 3,
            |display| display.present_mode = crate::shell::PresentMode::Immediate,
            |display| display.render_scale = Some(0.75),
        ];
        for edit in edits {
            for keep_edit in [false, true] {
                let (mut confirm, mut host, applying) = kept_undrawn();
                let old = confirm.confirmed().clone();
                let kept = host.requested.clone();
                edit(&mut host.requested);
                let edited = host.requested.clone();
                let mut at = applying + FRAME;
                assert!(!confirm.step(&mut host, keep_edit, false, at));
                assert_eq!(confirm.applied(), &edited);
                assert_eq!(confirm.confirmed(), &old, "saved before a picture");
                host.drew = true;
                at += FRAME;
                assert!(confirm.step(&mut host, false, false, at));
                assert_eq!(confirm.applied(), &edited);
                if keep_edit {
                    assert_eq!(confirm.confirmed(), &edited);
                    assert_eq!(confirm.remaining(at), None);
                    continue;
                }
                // The edit itself was not kept: it has its own countdown and goes back alone.
                assert_eq!(confirm.confirmed(), &kept);
                assert_eq!(confirm.remaining(at), Some(DISPLAY_CONFIRMATION));
                confirm.step(&mut host, false, false, at + DISPLAY_CONFIRMATION);
                assert_eq!(confirm.applied(), &kept);
                assert_eq!(confirm.confirmed(), &kept);
            }
        }
    }

    #[test]
    fn a_keep_after_an_edit_without_a_picture_counts_for_the_edit() {
        let (mut confirm, mut host, applying) = kept_undrawn();
        let old = confirm.confirmed().clone();
        host.requested.render_scale = Some(0.75);
        let edited = host.requested.clone();
        assert!(!confirm.step(&mut host, false, false, applying + FRAME));
        assert!(!confirm.step(&mut host, true, false, applying + 2 * FRAME));
        assert_eq!(confirm.confirmed(), &old);
        host.drew = true;
        let at = applying + 3 * FRAME;
        assert!(confirm.step(&mut host, false, false, at));
        assert_eq!(confirm.confirmed(), &edited);
        assert_eq!(confirm.remaining(at), None);
    }

    #[test]
    fn a_keep_between_the_change_and_its_picture_waits_for_the_picture() {
        let (mut confirm, mut host, now) = playing();
        let old = host.requested.clone();
        host.requested.quality.shadow_size = 1000;
        host.drew = false;
        confirm.step(&mut host, false, false, now);
        let applying = now + REBUILD_SETTLE;
        confirm.step(&mut host, false, false, applying);
        assert_eq!(host.rebuilds, 1);
        assert!(!confirm.step(&mut host, true, false, applying + FRAME));
        assert_eq!(confirm.confirmed(), &old);
        host.drew = true;
        assert!(confirm.step(&mut host, false, false, applying + 2 * FRAME));
        assert_eq!(confirm.confirmed(), confirm.applied());
    }

    #[test]
    fn a_quality_kept_before_the_renderer_is_ready_counts_after_a_picture() {
        for edit in [false, true] {
            let (mut confirm, mut host, now) = start(false);
            let old = host.requested.clone();
            host.drew = false;
            host.requested.quality.shadow_size = 1000;
            let kept = host.requested.clone();
            assert!(!confirm.step(&mut host, true, false, now));
            assert_eq!(confirm.confirmed(), &old, "saved before a picture");
            assert_eq!(confirm.remaining(now), None);
            if edit {
                // A later edit is not kept with it, but does not lose the Keep either.
                host.requested.render_scale = Some(0.75);
            }
            assert!(!confirm.step(&mut host, false, false, now + SECOND));
            let shown = host.requested.clone();

            let display = host.deferred.take().expect("deferred display");
            host.warm = true;
            let at = now + 30 * SECOND;
            let applied = confirm.apply(&mut host, display, at);
            assert!(applied.ok && !applied.save);
            assert_eq!(confirm.applied(), &shown);
            assert!(!confirm.step(&mut host, false, false, at + FRAME));
            assert_eq!(confirm.confirmed(), &old);
            host.drew = true;
            assert!(confirm.step(&mut host, false, false, at + 2 * FRAME));
            assert_eq!(confirm.confirmed(), &kept);
            assert_eq!(confirm.remaining(at + 2 * FRAME).is_some(), edit);
        }
    }

    #[test]
    fn a_quality_kept_before_the_renderer_is_ready_goes_back_without_a_picture() {
        let (mut confirm, mut host, now) = start(false);
        let old = host.requested.clone();
        host.drew = false;
        host.requested.quality.shadow_size = 1000;
        confirm.step(&mut host, true, false, now);
        let display = host.deferred.take().expect("deferred display");
        host.warm = true;
        confirm.apply(&mut host, display, now);
        assert!(!confirm.step(&mut host, false, false, now + DISPLAY_CONFIRMATION));
        assert_eq!(confirm.applied(), &old);
        assert_eq!(confirm.confirmed(), &old);
    }

    #[test]
    fn a_refused_window_size_is_part_of_the_kept_quality() {
        let (mut confirm, mut host, applying) = kept_undrawn();
        confirm.size_refused(&mut host.requested, [640, 360]);
        host.drew = true;
        assert!(confirm.step(&mut host, false, false, applying + FRAME));
        assert_eq!(confirm.confirmed(), confirm.applied());
        assert_eq!(confirm.remaining(applying + FRAME), None);
    }

    #[test]
    fn a_waiting_quality_can_be_taken_back() {
        let (mut confirm, mut host, now) = playing();
        host.requested.quality.shadow_size = 1000;
        confirm.step(&mut host, false, false, now);
        assert!(!confirm.step(&mut host, false, true, now + FRAME));
        assert_eq!(host.requested, DisplaySettings::default());
        assert_eq!(confirm.remaining(now + FRAME), None);
        // The next one waits its own time.
        host.requested.quality.shadow_size = 1000;
        confirm.step(&mut host, false, false, now + REBUILD_SETTLE);
        assert_eq!(host.rebuilds, 0);
        confirm.step(&mut host, false, false, now + 2 * REBUILD_SETTLE);
        assert_eq!(host.rebuilds, 1);
        // A revert does not wait.
        confirm.step(&mut host, false, true, now + 3 * REBUILD_SETTLE);
        assert_eq!(host.rebuilds, 2);
        assert_eq!(confirm.applied(), &DisplaySettings::default());
    }

    #[test]
    fn point_lights_apply_at_once_without_a_rebuild() {
        let (mut confirm, mut host, now) = playing();
        for point_lights in [3, 4, 5] {
            host.requested.quality.point_lights = point_lights;
            confirm.step(&mut host, false, false, now);
            assert_eq!(confirm.applied().quality.point_lights, point_lights);
        }
        assert_eq!((host.rebuilds, host.applies), (0, 3));
    }

    #[test]
    fn keeping_a_change_saves_it_and_ends_the_countdown() {
        let (mut confirm, mut host, now) = start(true);
        host.requested = windowed();
        confirm.step(&mut host, false, false, now);

        assert!(confirm.step(&mut host, true, false, now + SECOND));
        assert_eq!(confirm.confirmed(), &windowed());
        assert_eq!(confirm.remaining(now + SECOND), None);

        // Nothing reverts once the old deadline passes.
        assert!(!confirm.step(&mut host, false, false, now + 20 * SECOND));
        assert_eq!(confirm.applied(), &windowed());
        assert_eq!(host.requested, windowed());
        assert_eq!(host.applies, 1);
    }

    #[test]
    fn an_unkept_change_reverts_when_the_time_runs_out() {
        let (mut confirm, mut host, now) = start(true);
        host.requested = windowed();
        confirm.step(&mut host, false, false, now);

        assert!(!confirm.step(&mut host, false, false, now + 14 * SECOND));
        assert_eq!(confirm.applied(), &windowed());

        assert!(!confirm.step(&mut host, false, false, now + 15 * SECOND));
        assert_eq!(confirm.applied(), &DisplaySettings::default());
        assert_eq!(host.requested, DisplaySettings::default());
        assert_eq!(confirm.remaining(now + 15 * SECOND), None);
        assert_eq!(host.applies, 2);
    }

    #[test]
    fn the_game_can_revert_before_the_time_runs_out() {
        let (mut confirm, mut host, now) = start(true);
        host.requested = windowed();
        confirm.step(&mut host, false, false, now);

        // A revert wins over a keep sent in the same frame.
        assert!(!confirm.step(&mut host, true, true, now + SECOND));
        assert_eq!(confirm.applied(), &DisplaySettings::default());
        assert_eq!(confirm.confirmed(), &DisplaySettings::default());
        assert_eq!(confirm.remaining(now + SECOND), None);
    }

    #[test]
    fn a_rollback_is_fitted_to_the_outputs_that_remain() {
        let (mut confirm, mut host, now) = start(true);
        host.outputs = vec![output("DP-1", 0), output("DP-2", 1920)];
        host.requested.monitor = Some(1);
        confirm.step(&mut host, false, false, now);
        confirm.step(&mut host, true, false, now);
        assert_eq!(confirm.confirmed().monitor_name.as_deref(), Some("DP-2"));

        host.requested = DisplaySettings {
            monitor: Some(0),
            ..windowed()
        };
        confirm.step(&mut host, false, false, now + SECOND);
        assert_eq!(confirm.applied().monitor_name.as_deref(), Some("DP-1"));

        // DP-2 is unplugged during the preview. The rollback lands on the output that is
        // left, and that fitted display becomes the confirmed one and is saved.
        host.outputs.truncate(1);
        assert!(confirm.step(&mut host, false, true, now + 2 * SECOND));
        assert_eq!(confirm.applied().monitor, None);
        assert_eq!(confirm.applied().window_mode, WindowMode::Borderless);
        assert_eq!(confirm.confirmed(), confirm.applied());
        assert_eq!(confirm.remaining(now + 2 * SECOND), None);
    }

    #[test]
    fn an_invalid_change_is_rejected_and_the_settings_go_back() {
        let (mut confirm, mut host, now) = start(true);
        host.requested.frame_latency = 9;
        assert!(!confirm.step(&mut host, false, false, now));
        assert_eq!(host.applies, 0);
        assert!(host.error.is_some());
        assert_eq!(host.requested, DisplaySettings::default());
        assert_eq!(confirm.remaining(now), None);
    }

    #[test]
    fn a_change_waits_while_the_renderer_warms() {
        let (mut confirm, mut host, now) = start(false);
        host.requested = windowed();
        assert!(!confirm.step(&mut host, false, false, now));
        assert_eq!(host.applies, 0);
        assert_eq!(host.deferred, Some(windowed()));
        // The countdown has not started, but the change still needs the player's answer.
        assert_eq!(
            confirm.remaining(now + 30 * SECOND),
            Some(DISPLAY_CONFIRMATION)
        );

        // Changing back before the renderer is ready drops the deferred change.
        host.requested = DisplaySettings::default();
        confirm.step(&mut host, false, false, now + SECOND);
        assert_eq!(host.deferred, None);
        assert_eq!(confirm.remaining(now + SECOND), None);

        // A deferred change that applies unkept starts its countdown then.
        host.requested = windowed();
        confirm.step(&mut host, false, false, now + 2 * SECOND);
        let display = host.deferred.take().expect("deferred display");
        host.warm = true;
        let applied = confirm.apply(&mut host, display, now + 40 * SECOND);
        assert_eq!(
            applied,
            Applied {
                ok: true,
                save: false
            }
        );
        assert_eq!(
            confirm.remaining(now + 41 * SECOND),
            Some(DISPLAY_CONFIRMATION - SECOND)
        );
    }

    #[test]
    fn keeping_a_deferred_change_keeps_it_after_it_applies() {
        let (mut confirm, mut host, now) = start(false);
        host.requested = windowed();
        confirm.step(&mut host, false, false, now);

        // The player keeps the change before the renderer is ready. The kept display is
        // the deferred one, and that is what gets saved.
        assert!(confirm.step(&mut host, true, false, now + SECOND));
        assert_eq!(confirm.confirmed(), &windowed());
        assert_eq!(confirm.applied(), &DisplaySettings::default());
        assert_eq!(confirm.remaining(now + SECOND), None);
        assert_eq!(host.deferred, Some(windowed()));

        // Later frames keep deferring without asking again.
        assert!(!confirm.step(&mut host, false, false, now + 2 * SECOND));
        assert_eq!(confirm.remaining(now + 2 * SECOND), None);

        // The renderer warms and the shell applies the deferred display. No deadline starts.
        let display = host.deferred.take().expect("deferred display");
        host.warm = true;
        let applied = confirm.apply(&mut host, display, now + 3 * SECOND);
        assert_eq!(
            applied,
            Applied {
                ok: true,
                save: false
            }
        );
        assert_eq!(confirm.remaining(now + 3 * SECOND), None);

        // Well past 15 s, the kept display is still on screen and nothing was reverted.
        assert!(!confirm.step(&mut host, false, false, now + 60 * SECOND));
        assert_eq!(confirm.applied(), &windowed());
        assert_eq!(confirm.confirmed(), &windowed());
        assert_eq!(host.requested, windowed());
        assert_eq!(host.applies, 1);
    }

    #[test]
    fn a_kept_deferred_change_saves_the_fallback_the_outputs_forced() {
        let (mut confirm, mut host, now) = start(false);
        host.requested.monitor = Some(4);
        confirm.step(&mut host, true, false, now);
        assert_eq!(confirm.confirmed().monitor, Some(4));

        // Output 4 does not exist, so the shell applies the visible output instead. The
        // player kept the change, so the fitted display is confirmed and saved again.
        let display = host.deferred.take().expect("deferred display");
        host.warm = true;
        let applied = confirm.apply(&mut host, display, now + SECOND);
        assert_eq!(
            applied,
            Applied {
                ok: true,
                save: true
            }
        );
        assert_eq!(confirm.confirmed().monitor, None);
        assert_eq!(confirm.confirmed(), confirm.applied());
        assert_eq!(confirm.remaining(now + SECOND), None);
    }

    #[test]
    fn an_invalid_deferred_change_is_rejected_when_the_player_keeps_it() {
        let (mut confirm, mut host, now) = start(false);
        host.requested.frame_latency = 9;
        confirm.step(&mut host, false, false, now);
        assert!(host.deferred.is_some());

        assert!(confirm.step(&mut host, true, false, now + SECOND));
        assert!(host.error.is_some());
        assert_eq!(host.deferred, None);
        assert_eq!(host.requested, DisplaySettings::default());
        assert_eq!(confirm.confirmed(), &DisplaySettings::default());
        assert_eq!(confirm.remaining(now + SECOND), None);
    }

    #[test]
    fn a_refused_window_size_becomes_the_resolution_the_game_sees() {
        let (mut confirm, mut host, now) = start(true);
        let resolution = |width, height| crate::settings::Resolution {
            width,
            height,
            refresh_millihz: None,
        };
        host.requested = windowed();
        host.requested.resolution = Some(resolution(1600, 900));
        confirm.step(&mut host, true, false, now);
        assert_eq!(confirm.confirmed().resolution, Some(resolution(1600, 900)));

        // Kept and on screen: the size the window system gave replaces it and is saved.
        assert!(confirm.size_refused(&mut host.requested, [1500, 800]));
        assert_eq!(host.requested.resolution, Some(resolution(1500, 800)));
        assert_eq!(confirm.applied(), &host.requested);
        assert_eq!(confirm.confirmed(), &host.requested);
        // The game's settings match what is applied, so nothing is applied again.
        let applies = host.applies;
        assert!(!confirm.step(&mut host, false, false, now + SECOND));
        assert_eq!(host.applies, applies);

        // A change still waiting to be kept: the kept display stays the rollback target.
        host.requested.resolution = Some(resolution(1280, 720));
        confirm.step(&mut host, false, false, now + SECOND);
        assert!(!confirm.size_refused(&mut host.requested, [1200, 700]));
        assert_eq!(confirm.applied().resolution, Some(resolution(1200, 700)));
        assert_eq!(confirm.confirmed().resolution, Some(resolution(1500, 800)));
        assert!(confirm.remaining(now + SECOND).is_some());
    }
}
