//! Suspend and resume: the state machine behind a backgrounded app.
//!
//! A host can take the window away (Android destroys the surface, iOS resigns active), a tab can
//! hide, or a page can enter the back/forward cache. All of them go through [`Lifecycle`], so the
//! surface, the mixer, the frame clock and the game's hooks change state once per transition, not
//! once per event. A redundant `suspended` or `resumed` does nothing.

use crate::Error;

/// What [`Lifecycle`] acts on. The window shell implements it on [`Live`](super::window), where
/// the surface, the runtime's mixer and clock and the game all live; a test implements it with a
/// double, so the state machine runs with no device and no window.
pub(crate) trait LifecycleTarget {
    /// Stops presenting. The frame's surface texture is always released; `release` also drops the
    /// surface itself, which a platform that takes the window away requires.
    fn release(&mut self, release_surface: bool);
    /// Creates the surface again if it was released, and configures it for the live window.
    fn restore(&mut self) -> Result<(), Error>;
    /// Silences or restores the mixer.
    fn pause_audio(&mut self, paused: bool);
    /// Stops the frame clock (so no elapsed background time is simulated) or restarts it.
    fn pause_clock(&mut self, paused: bool);
    /// Calls the game's [`Game::suspended`](crate::app::Game::suspended) hook.
    fn game_suspended(&mut self);
    /// Calls the game's [`Game::resumed`](crate::app::Game::resumed) hook.
    fn game_resumed(&mut self);
}

/// Whether the app is running or in the background. Created running.
#[derive(Default)]
pub(crate) struct Lifecycle {
    suspended: bool,
    stopped: bool,
}

impl Lifecycle {
    /// Whether a suspend happened and no resume has completed since.
    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// Whether an error stopped the app for good, see [`Self::stop`].
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Whether the app may draw: neither in the background nor stopped.
    pub fn draws(&self) -> bool {
        !self.suspended && !self.stopped
    }

    /// Ends the app after an error it cannot recover from. iOS does not let an app exit, so its
    /// events keep coming. True the first time only, so that the game hears of the error once.
    pub fn stop(&mut self) -> bool {
        !std::mem::replace(&mut self.stopped, true)
    }

    /// Releases the surface, silences audio, stops the clock and tells the game. Returns false
    /// when the app was already suspended, so the hooks fire once per transition.
    pub fn suspend(&mut self, target: &mut impl LifecycleTarget, release_surface: bool) -> bool {
        if self.suspended {
            return false;
        }
        self.suspended = true;
        target.release(release_surface);
        target.pause_audio(true);
        target.pause_clock(true);
        target.game_suspended();
        true
    }

    /// Recreates the surface, restores audio and the clock, and tells the game. Returns false when
    /// the app was already running or an error stopped it. A failed surface recreation leaves the
    /// app suspended, so a later resume can try again.
    pub fn resume(&mut self, target: &mut impl LifecycleTarget) -> Result<bool, Error> {
        if !self.suspended || self.stopped {
            return Ok(false);
        }
        target.restore()?;
        self.suspended = false;
        target.pause_audio(false);
        target.pause_clock(false);
        target.game_resumed();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_audio::Audio;

    /// What a live app's suspend touches, with the device and window replaced by plain state.
    #[derive(Default)]
    struct FakeLive {
        surface: Option<&'static str>,
        audio: Audio,
        clock_paused: bool,
        suspended_hooks: u32,
        resumed_hooks: u32,
    }

    impl FakeLive {
        fn running() -> Self {
            Self {
                surface: Some("surface"),
                audio: Audio::null(1, 0),
                ..Self::default()
            }
        }
    }

    impl LifecycleTarget for FakeLive {
        fn release(&mut self, release_surface: bool) {
            if release_surface {
                self.surface = None;
            }
        }

        fn restore(&mut self) -> Result<(), Error> {
            self.surface = Some("surface");
            Ok(())
        }

        fn pause_audio(&mut self, paused: bool) {
            self.audio.set_suspended(paused);
        }

        fn pause_clock(&mut self, paused: bool) {
            self.clock_paused = paused;
        }

        fn game_suspended(&mut self) {
            self.suspended_hooks += 1;
        }

        fn game_resumed(&mut self) {
            self.resumed_hooks += 1;
        }
    }

    #[test]
    fn suspending_drops_the_surface_pauses_audio_and_tells_the_game_once() {
        let mut lifecycle = Lifecycle::default();
        let mut live = FakeLive::running();
        assert!(!lifecycle.is_suspended());

        assert!(lifecycle.suspend(&mut live, true));
        assert!(lifecycle.is_suspended());
        assert_eq!(live.surface, None);
        assert!(live.audio.is_suspended());
        assert_eq!(live.audio.bus_volume(amper_audio::Bus::Master), 0.0);
        assert!(live.clock_paused);
        assert_eq!((live.suspended_hooks, live.resumed_hooks), (1, 0));

        // A repeated background event (a visibility change after winit's suspend) does nothing.
        assert!(!lifecycle.suspend(&mut live, true));
        assert_eq!((live.suspended_hooks, live.resumed_hooks), (1, 0));
    }

    #[test]
    fn resuming_recreates_the_surface_restores_audio_and_tells_the_game_once() {
        let mut lifecycle = Lifecycle::default();
        let mut live = FakeLive::running();
        lifecycle.suspend(&mut live, true);

        assert!(lifecycle.resume(&mut live).unwrap());
        assert!(!lifecycle.is_suspended());
        assert_eq!(live.surface, Some("surface"));
        assert!(!live.audio.is_suspended());
        assert_eq!(live.audio.bus_volume(amper_audio::Bus::Master), 1.0);
        assert!(!live.clock_paused);
        assert_eq!((live.suspended_hooks, live.resumed_hooks), (1, 1));

        // A redundant resume, and a suspend that kept the browser's surface, behave the same way.
        assert!(!lifecycle.resume(&mut live).unwrap());
        lifecycle.suspend(&mut live, false);
        assert_eq!(live.surface, Some("surface"));
        assert!(lifecycle.resume(&mut live).unwrap());
        assert_eq!((live.suspended_hooks, live.resumed_hooks), (2, 2));
    }

    #[test]
    fn an_error_stops_the_app_once_and_a_resume_does_not_start_it_again() {
        let mut lifecycle = Lifecycle::default();
        let mut live = FakeLive::running();
        assert!(lifecycle.draws());

        assert!(lifecycle.stop());
        assert!(!lifecycle.draws());
        assert!(!lifecycle.stop(), "the game hears of the first error only");

        // The game can still save when the player leaves the stopped app.
        assert!(lifecycle.suspend(&mut live, false));
        assert_eq!(live.suspended_hooks, 1);
        assert!(!lifecycle.resume(&mut live).unwrap());
        assert!(!lifecycle.draws());
        assert!(live.audio.is_suspended());
        assert_eq!(live.resumed_hooks, 0);
    }
}
