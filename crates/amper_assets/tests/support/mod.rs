//! Waiting for the loader's worker threads and the file watcher.

use std::{
    thread,
    time::{Duration, Instant},
};

/// Stops a test whose worker never answers. No test checks it: a loaded host
/// may not schedule that thread for seconds.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// Calls `step` until it returns true. `step` polls the loader and looks at
/// what it published. How long that takes changes no test's outcome.
#[allow(
    clippy::disallowed_methods,
    reason = "a hang guard and a poll backoff, never an assertion"
)]
pub fn until(what: &str, mut step: impl FnMut() -> bool) {
    // wall-clock: hang guard
    let deadline = Instant::now() + HANG_GUARD;
    while !step() {
        // wall-clock: hang guard
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        // wall-clock: poll backoff, the loader has no blocking wait
        thread::sleep(Duration::from_millis(1));
    }
}
