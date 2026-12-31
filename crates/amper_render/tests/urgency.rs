//! The threads that build pipelines are as urgent as the one that starts them.
#![cfg(target_vendor = "apple")]
#![allow(clippy::disallowed_methods, reason = "hang guard")]

use amper_render::{pipeline_stats::build_on_threads, urgency};
use std::{
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
    time::{Duration, Instant},
};

#[test]
fn build_threads_are_as_urgent_as_the_thread_that_starts_them() {
    for urgent in [false, true] {
        // Holds each thread until all three have their share.
        let arrived = AtomicUsize::new(0);
        let seen = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    if urgent {
                        urgency::player_waits();
                    }
                    build_on_threads(3, 3, |_| {
                        arrived.fetch_add(1, SeqCst);
                        // wall-clock: hang guard, should the system refuse a thread.
                        let limit = Instant::now() + Duration::from_secs(60);
                        while arrived.load(SeqCst) < 3 {
                            // wall-clock: the same hang guard.
                            assert!(Instant::now() < limit, "not all three threads started");
                            std::thread::yield_now();
                        }
                        urgency::is_waited_for()
                    })
                })
                .join()
                .unwrap()
        });
        assert_eq!(seen, [urgent; 3]);
    }
}
