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
