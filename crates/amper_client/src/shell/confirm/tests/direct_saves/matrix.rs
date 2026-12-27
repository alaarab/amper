mod released;
use super::*;
use crate::shell::display::RollbackTarget;
use crate::{
    settings::{Backend, Quality, QualityPreset, Resolution},
    shell::ShellRequests,
};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Seed {
    Defaults,
    Preset,
    Below,
    Above,
    Exclusive,
    Custom,
    UnmarkedCustom,
    LegacyRange,
}
#[derive(Debug, Clone, Copy, PartialEq)]
enum Init {
    Unchanged,
    SetLow,
    SetLowWindow,
    Edit,
}
#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Preview,
    Game,
    Recovery,
    Fallback,
    Retained,
}
#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    Cap,
    Window,
    Present,
    Expire,
    Revert,
    Bare,
    PageKeep,
    PageRevert,
    PageExpire,
    Refusal,
    ApplyFailure,
    LateResize,
    GpuRollback,
    RefusedTakeover,
    Interrupted,
}
use Action::*;
use Phase::*;
use Seed::*;

// Desktop 0.3.2 literals independent of the production presets and fitter.
const HIGH: Quality = Quality {
    shadow_size: 2048,
    shadow_filter: 3,
    msaa: 4,
    hdr: true,
    bloom: true,
    ao: None,
    ssgi: false,
    point_lights: 32,
    particles: 32768,
    scale_range: [0.6, 1.],
};
const LOW: Quality = Quality {
    shadow_size: 1024,
    shadow_filter: 2,
    msaa: 1,
    hdr: false,
    bloom: false,
    point_lights: 8,
    particles: 8192,
    scale_range: [0.5, 1.],
    ..HIGH
};
const MOBILE: Quality = Quality {
    shadow_size: 512,
    shadow_filter: 1,
    point_lights: 4,
    particles: 4096,
    ..LOW
};
fn desktop() -> DisplaySettings {
    DisplaySettings {
        backend: Backend::Auto,
        window_mode: WindowMode::Borderless,
        monitor: None,
        monitor_name: None,
        resolution: None,
        present_mode: PresentMode::Fifo,
        frame_cap: None,
        frame_cap_auto: false,
        cap_unfocused: true,
        frame_latency: 1,
        render_scale: None,
        preset: QualityPreset::High,
        quality: HIGH,
    }
}

fn profile_matches(d: &DisplaySettings, original: &DisplaySettings) {
    assert_eq!(d.preset, original.preset);
    assert_eq!(d.quality, original.quality, "rollback changed quality");
    assert_eq!(
        d.render_scale.map(f32::to_bits),
        original.render_scale.map(f32::to_bits)
    );
    assert_eq!(
        d.quality.scale_range.map(f32::to_bits),
        original.quality.scale_range.map(f32::to_bits)
    );
}

fn consistent(d: &DisplaySettings) {
    let [min, max] = d.quality.scale_range;
    // 0.3.2 accepts a manual scale outside a custom range and clamps only for rendering.
    if max <= 1. {
        d.validate().unwrap();
        if let Some(raw) = d.render_scale {
            assert_eq!(d.legacy_scale(), raw.clamp(min, max));
        }
    } else {
        assert!(d.render_scale.is_none_or(|v| (min..=max).contains(&v)));
    }
    if max > 1. {
        let path =
            TEST_CONFIG.with_borrow(|dir| dir.as_ref().unwrap().join("player/settings.json"));
        let file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(file["display"]["video"], 1);
    }
}

struct Case {
    runtime: Runtime<Player>,
    host: Host,
    state: DisplayConfirm,
    now: Instant,
    draft: Option<DisplaySettings>,
    released_game: bool,
}

impl Case {
    fn new(seed: Seed, init: Init, page: bool) -> Result<Self, Error> {
        let (_, mut host, now) = start(true);
        host.outputs.push(output("second", 1920));
        host.current = 1;
        let mode = Resolution {
            width: 1920,
            height: 1080,
            refresh_millihz: Some(60000),
        };
        host.outputs[1].modes.push(mode);
        let mut prefs = Settings::default();
        let d = &mut prefs.display;
        match seed {
            Defaults => *d = desktop(),
            LegacyRange => {
                *d = desktop();
                d.render_scale = Some(0.9);
                d.quality.scale_range = [0.5, 0.7];
            }
            Custom | UnmarkedCustom => {
                *d = desktop();
                d.preset = QualityPreset::Low;
                d.quality = MOBILE;
            }
            Preset => d.set_preset(QualityPreset::Medium),
            Below | Above => {
                d.render_scale = Some(if seed == Below { 0.75 } else { 1.5 });
                d.quality.scale_range = [0.5, 2.];
            }
            Exclusive => {
                d.window_mode = WindowMode::Exclusive;
                d.monitor = Some(1);
                d.monitor_name = Some("second".into());
                d.resolution = Some(mode);
            }
        }
        prefs.save_confirmed("player", matches!(seed, Preset | Below | Above | Custom))?;
        let loaded = Settings::load("player")?;
        assert_eq!(loaded.display, prefs.display);
        let saved = loaded.display.clone();
        let mut runtime = Runtime::new(
            &AppConfig::default(),
            loaded,
            Box::new(crate::platform::Desktop),
            None,
            false,
            |cx| {
                match init {
                    Init::Unchanged => (),
                    Init::SetLow | Init::SetLowWindow => {
                        cx.settings.display.set_preset(QualityPreset::Low);
                        if init == Init::SetLowWindow {
                            cx.settings.display.window_mode = WindowMode::Windowed;
                        }
                    }
                    Init::Edit => {
                        cx.settings.display.quality.point_lights = 6;
                        cx.settings.display.frame_cap = Some(90);
                        if seed == Defaults {
                            cx.settings.display.render_scale = Some(0.8);
                        }
                    }
                }
                Ok(Player {
                    page: if page {
                        Some(Video::load(cx, THEME)?)
                    } else {
                        None
                    },
                    game_edit: None,
                    close: None,
                    action: None,
                    save_ui: false,
                    expected: prefs.display.clone(),
                })
            },
        )?;
        let mut expected = saved.clone();
        match init {
            Init::Unchanged => (),
            Init::SetLow | Init::SetLowWindow => {
                expected.preset = QualityPreset::Low;
                expected.quality = LOW;
                if seed != LegacyRange {
                    expected.render_scale = None;
                }
            }
            Init::Edit => expected.quality.point_lights = 6,
        }
        let initial = DisplayConfirm::initial(saved, &runtime.settings_mut().display);
        consistent(&initial);
        assert_eq!(initial, expected, "initial baseline");
        let state = DisplayConfirm::new(initial);
        let status = runtime.display_mut();
        status.outputs.clone_from(&host.outputs);
        status.placement = true;
        status.exclusive = true;
        let mut case = Self {
            runtime,
            host,
            state,
            now,
            draft: None,
            released_game: matches!(seed, Defaults | UnmarkedCustom) && !page,
        };
        case.public(|_| {}, None)?;
        if init == Init::SetLowWindow {
            assert_eq!(case.state.applied().window_mode, WindowMode::Windowed);
            assert_eq!(case.state.applied().render_scale, None);
            assert!(case.state.remaining(now).is_some());
            case.now += DISPLAY_CONFIRMATION;
            case.public(|_| {}, None)?;
        }
        if init == Init::Edit {
            assert_eq!(case.state.applied().frame_cap, Some(90));
            if seed == Defaults {
                assert_eq!(case.state.applied().render_scale, Some(0.8));
                assert_eq!(case.state.confirmed().render_scale, None);
            }
            assert!(case.state.remaining(now).is_some());
            case.public(|cx| cx.shell.revert_display = true, None)?;
        }
        assert_eq!(case.state.remaining(now), None, "spurious startup trial");
        assert_eq!(case.state.applied(), &expected);
        case.runtime
            .save_settings("player", case.state.confirmed().clone())?;
        case.verify(&expected)?;
        Ok(case)
    }

    fn process(&mut self, cmd: ShellRequests, given: Option<[u32; 2]>) -> Result<(), Error> {
        self.host.reverting = false;
        self.host.error = None;
        let (request, refused) = self.state.prepare(&mut self.runtime, &cmd, given);
        let changed = self.state.dispatch(
            &mut Driver {
                host: &mut self.host,
                runtime: &mut self.runtime,
            },
            request,
            self.now,
        );
        self.state
            .publish(&mut self.runtime, changed && !self.host.reverting);
        self.runtime.video_caps.recovering = self.state.recovering();
        let status = self.runtime.display_mut();
        status.outputs.clone_from(&self.host.outputs);
        status.confirm_remaining = self.state.remaining(self.now);
        status.error.clone_from(&self.host.error);
        let fitted = fit(
            self.state.applied(),
            &self.host.outputs,
            Some(self.host.current),
            true,
        );
        let mut applied = DisplayApplied::new(&fitted, PresentMode::Fifo, [1280, 720]);
        applied.presented = true;
        status.applied = Some(applied);
        if changed || refused || cmd.save_settings {
            self.runtime
                .save_settings("player", self.state.confirmed().clone())?;
        }
        consistent(self.state.confirmed());
        Ok(())
    }

    fn page(&mut self, key: Option<&'static str>) -> Result<(), Error> {
        self.runtime.game.expected = self.runtime.settings_mut().display.clone();
        draw(&mut self.runtime, key);
        if key == Some("apply") && self.state.remaining(self.now).is_none() {
            self.draft = self.runtime.video_pending.clone();
        }
        self.runtime.ui.clear_actions();
        let cmd = self.runtime.shell_requests();
        self.process(cmd, None)
    }

    fn public(
        &mut self,
        f: impl FnOnce(&mut ShellCx<'_>),
        given: Option<[u32; 2]>,
    ) -> Result<(), Error> {
        let mut commands = ShellRequests::default();
        f(&mut ShellCx::detached(
            self.runtime.settings_mut(),
            &mut commands,
        ));
        self.process(commands, given)
    }

    fn trial(&mut self, recovery: bool) -> Result<(), Error> {
        self.preview(if recovery { "shadow" } else { "cap" })
    }

    fn preview(&mut self, key: &'static str) -> Result<(), Error> {
        let index = self.host.current;
        self.page(None)?;
        self.page(Some(key))?;
        if key == "preset" {
            self.page(Some(key))?; // High -> Mobile -> Low
        }
        self.page(Some("apply"))?;
        assert!(
            self.state.remaining(self.now).is_some(),
            "Video Apply did not start {:?}",
            self.host.error
        );
        self.host.target = Some(RollbackTarget {
            index,
            size: [1280, 720],
            mode: self
                .state
                .baseline()
                .resolution
                .filter(|_| self.state.baseline().window_mode == WindowMode::Exclusive),
        });
        self.page(None)?;
        Ok(())
    }

    fn check_released_file(&self, display: &DisplaySettings) -> Result<(), Error> {
        if self.released_game {
            let path =
                TEST_CONFIG.with_borrow(|dir| dir.as_ref().unwrap().join("player/settings.json"));
            assert_eq!(
                std::fs::read_to_string(path)?,
                released::bytes(display),
                "0.3.2 callback bytes"
            );
        }
        Ok(())
    }

    fn check_pending_saves(
        &mut self,
        expected: &DisplaySettings,
        public: &DisplaySettings,
    ) -> Result<(), Error> {
        self.runtime
            .save_settings("player", self.state.confirmed().clone())?;
        assert_eq!(
            Settings::load("player")?.display,
            *expected,
            "pending shell save"
        );
        self.runtime.game.expected = public.clone();
        self.runtime.shell_event(ShellEvent::Focused(false));
        assert_eq!(
            Settings::load("player")?.display,
            *public,
            "pending callback save"
        );
        self.check_released_file(public)
    }

    fn verify(&mut self, expected: &DisplaySettings) -> Result<(), Error> {
        self.verify_disk(expected, expected)
    }

    fn verify_disk(
        &mut self,
        expected: &DisplaySettings,
        disk: &DisplaySettings,
    ) -> Result<(), Error> {
        assert_eq!(
            self.state.confirmed(),
            expected,
            "wrong confirmation {:?}",
            self.host.error
        );
        assert_eq!(
            &self.runtime.settings_mut().display,
            expected,
            "wrong public settings"
        );
        assert_eq!(
            Settings::load("player")?.display,
            *disk,
            "disk after dispatch"
        );
        self.runtime
            .save_settings("player", self.state.confirmed().clone())?;
        assert_eq!(Settings::load("player")?.display, *expected, "shell save");
        self.runtime.game.expected = expected.clone();
        self.runtime.shell_event(ShellEvent::Focused(false));
        let reloaded = Settings::load("player")?;
        assert_eq!(reloaded.display, *expected, "public save");
        assert_eq!(reloaded.audio.master, 0.375);
        self.check_released_file(expected)
    }
}

fn cell(seed: Seed, init: Init, phase: Phase, action: Action) -> Result<(), Error> {
    let page_action = matches!(action, PageKeep | PageRevert | PageExpire);
    let mut c = Case::new(
        seed,
        init,
        page_action || matches!(phase, Preview | Fallback | Recovery | Retained),
    )?;
    let gone = matches!(phase, Recovery | Fallback);
    let fitted = |mut d: DisplaySettings| {
        if gone && d.monitor == Some(1) {
            d.monitor = None;
            d.monitor_name = None;
            if d.window_mode == WindowMode::Exclusive {
                d.window_mode = WindowMode::Borderless;
                d.resolution = None;
            }
        }
        d
    };
    if action == Refusal && !gone {
        c.public(
            |cx| {
                cx.settings.display.window_mode = WindowMode::Windowed;
                cx.settings.display.resolution = Some(Resolution::default());
                cx.shell.confirm_display = true;
            },
            None,
        )?;
        assert_eq!(
            c.state.confirmed().resolution,
            Some(Resolution::default()),
            "refusal setup {:?}",
            c.host.error
        );
    }
    let start = c.state.confirmed().clone();
    match phase {
        Idle => (),
        Preview | Retained if action == Interrupted => {
            if seed == Defaults && init == Init::Unchanged {
                c.preview("preset")?;
                assert_eq!(c.state.applied().preset, QualityPreset::Low);
            } else {
                c.trial(true)?;
            }
            c.host.persistent_failure = true;
            if phase == Retained {
                c.page(Some("revert"))?;
                assert!(c.state.recovering());
            }
        }
        Retained => unreachable!(),
        Preview => c.trial(false)?,
        Game => {
            c.public(|cx| cx.settings.display.frame_latency = 2, None)?;
            assert!(
                c.state.remaining(c.now).is_some(),
                "game trial rejected {:?}",
                c.host.error
            );
        }
        Recovery | Fallback => {
            c.trial(phase == Recovery)?;
            c.host.outputs.pop();
            c.host.failures = u32::from(phase == Recovery);
            c.page(Some("revert"))?;
            profile_matches(c.state.confirmed(), &start);
            assert_eq!(c.state.recovering(), phase == Recovery, "recovery setup");
            assert_eq!(c.state.applied().window_mode, WindowMode::Windowed);
        }
    }
    assert_eq!(Settings::load("player")?.display, start);
    let baseline = c.state.baseline().clone();
    let mut expected = start.clone();
    // 0.3.2 direct saves serialize the live game trial. Video keeps its preview private.
    if phase == Game {
        expected.frame_latency = 2;
    }
    c.check_pending_saves(&start, &expected)?;
    match action {
        Interrupted => {
            let private = c.state.applied().clone();
            assert_ne!(private.render_profile(), start.render_profile());
            c.public(
                |cx| {
                    cx.settings.display.frame_cap = Some(60);
                    cx.shell.confirm_display = true;
                },
                None,
            )?;
            assert_eq!(
                c.state.confirmed(),
                &start,
                "failed restoration promoted private profile"
            );
            assert!(c.runtime.video_owned() && c.state.recovering());
            assert_eq!(c.state.applied().render_profile(), private.render_profile());
            c.verify(&start)?;
            c.public(|cx| cx.shell.confirm_display = true, None)?;
            c.verify(&start)?;
            c.host.persistent_failure = false;
            c.public(
                |cx| {
                    cx.settings.display.frame_cap = Some(60);
                    cx.shell.confirm_display = true;
                },
                None,
            )?;
            assert!(!c.runtime.video_owned() && !c.state.recovering());
            expected.frame_cap = Some(60);
        }
        LateResize => {
            // The ordinary game host fits first. Only a later frame reports the OS grant.
            c.public(
                |cx| {
                    cx.shell.window_mode = Some(WindowMode::Windowed);
                    cx.settings.display.resolution = Some(Resolution {
                        width: 2400,
                        height: 1350,
                        refresh_millihz: None,
                    });
                    cx.shell.confirm_display = true;
                },
                None,
            )?;
            expected = fitted(expected);
            expected.window_mode = WindowMode::Windowed;
            expected.resolution = Some(Resolution {
                width: 1920,
                height: 1080,
                refresh_millihz: None,
            });
            c.verify(&expected)?;
            let mut sizes = crate::shell::display::WindowSize::default();
            sizes.request(c.state.applied(), c.now);
            c.now += SECOND;
            let actual = sizes.refused([1200, 700], 1., c.now).unwrap();
            c.public(|_| {}, Some(actual))?;
            expected.resolution = Some(Resolution {
                width: 1200,
                height: 700,
                refresh_millihz: None,
            });
        }
        RefusedTakeover => {
            c.host.window_failure = true;
            c.public(
                |cx| {
                    cx.settings.display.frame_cap = Some(60);
                    cx.shell.confirm_display = true;
                },
                None,
            )?;
            assert!(c.host.error.is_some());
            assert_eq!(c.state.applied(), &baseline);
            c.verify(&start)?;
            c.host.window_failure = false;
            c.public(|cx| cx.shell.confirm_display = true, None)?;
            c.verify(&start)?;
            c.public(
                |cx| {
                    cx.settings.display.frame_cap = Some(90);
                    cx.shell.confirm_display = true;
                },
                None,
            )?;
            expected = fitted(start.clone());
            expected.frame_cap = Some(90);
        }
        ApplyFailure | GpuRollback => {
            // Inject the fault only into the game's GPU work, after any private restore.
            let low = start.quality.hdr;
            let preset = if low {
                QualityPreset::Low
            } else {
                QualityPreset::High
            };
            c.host.reject_game_rebuild = action == ApplyFailure;
            c.public(|cx| cx.settings.display.set_preset(preset), None)?;
            if action != ApplyFailure {
                expected.preset = preset;
                expected.quality = if low { LOW } else { HIGH };
                if seed != LegacyRange {
                    expected.render_scale = None;
                }
                expected = fitted(expected);
                assert_eq!(c.state.applied(), &expected);

                c.host.reject_game_rebuild = true;
                c.now += DISPLAY_CONFIRMATION;
                c.public(|_| {}, None)?;
            }
            assert!(c.host.error.is_some(), "missing refusal");
            profile_matches(c.state.confirmed(), &start);
            if action != ApplyFailure {
                assert_eq!(c.state.remaining(c.now), None, "refusal left countdown");
            }
            if gone && action == ApplyFailure {
                c.verify(&start)?;
                expected = start.clone();
            } else {
                c.check_pending_saves(&start, &expected)?;
            }
            c.host.window_failure = false;
            c.host.reject_game_rebuild = false;
            c.public(
                |cx| {
                    cx.settings.display.frame_cap = Some(90);
                    cx.shell.confirm_display = true;
                },
                None,
            )?;
            expected.frame_cap = Some(90);
            expected = fitted(expected);
            assert_eq!(c.state.applied(), &expected, "next request blocked");
        }
        Refusal if gone => {
            let mut size = crate::shell::display::WindowSize::default();
            size.request(c.state.applied(), c.now);
            size.restored(None);
            assert!(!size.waiting());
            assert_eq!(size.scale_changed(false, c.now), Some([1280, 720]));
            let given = size.refused([1200, 700], 1., c.now + SECOND).unwrap();
            c.public(|_| {}, Some(given))?;
            assert_eq!(c.state.applied().resolution.unwrap().width, 1200);
        }
        Cap | Window | Present | Refusal | Bare => {
            match action {
                Cap => expected.frame_cap = Some(60),
                Window => expected.window_mode = WindowMode::Windowed,
                Present | Refusal => expected.present_mode = PresentMode::Immediate,
                _ => (),
            }
            c.public(
                |cx| {
                    match action {
                        Cap => cx.settings.display.frame_cap = Some(60),
                        Window => cx.shell.window_mode = Some(WindowMode::Windowed),
                        Present | Refusal => cx.shell.present_mode = Some(PresentMode::Immediate),
                        _ => (),
                    }
                    cx.shell.confirm_display = true;
                },
                (action == Refusal).then_some([1200, 700]),
            )?;
            // 0.3.2 confirmation saves the fitted request, including earlier trial edits.
            if action != Bare {
                expected = fitted(expected);
                assert_eq!(
                    c.state.applied(),
                    &expected,
                    "game edit dropped {:?}",
                    c.host.error
                );
            } else if phase == Preview {
                assert!(c.state.remaining(c.now).is_some());
            }
        }
        Expire | Revert => {
            let preset = if start.preset == QualityPreset::Low && start.quality == MOBILE {
                QualityPreset::Mobile
            } else if start.preset == QualityPreset::Low {
                QualityPreset::High
            } else {
                QualityPreset::Low
            };
            c.public(|cx| cx.settings.display.set_preset(preset), None)?;
            assert_eq!(
                c.state.applied().preset,
                preset,
                "preset trial rejected {:?}",
                c.host.error
            );
            expected.preset = preset;
            if seed != LegacyRange {
                expected.render_scale = None;
            }
            expected.quality = match preset {
                QualityPreset::Low => LOW,
                QualityPreset::Mobile => MOBILE,
                _ => HIGH,
            };
            let pending = fitted(expected);
            c.check_pending_saves(&start, &pending)?;
            c.now += if action == Expire {
                DISPLAY_CONFIRMATION
            } else {
                SECOND
            };
            c.public(|cx| cx.shell.revert_display = action == Revert, None)?;
            profile_matches(c.state.confirmed(), &start);
            expected = fitted(start.clone());
            assert_eq!(
                c.state.applied(),
                &expected,
                "rollback failed {:?}",
                c.host.error
            );
            assert_eq!(c.state.remaining(c.now), None);
            // 0.3.2 expiry and Revert restore the live object but save only a changed fit.
            let disk = if expected == start {
                &pending
            } else {
                &expected
            };
            return c.verify_disk(&expected, disk);
        }
        PageKeep | PageRevert | PageExpire => {
            if phase != Preview {
                c.trial(false)?;
            }
            c.check_pending_saves(&start, &start)?;
            let preview = fit(
                c.draft.as_ref().unwrap(),
                &c.host.outputs,
                Some(c.host.current),
                true,
            )
            .display;
            if action == PageExpire {
                c.now += DISPLAY_CONFIRMATION;
            }
            c.page(match action {
                PageKeep => Some("apply"),
                PageRevert => Some("revert"),
                _ => None,
            })?;
            if action == PageKeep {
                expected = preview;
                assert_eq!(c.state.applied(), &expected);
            } else {
                profile_matches(c.state.confirmed(), &start);
                assert_eq!(c.state.applied(), &baseline, "wrong private rollback");
            }
            assert_eq!(c.state.remaining(c.now), None);
        }
    }
    c.verify(&expected)
}

#[test]
fn display_ownership_matrix() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("display-matrix-{}", std::process::id()));
    let prev = TEST_CONFIG.replace(Some(dir.clone()));
    let mut failures = vec![];
    let mut count = 0;
    for seed in [
        Defaults,
        Preset,
        Below,
        Above,
        Exclusive,
        Custom,
        UnmarkedCustom,
        LegacyRange,
    ] {
        for init in [
            Init::Unchanged,
            Init::SetLow,
            Init::Edit,
            Init::SetLowWindow,
        ] {
            for phase in [Idle, Preview, Game, Recovery, Fallback, Retained] {
                for action in [
                    Cap,
                    Window,
                    Present,
                    Expire,
                    Revert,
                    Bare,
                    PageKeep,
                    PageRevert,
                    PageExpire,
                    Refusal,
                    ApplyFailure,
                    LateResize,
                    GpuRollback,
                    RefusedTakeover,
                    Interrupted,
                ] {
                    // Only a saved Video manual scale needs the combined reset and window edit.
                    if init == Init::SetLowWindow && !matches!(seed, Above | Below) {
                        continue;
                    }
                    match (phase, action) {
                        (Retained, Interrupted) | (Preview, Interrupted) => (),
                        (Retained, _) | (_, Interrupted) => continue, // Persistent fault during or immediately before takeover.
                        (Game | Recovery, PageKeep | PageRevert | PageExpire) => continue, // No Apply during game confirmation or retained recovery.
                        (_, RefusedTakeover) if phase != Fallback => continue, // Requires a released fallback.
                        _ => (),
                    }
                    count += 1;
                    let result = std::panic::catch_unwind(|| cell(seed, init, phase, action));
                    let why = match result {
                        Ok(Ok(())) => None,
                        Ok(Err(error)) => Some(error.to_string()),
                        Err(panic) => {
                            Some(panic.downcast_ref::<String>().cloned().unwrap_or_default())
                        }
                    };
                    if let Some(why) = why {
                        failures.push(format!(
                            "{seed:?}/{init:?} {phase:?} {action:?} {}",
                            why.lines().next().unwrap_or("panic")
                        ));
                    }
                    if dir.exists() {
                        std::fs::remove_dir_all(&dir).unwrap();
                    }
                }
            }
        }
    }
    TEST_CONFIG.set(prev);
    assert_eq!(count, 1612);
    assert!(
        failures.is_empty(),
        "{} failed cells:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn game_can_keep_a_preset_but_cannot_submit_a_new_extended_scale() -> Result<(), Error> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("display-preset-{}", std::process::id()));
    let previous = TEST_CONFIG.replace(Some(dir.clone()));
    for seed in [Below, Above] {
        let mut c = Case::new(seed, Init::Unchanged, false)?;
        let mut expected = c.state.confirmed().clone();
        for range in [false, true] {
            c.public(
                |cx| {
                    if range {
                        cx.settings.display.quality.scale_range = [0.5, 1.75];
                    } else {
                        cx.settings.display.render_scale = Some(1.25);
                    }
                    cx.shell.confirm_display = true;
                },
                None,
            )?;
            assert_eq!(c.host.error.as_deref(), Some("invalid display settings"));
            c.verify(&expected)?;
        }
        c.public(
            |cx| {
                cx.settings.display.set_preset(QualityPreset::Low);
                cx.shell.confirm_display = true;
            },
            None,
        )?;
        // Nothing is kept before a picture was drawn with it.
        assert_eq!(c.state.confirmed(), &expected);
        expected.preset = QualityPreset::Low;
        expected.quality = QualityPreset::Low.quality();
        expected.render_scale = None;
        assert_eq!(c.state.applied(), &expected);
        c.public(|_| {}, None)?;
        c.verify(&expected)?;
    }
    TEST_CONFIG.set(previous);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn unmarked_custom_only_changes_the_released_rollback_result() -> Result<(), Error> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("custom-032-{}", std::process::id()));
    let prev = TEST_CONFIG.replace(Some(dir.clone()));
    for action in [Cap, Bare, Revert, Expire] {
        let mut c = Case::new(UnmarkedCustom, Init::Unchanged, false)?;
        let mut expected = DisplaySettings {
            preset: QualityPreset::Low,
            quality: MOBILE,
            ..desktop()
        };
        assert_eq!(c.state.confirmed(), &expected);
        assert!(c.runtime.game.page.is_none());
        if action == Cap {
            c.public(|cx| cx.settings.display.frame_cap = Some(60), None)?;
        } else {
            c.public(
                |cx| cx.settings.display.set_preset(QualityPreset::Mobile),
                None,
            )?;
        }
        assert_eq!(c.state.applied().quality, MOBILE);
        assert_eq!(c.state.confirmed(), &expected);
        if action == Expire {
            c.now += DISPLAY_CONFIRMATION;
        }
        let before =
            TEST_CONFIG.with_borrow(|dir| dir.as_ref().unwrap().join("player/settings.json"));
        let original = std::fs::read(&before)?;
        assert!(!String::from_utf8_lossy(&original).contains(r#""video""#));
        c.public(
            |cx| {
                cx.shell.confirm_display = matches!(action, Cap | Bare);
                cx.shell.revert_display = action == Revert;
            },
            None,
        )?;
        match action {
            Cap => expected.frame_cap = Some(60),
            Bare => expected.preset = QualityPreset::Mobile,
            Revert | Expire => {
                // 0.3.2 substituted LOW here and saved it. Exact rollback needs no write.
                assert_eq!(std::fs::read(&before)?, original);
            }
            _ => unreachable!(),
        }
        assert_eq!(c.state.applied(), &expected);
        assert_eq!(c.state.remaining(c.now), None);
        c.verify(&expected)?;
        std::fs::remove_dir_all(&dir)?;
    }
    TEST_CONFIG.set(prev);
    Ok(())
}

#[test]
fn video_controls_unlock_after_first_scene() -> Result<(), Error> {
    use crate::ui::Kind;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("menu-controls-{}", std::process::id()));
    let previous = TEST_CONFIG.replace(Some(dir.clone()));
    let mut c = Case::new(Defaults, Init::Unchanged, true)?;
    c.runtime.start_menu_display(c.state.confirmed());
    for enabled in [false, true] {
        if enabled {
            c.runtime.finish_menu_display();
        }
        draw(&mut c.runtime, None);
        let model = c.runtime.ui.model();
        for name in ["video.ready", "video.can_revert"] {
            let slot = model.declare(name, Kind::Bool);
            assert_eq!(model.bool(slot), Some(enabled));
        }
        let slot = model.declare("video.status", Kind::Text);
        assert_eq!(model.text(slot).unwrap().contains("first scene"), !enabled);
        if !enabled {
            let pending = c.runtime.settings_mut().display.clone();
            draw(&mut c.runtime, Some("cap"));
            c.runtime.ui.clear_actions();
            for (button, name) in [("apply", "video.ready"), ("revert", "video.can_revert")] {
                // Simulate an action already in flight when the controls lock.
                let model = c.runtime.ui.model();
                let slot = model.declare(name, Kind::Bool);
                model.set_bool(slot, true);
                draw(&mut c.runtime, Some(button));
                let ui = &mut c.runtime.ui;
                assert_eq!(
                    ui.action_name(ui.actions().last().unwrap().name),
                    Some(format!("video.{button}").as_str())
                );
                ui.clear_actions();
                assert!(c.runtime.video_pending.is_none());
                assert!(!c.runtime.video_requests.revert_display);
                assert_eq!(c.runtime.settings_mut().display, pending);
                assert_eq!(c.runtime.menu_display.as_ref().unwrap().kept, pending);
            }
        }
    }
    // The locked Revert must also leave the edited draft intact.
    c.page(Some("apply"))?;
    assert!(c.state.remaining(c.now).is_some());
    c.page(None)?;
    c.page(Some("apply"))?;
    assert!(c.state.remaining(c.now).is_none());
    std::fs::remove_dir_all(dir)?;
    TEST_CONFIG.set(previous);
    Ok(())
}

#[test]
fn menu_first_last_value_and_immediate_saves() -> Result<(), Error> {
    use WindowMode::{Borderless, Windowed};
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("menu-display-{}", std::process::id()));
    let previous = TEST_CONFIG.replace(Some(dir.clone()));
    // Boxed: this test keeps many runtimes, and together they outgrow a test thread's 2 MB stack.
    let start = || -> Result<Box<Case>, Error> {
        let mut c = Box::new(Case::new(Defaults, Init::Unchanged, false)?);
        c.public(
            |cx| {
                cx.shell.window_mode = Some(Windowed);
                cx.shell.confirm_display = true;
            },
            None,
        )?;
        c.runtime.start_menu_display(c.state.confirmed());
        Ok(c)
    };
    let handoff = |c: &mut Case| -> Result<(), Error> {
        assert_eq!(c.state.applied().window_mode, Windowed);
        assert!(c.state.remaining(c.now).is_none());
        c.runtime.finish_menu_display();
        let cmd = c.runtime.shell_requests();
        c.process(cmd, None)?;
        assert!(c.runtime.menu_display.is_none());
        assert_eq!(c.state.applied(), &c.runtime.settings_mut().display);
        Ok(())
    };
    let fullscreen = |c: &mut Case| {
        c.runtime.shell_callback(|_, cx| {
            cx.shell.window_mode = Some(Borderless);
            cx.shell.confirm_display = true;
        });
        assert_eq!(c.runtime.settings_mut().display.window_mode, Borderless);
    };

    // A later edit can keep the mode or explicitly return to startup.
    for mode in [Borderless, Windowed] {
        let mut c = start()?;
        fullscreen(&mut c);
        c.runtime.shell_callback(|_, cx| {
            assert_eq!(cx.settings.display.window_mode, Borderless);
            if mode == Windowed {
                cx.settings.display.window_mode = Windowed;
            } else {
                cx.settings.display.frame_cap = Some(73);
            }
            cx.shell.confirm_display = true;
        });
        let expected = c.runtime.settings_mut().display.clone();
        handoff(&mut c)?;
        assert_eq!(c.state.confirmed(), &expected);
        assert_eq!(Settings::load("player")?.display, expected);
        assert!(c.state.remaining(c.now).is_none());
    }

    // Live and cloned values write their own bytes immediately, even across
    // more calls than the former queue could hold.
    let mut c = start()?;
    let clone = c.runtime.settings_mut().clone();
    fullscreen(&mut c);
    clone.save("backup")?;
    let backup = dir.join("backup/settings.json");
    assert_eq!(std::fs::read(&backup)?, serde_json::to_vec_pretty(&clone)?);
    c.runtime.game.expected = c.runtime.settings_mut().display.clone();
    for _ in 0..256 {
        c.runtime.shell_event(ShellEvent::Focused(false));
    }
    assert_eq!(Settings::load("player")?.display.window_mode, Borderless);
    assert_eq!(std::fs::read(&backup)?, serde_json::to_vec_pretty(&clone)?);
    handoff(&mut c)?;
    assert_eq!(Settings::load("backup")?, clone);
    assert_eq!(c.state.confirmed().window_mode, Borderless);

    // Revert restores the early Keep. No amount of later input can evict it.
    let mut c = start()?;
    fullscreen(&mut c);
    c.runtime
        .shell_callback(|_, cx| cx.shell.window_mode = Some(Windowed));
    c.runtime
        .shell_callback(|_, cx| cx.shell.revert_display = true);
    for cap in 1..=254 {
        c.runtime.shell_callback(|_, cx| {
            assert_eq!(cx.settings.display.window_mode, Borderless);
            cx.settings.display.frame_cap = Some(cap);
            cx.shell.confirm_display = true;
        });
    }
    handoff(&mut c)?;
    assert_eq!(c.state.confirmed().frame_cap, Some(254));
    assert_eq!(c.state.confirmed().window_mode, Borderless);
    assert_eq!(Settings::load("player")?.display, *c.state.confirmed());

    for allow in [false, true] {
        let mut c = start()?;
        c.runtime.game.close = Some((Settings::default(), allow));
        c.runtime.shell_event(ShellEvent::CloseRequested);
        assert_eq!(Settings::load("player")?.audio.master, 0.25);
        assert_eq!(crate::app::Game::allow_close(&mut *c.runtime.game), allow);
        assert_eq!(Settings::load("player")?.audio.master, 0.75);
        if !allow {
            handoff(&mut c)?;
        }
        drop(c);
        assert_eq!(Settings::load("player")?.audio.master, 0.75);
    }

    // Only the last request is validated and fitted, using current outputs.
    let mut c = start()?;
    c.runtime.shell_callback(|_, cx| {
        cx.settings.display.monitor = Some(1);
        cx.settings.display.monitor_name = Some("second".into());
        cx.shell.confirm_display = true;
    });
    c.host.outputs.pop();
    handoff(&mut c)?;
    assert_eq!(c.state.confirmed().monitor, None);
    assert_eq!(Settings::load("player")?.display, *c.state.confirmed());
    let mut c = start()?;
    c.runtime
        .settings_mut()
        .display
        .set_preset(QualityPreset::Low);
    c.host.reject_game_rebuild = true;
    handoff(&mut c)?;
    assert!(c.host.error.is_some());
    assert_eq!(c.state.applied().preset, QualityPreset::High);
    let mut c = start()?;
    fullscreen(&mut c);
    c.runtime.settings_mut().display.frame_cap = Some(73);
    handoff(&mut c)?;
    assert_eq!(c.state.applied().frame_cap, Some(73));
    assert_eq!(c.state.remaining(c.now), Some(DISPLAY_CONFIRMATION));
    std::fs::remove_dir_all(dir)?;
    TEST_CONFIG.set(previous);
    Ok(())
}
