use super::*;
use crate::{
    app::{AppConfig, FrameOptions, Game, PresentCx, Runtime, ShellCx, SimCx, UiCx},
    capture::trace::Traces,
    clock::Clock,
    settings::{Settings, TEST_CONFIG},
    shell::{DisplayApplied, PresentMode, ShellEvent},
    ui::{LayerName, UiInput},
    video::{THEME, Video},
};

struct Player {
    page: Option<Video>,
    game_edit: Option<bool>,
    close: Option<(Settings, bool)>,
    action: Option<&'static str>,
    save_ui: bool,
    expected: DisplaySettings,
}

fn save_audio(settings: &mut Settings, expected: &DisplaySettings) {
    assert_eq!(&settings.display, expected);
    settings.audio.master = 0.375;
    settings.save("player").unwrap();
}

impl Game for Player {
    fn allow_close(&mut self) -> bool {
        let Some((mut clone, allow)) = self.close.take() else {
            return true;
        };
        clone.audio.master = 0.75;
        clone.save("player").unwrap();
        allow
    }
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, _: &mut PresentCx<'_>) {}
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        if let Some(key) = self.action.take() {
            cx.ui.layout([1280, 720]);
            let screen = cx.ui.top(LayerName::Modal).unwrap();
            cx.ui.focus(cx.ui.node(screen, key).unwrap());
            cx.ui.input(UiInput::Accept);
        }
        if let Some(page) = &mut self.page {
            page.show(cx);
        }
        assert_eq!(cx.settings.display, self.expected);
        if self.save_ui {
            save_audio(cx.settings, &self.expected);
        }
    }
    fn shell_event(&mut self, event: &ShellEvent, cx: &mut ShellCx<'_>) {
        if matches!(event, ShellEvent::CloseRequested)
            && let Some((clone, _)) = &mut self.close
        {
            cx.settings.audio.master = 0.25;
            cx.settings.save("player").unwrap();
            clone.clone_from(cx.settings);
        }
        if let Some(edit) = self.game_edit.take() {
            if edit {
                cx.settings.display.frame_cap = Some(60);
            }
            cx.shell.confirm_display = true;
        } else if matches!(event, ShellEvent::Focused(false)) {
            save_audio(cx.settings, &self.expected);
        }
    }
}

fn draw(runtime: &mut Runtime<Player>, key: Option<&'static str>) {
    runtime.game.action = key;
    runtime
        .frame(
            &mut Clock::fixed(0.016),
            &mut Traces::default(),
            FrameOptions {
                applied_display: None,
                script: None,
                recorder: None,
                ui_format: crate::render::wgpu::TextureFormat::Rgba8UnormSrgb,
                minimized: false,
                focused: true,
                size: [1280, 720],
                scale_factor: 1.,
                safe_area: crate::ui::SafeArea::ZERO,
                draw_ui: true,
                native_resolution: false,
            },
            &mut (),
            |(), _| (),
            |(), _| Ok(Default::default()),
        )
        .unwrap();
}

#[derive(Clone, Copy)]
enum Exit {
    Revert,
    Close,
    Expire,
    Keep,
    StaleCopy,
    GameEdit,
    ConfirmOnly,
}

fn exercise(ui: bool, fallback: bool, exit: Exit) -> Result<(), Error> {
    let (_, mut host, now) = start(true);
    // B is primary. A is the last confirmed monitor and may be removed.
    host.outputs.push(output("A", 1920));
    host.current = 1;
    let saved = DisplaySettings {
        monitor: Some(1),
        monitor_name: Some("A".into()),
        ..Default::default()
    };
    let mut state = DisplayConfirm::new(saved.clone());
    let prefs = Settings {
        display: saved.clone(),
        ..Default::default()
    };
    let mut runtime = Runtime::new(
        &AppConfig::default(),
        prefs.clone(),
        Box::new(crate::platform::Desktop),
        None,
        false,
        |cx| {
            Ok(Player {
                page: Some(Video::load(cx, THEME)?),
                game_edit: None,
                close: None,
                action: None,
                save_ui: false,
                expected: saved.clone(),
            })
        },
    )?;
    let status = runtime.display_mut();
    status.outputs.clone_from(&host.outputs);
    status.exclusive = true;
    status.placement = true;
    draw(&mut runtime, None);
    draw(&mut runtime, Some("monitor")); // Auto
    draw(&mut runtime, Some("monitor")); // primary
    draw(&mut runtime, Some("apply"));
    assert_eq!(runtime.requested_display().monitor, Some(0));
    host.requested.clone_from(runtime.requested_display());
    host.submitted.clone_from(&runtime.video_pending);
    assert!(!state.step(&mut host, false, false, now));
    assert!(state.remaining(now).is_some());
    host.target = Some(super::super::super::display::RollbackTarget {
        index: 1,
        size: [1920, 1080],
        mode: None,
    });
    if fallback {
        host.outputs.pop();
        assert!(!state.step(&mut host, false, true, now));
        assert!(!state.recovering());
        assert_eq!(state.applied().window_mode, WindowMode::Windowed);
    }
    runtime.requested_display().clone_from(&host.requested);
    state.publish(&mut runtime, false);
    let status = runtime.display_mut();
    status.outputs.clone_from(&host.outputs);
    status.confirm_remaining = state.remaining(now);
    let fitted = fit(state.applied(), &host.outputs, Some(host.current), true);
    let mut applied = DisplayApplied::new(&fitted, PresentMode::Fifo, [1280, 720]);
    applied.presented = true;
    status.applied = Some(applied);
    assert_ne!(state.applied(), &saved);
    if ui {
        runtime.game.save_ui = true;
        draw(&mut runtime, None);
        runtime.game.save_ui = false;
    } else {
        runtime.shell_event(ShellEvent::Focused(false));
    }
    let path = TEST_CONFIG.with_borrow(|dir| dir.as_ref().unwrap().join("player/settings.json"));
    let before = std::fs::read(&path)?;
    let mut expected = prefs;
    expected.audio.master = 0.375;
    assert_eq!(Settings::load("player")?, expected);
    assert_eq!(before, serde_json::to_vec_pretty(&expected)?);
    if fallback && !matches!(exit, Exit::Close | Exit::GameEdit | Exit::ConfirmOnly) {
        // A released fallback has no timer. Start another trial from that window
        // to exercise Revert, expiration and Keep without any intervening save.
        draw(&mut runtime, None);
        draw(&mut runtime, Some("cap"));
        draw(&mut runtime, Some("apply"));
        host.requested.clone_from(runtime.requested_display());
        host.submitted.clone_from(&runtime.video_pending);
        host.target = Some(super::super::super::display::RollbackTarget {
            index: 0,
            size: [1280, 720],
            mode: None,
        });
        assert!(!state.step(&mut host, false, false, now));
        assert!(state.remaining(now).is_some());
        runtime.requested_display().clone_from(&host.requested);
        state.publish(&mut runtime, false);
        runtime.display_mut().confirm_remaining = state.remaining(now);
        draw(&mut runtime, None);
    }
    let mut stale = runtime.settings_mut().clone();
    match exit {
        Exit::GameEdit | Exit::ConfirmOnly => {
            let edit = matches!(exit, Exit::GameEdit);
            runtime.game.game_edit = Some(edit);
            runtime.shell_event(ShellEvent::Focused(true));
            let applies = host.applies;
            let changed = run_request(&mut state, &mut host, &mut runtime, now + SECOND);
            assert_eq!(changed, edit);
            if edit {
                assert!(!runtime.video_owned());
                assert_eq!(host.applies - applies, if fallback { 1 } else { 2 });
                if !fallback {
                    assert!(host.restored.is_some());
                }
                expected.display.frame_cap = Some(60);
                if fallback {
                    expected.display.monitor = None;
                    expected.display.monitor_name = None;
                }
                assert_eq!(runtime.settings_mut().display, expected.display);
                assert_eq!(state.confirmed(), &expected.display);
                runtime.save_settings("player", state.confirmed().clone())?;
                assert_eq!(Settings::load("player")?.display, expected.display);
                assert!(!runtime.video_kept);
            } else {
                assert_eq!(state.confirmed(), &saved);
                assert_eq!(state.remaining(now + SECOND).is_some(), !fallback);
                assert_eq!(std::fs::read(path)?, before);
                assert!(runtime.video_owned());
            }
            return Ok(());
        }
        Exit::Close => runtime.shell_event(ShellEvent::CloseRequested),
        Exit::Revert => {
            assert!(!state.step(&mut host, false, true, now + SECOND));
        }
        Exit::Expire => {
            assert!(!state.step(&mut host, false, false, now + DISPLAY_CONFIRMATION));
        }
        Exit::Keep | Exit::StaleCopy => {
            draw(&mut runtime, Some("apply"));
            let commands = runtime.shell_requests();
            assert!(!commands.confirm_display);
            let request = state.request(&mut runtime, &commands);
            assert!(state.dispatch(&mut host, request, now + SECOND));
            state.publish(&mut runtime, true);
            runtime.game.expected = state.confirmed().clone();
            assert!(runtime.video_kept);
            runtime.save_settings("player", state.confirmed().clone())?;
            runtime.shell_event(ShellEvent::Focused(false));
            expected.display.clone_from(state.confirmed());
            assert_eq!(expected.display.monitor, Some(0));
            let loaded = Settings::load("player")?;
            assert_eq!(loaded.display, expected.display);
            assert_eq!(loaded.audio.master, 0.375);
            if matches!(exit, Exit::StaleCopy) {
                stale.audio.master = 0.625;
                stale.save("player")?;
                let overwritten = Settings::load("player")?;
                assert_eq!(overwritten.display, saved);
                assert_eq!(overwritten.audio.master, 0.625);
                assert_eq!(runtime.settings_mut().display, expected.display);
            }
            return Ok(());
        }
    }
    if !matches!(exit, Exit::Close) {
        runtime.requested_display().clone_from(&host.requested);
        state.publish(&mut runtime, false);
        runtime.display_mut().confirm_remaining = state.remaining(now + DISPLAY_CONFIRMATION);
        assert_eq!(runtime.display_mut().confirm_remaining, None);
        assert_eq!(runtime.requested_display(), state.applied());
        assert_eq!(runtime.settings_mut().display, saved);
        if ui {
            runtime.game.save_ui = true;
            draw(&mut runtime, None);
        } else {
            runtime.shell_event(ShellEvent::Focused(false));
        }
    }
    assert_eq!(std::fs::read(path)?, before);
    assert_eq!(Settings::load("player")?, expected);
    assert_eq!(state.confirmed(), &saved);
    Ok(())
}

fn cases(ui: bool, fallback: bool) -> Result<(), Error> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("direct-{}-{ui}-{fallback}", std::process::id()));
    let previous = TEST_CONFIG.replace(Some(dir.clone()));
    for exit in [Exit::Revert, Exit::Close, Exit::Expire, Exit::Keep] {
        exercise(ui, fallback, exit)?;
        std::fs::remove_dir_all(&dir)?;
    }
    TEST_CONFIG.set(previous);
    Ok(())
}

#[test]
fn ui_save_during_trial() -> Result<(), Error> {
    cases(true, false)
}
#[test]
fn shell_save_during_trial() -> Result<(), Error> {
    cases(false, false)
}
#[test]
fn ui_save_after_released_fallback() -> Result<(), Error> {
    cases(true, true)
}
#[test]
fn shell_save_after_released_fallback() -> Result<(), Error> {
    cases(false, true)
}

#[test]
fn saving_a_stale_copy_after_keep_replaces_newer_preferences() -> Result<(), Error> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("stale-{}", std::process::id()));
    let previous = TEST_CONFIG.replace(Some(dir.clone()));
    exercise(true, false, Exit::StaleCopy)?;
    std::fs::remove_dir_all(dir)?;
    TEST_CONFIG.set(previous);
    Ok(())
}

// Use the runtime's real public/private storage and substitute only the OS and GPU.
struct Driver<'a> {
    host: &'a mut Host,
    runtime: &'a mut Runtime<Player>,
}
impl DisplayHost for Driver<'_> {
    fn requested(&mut self) -> &mut DisplaySettings {
        self.runtime.requested_display()
    }
    fn video_submission(&self, d: &DisplaySettings) -> bool {
        self.runtime.video_pending.as_ref() == Some(d)
    }
    fn drew(&self) -> bool {
        self.host.drew()
    }
    fn begin_revert(&mut self) -> bool {
        self.host.reverting = self.runtime.video_owned();
        self.host.reverting
    }
    fn release_video(&mut self) {
        self.runtime.release_video();
        self.host.release_video();
    }
    fn rebuild_allowed(&self) -> bool {
        true
    }
    fn rebuild_settle(&self) -> std::time::Duration {
        self.host.rebuild_settle()
    }
    fn rebuild(&mut self, d: &DisplaySettings, a: &DisplaySettings) -> Result<(), Error> {
        if self.host.reject_game_rebuild
            && !self.runtime.video_owned()
            && d.render_profile() != a.render_profile()
        {
            return Err("GPU unavailable".into());
        }
        self.host.rebuild(d, a)
    }
    fn window(
        &mut self,
        d: DisplaySettings,
        a: &DisplaySettings,
    ) -> Result<DisplaySettings, Error> {
        if self.host.window_failure && !self.runtime.video_owned() {
            return Err("window refused rollback".into());
        }
        let fitted = self.host.window(d, a)?;
        self.requested().clone_from(&fitted);
        Ok(fitted)
    }
    fn fitted_output(&mut self) -> Option<(usize, &[DisplayOutput])> {
        self.host.fitted_output()
    }
    fn primary(&mut self) -> (Option<usize>, bool) {
        self.host.primary()
    }
    fn rejected(&mut self, message: String) {
        self.host.rejected(message);
    }
    fn clear_deferred(&mut self) {}
    fn defer(&mut self, _: DisplaySettings) {
        unreachable!()
    }
}

fn run_request(
    state: &mut DisplayConfirm,
    host: &mut Host,
    runtime: &mut Runtime<Player>,
    now: Instant,
) -> bool {
    let commands = runtime.shell_requests();
    let request = state.request(runtime, &commands);
    let changed = state.dispatch(&mut Driver { host, runtime }, request, now);
    state.publish(runtime, changed && !host.reverting);
    changed
}

fn competing_game_request(edit: bool, fallback: bool) -> Result<(), Error> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("owners-{}-{edit}-{fallback}", std::process::id()));
    let previous = TEST_CONFIG.replace(Some(dir.clone()));
    exercise(
        false,
        fallback,
        if edit {
            Exit::GameEdit
        } else {
            Exit::ConfirmOnly
        },
    )?;
    std::fs::remove_dir_all(dir)?;
    TEST_CONFIG.set(previous);
    Ok(())
}

#[test]
fn public_confirmation_alone_cannot_keep_private_state() -> Result<(), Error> {
    competing_game_request(false, false)?;
    competing_game_request(false, true)
}
#[test]
fn game_edit_rolls_back_active_preview_before_saving() -> Result<(), Error> {
    competing_game_request(true, false)
}
#[test]
fn game_edit_after_monitor_loss_fits_public_settings() -> Result<(), Error> {
    competing_game_request(true, true)
}

fn game_menu(load: bool) -> Result<(), Error> {
    let (mut state, mut host, now) = start(true);
    let mut runtime = Runtime::new(
        &AppConfig::default(),
        Settings::default(),
        Box::new(crate::platform::Desktop),
        None,
        false,
        |cx| {
            Ok(Player {
                page: if load {
                    Some(Video::load(cx, THEME)?)
                } else {
                    None
                },
                game_edit: None,
                close: None,
                action: None,
                save_ui: false,
                expected: DisplaySettings::default(),
            })
        },
    )?;
    assert!(!runtime.video_owned());
    let mut requests = Default::default();
    ShellCx::detached(runtime.settings_mut(), &mut requests)
        .settings
        .display
        .window_mode = WindowMode::Windowed;
    assert!(!run_request(&mut state, &mut host, &mut runtime, now));
    assert!(runtime.video_pending.is_none());
    assert!(state.accept_frame(
        runtime.video_pending.is_some(),
        true,
        true,
        now + 5 * SECOND
    ));
    assert_eq!(state.remaining(now + 5 * SECOND), Some(10 * SECOND));
    state.outputs_refreshed(&[], now);
    state.outputs_refreshed(&[], now);
    state.moved_to(0, &host.outputs);
    state.moved_to(0, &host.outputs);
    assert!(!run_request(
        &mut state,
        &mut host,
        &mut runtime,
        now + 6 * SECOND
    ));
    assert_eq!(state.applied().window_mode, WindowMode::Windowed);
    assert!(!run_request(
        &mut state,
        &mut host,
        &mut runtime,
        now + DISPLAY_CONFIRMATION
    ));
    assert_eq!(state.applied(), &DisplaySettings::default());
    assert!(!host.reverting && host.restored.is_none());
    runtime.game.game_edit = Some(true);
    runtime.shell_event(ShellEvent::Focused(true));
    assert!(run_request(
        &mut state,
        &mut host,
        &mut runtime,
        now + 20 * SECOND
    ));
    assert_eq!(state.confirmed().frame_cap, Some(60));
    Ok(())
}
#[test]
fn loading_without_opening_preserves_game_menu_rules() -> Result<(), Error> {
    game_menu(true)
}
#[test]
fn game_menu_without_video_preserves_released_rules() -> Result<(), Error> {
    game_menu(false)
}

mod matrix;

#[cfg(all(feature = "capture", target_os = "linux"))]
#[test]
fn capture_session_reports_compiler_status_on_lavapipe() -> Result<(), Error> {
    use crate::{
        capture::{Capture, FixedStep},
        headless::{Gpu, HeadlessConfig},
    };
    let capture = Capture::new(
        HeadlessConfig {
            gpu: Gpu::Lavapipe,
            size: [64, 64],
            ..Default::default()
        },
        FixedStep::new(0, 0., 60, 60)?,
        None,
        false,
        |_| {
            Ok(Player {
                page: None,
                game_edit: None,
                close: None,
                action: None,
                save_ui: false,
                expected: DisplaySettings::default(),
            })
        },
    )?;
    assert_eq!(capture.compiler_status(), "");
    Ok(())
}
