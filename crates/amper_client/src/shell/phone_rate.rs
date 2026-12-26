//! Lowers a phone's frame rate while it is hot, saves battery or cannot hold the full rate.

use crate::mobile::MOBILE_LOW_FRAME_CAP;
use std::time::Duration;

const WINDOW: Duration = Duration::from_secs(2);
/// A longer gap is loading or a paused app, not a slow frame.
const PAUSE: Duration = Duration::from_millis(250);
const FEWEST_FRAMES: u32 = 10;
/// Slow windows in a row before the rate drops. Dynamic resolution gets this long to help first.
const SLOW_WINDOWS: u32 = 3;
const FIRST_RETRY: Duration = Duration::from_secs(30);
const LAST_RETRY: Duration = Duration::from_secs(480);
/// Good windows in a row that make the next drop start from the short retry again.
const SETTLED_WINDOWS: u32 = 30;

/// Picks the frame cap from the player's cap, the phone's state and measured frame times.
/// Times are elapsed durations from one origin, so a test drives it with a virtual clock.
#[derive(Debug, Default)]
pub(crate) struct PhoneRate {
    last: Option<Duration>,
    window: Option<Duration>,
    frames: u32,
    slow_frames: u32,
    slow_windows: u32,
    good_windows: u32,
    low_until: Option<Duration>,
    retry: Option<Duration>,
}

impl PhoneRate {
    /// The cap to use now. `spare` is true while the phone is hot or in battery saver.
    pub(crate) fn cap(&mut self, now: Duration, wanted: Option<u32>, spare: bool) -> Option<u32> {
        if wanted.is_some_and(|hz| hz <= MOBILE_LOW_FRAME_CAP) {
            return wanted;
        }
        if self.low_until.is_some_and(|until| now >= until) {
            self.low_until = None;
            self.restart();
        }
        if spare || self.low_until.is_some() {
            self.restart();
            return Some(MOBILE_LOW_FRAME_CAP);
        }
        wanted
    }

    fn restart(&mut self) {
        self.last = None;
        self.window = None;
        self.slow_windows = 0;
        self.good_windows = 0;
    }

    /// Records a frame drawn at `now` under the cap `cap` returned.
    pub(crate) fn drew(&mut self, now: Duration, cap: Option<u32>) {
        let target = cap.unwrap_or(60).min(60);
        if target <= MOBILE_LOW_FRAME_CAP || self.low_until.is_some() {
            return;
        }
        let gap = self.last.replace(now).map(|last| now.saturating_sub(last));
        let start = *self.window.get_or_insert(now);
        if start == now || gap.is_some_and(|gap| gap > PAUSE) {
            self.window = Some(now);
            self.frames = 0;
            self.slow_frames = 0;
            return;
        }
        let slow = Duration::from_secs_f64(1.25 / f64::from(target));
        self.frames += 1;
        self.slow_frames += u32::from(gap.is_some_and(|gap| gap > slow));
        if now - start < WINDOW {
            return;
        }
        if self.frames >= FEWEST_FRAMES {
            if self.slow_frames * 2 > self.frames {
                self.slow_windows += 1;
                self.good_windows = 0;
            } else {
                self.slow_windows = 0;
                self.good_windows += 1;
            }
        }
        self.window = Some(now);
        self.frames = 0;
        self.slow_frames = 0;
        if self.good_windows >= SETTLED_WINDOWS {
            self.retry = None;
        }
        if self.slow_windows >= SLOW_WINDOWS {
            let wait = self.retry.unwrap_or(FIRST_RETRY);
            self.retry = Some((wait * 2).min(LAST_RETRY));
            self.low_until = Some(now + wait);
        }
    }
}

/// How long a menu stays still before its rate drops. Longer than a second, so that a countdown
/// of seconds never drops.
const SETTLE: Duration = Duration::from_secs(2);

/// Draws a menu in which nothing moves at the low rate, to save battery and heat.
#[derive(Debug, Default)]
pub(crate) struct StillMenu {
    since: Option<Duration>,
}

impl StillMenu {
    /// Records a frame drawn at `now`, and whether it showed a still menu.
    pub(crate) fn drew(&mut self, now: Duration, still: bool) {
        self.since = if still {
            self.since.or(Some(now))
        } else {
            None
        };
    }

    /// The player or the host did something: the next frame comes at the full rate, at once.
    pub(crate) fn woke(&mut self) {
        self.since = None;
    }

    /// The cap to use now, given the one that applies while something moves.
    pub(crate) fn cap(&self, now: Duration, wanted: Option<u32>) -> Option<u32> {
        match self.since {
            Some(since) if now.saturating_sub(since) >= SETTLE => Some(
                wanted
                    .filter(|&hz| hz > 0)
                    .map_or(MOBILE_LOW_FRAME_CAP, |hz| hz.min(MOBILE_LOW_FRAME_CAP)),
            ),
            _ => wanted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_still_menu_drops_after_two_seconds_and_any_change_or_touch_ends_it() {
        let at = Duration::from_millis;
        let mut menu = StillMenu::default();
        assert_eq!(menu.cap(at(9_000), Some(60)), Some(60), "nothing drawn yet");
        menu.drew(at(0), true);
        menu.drew(at(1_900), true);
        assert_eq!(menu.cap(at(1_900), Some(60)), Some(60));
        assert_eq!(menu.cap(at(2_000), Some(60)), Some(30));
        assert_eq!(menu.cap(at(2_000), None), Some(30));
        assert_eq!(menu.cap(at(2_000), Some(0)), Some(30));
        assert_eq!(menu.cap(at(2_000), Some(20)), Some(20));
        menu.woke();
        assert_eq!(menu.cap(at(2_001), Some(60)), Some(60), "touched");
        menu.drew(at(2_002), true);
        assert_eq!(menu.cap(at(4_002), Some(60)), Some(30));
        menu.drew(at(4_003), false);
        assert_eq!(menu.cap(at(4_004), Some(60)), Some(60), "something moved");
    }

    #[test]
    fn a_countdown_of_seconds_never_drops() {
        let mut menu = StillMenu::default();
        for frame in 0..600_u64 {
            let now = Duration::from_millis(frame * 17);
            assert_eq!(menu.cap(now, Some(60)), Some(60));
            menu.drew(now, frame % 59 != 0);
        }
    }

    #[test]
    fn the_first_frame_after_a_touch_does_not_wait() {
        let at = Duration::from_millis;
        let mut menu = StillMenu::default();
        let mut pacer = super::super::frame_pacer::FramePacer::default();
        menu.drew(at(0), true);
        pacer.set_cap(menu.cap(at(3_000), Some(60)));
        pacer.drew(at(3_000));
        assert!(!pacer.due(at(3_005)));
        menu.woke();
        pacer.set_cap(menu.cap(at(3_005), Some(60)));
        assert!(pacer.due(at(3_005)));
    }

    /// Draws for `seconds` with `gap` milliseconds between frames and returns the last cap.
    fn play(rate: &mut PhoneRate, now: &mut Duration, seconds: u64, gap: u64) -> Option<u32> {
        let end = *now + Duration::from_secs(seconds);
        let mut cap = None;
        while *now < end {
            *now += Duration::from_millis(gap);
            cap = rate.cap(*now, Some(60), false);
            rate.drew(*now, cap);
        }
        cap
    }

    #[test]
    fn heat_or_battery_saver_lowers_the_rate_only_while_it_lasts() {
        let mut rate = PhoneRate::default();
        assert_eq!(rate.cap(Duration::ZERO, Some(60), true), Some(30));
        assert_eq!(rate.cap(Duration::ZERO, None, true), Some(30));
        assert_eq!(rate.cap(Duration::ZERO, Some(20), true), Some(20));
        assert_eq!(rate.cap(Duration::ZERO, Some(60), false), Some(60));
    }

    #[test]
    fn a_phone_that_cannot_hold_the_rate_drops_then_tries_again() {
        let (mut rate, mut now) = (PhoneRate::default(), Duration::ZERO);
        assert_eq!(play(&mut rate, &mut now, 60, 17), Some(60));
        assert_eq!(play(&mut rate, &mut now, 10, 33), Some(30));
        assert_eq!(play(&mut rate, &mut now, 32, 33), Some(60), "tries again");
        assert_eq!(play(&mut rate, &mut now, 10, 33), Some(30));
        assert_eq!(play(&mut rate, &mut now, 40, 33), Some(30), "waits longer");
    }

    #[test]
    fn loading_pauses_and_single_long_frames_do_not_count() {
        let (mut rate, mut now) = (PhoneRate::default(), Duration::ZERO);
        for _ in 0..20 {
            assert_eq!(play(&mut rate, &mut now, 1, 17), Some(60));
            now += Duration::from_millis(900);
        }
        for _ in 0..40 {
            assert_eq!(play(&mut rate, &mut now, 1, 17), Some(60));
            now += Duration::from_millis(100);
        }
    }
}
