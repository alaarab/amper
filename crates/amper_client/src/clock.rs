//! Real, fixed-step, and scripted clocks for the same frame driver.

pub use amper_client_core::{FrameTime, HitStop, TimelineId, Timelines};
pub(crate) use web_time::Instant;

#[derive(Clone)]
enum Source {
    Real {
        last: Instant,
        paused: bool,
        resumed: bool,
    },
    Fixed {
        step: f64,
        script: Vec<f64>,
    },
    #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
    Capture(crate::capture::FixedStep),
}

#[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
#[derive(Clone, Copy)]
enum Speed {
    Times(f64),
    Seconds(f64),
}

/// The shell's frame clock. It follows real time by default; a replay or capture sets a fixed
/// step or a script of steps so animation, VFX and the camera stay on integer ticks.
#[derive(Clone)]
pub struct Clock {
    index: u64,
    now: f64,
    source: Source,
    /// The pace set by the time controls.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    speed: Option<Speed>,
}

impl std::fmt::Debug for Clock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clock")
            .field("index", &self.index)
            .field("now", &self.now)
            .field("fixed", &matches!(self.source, Source::Fixed { .. }))
            .finish_non_exhaustive()
    }
}

impl Clock {
    /// Measure elapsed wall time, capping each update at 0.25 seconds.
    pub fn real() -> Self {
        Self {
            index: 0,
            now: 0.0,
            source: Source::Real {
                last: Instant::now(),
                paused: false,
                resumed: false,
            },
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            speed: None,
        }
    }

    /// Advance by a constant number of seconds per frame.
    ///
    /// # Panics
    ///
    /// Panics unless the step is finite, positive after conversion to `f32` and within its range.
    pub fn fixed(step: f64) -> Self {
        Self::scripted(step, Vec::new())
    }

    /// Consume scripted intervals in seconds after frame zero, then use the fallback step.
    ///
    /// # Panics
    ///
    /// Panics if any interval or the fallback exceeds `f32::MAX`, is nonfinite or rounds to zero
    /// or less.
    pub fn scripted(step: f64, script: Vec<f64>) -> Self {
        assert!(valid_step(step) && script.iter().copied().all(valid_step));
        Self {
            index: 0,
            now: 0.0,
            source: Source::Fixed { step, script },
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            speed: None,
        }
    }

    #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
    pub(crate) fn capture(step: crate::capture::FixedStep) -> Self {
        Self {
            index: 0,
            now: 0.0,
            source: Source::Capture(step),
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            speed: None,
        }
    }

    /// Run time at a multiple of its own speed. Zero keeps frames coming with no time passing.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) fn set_speed(&mut self, speed: f64) {
        self.speed = Some(Speed::Times(speed));
    }

    /// Advance the next frame by exactly this many seconds.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) fn step_once(&mut self, seconds: f64) {
        self.speed = Some(Speed::Seconds(seconds));
    }

    /// Pause the display clock and discard time spent without display frames.
    pub(crate) fn set_paused(&mut self, paused: bool) {
        self.set_paused_with(paused, Instant::now);
    }

    pub(crate) fn pause_for_lifecycle(&mut self, paused: bool) {
        self.set_paused(paused);
        if !paused && let Source::Real { resumed, .. } = &mut self.source {
            *resumed = true;
        }
    }

    fn set_paused_with(&mut self, paused: bool, now: impl FnOnce() -> Instant) {
        if let Source::Real {
            last,
            paused: previous,
            ..
        } = &mut self.source
            && *previous != paused
        {
            *previous = paused;
            *last = now();
        }
    }

    pub(crate) fn debug_step(&mut self) -> FrameTime {
        let previous = self.now;
        let mut time = self.begin();
        if matches!(self.source, Source::Real { .. }) {
            self.now = previous + 1. / 60.;
            time.now = self.now;
            time.dt = 1. / 60.;
            time.real_dt = time.dt;
        }
        time
    }

    /// Advance one frame and sample its interval in seconds, starting with zero delta.
    pub fn begin(&mut self) -> FrameTime {
        self.begin_with(Instant::now)
    }

    fn begin_with(&mut self, now: impl FnOnce() -> Instant) -> FrameTime {
        let index = self.index;
        self.index += 1;
        let previous = self.now;
        let (now, fixed) = match &mut self.source {
            Source::Real {
                last,
                paused,
                resumed,
            } => {
                let actual = now();
                let elapsed = actual.duration_since(*last).as_secs_f64();
                *last = actual;
                // Long stalls should not advance presentation by an unbounded step.
                let dt = if *paused || std::mem::take(resumed) || index == 0 {
                    0.0
                } else {
                    elapsed.min(0.25)
                };
                (previous + dt, false)
            }
            Source::Fixed { step, script } => {
                let now = if script.is_empty() {
                    index as f64 * *step
                } else if index == 0 {
                    0.0
                } else {
                    previous + script.get((index - 1) as usize).copied().unwrap_or(*step)
                };
                (now, true)
            }
            #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
            Source::Capture(step) => (step.seconds_at(index), true),
        };
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        let now = match (self.speed, &self.source) {
            _ if index == 0 => now,
            (Some(Speed::Seconds(seconds)), _) => previous + seconds,
            // Fixed time counts from the start, so its interval is measured on its own.
            (Some(Speed::Times(speed)), Source::Fixed { step, script }) if script.is_empty() => {
                previous + step * speed
            }
            (Some(Speed::Times(speed)), _) => previous + (now - previous) * speed,
            (None, _) => now,
        };
        self.now = now;
        let dt = if index == 0 {
            0.0
        } else {
            (now - previous) as f32
        };
        FrameTime {
            index,
            now,
            dt,
            real_dt: dt,
            fixed,
        }
    }
}

pub(crate) fn valid_step(step: f64) -> bool {
    step.is_finite() && step <= f64::from(f32::MAX) && (step as f32) > 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_intervals(clock: &mut Clock, expected: &[f64]) {
        let mut previous = expected[0];
        for (index, &now) in expected.iter().enumerate() {
            let time = clock.begin();
            assert_eq!(time.index, index as u64);
            assert!((time.now - now).abs() < 1e-8, "{time:?}");
            assert!((time.dt - (now - previous) as f32).abs() < 1e-7, "{time:?}");
            previous = now;
        }
    }

    #[test]
    fn fixed_and_scripted_steps_describe_the_interval_ending_at_now() {
        assert_intervals(&mut Clock::fixed(0.125), &[0.0, 0.125, 0.25]);
        assert_intervals(
            &mut Clock::scripted(0.125, vec![0.5, 0.25]),
            &[0.0, 0.5, 0.75, 0.875],
        );
    }

    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    #[test]
    fn time_controls_scale_scripted_intervals_and_the_fallback() {
        let mut clock = Clock::scripted(0.125, vec![0.5, 0.25]);
        clock.set_speed(1.);
        assert_intervals(&mut clock, &[0., 0.5, 0.75, 0.875]);
        let mut clock = Clock::scripted(0.125, vec![0.5, 0.25]);
        clock.set_speed(0.5);
        assert_intervals(&mut clock, &[0., 0.25, 0.375, 0.4375]);
    }

    #[test]
    fn fixed_clock_advances_one_step_per_frame_across_display_pause() {
        fn assert_fixed_step(clock: &mut Clock, index: u64, step: f64) {
            let time = clock.begin();
            assert_eq!(time.index, index);
            assert!(time.fixed);
            assert_eq!(time.now, index as f64 * step);
            if index > 0 {
                assert!((time.dt - step as f32).abs() < 1e-7, "{time:?}");
            }
        }

        let step = 1.0 / 60.0;
        let mut clock = Clock::fixed(step);
        assert_fixed_step(&mut clock, 0, step);

        clock.set_paused(true);
        for index in 1..=3 {
            assert_fixed_step(&mut clock, index, step);
        }
        clock.set_paused(false);
        assert_fixed_step(&mut clock, 4, step);
        clock.set_paused(true);
        assert_fixed_step(&mut clock, 5, step);
        clock.set_paused(false);
        assert_fixed_step(&mut clock, 6, step);
    }

    #[test]
    fn lifecycle_resume_discards_restoration_time() {
        use std::time::Duration;
        let mut clock = Clock::real();
        clock.begin();
        clock.pause_for_lifecycle(true);
        clock.pause_for_lifecycle(false);
        // wall-clock: epoch only. Simulate time spent in the resume callback.
        let next = Instant::now() + Duration::from_millis(200);
        let resumed = clock.begin_with(|| next);
        assert_eq!((resumed.dt, resumed.real_dt), (0.0, 0.0));
        assert_eq!(
            clock.begin_with(|| next + Duration::from_millis(10)).dt,
            0.01
        );
    }

    #[test]
    fn live_clock_discards_hidden_time_and_caps_long_stalls() {
        use std::time::Duration;
        let mut clock = Clock::real();
        // wall-clock: epoch only. All elapsed times are supplied by this test.
        let start = Instant::now();
        assert_eq!(clock.begin_with(|| start), FrameTime::default());
        let stalled_at = start + Duration::from_secs(60);
        let stalled = clock.begin_with(|| stalled_at);
        assert_eq!(stalled.now, 0.25);
        assert_eq!(stalled.dt, 0.25);
        clock.set_paused_with(true, || stalled_at);
        let hidden = clock.begin_with(|| stalled_at + Duration::from_secs(60));
        assert_eq!(hidden.now, stalled.now);
        assert_eq!(hidden.dt, 0.0);
        let shown_at = stalled_at + Duration::from_secs(120);
        clock.set_paused_with(false, || shown_at);
        let next = shown_at + Duration::from_millis(20);
        let restored = clock.begin_with(|| next);
        assert_eq!(restored.dt, 0.02);

        // Negative control: with no visibility pause the same gap reaches the stall cap.
        let mut unpaused = Clock::real();
        unpaused.begin_with(|| shown_at);
        assert_eq!(
            unpaused.begin_with(|| next + Duration::from_secs(120)).dt,
            0.25
        );
    }

    #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
    #[test]
    fn capture_starts_with_zero_delta_at_the_requested_journal_time() -> Result<(), crate::Error> {
        let step = crate::capture::FixedStep::new(600, 0.5, 60, 30)?;
        let start = 600.5 / 60.0;
        assert_intervals(
            &mut Clock::capture(step),
            &[start, start + 1.0 / 30.0, start + 2.0 / 30.0],
        );
        Ok(())
    }
}
