//! Native frame scheduling with a rolling estimate of draw time.
use crate::clock::Instant;
use std::time::Duration;

const HISTORY: usize = 120;
const MARGIN: Duration = Duration::from_micros(300);
const SPIN: Duration = Duration::from_micros(500);

/// Frame cap scheduler that estimates rendering time from recent samples.
pub struct Limiter {
    samples: [Duration; HISTORY],
    cursor: usize,
    observed: usize,
    interval: Option<Duration>,
    deadline: Option<Instant>,
}

impl Default for Limiter {
    fn default() -> Self {
        Self {
            samples: [Duration::ZERO; HISTORY],
            cursor: 0,
            observed: 0,
            interval: None,
            deadline: None,
        }
    }
}

impl Limiter {
    /// Change the target in frames per second, disabling the cap for zero or `None`.
    pub fn set_cap(&mut self, hz: Option<u32>) {
        let interval = hz
            .filter(|hz| *hz > 0)
            .map(|hz| Duration::from_secs_f64(1.0 / f64::from(hz)));
        if interval != self.interval {
            self.interval = interval;
            self.deadline = None;
        }
    }

    fn predicted(&self) -> Duration {
        if self.observed == 0 {
            return MARGIN;
        }
        let mut samples = self.samples;
        let index = (self.observed * 9).div_ceil(10) - 1;
        *samples[..self.observed].select_nth_unstable(index).1 + MARGIN
    }

    /// When the next frame should start. A frame that takes longer than the interval cannot hold the
    /// cap, so it starts at the last deadline. An earlier start would let the deadlines run ahead,
    /// and the first frame after the slow ones leave the history would wait for all of that.
    fn start(&self) -> Option<Instant> {
        let predicted = self.predicted().min(self.interval?);
        self.deadline?.checked_sub(predicted)
    }

    /// Returns a winit wake time while there's a coarse wait remaining.
    /// Once it elapses, finishes the last half millisecond here.
    pub fn coarse_wake(&self) -> Option<Instant> {
        let desired = self.start()?;
        let now = Instant::now();
        if let Some(coarse) = desired.checked_sub(SPIN)
            && now < coarse
        {
            return Some(coarse);
        }
        while Instant::now() < desired {
            std::hint::spin_loop();
        }
        None
    }

    /// Add a frame duration to the rolling history and update the next capped deadline.
    pub fn record(&mut self, start: Instant, end: Instant) {
        self.samples[self.cursor] = end.duration_since(start);
        self.cursor = (self.cursor + 1) % HISTORY;
        self.observed = (self.observed + 1).min(HISTORY);
        if let Some(interval) = self.interval {
            self.deadline = Some(
                self.deadline.map_or(end, |deadline| {
                    if end.saturating_duration_since(deadline) >= interval {
                        end
                    } else {
                        deadline
                    }
                }) + interval,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_higher_cap_draws_at_once_instead_of_waiting_for_the_old_one() {
        let mut limiter = Limiter::default();
        limiter.set_cap(Some(1));
        // wall-clock: epoch for the times this test passes in
        let now = Instant::now();
        limiter.record(now, now);
        assert!(limiter.coarse_wake().is_some(), "waits under the low cap");
        limiter.set_cap(Some(60));
        assert!(limiter.coarse_wake().is_none());
    }

    #[test]
    fn no_frame_waits_for_the_lead_of_slow_frames() {
        let slow = Duration::from_millis(100);
        let fast = Duration::from_millis(5);
        let mut limiter = Limiter::default();
        limiter.set_cap(Some(60));
        let interval = limiter.interval.unwrap();
        // wall-clock: epoch for simulated frames.
        let mut now = Instant::now();
        let mut waits = Vec::new();
        for cost in std::iter::repeat_n(slow, 20).chain(std::iter::repeat_n(fast, 200)) {
            let start = limiter.start().map_or(now, |start| start.max(now));
            waits.push(start - now);
            now = start + cost;
            limiter.record(start, now);
        }
        // The slow frames leave the history well before the end.
        assert!(limiter.predicted() < interval);
        let longest = waits.iter().max().unwrap();
        assert!(*longest <= interval * 2, "waited {longest:?}");
        // The fast frames are still held to the cap.
        let last: Duration = waits[210..].iter().sum();
        let expected = (interval - fast) * 10;
        assert!(last.abs_diff(expected) < Duration::from_micros(10));
    }
}
