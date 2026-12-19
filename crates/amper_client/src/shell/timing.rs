//! Native startup timings, printed as `amper:` lines from shell start.

use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

static START: OnceLock<Instant> = OnceLock::new();

pub(crate) fn reset() {
    let _ = START.set(Instant::now());
}

pub(crate) fn mark(phase: &str, detail: &str) {
    let Some(start) = START.get() else {
        return;
    };
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    if detail.is_empty() {
        eprintln!("amper:{phase} {elapsed:.3}ms");
    } else {
        eprintln!("amper:{phase} {elapsed:.3}ms {detail}");
    }
}

/// Counts presented frames and, when `AMPER_FRAME_HEARTBEAT` is set, prints
/// `amper:frames <ms> count=<n>` about once a second. A boot check uses it to tell a frozen
/// picture from a still menu: a driver can stall presentation while Windows still reports the
/// window as responding. It also feeds [`FrameStats`] when `AMPER_FRAME_STATS` is set.
pub(crate) fn presented_frame() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static COUNT: AtomicU64 = AtomicU64::new(0);
    static NEXT_MS: AtomicU64 = AtomicU64::new(0);
    frame_stats();
    let enabled = ENABLED.get_or_init(|| {
        std::env::var_os("AMPER_FRAME_HEARTBEAT").is_some_and(|value| !value.is_empty())
    });
    if !*enabled {
        return;
    }
    let Some(start) = START.get() else {
        return;
    };
    let count = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    let now = elapsed as u64;
    if now >= NEXT_MS.load(Ordering::Relaxed) {
        NEXT_MS.store(now + 1000, Ordering::Relaxed);
        eprintln!("amper:frames {elapsed:.3}ms count={count}");
    }
}

/// Frame-time statistics for a performance check, enabled by `AMPER_FRAME_STATS`.
///
/// The value is `SECONDS` or `DELAY+SECONDS`. Counting from the first present, frames presented
/// in the first `DELAY` seconds are ignored, then the interval before each presented frame is
/// recorded for `SECONDS`. When the window closes, one
/// `amper:frame-stats <ms> p50=<ms> p99=<ms> max=<ms> n=<count>` line is printed. Unset, it
/// costs one cached check per presented frame.
#[derive(Debug)]
pub(crate) struct FrameStats {
    delay: Duration,
    window: Duration,
    first: Option<Instant>,
    last: Option<Instant>,
    intervals: Vec<f64>,
    done: bool,
}

impl FrameStats {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let seconds = |text: &str| {
            text.trim()
                .parse::<f64>()
                .ok()
                .filter(|s| s.is_finite() && *s >= 0.0)
                .map(Duration::from_secs_f64)
        };
        let (delay, window) = match value.split_once('+') {
            Some((delay, window)) => (seconds(delay)?, seconds(window)?),
            None => (Duration::ZERO, seconds(value)?),
        };
        (!window.is_zero()).then(|| Self {
            delay,
            window,
            first: None,
            last: None,
            intervals: Vec::new(),
            done: false,
        })
    }

    /// Records a frame presented at `now` and returns the summary once the window has closed.
    pub(crate) fn frame(&mut self, now: Instant) -> Option<String> {
        if self.done {
            return None;
        }
        let first = *self.first.get_or_insert(now);
        let since = now.duration_since(first);
        if since < self.delay {
            return None;
        }
        if let Some(last) = self.last {
            self.intervals
                .push(now.duration_since(last).as_secs_f64() * 1000.0);
        }
        self.last = Some(now);
        if since < self.delay + self.window {
            return None;
        }
        self.done = true;
        Some(self.summary())
    }

    fn summary(&self) -> String {
        let mut sorted = self.intervals.clone();
        sorted.sort_by(f64::total_cmp);
        // Nearest rank: the smallest sample with at least p percent of the samples at or below it.
        let rank = |p: f64| {
            let index = (p / 100.0 * sorted.len() as f64).ceil() as usize;
            sorted.get(index.saturating_sub(1)).copied().unwrap_or(0.0)
        };
        format!(
            "p50={:.3} p99={:.3} max={:.3} n={}",
            rank(50.0),
            rank(99.0),
            sorted.last().copied().unwrap_or(0.0),
            sorted.len()
        )
    }
}

fn frame_stats() {
    use std::sync::Mutex;
    static STATS: OnceLock<Option<Mutex<FrameStats>>> = OnceLock::new();
    let stats = STATS.get_or_init(|| {
        let value = std::env::var("AMPER_FRAME_STATS").ok()?;
        let stats = FrameStats::parse(&value);
        if stats.is_none() {
            eprintln!(
                "amper: ignoring AMPER_FRAME_STATS={value:?}: expected SECONDS or DELAY+SECONDS"
            );
        }
        stats.map(Mutex::new)
    });
    let Some(stats) = stats else {
        return;
    };
    let line = stats
        .lock()
        .ok()
        .and_then(|mut stats| stats.frame(Instant::now()));
    if let Some(line) = line {
        mark("frame-stats", &line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(value: &str, frames_ms: &[u64]) -> Vec<String> {
        let mut stats = FrameStats::parse(value).unwrap();
        // wall-clock: epoch for the frame times the test passes in.
        let start = Instant::now();
        frames_ms
            .iter()
            .filter_map(|ms| stats.frame(start + Duration::from_millis(*ms)))
            .collect()
    }

    #[test]
    fn frame_stats_summarise_the_window_after_the_delay_once() {
        // Slow frames during the delay are ignored. In the window, frames come every 10 ms
        // except for one 50 ms hitch, and frames after the window are not counted.
        let mut frames: Vec<u64> = (0..=10).map(|i| i * 100).collect();
        let mut t = 1000;
        for i in 0..150 {
            t += if i == 40 { 50 } else { 10 };
            frames.push(t);
        }
        assert_eq!(
            summary("1+1", &frames),
            ["p50=10.000 p99=50.000 max=50.000 n=96"]
        );
        assert!(summary("1+1", &frames[..100]).is_empty());
        assert_eq!(
            summary("0.05", &[0, 20, 40, 60, 80, 100]),
            ["p50=20.000 p99=20.000 max=20.000 n=3"]
        );
    }

    #[test]
    fn frame_stats_reject_invalid_settings() {
        for bad in ["", "0", "x", "1+", "-1", "2+0", "inf", "1+2+3"] {
            assert!(FrameStats::parse(bad).is_none(), "{bad}");
        }
        assert!(FrameStats::parse(" 2 + 10 ").is_some());
    }
}
