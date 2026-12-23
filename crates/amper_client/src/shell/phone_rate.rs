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

#[cfg(test)]
mod tests {
    use super::*;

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
