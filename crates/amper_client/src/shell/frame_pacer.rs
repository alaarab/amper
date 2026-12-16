//! Skips browser animation frames to hold a frame cap without sleeping.

use std::time::Duration;

/// How early a callback may come and still draw. A display's refresh and a round cap rarely
/// match exactly (a 60 Hz panel delivers frames about every 16.68 ms), and a frame that waits
/// for the last fraction of a millisecond is a frame the browser gives away.
const EARLY: Duration = Duration::from_millis(1);

/// Decides which `requestAnimationFrame` callbacks draw.
///
/// The browser calls on every display refresh; an uncapped page draws in all of them. With a
/// cap, a callback that is not due only asks for the next one, so a phone at 30 fps lights the
/// screen half as often instead of blocking a thread. Times are elapsed durations from one
/// origin rather than instants, so a test drives it with a virtual clock.
#[derive(Debug, Default)]
pub(crate) struct FramePacer {
    interval: Option<Duration>,
    /// When the next callback should draw; `None` before the first draw after a cap change.
    next: Option<Duration>,
}

impl FramePacer {
    /// Caps drawing at `hz` frames per second, or removes the cap with `None` or zero.
    pub(crate) fn set_cap(&mut self, hz: Option<u32>) {
        let interval = hz
            .filter(|hz| *hz > 0)
            .map(|hz| Duration::from_secs_f64(1.0 / f64::from(hz)));
        if interval != self.interval {
            self.interval = interval;
            self.next = None;
        }
    }

    /// Whether a callback at `now` should draw.
    pub(crate) fn due(&self, now: Duration) -> bool {
        let Some(interval) = self.interval else {
            return true;
        };
        self.next
            .is_none_or(|next| now + EARLY.min(interval / 2) >= next)
    }

    /// Records a callback at `now` that drew. A callback more than one interval late starts a
    /// fresh cadence instead of drawing the frames it missed back to back.
    pub(crate) fn drew(&mut self, now: Duration) {
        let Some(interval) = self.interval else {
            return;
        };
        self.next = Some(
            match self.next {
                Some(next) if now < next + interval => next,
                _ => now,
            } + interval,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `callbacks` callbacks `step` apart on a virtual clock and returns how many drew.
    fn draws(pacer: &mut FramePacer, step: Duration, callbacks: usize) -> usize {
        (0..callbacks)
            .filter(|i| {
                let now = step * (*i as u32);
                if pacer.due(now) {
                    pacer.drew(now);
                    true
                } else {
                    false
                }
            })
            .count()
    }

    fn refresh(hz: u32) -> Duration {
        Duration::from_secs_f64(1.0 / f64::from(hz))
    }

    #[test]
    fn thirty_on_a_sixty_hertz_display_draws_every_other_callback() {
        let mut first = FramePacer::default();
        first.set_cap(Some(30));
        assert_eq!(draws(&mut first, refresh(60), 60), 30);
        let mut second = FramePacer::default();
        second.set_cap(Some(30));
        assert_eq!(draws(&mut second, refresh(60), 120), 60);
    }

    #[test]
    fn sixty_on_a_sixty_hertz_display_does_not_skip_frames() {
        let mut exact = FramePacer::default();
        exact.set_cap(Some(60));
        assert_eq!(draws(&mut exact, refresh(60), 60), 60);
        // A panel a hair off 60 Hz still draws every callback.
        let mut jittery = FramePacer::default();
        jittery.set_cap(Some(60));
        assert_eq!(draws(&mut jittery, refresh(59), 59), 59);
    }

    #[test]
    fn sixty_on_a_hundred_and_twenty_hertz_display_draws_about_sixty() {
        let mut pacer = FramePacer::default();
        pacer.set_cap(Some(60));
        let drawn = draws(&mut pacer, refresh(120), 120);
        assert!((58..=60).contains(&drawn), "{drawn} draws in a second");
    }

    #[test]
    fn no_cap_draws_every_callback() {
        let mut pacer = FramePacer::default();
        assert!(pacer.due(Duration::ZERO));
        pacer.drew(Duration::ZERO);
        assert!(pacer.due(Duration::from_millis(1)));
        pacer.set_cap(None);
        assert!(pacer.due(Duration::from_millis(2)));
        pacer.set_cap(Some(0));
        assert!(pacer.due(Duration::from_millis(3)));
    }

    #[test]
    fn a_late_callback_does_not_draw_the_missed_frames_back_to_back() {
        let mut pacer = FramePacer::default();
        pacer.set_cap(Some(30));
        assert!(pacer.due(Duration::ZERO));
        pacer.drew(Duration::ZERO);
        // The page was hidden for a second: the first callback draws, the next does not.
        let wake = Duration::from_secs(1);
        assert!(pacer.due(wake));
        pacer.drew(wake);
        assert!(!pacer.due(wake + Duration::from_millis(5)));
        assert!(pacer.due(wake + Duration::from_millis(34)));
    }
}
