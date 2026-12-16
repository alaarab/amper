//! Client-observed join milestones. Game events can overlap network work.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use web_time::Instant;

/// Elapsed from connect start. Missing observations stay absent.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct JoinReport {
    /// Time origin, zero for a new attempt.
    pub connect_start: Duration,
    /// Transport became available.
    pub transport_open: Option<Duration>,
    /// Client sent the handshake.
    pub handshake_sent: Option<Duration>,
    /// Welcome confirmed compatibility, absent for unchecked joins.
    pub compatible: Option<Duration>,
    /// Client received the welcome.
    pub room_joined: Option<Duration>,
    /// Client announced readiness.
    pub ready_sent: Option<Duration>,
    /// Match start observed.
    pub match_start: Option<Duration>,
    /// First snapshot observed.
    pub first_snapshot: Option<Duration>,
    /// First-frame assets became available.
    pub assets_loaded: Option<Duration>,
    /// First match frame drawn.
    pub first_frame: Option<Duration>,
}

/// Clone one handle per observer and start a fresh one for each attempt.
#[derive(Clone)]
pub struct JoinTiming(Arc<(Instant, Mutex<JoinReport>)>);

impl JoinTiming {
    /// Call immediately before dialling.
    #[allow(clippy::disallowed_methods)] // Presentation telemetry only.
    pub fn start() -> Self {
        Self(Arc::new((Instant::now(), Mutex::default())))
    }

    /// Copy the current milestones without resetting them.
    pub fn report(&self) -> JoinReport {
        *self.0.1.lock().unwrap()
    }

    pub(super) fn mark(&self, field: impl FnOnce(&mut JoinReport) -> &mut Option<Duration>) {
        let mut report = self.0.1.lock().unwrap();
        field(&mut report).get_or_insert_with(|| self.0.0.elapsed());
    }

    pub(super) fn welcomed(&self, checked: bool) {
        let mut report = self.0.1.lock().unwrap();
        let at = *report.room_joined.get_or_insert_with(|| self.0.0.elapsed());
        if checked {
            report.compatible = Some(at);
        }
    }

    /// Record the open before lobby traffic if Join starts on an existing connection.
    pub fn transport_opened(&self) {
        self.mark(|r| &mut r.transport_open);
    }

    /// The game's start signal, observed locally.
    pub fn match_started(&self) {
        self.mark(|r| &mut r.match_start);
    }

    /// The game's first-frame asset set can be drawn.
    pub fn assets_loaded(&self) {
        self.mark(|r| &mut r.assets_loaded);
    }

    /// Call after drawing the first match frame. Logs once in debug builds.
    pub fn frame_drawn(&self) {
        let mut report = self.0.1.lock().unwrap();
        if report.first_frame.is_none() {
            report.first_frame = Some(self.0.0.elapsed());
            #[cfg(debug_assertions)]
            eprintln!("join {report:?}");
        }
    }
}

#[test]
fn observing_twice_preserves_first_frame_and_early_assets() {
    let timing = JoinTiming::start();
    timing.transport_opened();
    let opened = timing.report().transport_open.unwrap();
    timing.transport_opened();
    assert_eq!(timing.report().transport_open, Some(opened));
    timing.assets_loaded();
    timing.clone().frame_drawn();
    let report = timing.report();
    timing.assets_loaded();
    timing.frame_drawn();
    assert_eq!(report, timing.report());
    assert!(report.first_frame.is_some());
    assert!(report.assets_loaded.unwrap() <= report.first_frame.unwrap());
    assert_eq!(report.first_snapshot, None);
}
