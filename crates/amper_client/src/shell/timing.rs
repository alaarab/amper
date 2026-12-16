//! Native startup timings, printed as `amper:` lines from shell start.

use std::{sync::OnceLock, time::Instant};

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
/// window as responding.
pub(crate) fn presented_frame() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static COUNT: AtomicU64 = AtomicU64::new(0);
    static NEXT_MS: AtomicU64 = AtomicU64::new(0);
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
