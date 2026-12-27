use amper_crash::{Destination, Inbox, consent::Choice};
use std::{fs, path::PathBuf, process::Command, time::Duration};

fn setup(name: &str) -> (PathBuf, Inbox) {
    let dir = std::env::temp_dir().join(format!("amper-{}-{name}", std::process::id()));
    assert!(!dir.exists());
    let inbox = Inbox::open(&dir, &"a".repeat(64)).unwrap();
    (dir, inbox)
}
#[inline(never)]
fn forced_failure() {
    panic!("forced playtest failure")
}
#[test]
fn forced_crash() {
    if let Some(dir) = std::env::var_os("AMPER_TEST_PANIC") {
        Inbox::open(dir.as_ref(), &"a".repeat(64))
            .unwrap()
            .install();
        forced_failure();
    }
    let (dir, inbox) = setup("panic");
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "forced_crash"])
        .env("AMPER_TEST_PANIC", &dir)
        .output()
        .unwrap();
    assert!(!result.status.success());
    let report = fs::read_to_string(&inbox.pending().unwrap()[0]).unwrap();
    assert!(report.contains("reports::forced_failure"), "{report}");
    fs::remove_dir_all(dir).unwrap();
}
/// Windows ends a program that calls Rust's own abort at once, without asking a handler. An abort
/// in C or C++ code goes through one, as Rust's does elsewhere.
fn native_code_aborts() -> ! {
    #[cfg(windows)]
    #[allow(unsafe_code, reason = "the C library's abort")]
    {
        unsafe extern "C" {
            fn abort() -> !;
        }
        // SAFETY: it takes nothing and never returns.
        unsafe { abort() }
    }
    #[cfg(not(windows))]
    std::process::abort()
}
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
#[test]
fn native_abort() {
    if let Some(dir) = std::env::var_os("AMPER_TEST_ABORT") {
        let inbox = Inbox::open(dir.as_ref(), &"a".repeat(64)).unwrap();
        let _guard =
            amper_crash::native::attach(&inbox, env!("CARGO_BIN_EXE_amper-monitor").as_ref())
                .unwrap();
        native_code_aborts();
    }
    let (dir, inbox) = setup("abort");
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "native_abort"])
        .env("AMPER_TEST_ABORT", &dir)
        .output()
        .unwrap();
    assert!(!result.status.success());
    let files = inbox.pending().unwrap();
    assert_eq!(files.len(), 1, "{result:?}");
    assert!(fs::read(&files[0]).unwrap().starts_with(b"MDMP"));
    if std::env::var_os("AMPER_CHECK_SYMBOLS").is_some() {
        let exe = std::env::current_exe().unwrap();
        let archive = dir.join("symbols");
        let build = archive.join("a".repeat(64));
        fs::create_dir_all(&build).unwrap();
        let binary = build.join(exe.file_name().unwrap());
        fs::copy(&exe, &binary).unwrap();
        for path in [&binary, &files[0]] {
            assert!(
                Command::new("python3")
                    .arg("../../examples/crash-collector/symbolicate.py")
                    .arg(&archive)
                    .arg(path)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let trace = fs::read_to_string(files[0].with_extension("trace")).unwrap();
        assert!(trace.contains("reports::native_abort"), "{trace}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(windows)]
#[test]
fn rust_abort_ends_the_process_without_a_dump() {
    if let Some(dir) = std::env::var_os("AMPER_TEST_RUST_ABORT") {
        let inbox = Inbox::open(dir.as_ref(), &"a".repeat(64)).unwrap();
        let _guard =
            amper_crash::native::attach(&inbox, env!("CARGO_BIN_EXE_amper-monitor").as_ref())
                .unwrap();
        std::process::abort();
    }
    let (dir, inbox) = setup("rust-abort");
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "rust_abort_ends_the_process_without_a_dump"])
        .env("AMPER_TEST_RUST_ABORT", &dir)
        .output()
        .unwrap();
    // A failed setup would exit through the test harness with an ordinary failure.
    assert!(
        result.status.code().is_some_and(|code| code < 0),
        "{result:?}"
    );
    assert!(inbox.pending().unwrap().is_empty(), "{result:?}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn private_until_approved() {
    let (dir, inbox) = setup("private");
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let dest = Destination::new(&format!("http://{}/reports", server.server_addr())).unwrap();
    let path = dir.join(format!("{}-1-2-3.panic", "a".repeat(64)));
    fs::write(&path, "local").unwrap();
    inbox.decide(&path, Choice::Later, None).unwrap();
    dest.telemetry(&inbox, false, Some("launch")).unwrap();
    dest.telemetry(&inbox, true, Some("level")).unwrap();
    assert_eq!(dest.flush(&inbox, false).unwrap(), 0);
    assert!(
        server
            .recv_timeout(Duration::from_millis(50))
            .unwrap()
            .is_none()
    );
    inbox.decide(&path, Choice::Delete, None).unwrap();
    assert!(!path.exists());
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn retry_after_restart() {
    let (dir, inbox) = setup("retry");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let dest = Destination::new(&format!("http://{addr}/reports")).unwrap();
    let path = dir.join(format!("{}-1-2-3.panic", "a".repeat(64)));
    fs::write(&path, "trace").unwrap();
    inbox.decide(&path, Choice::Send, Some(&dest)).unwrap();
    assert!(dest.flush(&inbox, false).is_err());
    let reopened = Inbox::open(&dir, &"b".repeat(64)).unwrap();
    let server = tiny_http::Server::http(addr).unwrap();
    let worker = std::thread::spawn(move || {
        let mut req = server
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let mut body = String::new();
        req.as_reader().read_to_string(&mut body).unwrap();
        assert_eq!(body, "trace");
        req.respond(tiny_http::Response::empty(201)).unwrap();
    });
    assert_eq!(dest.flush(&reopened, false).unwrap(), 1);
    worker.join().unwrap();
    assert_eq!(dest.flush(&reopened, false).unwrap(), 0);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn withdrawal_covers_previous_endpoints() {
    let (dir, inbox) = setup("withdraw");
    let old = Destination::new("https://one.invalid/reports").unwrap();
    let new = Destination::new("https://two.invalid/reports").unwrap();
    old.telemetry(&inbox, true, Some("opened")).unwrap();
    new.telemetry(&inbox, false, None).unwrap();
    let path = dir.join(format!("{}-1-2-3.dmp", "a".repeat(64)));
    fs::write(&path, "private").unwrap();
    fs::write(path.with_extension("trace"), "derived").unwrap();
    inbox.decide(&path, Choice::Send, Some(&old)).unwrap();
    assert!(!path.with_extension("trace").exists());
    assert_eq!(inbox.withdraw().unwrap(), 1);
    assert_eq!(old.flush(&inbox, true).unwrap(), 0);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn replacement_after_approval_is_not_sent() {
    let (dir, inbox) = setup("replace");
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let destination =
        Destination::new(&format!("http://{}/reports", server.server_addr())).unwrap();
    let path = dir.join(format!("{}-1-2-3.panic", "a".repeat(64)));
    fs::write(&path, "approved").unwrap();
    inbox
        .decide(&path, Choice::Send, Some(&destination))
        .unwrap();
    let queue = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    let queued = fs::read_dir(queue).unwrap().next().unwrap().unwrap().path();
    fs::write(queued, "replaced").unwrap();
    assert!(destination.flush(&inbox, false).is_err());
    assert!(
        server
            .recv_timeout(Duration::from_millis(50))
            .unwrap()
            .is_none()
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_review_goes_on_when_a_report_was_decided_elsewhere() {
    use amper_crash::consent::Review;
    let (dir, inbox) = setup("two-reviews");
    let report = |n: u32| dir.join(format!("{}-1-2-{n}.panic", "a".repeat(64)));
    for n in [1, 2] {
        fs::write(report(n), "trace").unwrap();
    }
    let mut review = Review::new(&inbox, None).unwrap();
    // The other copy of the game shows the same report first.
    inbox.decide(&report(2), Choice::Delete, None).unwrap();
    let ctx = egui::Context::default();
    let mut done = false;
    for frame in 0..8 {
        let mut input = egui::RawInput::default();
        // Escape means later.
        if frame % 2 == 1 {
            input.events.push(egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
        let _ = ctx.run(input, |ctx| done = review.show(ctx, &inbox).unwrap());
    }
    assert!(done);
    // As files, because Windows has several names for one folder.
    let left = inbox.pending().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].file_name(), report(1).file_name());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_report_is_found_by_another_name_of_its_folder() {
    let (dir, inbox) = setup("names");
    let name = format!("{}-1-2-3.panic", "a".repeat(64));
    fs::write(dir.join(&name), "trace").unwrap();
    fs::create_dir(dir.join("other")).unwrap();
    let elsewhere = dir.join("other").join(&name);
    fs::write(&elsewhere, "trace").unwrap();
    assert!(inbox.decide(&elsewhere, Choice::Delete, None).is_err());
    let around = dir.join("other").join("..").join(&name);
    inbox.decide(&around, Choice::Delete, None).unwrap();
    assert!(inbox.pending().unwrap().is_empty() && elsewhere.exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_report_whose_trace_cannot_be_deleted_stays_to_be_asked_about() {
    let (dir, inbox) = setup("trace");
    let report = dir.join(format!("{}-1-2-3.dmp", "a".repeat(64)));
    fs::write(&report, "dump").unwrap();
    // A directory cannot be deleted as a file.
    let trace = report.with_extension("trace");
    fs::create_dir(&trace).unwrap();
    assert!(inbox.decide(&report, Choice::Delete, None).is_err());
    assert!(report.exists());
    fs::remove_dir(&trace).unwrap();
    inbox.decide(&report, Choice::Delete, None).unwrap();
    assert!(!report.exists());
    fs::remove_dir_all(dir).unwrap();
}
