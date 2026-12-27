use super::*;
use crate::settings::{Settings, TEST_CONFIG, WindowSession};
use std::path::{Path, PathBuf};

const KEY: &str = "player";

/// An empty player folder for one test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.scratch")
            .join(format!("start-mark-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TEST_CONFIG.set(Some(dir.clone()));
        Self(dir)
    }

    fn marks(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.0.join("local").join(KEY).join("start"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|kind| kind == "mark"))
            .collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        TEST_CONFIG.set(None);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn preset(preset: QualityPreset) -> DisplaySettings {
    let mut display = DisplaySettings::default();
    display.set_preset(preset);
    display
}

/// A start that has marked itself and is building its renderer.
fn start(display: &DisplaySettings) -> Start {
    let mut start = Start::new(KEY, display);
    start.begin();
    start.renderer(start.base());
    start
}

/// The first picture is on screen and the GPU has finished it.
fn draw(start: &mut Start) -> bool {
    start.presented(start.base()).unwrap()();
    start.finished(|_| true)
}

/// Dropping a start does what a crash does: nobody takes the mark back.
fn crash(start: Start) {
    drop(start);
}

/// What the next start falls back to. The player ends that one.
fn fallback_after(display: &DisplaySettings) -> Option<QualityPreset> {
    let mut next = start(display);
    next.end();
    next.fallback().map(|profile| profile.preset)
}

use QualityPreset::{High, Low, Medium, Ultra};

#[test]
fn the_start_after_one_without_a_picture_uses_the_last_quality_that_drew() {
    let folder = Folder::new("twice");
    let mut first = start(&preset(Medium));
    assert_eq!(first.fallback(), None);
    assert!(draw(&mut first));
    assert!(folder.marks().is_empty());

    crash(start(&preset(High)));
    let mut next = start(&preset(High));
    assert_eq!(next.fallback(), Some(Profile::of(&preset(Medium))));
    let told = next.message(&next.base()).unwrap();
    assert!(told.contains("last graphics quality that worked"));
    let mut saved = None;
    next.presented(next.base()).unwrap()();
    assert!(next.finished(|profile| {
        saved = Some(profile);
        true
    }));
    assert_eq!(saved, next.fallback());
    assert!(folder.marks().is_empty());
    // The player may choose the other quality again. It starts with a clean sheet.
    assert_eq!(fallback_after(&preset(High)), None);
}

#[test]
fn without_a_quality_that_ever_drew_the_next_start_uses_low() {
    let _folder = Folder::new("never");
    crash(start(&preset(High)));
    let next = start(&preset(High));
    assert_eq!(next.fallback(), Some(Profile::of(&preset(Low))));
    assert!(next.message(&next.base()).unwrap().contains("low graphics"));
    // Low fails too, so the quality is not the reason. The player gets the own choice back.
    crash(next);
    let last = start(&preset(High));
    assert_eq!((last.fallback(), last.message(&last.base())), (None, None));
}

#[test]
fn an_ended_start_is_not_a_failure() {
    let folder = Folder::new("ended");
    let mut ended = start(&preset(High));
    assert_eq!(folder.marks().len(), 1);
    ended.end();
    assert!(folder.marks().is_empty());
    crash(ended);
    assert_eq!(fallback_after(&preset(High)), None);
}

#[test]
fn an_app_killed_in_the_background_is_not_a_failure_but_one_in_front_is() {
    let _folder = Folder::new("background");
    let mut away = start(&preset(High));
    away.set_foreground(false);
    // A renderer that is finished in the background marks nothing either.
    away.renderer(Profile::of(&preset(Medium)));
    crash(away);
    let mut back = start(&preset(High));
    assert_eq!(back.fallback(), None);
    back.set_foreground(false);
    back.set_foreground(true);
    crash(back);
    assert_eq!(fallback_after(&preset(High)), Some(Low));
}

#[test]
fn a_lost_device_leaves_the_mark_while_the_program_stays_open() {
    let folder = Folder::new("lost");
    let mut lost = start(&preset(High));
    lost.fail();
    // iOS keeps the stopped app, and sends it to the background later.
    lost.set_foreground(false);
    lost.end();
    assert_eq!(folder.marks().len(), 1);
    assert_eq!(fallback_after(&preset(High)), Some(Low));
}

#[test]
fn a_presented_picture_counts_once_the_gpu_finished_it() {
    let folder = Folder::new("late");
    let mut early = start(&preset(High));
    let done = early.presented(early.base()).unwrap();
    assert!(!early.finished(|_| true));
    assert_eq!(folder.marks().len(), 1);
    crash(early);
    drop(done);
    assert_eq!(fallback_after(&preset(High)), Some(Low));
}

#[test]
fn a_new_quality_after_the_first_picture_is_not_blamed_on_the_stored_one() {
    let _folder = Folder::new("changing");
    let mut early = start(&preset(High));
    let _done = early.presented(early.base()).unwrap();
    early.changing();
    crash(early);
    assert_eq!(fallback_after(&preset(High)), None);
}

#[test]
fn a_quality_that_drew_before_gets_a_second_try() {
    let _folder = Folder::new("second");
    assert!(draw(&mut start(&preset(Medium))));
    assert!(draw(&mut start(&preset(High))));
    crash(start(&preset(High)));
    let again = start(&preset(High));
    assert_eq!(again.fallback(), None);
    crash(again);
    assert_eq!(fallback_after(&preset(High)), Some(Medium));
}

#[test]
fn an_ended_start_passes_on_what_it_knew() {
    let _folder = Folder::new("knowledge");
    crash(start(&preset(High)));
    let mut next = start(&preset(High));
    assert!(next.fallback().is_some());
    next.end();
    assert_eq!(fallback_after(&preset(High)), Some(Low));
}

#[test]
fn a_fallback_that_could_not_be_saved_is_used_again() {
    let _folder = Folder::new("unsaved");
    crash(start(&preset(High)));
    let mut next = start(&preset(High));
    next.presented(next.base()).unwrap()();
    assert!(next.finished(|_| false));
    assert_eq!(fallback_after(&preset(High)), Some(Low));
}

#[test]
fn the_quality_the_game_or_the_adapter_made_of_it_is_blamed_too() {
    let _folder = Folder::new("used");
    let mut changed = start(&preset(High));
    changed.renderer(Profile::of(&preset(Low)));
    crash(changed);
    // Low failed under another name, so only the stored quality is left.
    assert_eq!(fallback_after(&preset(High)), None);

    // A choice made while the first renderer warmed is the only one that was built last.
    let mut replaced = start(&preset(High));
    replaced.replaced(Profile::of(&preset(Ultra)));
    crash(replaced);
    assert_eq!(fallback_after(&preset(High)), None);
    crash(start(&preset(High)));
}

#[test]
fn two_running_copies_leave_each_others_mark_alone() {
    let folder = Folder::new("copies");
    let mut first = start(&preset(High));
    let mut second = start(&preset(High));
    assert_eq!(second.fallback(), None);
    assert_eq!(folder.marks().len(), 2);
    assert!(draw(&mut second));
    assert_eq!(folder.marks().len(), 1);
    // One copy crashes while the other still loads.
    let third = start(&preset(Ultra));
    crash(third);
    let fourth = start(&preset(Ultra));
    assert_eq!(fourth.fallback().map(|profile| profile.preset), Some(High));
    first.end();
    assert_eq!(folder.marks().len(), 1);
}

#[test]
fn a_lock_that_is_released_late_does_not_hide_a_crash() {
    let folder = Folder::new("late-lock");
    crash(start(&preset(High)));
    let held = std::fs::File::open(&folder.marks()[0]).unwrap();
    held.try_lock().unwrap();
    let release = std::thread::spawn(move || {
        // wall-clock: longer than a starting program holds a lock of its parent.
        std::thread::sleep(std::time::Duration::from_millis(80));
        drop(held);
    });
    assert_eq!(fallback_after(&preset(High)), Some(Low));
    release.join().unwrap();
}

#[test]
fn damaged_marks_and_a_folder_that_cannot_be_written_do_not_stop_a_start() {
    let folder = Folder::new("damaged");
    let dir = folder.0.join("local").join(KEY).join("start");
    std::fs::create_dir_all(&dir).unwrap();
    let invalid = r#"[{"preset":"low","quality":{"msaa":3},"render_scale":null}]"#;
    for (name, bytes) in [
        ("a.mark", &b""[..]),
        ("b.mark", b"\xff\xfe"),
        ("c.mark", b"[]\n[{\"preset\":\"nonsense\"}]\n"),
        ("d.mark", b"{}\n{}"),
        ("drawn.json", invalid.as_bytes()),
    ] {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    std::fs::create_dir(dir.join("e.mark")).unwrap();
    let mut next = start(&preset(High));
    assert_eq!((next.fallback(), next.drawn.len()), (None, 0));
    assert!(draw(&mut next));

    // A file where the folder should be.
    std::fs::remove_dir_all(folder.0.join("local")).unwrap();
    std::fs::write(folder.0.join("local"), "").unwrap();
    let mut next = start(&preset(High));
    assert_eq!(next.fallback(), None);
    next.set_foreground(false);
    next.set_foreground(true);
    assert!(draw(&mut next));
}

#[test]
fn only_the_quality_in_the_settings_file_falls_back() {
    let folder = Folder::new("file");
    let file = folder.0.join(KEY).join("settings.json");
    let mut stored = Settings {
        display: preset(High),
        ..Default::default()
    };
    stored.display.window_mode = crate::shell::WindowMode::Windowed;
    stored.display.monitor = Some(1);
    stored.display.monitor_name = Some("right".into());
    stored.audio.music = 0.25;
    stored.game.insert("level".into(), 7.into());
    stored.save(KEY).unwrap();
    let raw =
        || -> serde_json::Value { serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap() };
    let mut before = raw();
    before["later"] = "field".into();
    before["display"]["quality"]["later"] = 5.into();
    before["display"]["later"] = 6.into();
    before["input"]["overrides"] = serde_json::json!({"bindings": {}, "deadzones": null});
    std::fs::write(&file, before.to_string()).unwrap();

    crash(start(&stored.display));
    let next = start(&stored.display);
    let fallback = next.fallback().unwrap();

    // Before the picture a game saves what it sees. The file keeps the player's quality.
    let mut live = Settings::load(KEY).unwrap();
    fallback.apply(&mut live.display);
    let session = WindowSession::open(KEY, &live.display, &live.display);
    session.borrow_mut().unproven = Some(fallback);
    live.audio.music = 0.5;
    live.save(KEY).unwrap();
    before["audio"]["music"] = 0.5.into();
    assert_eq!(raw(), before);
    assert_eq!(Settings::stored_quality(KEY), Profile::of(&stored.display));
    // Another choice of the player is saved at once.
    let mut other = live.clone();
    other.display.set_preset(Medium);
    other.save(KEY).unwrap();
    assert_eq!(Settings::load(KEY).unwrap().display.preset, Medium);
    std::fs::write(&file, before.to_string()).unwrap();
    drop(session);

    assert!(Settings::save_quality(KEY, &Settings::stored_quality(KEY), &fallback).unwrap());
    let after = raw();
    assert_eq!(after["display"]["preset"], "low");
    for field in ["preset", "quality", "render_scale"] {
        before["display"][field] = after["display"][field].clone();
    }
    assert_eq!(after["display"]["quality"]["later"], 5);
    assert_eq!(after, before, "something else changed");
    assert_eq!(Settings::load(KEY).unwrap().display, live.display);
}

#[test]
fn a_quality_of_the_video_page_comes_back_from_a_file_without_its_mark() {
    let _folder = Folder::new("video");
    let mut profile = Profile::of(&preset(High));
    profile.quality.scale_range = [0.5, 1.5];
    profile.render_scale = Some(1.25);
    profile.quality.ssgi = true;
    assert!(Settings::save_quality(KEY, &Settings::stored_quality(KEY), &profile).unwrap());
    assert_eq!(Settings::stored_quality(KEY), profile);
    Settings::load(KEY).unwrap().save(KEY).unwrap();
}

#[test]
fn a_game_that_loads_its_settings_again_still_gets_the_fallback() {
    let _folder = Folder::new("insist");
    crash(start(&preset(High)));
    let next = start(&preset(High));
    let mut display = preset(High);
    display.frame_cap = Some(73);
    next.insist(&mut display);
    assert_eq!((display.preset, display.frame_cap), (Low, Some(73)));
    // Its own choice stays.
    let mut display = preset(Medium);
    next.insist(&mut display);
    assert_eq!(display.preset, Medium);
    assert_eq!(next.message(&Profile::of(&display)), None);
}

#[test]
fn a_quality_saved_by_another_copy_stays() {
    let _folder = Folder::new("other-copy");
    let mut settings = Settings::default();
    settings.save(KEY).unwrap();
    let stored = Settings::stored_quality(KEY);
    settings.display.set_preset(Medium);
    settings.audio.music = 0.25;
    settings.save(KEY).unwrap();
    assert!(!Settings::save_quality(KEY, &stored, &Profile::of(&preset(Low))).unwrap());
    assert_eq!(Settings::load(KEY).unwrap().display.preset, Medium);
    assert_eq!(Settings::load(KEY).unwrap().audio.music, 0.25);
}

#[test]
fn a_refused_change_after_the_first_picture_leaves_the_mark() {
    let folder = Folder::new("refused");
    let mut refused = start(&preset(High));
    let _done = refused.presented(refused.base()).unwrap();
    refused.changing();
    refused.changed(false);
    crash(refused);
    assert_eq!(fallback_after(&preset(High)), Some(Low));
    // An applied one is not to blame on the stored quality.
    for mark in folder.marks() {
        std::fs::remove_file(mark).unwrap();
    }
    let mut applied = start(&preset(High));
    let _done = applied.presented(applied.base()).unwrap();
    applied.changing();
    applied.changed(true);
    crash(applied);
    assert_eq!(fallback_after(&preset(High)), None);
}

/// How a process ends, and whether the next start has to take it for a crash.
#[cfg(all(unix, not(any(target_os = "android", target_os = "ios"))))]
#[test]
fn a_process_the_system_ends_takes_its_mark_back_and_a_killed_one_does_not() {
    use std::{
        io::{BufRead, BufReader},
        os::unix::process::ExitStatusExt,
        process::{Command, Stdio},
        time::Duration,
    };
    const CHILD: &str = "AMPER_START_MARK_CHILD";
    let name = std::thread::current().name().unwrap().to_owned();
    if let Some(dir) = std::env::var_os(CHILD) {
        TEST_CONFIG.set(Some(dir.into()));
        // Whatever goes wrong here, neither process waits for ever.
        std::thread::spawn(|| {
            // wall-clock: hang guard if the parent fails to end this child
            std::thread::sleep(Duration::from_secs(30));
            std::process::abort();
        });
        // The tests may run under something that ignores a signal, which a child inherits.
        #[allow(unsafe_code)]
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // SAFETY: nothing else in this process handles signals.
            unsafe { libc::signal(signal, libc::SIG_DFL) };
        }
        let _start = start(&preset(High));
        eprintln!("marked");
        match std::env::var("AMPER_START_MARK_END").unwrap().as_str() {
            "exit" => std::process::exit(0),
            "fork" => {
                // A child of the game ends in the normal way, and then the game crashes.
                // SAFETY: the child only leaves, and this process waits for it.
                #[allow(unsafe_code)]
                unsafe {
                    let child = libc::fork();
                    if child == 0 {
                        libc::exit(0);
                    }
                    libc::waitpid(child, std::ptr::null_mut(), 0);
                }
                std::process::abort()
            }
            "chain" => {
                static EARLIER: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                extern "C" fn goes_on(signal: libc::c_int) {
                    let earlier = EARLIER.load(std::sync::atomic::Ordering::Relaxed);
                    // SAFETY: the engine's handler was installed before this one.
                    #[allow(unsafe_code)]
                    unsafe {
                        std::mem::transmute::<usize, extern "C" fn(libc::c_int)>(earlier)(signal);
                    }
                }
                // SAFETY: plain calls with valid arguments.
                #[allow(unsafe_code)]
                unsafe {
                    let handler = goes_on as extern "C" fn(libc::c_int) as usize;
                    let earlier = libc::signal(libc::SIGTERM, handler);
                    assert!(earlier != libc::SIG_DFL && earlier != libc::SIG_ERR);
                    EARLIER.store(earlier, std::sync::atomic::Ordering::Relaxed);
                    libc::raise(libc::SIGTERM);
                }
                std::process::abort()
            }
            "abort" => std::process::abort(),
            _ => loop {
                std::thread::park();
            },
        }
    }
    for (end, signal, failure) in [
        ("TERM", Some(libc::SIGTERM), false),
        ("INT", Some(libc::SIGINT), false),
        ("HUP", Some(libc::SIGHUP), false),
        ("exit", None, false),
        ("KILL", Some(libc::SIGKILL), true),
        ("abort", Some(libc::SIGABRT), true),
        // Neither a child made by fork nor a handler of the game that goes on ends the start.
        ("fork", Some(libc::SIGABRT), true),
        ("chain", Some(libc::SIGABRT), true),
    ] {
        let folder = Folder::new(&format!("process-{end}"));
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(CHILD, &folder.0)
            .env("AMPER_START_MARK_END", end)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        assert!(lines.any(|line| line.unwrap().contains("marked")));
        if end == end.to_uppercase() {
            // While it runs, its mark belongs to a running copy.
            assert_eq!(fallback_after(&preset(High)), None);
            let sent = Command::new("kill")
                .args([format!("-{end}"), child.id().to_string()])
                .status();
            assert!(sent.unwrap().success());
        }
        let mut status = None;
        for _ in 0..600 {
            status = child.try_wait().unwrap();
            if status.is_some() {
                break;
            }
            // wall-clock: poll backoff until the child exits, bounded by one minute
            std::thread::sleep(Duration::from_millis(100));
        }
        let Some(status) = status else {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("the process did not end after {end}");
        };
        assert_eq!(status.signal(), signal, "{end} did not end the process");
        assert_eq!(fallback_after(&preset(High)).is_some(), failure, "{end}");
    }
}
