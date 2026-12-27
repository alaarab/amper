//! Two-stage renderer startup shared by browser and desktop.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use crate::{
    assets::{AssetEvent, ModelId},
    render_status::RenderStatus,
    settings::DisplaySettings,
};

/// How many times a recoverable stage-B build may be retried before the shell fails.
pub(crate) const MAX_STAGE_B_ATTEMPTS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartupStage {
    /// Clear + UI only; the full renderer does not exist yet.
    A,
    /// Stage A presented; the full eager renderer may be built on a later turn.
    B,
    /// The full renderer was built and its warmup submitted; keep drawing clear + UI.
    Warming,
    /// The full renderer is warm; scene drawing is enabled.
    Warm,
    /// Startup cannot continue; the shell reports the error.
    Failed,
}

pub(crate) struct StartupState {
    status: RenderStatus,
    enabled: bool,
    stage: StartupStage,
    stage_b_attempts: u32,
    events: Vec<AssetEvent>,
    pending_display: Option<DisplaySettings>,
    pending_prewarm: Vec<ModelId>,
    error: Option<String>,
}

impl StartupState {
    /// Browser WebGPU starts staged. Other paths can opt in during initialization.
    pub fn new(enabled: bool) -> Self {
        let status = RenderStatus::new(false);
        if !enabled {
            status.set_warm(true);
        }
        Self {
            status,
            enabled,
            stage: if enabled {
                StartupStage::A
            } else {
                StartupStage::Warm
            },
            stage_b_attempts: 0,
            events: Vec::new(),
            pending_display: None,
            pending_prewarm: Vec::new(),
            error: None,
        }
    }

    /// A game may opt in during InitCx, after the status was shared.
    pub fn enable_staging(&mut self) {
        self.enabled = true;
        self.stage = StartupStage::A;
        self.status.set_warm(false);
    }

    /// Clone the shared readiness handle seen by game callbacks.
    pub fn status(&self) -> RenderStatus {
        self.status.clone()
    }

    /// Current phase of staged renderer initialization.
    pub fn stage(&self) -> StartupStage {
        self.stage
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Whether this startup uses separate UI and scene stages.
    pub fn staged(&self) -> bool {
        self.enabled
    }

    /// True while scene drawing must stay off.
    pub fn scene_suppressed(&self) -> bool {
        self.enabled
            && matches!(
                self.stage,
                StartupStage::A | StartupStage::B | StartupStage::Warming
            )
    }

    /// True while GPU asset events must be buffered because no full renderer is installed.
    pub fn buffers_assets(&self) -> bool {
        self.enabled && matches!(self.stage, StartupStage::A | StartupStage::B)
    }

    /// A skipped acquire, resize or minimized window cannot start compilation.
    pub fn finish_ui_frame(&mut self, presented: bool) -> bool {
        if !presented || self.stage != StartupStage::A {
            return false;
        }
        self.stage = StartupStage::B;
        true
    }

    /// Count an initialization attempt only in stage B and report whether it may proceed.
    pub fn begin_stage_b(&mut self) -> bool {
        if self.stage != StartupStage::B {
            return false;
        }
        self.stage_b_attempts += 1;
        true
    }

    /// Move stage B into the warming state after submission.
    pub fn stage_b_submitted(&mut self) {
        if self.stage == StartupStage::B {
            self.stage = StartupStage::Warming;
        }
    }

    /// Mark startup complete and publish pipeline readiness.
    pub fn stage_b_warm(&mut self) {
        self.stage = StartupStage::Warm;
        self.status.set_warm(true);
    }

    /// Records a failed stage-B build. Returns true when the shell may retry.
    pub fn stage_b_failed(&mut self, error: &crate::Error, permanent: bool) -> bool {
        self.error = Some(error.to_string());
        if permanent || self.stage_b_attempts >= MAX_STAGE_B_ATTEMPTS {
            self.stage = StartupStage::Failed;
            self.status.set_warm(false);
            false
        } else {
            self.stage = StartupStage::B;
            true
        }
    }

    #[cfg(test)]
    /// Last recorded stage B failure message, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Queue an asset notification for replay during renderer handoff, skipping superseded revisions.
    pub fn buffer_event(&mut self, event: AssetEvent) {
        self.events.push(event);
    }

    #[cfg(test)]
    /// Inspect queued asset notifications in arrival order.
    pub fn events(&self) -> &[AssetEvent] {
        &self.events
    }

    /// Drain asset notifications for replay in arrival order.
    pub fn take_events(&mut self) -> Vec<AssetEvent> {
        std::mem::take(&mut self.events)
    }

    #[cfg(test)]
    /// Discard all buffered asset notifications.
    pub fn clear_events(&mut self) {
        self.events.clear();
    }

    /// Replace the display configuration waiting for renderer readiness.
    pub fn defer_display(&mut self, display: DisplaySettings) {
        self.pending_display = Some(display);
    }

    /// Discard the pending display change.
    pub fn clear_display(&mut self) {
        self.pending_display = None;
    }

    #[cfg(test)]
    /// Whether a display configuration is waiting to be applied.
    pub fn has_display(&self) -> bool {
        self.pending_display.is_some()
    }

    #[cfg(any(test, target_arch = "wasm32"))]
    /// Remove and return the pending display change, if any.
    pub fn take_display(&mut self) -> Option<DisplaySettings> {
        self.pending_display.take()
    }

    /// Queue model identifiers for warmup, keeping only the first occurrence of each.
    pub fn defer_prewarm(&mut self, models: impl IntoIterator<Item = ModelId>) {
        for model in models {
            if !self.pending_prewarm.contains(&model) {
                self.pending_prewarm.push(model);
            }
        }
    }

    /// Drain queued model identifiers once warm, leaving them pending otherwise.
    pub fn take_prewarm(&mut self) -> Vec<ModelId> {
        if self.stage == StartupStage::Warm {
            std::mem::take(&mut self.pending_prewarm)
        } else {
            Vec::new()
        }
    }

    /// Allow renderer reconstruction only in the warm state.
    pub fn rebuild_allowed(&self) -> bool {
        self.stage == StartupStage::Warm
    }
}

/// Replays buffered asset events in order, dropping revisions that the asset store has
/// already superseded.
pub(crate) fn replay_events(
    events: Vec<AssetEvent>,
    published: impl Fn(ModelId) -> Option<u64>,
    requested: impl Fn(ModelId) -> Option<u64>,
    mut apply: impl FnMut(AssetEvent),
) {
    for event in events {
        if event_is_current(&event, &published, &requested) {
            apply(event);
        }
    }
}

/// Keep desktop replacement warm-up out of the menu loop. Ready can trigger a
/// blocking draw even while the last startup submission is still pending.
/// Queue the entire suffix so later geometry and mips cannot overtake Ready.
pub(crate) fn route_asset_event(
    startup: &mut StartupState,
    event: AssetEvent,
    forward: impl FnOnce(AssetEvent),
) {
    let defer = cfg!(not(target_arch = "wasm32"))
        && startup.stage() == StartupStage::Warming
        && (!startup.events.is_empty() || matches!(event, AssetEvent::Ready { .. }));
    if startup.buffers_assets() || defer {
        startup.buffer_event(event);
    } else {
        forward(event);
    }
}

/// One Stage-B handoff: prepare published models, drain buffered GPU work, install.
pub(crate) trait StageBHandoff {
    fn prepare(&mut self) -> Result<(), crate::Error>;
    fn replay(&mut self) -> Result<(), crate::Error>;
    fn install(&mut self);
}

/// Production Stage-B handoff. Preparing first means a prewarm upload cannot overwrite a
/// model that the replay just started.
pub(crate) fn run_stage_b_handoff(handoff: &mut impl StageBHandoff) -> Result<(), crate::Error> {
    handoff.prepare()?;
    handoff.replay()?;
    handoff.install();
    Ok(())
}

fn event_is_current(
    event: &AssetEvent,
    published: &impl Fn(ModelId) -> Option<u64>,
    requested: &impl Fn(ModelId) -> Option<u64>,
) -> bool {
    match event {
        AssetEvent::Ready {
            id,
            revision: value,
        } => published(*id) == Some(*value),
        // Geometry and mips belong to the requested stream even while the old revision is
        // still published.
        AssetEvent::GeometryReady {
            id,
            revision: value,
            ..
        }
        | AssetEvent::MipReady {
            id,
            revision: value,
            ..
        } => requested(*id) == Some(*value),
        // Failed and dev-only watcher events carry no replacement GPU work.
        _ => true,
    }
}

/// An explicitly transient startup failure. Setup validation is permanent by default.
#[derive(Debug)]
pub(crate) struct RecoverableStartupError(pub String);

impl std::fmt::Display for RecoverableStartupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RecoverableStartupError {}

/// The thread that builds the renderer ended without a result, so it panicked.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub(crate) struct WorkerStopped;

#[cfg(not(target_arch = "wasm32"))]
impl std::fmt::Display for WorkerStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("renderer worker stopped")
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl std::error::Error for WorkerStopped {}

/// Errors that will fail every retry with the same `RenderSetup`.
pub(crate) fn startup_error_is_permanent(error: &crate::Error) -> bool {
    !error.is::<RecoverableStartupError>()
}

#[cfg(test)]
mod tests {
    #[test]
    fn pack_opt_in_holds_the_scene_and_updates_existing_status() {
        let mut state = StartupState::new(false);
        let status = state.status();
        assert!(status.pipelines_warm());
        assert!(!state.scene_suppressed());
        state.enable_staging();
        assert!(!status.pipelines_warm());
        state.finish_ui_frame(true);
        assert!(state.begin_stage_b());
        state.stage_b_submitted();
        assert!(state.scene_suppressed());
        state.stage_b_warm();
        assert!(status.pipelines_warm());
        assert!(!state.scene_suppressed());
    }

    use super::*;
    use crate::settings::DisplaySettings;

    fn ready(id: u32, revision: u64) -> AssetEvent {
        AssetEvent::Ready {
            id: ModelId(id),
            revision,
        }
    }

    fn geometry(id: u32, revision: u64) -> AssetEvent {
        AssetEvent::GeometryReady {
            id: ModelId(id),
            revision,
            model: std::sync::Arc::new(crate::assets::Model::default()),
        }
    }

    fn mip(id: u32, revision: u64) -> AssetEvent {
        AssetEvent::MipReady {
            id: ModelId(id),
            revision,
            texture: 0,
            level: 0,
            layout: crate::assets::TextureLayout {
                format: crate::assets::TextureFormat::Rgba8,
                width: 1,
                height: 1,
                levels: 1,
            },
            mip: crate::assets::Mip {
                width: 1,
                height: 1,
                bytes: vec![0; 4],
            },
            lease: None,
        }
    }

    fn desktop_menu() -> StartupState {
        let mut state = StartupState::new(false);
        state.enable_staging();
        state
    }

    #[test]
    fn native_resize_minimize_restore_only_start_one_worker() {
        let mut state = desktop_menu();
        let status = state.status();
        // No acquired texture during resize or while minimized.
        assert!(!state.finish_ui_frame(false));
        assert_eq!(state.stage(), StartupStage::A);
        assert!(!state.begin_stage_b());
        assert!(state.finish_ui_frame(true));
        assert!(state.begin_stage_b());
        for presented in [true, false, false, true] {
            assert!(!state.finish_ui_frame(presented));
            assert!(state.scene_suppressed());
            assert!(!status.pipelines_warm());
        }
        state.stage_b_submitted();
        state.stage_b_warm();
        assert!(status.pipelines_warm());
        assert!(!state.finish_ui_frame(true));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn native_menu_handoff_keeps_latest_display_assets_and_prewarm() {
        let mut state = desktop_menu();
        let status = state.status();
        use crate::app::{AppConfig, Game, PresentCx, Runtime, SimCx, UiCx};
        struct Menu;
        impl Game for Menu {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            Default::default(),
            Box::new(crate::platform::Desktop),
            None,
            false,
            |_| Ok(Menu),
        )
        .unwrap();
        runtime.start_menu_display(&DisplaySettings::default());
        state.defer_prewarm([ModelId(2)]);
        route_asset_event(&mut state, geometry(2, 3), |_| panic!("no renderer"));
        assert!(state.finish_ui_frame(true));
        assert!(state.begin_stage_b());
        let mut changed = DisplaySettings::default();
        changed.set_preset(crate::settings::QualityPreset::Mobile);
        changed.frame_cap = Some(73);
        runtime.shell_callback(|_, cx| {
            cx.settings.display = changed.clone();
            cx.shell.confirm_display = true;
        });
        state.defer_prewarm([ModelId(2), ModelId(4)]);
        route_asset_event(&mut state, mip(2, 3), |_| panic!("no renderer"));
        assert!(!state.rebuild_allowed());
        let mut replayed = vec![];
        replay_events(
            state.take_events(),
            |_| None,
            |_| Some(3),
            |event| replayed.push(event),
        );
        assert!(matches!(
            replayed.as_slice(),
            [
                AssetEvent::GeometryReady { .. },
                AssetEvent::MipReady { .. }
            ]
        ));
        state.stage_b_submitted();
        assert!(!state.has_display());
        assert_eq!(runtime.menu_display.as_ref().unwrap().kept, changed);
        assert!(!status.pipelines_warm());
        assert!(state.take_prewarm().is_empty());
        state.stage_b_warm();
        runtime.finish_menu_display();
        assert!(runtime.menu_display.is_none());
        assert_eq!(runtime.settings_mut().display, changed);
        assert!(runtime.shell_requests().confirm_display);
        assert_eq!(state.take_prewarm(), [ModelId(2), ModelId(4)]);
        assert!(state.take_prewarm().is_empty());
    }

    #[test]
    fn native_close_releases_buffered_assets_without_publishing_warm() {
        let mut state = desktop_menu();
        let status = state.status();
        assert!(state.finish_ui_frame(true));
        state.begin_stage_b();
        let event = geometry(1, 2);
        let AssetEvent::GeometryReady { ref model, .. } = event else {
            unreachable!()
        };
        let weak = std::sync::Arc::downgrade(model);
        state.buffer_event(event);
        drop(state);
        assert!(weak.upgrade().is_none());
        assert!(!status.pipelines_warm());
    }

    #[test]
    fn native_device_loss_timeout_and_build_errors_never_retry() {
        for message in ["device lost", "renderer startup timed out", "build failed"] {
            let mut state = desktop_menu();
            let status = state.status();
            assert!(state.finish_ui_frame(true));
            assert!(state.begin_stage_b());
            assert!(!state.stage_b_failed(&message.into(), true));
            assert_eq!(state.stage(), StartupStage::Failed);
            assert!(!state.begin_stage_b());
            assert!(!state.rebuild_allowed());
            assert!(!status.pipelines_warm());
        }
    }

    #[test]
    fn stage_a_to_b_to_warm_publishes_readiness() {
        let mut startup = StartupState::new(true);
        assert_eq!(startup.stage(), StartupStage::A);
        assert!(startup.scene_suppressed());
        assert!(!startup.status().pipelines_warm());

        startup.finish_ui_frame(true);
        assert_eq!(startup.stage(), StartupStage::B);
        assert!(startup.begin_stage_b());
        startup.stage_b_submitted();
        assert_eq!(startup.stage(), StartupStage::Warming);
        assert!(startup.scene_suppressed());
        startup.stage_b_warm();
        assert_eq!(startup.stage(), StartupStage::Warm);
        assert!(!startup.scene_suppressed());
        assert!(startup.status().pipelines_warm());
    }

    #[test]
    fn disabled_startup_is_already_warm() {
        let startup = StartupState::new(false);
        assert_eq!(startup.stage(), StartupStage::Warm);
        assert!(!startup.scene_suppressed());
        assert!(startup.status().pipelines_warm());
    }

    #[test]
    fn retries_stop_at_the_bound() {
        let mut startup = StartupState::new(true);
        startup.finish_ui_frame(true);
        for attempt in 1..=MAX_STAGE_B_ATTEMPTS {
            assert!(startup.begin_stage_b());
            let error = "recoverable".to_owned().into();
            let retry = startup.stage_b_failed(&error, false);
            assert_eq!(retry, attempt < MAX_STAGE_B_ATTEMPTS);
        }
        assert_eq!(startup.stage(), StartupStage::Failed);
        assert!(!startup.status().pipelines_warm());
        assert_eq!(startup.error(), Some("recoverable"));
    }

    #[test]
    fn permanent_error_fails_immediately() {
        let mut startup = StartupState::new(true);
        startup.finish_ui_frame(true);
        assert!(startup.begin_stage_b());
        let error: crate::Error =
            "captured shadow atlas exceeds this adapter's texture limits".into();
        assert!(startup_error_is_permanent(&error));
        assert!(!startup.stage_b_failed(&error, true));
        assert_eq!(startup.stage(), StartupStage::Failed);

        let recoverable: crate::Error = Box::new(RecoverableStartupError("try again".into()));
        assert!(!startup_error_is_permanent(&recoverable));
    }

    #[test]
    fn buffered_events_replay_in_order_with_revision_checks() {
        let mut startup = StartupState::new(true);
        startup.buffer_event(ready(0, 1));
        startup.buffer_event(ready(1, 2));
        startup.buffer_event(AssetEvent::GeometryReady {
            id: ModelId(0),
            revision: 3,
            model: std::sync::Arc::new(crate::assets::Model::default()),
        });

        let mut order = Vec::new();
        replay_events(
            startup.take_events(),
            |id| if id.0 == 0 { Some(1) } else { Some(2) },
            |id| if id.0 == 0 { Some(3) } else { Some(2) },
            |event| match event {
                AssetEvent::Ready { id, revision } => order.push(("ready", id.0, revision)),
                AssetEvent::GeometryReady { id, revision, .. } => {
                    order.push(("geometry", id.0, revision))
                }
                _ => (),
            },
        );
        // The old published Ready still applies; the replacement geometry is accepted because
        // it matches the requested revision, not the still-old published one.
        assert_eq!(
            order,
            [("ready", 0, 1), ("ready", 1, 2), ("geometry", 0, 3)]
        );
    }

    #[test]
    fn reload_stream_buffers_geometry_then_routes_mips_and_ready() {
        let mut startup = StartupState::new(true);
        assert!(startup.buffers_assets());
        startup.buffer_event(geometry(0, 2));
        startup.buffer_event(mip(0, 2));

        // The replacement is requested as revision 2 while the old revision 1 is still published.
        let mut order = Vec::new();
        replay_events(
            startup.take_events(),
            |_| Some(1),
            |_| Some(2),
            |event| match event {
                AssetEvent::GeometryReady { revision, .. } => order.push(("geometry", revision)),
                AssetEvent::MipReady { revision, .. } => order.push(("mip", revision)),
                _ => (),
            },
        );
        assert_eq!(order, [("geometry", 2), ("mip", 2)]);

        // While Warming, browsers forward mips and Ready immediately. Desktop
        // defers the first Ready and all following events until the final handoff.
        startup.finish_ui_frame(true);
        startup.begin_stage_b();
        startup.stage_b_submitted();
        assert!(!startup.buffers_assets());
        assert!(startup.scene_suppressed());
    }

    #[test]
    fn production_handoff_drains_on_install_and_routes_warming_events() {
        let mut startup = StartupState::new(true);
        // A loader-valid first-time stream: nothing published, requested revision 1. Its
        // geometry arrives in Stage A; mips and Ready arrive after installation.
        startup.buffer_event(geometry(1, 1));

        let mut log = Vec::new();
        let mut received = Vec::new();
        let mut installed = false;

        struct Fake<'a> {
            startup: &'a mut StartupState,
            log: &'a mut Vec<&'static str>,
            received: &'a mut Vec<&'static str>,
            installed: &'a mut bool,
            fail: bool,
        }
        impl super::StageBHandoff for Fake<'_> {
            fn prepare(&mut self) -> Result<(), crate::Error> {
                if self.fail {
                    self.log.push("prepare-fail");
                    Err(Box::new(RecoverableStartupError("retry".into())))
                } else {
                    self.log.push("prepare");
                    Ok(())
                }
            }

            fn replay(&mut self) -> Result<(), crate::Error> {
                let log = &mut *self.log;
                let received = &mut *self.received;
                let events = self.startup.take_events();
                replay_events(
                    events,
                    |_| None,
                    |_| Some(1),
                    |event| {
                        log.push("replay");
                        match event {
                            AssetEvent::GeometryReady { revision: 1, .. } => {
                                received.push("geometry")
                            }
                            AssetEvent::MipReady { revision: 1, .. } => received.push("mip"),
                            AssetEvent::Ready { revision: 1, .. } => received.push("ready"),
                            _ => (),
                        }
                    },
                );
                Ok(())
            }

            fn install(&mut self) {
                *self.installed = true;
            }
        }

        {
            let mut failed = Fake {
                startup: &mut startup,
                log: &mut log,
                received: &mut received,
                installed: &mut installed,
                fail: true,
            };
            assert!(run_stage_b_handoff(&mut failed).is_err());
        }
        assert!(!installed);
        assert_eq!(startup.events().len(), 1, "failed attempt keeps the buffer");

        startup.finish_ui_frame(true);
        assert!(startup.begin_stage_b());
        {
            let mut retry = Fake {
                startup: &mut startup,
                log: &mut log,
                received: &mut received,
                installed: &mut installed,
                fail: false,
            };
            run_stage_b_handoff(&mut retry).expect("retry prepares and installs");
        }
        assert!(installed);
        assert!(startup.events().is_empty(), "installation drains the queue");
        assert_eq!(received, ["geometry"]);

        // The installed renderer receives the matching Warming mip and Ready once each.
        startup.stage_b_submitted();
        assert!(!startup.buffers_assets());
        for event in [mip(1, 1), ready(1, 1)] {
            route_asset_event(&mut startup, event, |event| match event {
                AssetEvent::MipReady { revision: 1, .. } => received.push("mip"),
                AssetEvent::Ready { revision: 1, .. } => received.push("ready"),
                _ => (),
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            assert_eq!(received, ["geometry", "mip"]);
            startup.stage_b_warm();
            replay_events(
                startup.take_events(),
                |_| Some(1),
                |_| Some(1),
                |event| {
                    assert!(matches!(event, AssetEvent::Ready { revision: 1, .. }));
                    received.push("ready");
                },
            );
        }
        assert_eq!(received, ["geometry", "mip", "ready"]);
        assert_eq!(log, ["prepare-fail", "prepare", "replay"]);
    }

    #[test]
    fn failed_stage_b_keeps_the_event_buffer_for_retry() {
        let mut startup = StartupState::new(true);
        startup.buffer_event(geometry(0, 2));
        startup.finish_ui_frame(true);
        assert!(startup.begin_stage_b());
        let error: crate::Error = Box::new(RecoverableStartupError("retry".into()));
        assert!(startup.stage_b_failed(&error, false));
        assert_eq!(startup.events().len(), 1);
        assert!(startup.begin_stage_b());
        startup.stage_b_submitted();
        startup.clear_events();
        assert!(startup.events().is_empty());
    }

    #[test]
    fn display_and_prewarm_wait_for_the_full_renderer() {
        let mut startup = StartupState::new(true);
        startup.finish_ui_frame(true);
        startup.defer_display(DisplaySettings::default());
        assert!(startup.has_display());
        startup.clear_display();
        assert!(!startup.has_display());
        startup.defer_display(DisplaySettings::default());
        startup.defer_prewarm([ModelId(4), ModelId(4), ModelId(5)]);
        assert!(startup.take_prewarm().is_empty());
        assert!(startup.has_display());
        assert!(!startup.rebuild_allowed());

        startup.begin_stage_b();
        startup.stage_b_submitted();
        startup.stage_b_warm();
        assert!(startup.rebuild_allowed());
        assert!(startup.take_display().is_some());
        assert_eq!(startup.take_prewarm(), [ModelId(4), ModelId(5)]);
    }
}
