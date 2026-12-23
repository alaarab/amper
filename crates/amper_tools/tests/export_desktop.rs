#[path = "../src/export/process.rs"]
mod process;
use std::{fs, process::Command};

#[test]
fn bundled_exporter_packages_desktop_and_web() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::create_dir(dir.join("assets")).unwrap();
    fs::write(dir.join("assets/data"), "level").unwrap();
    fs::create_dir_all(dir.join("data/tuning")).unwrap();
    fs::write(dir.join("data/tuning/units.json"), "{}").unwrap();
    fs::write(dir.join("data/private"), "local").unwrap();
    for (target, file) in [
        ("linux", "game"),
        ("windows", "game.exe"),
        ("macos", "game"),
        ("web", "index.html"),
    ] {
        let source = if target == "web" { "site" } else { "binary" };
        if target == "web" {
            fs::create_dir(dir.join(source)).unwrap();
            fs::write(dir.join("site/index.html"), "game").unwrap();
        } else {
            fs::write(dir.join(source), "game").unwrap();
        }
        let mut job = process::start(
            dir,
            target,
            &format!("--from {source} --out '{target} build'"),
            env!("CARGO_BIN_EXE_amper").into(),
        )
        .unwrap();
        let message = (0..6000)
            .find_map(|_| {
                // wall-clock: poll backoff for the editor job under a 60 second hang guard.
                std::thread::sleep(std::time::Duration::from_millis(10));
                job.poll().unwrap()
            })
            .expect("export timed out after 60 seconds");
        assert_eq!(message, "Export complete");
        let web = target == "web";
        let target = format!("{target} build");
        assert_eq!(fs::read(dir.join(&target).join(file)).unwrap(), b"game");
        assert_eq!(
            fs::read(dir.join(&target).join("data/tuning/units.json")).unwrap(),
            b"{}"
        );
        assert!(!dir.join(&target).join("data/private").exists());
        if web {
            assert!(!dir.join(&target).join("assets").exists());
            continue;
        }
        assert_eq!(
            fs::read(dir.join(&target).join("assets/data")).unwrap(),
            b"level"
        );
    }
}

#[test]
fn bundled_exporter_builds_current_project() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("Cargo.toml"),"[workspace]\n[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n[features]\nwebgpu=[]\nwebgl2=[]\n").unwrap();
    fs::write(dir.join("src/main.rs"), "fn main(){println!(\"ready\");}").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_amper"))
        .current_dir(dir)
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .args(["export", std::env::consts::OS, "--out", "my build"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let output = Command::new(
        dir.join("my build")
            .join(format!("game{}", std::env::consts::EXE_SUFFIX)),
    )
    .output()
    .unwrap();
    assert_eq!(output.stdout, b"ready\n");
}

#[test]
#[ignore = "requires wasm32-unknown-unknown and wasm-bindgen CLI"]
fn bundled_web_export_builds_both_backends() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        r#"[workspace]
[package]
name="browser"
version="0.1.0"
edition="2024"
[dependencies]
wasm-bindgen="=0.2.130"
[features]
webgpu=[]
webgl2=[]
"#,
    )
    .unwrap();
    fs::write(
        dir.join("src/main.rs"),
        r#"
#[cfg(all(feature="webgpu",feature="webgl2"))]
compile_error!("backends must be built separately");
#[cfg(all(feature="webgpu",not(target_feature="simd128")))]
compile_error!("the WebGPU build must use SIMD");
#[cfg(all(feature="webgl2",target_feature="simd128"))]
compile_error!("browsers without SIMD need a scalar WebGL2 build");
#[cfg(target_feature="relaxed-simd")]
compile_error!("relaxed SIMD results differ between CPUs");
#[cfg(not(web_sys_unstable_apis))]
compile_error!("missing web-sys flag");
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn ready()->bool {true}
fn main() {}
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_amper"))
        .current_dir(dir)
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .args(["export", "web"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for file in [
        "index.html",
        "game.js",
        "webgpu/game_bg.wasm",
        "webgl2/game_bg.wasm",
        "webgpu/game.js",
        "webgl2/game.js",
    ] {
        assert!(dir.join("build/web").join(file).is_file(), "{file}");
    }
}

#[cfg(feature = "editor")] // Uses `amper new`.
#[test]
#[ignore = "builds the full starter twice with wasm32-unknown-unknown and wasm-bindgen CLI"]
fn new_project_web_export() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let cli = env!("CARGO_BIN_EXE_amper");
    let create = Command::new(cli)
        .current_dir(dir)
        .env("XDG_CONFIG_HOME", dir)
        .env(
            "AMPER_ENGINE",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
        )
        .args(["new", "Example"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "{}",
        String::from_utf8_lossy(&create.stderr)
    );
    let game = dir.join("Example");
    let original = fs::read(game.join("Cargo.toml")).unwrap();
    let export = Command::new(cli)
        .current_dir(&game)
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .args(["export", "web"])
        .output()
        .unwrap();
    assert!(
        export.status.success(),
        "{}",
        String::from_utf8_lossy(&export.stderr)
    );
    assert_eq!(fs::read(game.join("Cargo.toml")).unwrap(), original);
    for backend in ["webgpu", "webgl2"] {
        let wasm = game.join("build/web").join(backend).join("game_bg.wasm");
        assert!(wasm.metadata().unwrap().len() > 1024);
    }
}

#[test]
fn overlapping_output_preserves_project_files() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::create_dir(dir.join("assets")).unwrap();
    fs::write(dir.join("binary"), "replacement").unwrap();
    fs::write(dir.join("game"), "authored").unwrap();
    fs::write(dir.join("index.html"), "original launcher").unwrap();
    for args in [
        vec!["linux", "--from", "binary", "--out", "."],
        vec!["web", "--out", "."],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_amper"))
            .current_dir(dir)
            .arg("export")
            .args(args)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert_eq!(fs::read(dir.join("game")).unwrap(), b"authored");
        assert_eq!(
            fs::read(dir.join("index.html")).unwrap(),
            b"original launcher"
        );
        assert!(String::from_utf8_lossy(&result.stderr).contains("unsafe export"));
    }
}

#[test]
fn repeat_export_removes_stale_assets_and_protects_unrelated_directories() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::create_dir(dir.join("assets")).unwrap();
    fs::write(dir.join("assets/removed"), "old").unwrap();
    fs::write(dir.join("binary"), "game").unwrap();
    let export = |out: &str| {
        Command::new(env!("CARGO_BIN_EXE_amper"))
            .current_dir(dir)
            .args(["export", "linux", "--from", "binary", "--out", out])
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(export("dist"));
    assert!(dir.join("dist/assets/removed").is_file());
    fs::remove_file(dir.join("assets/removed")).unwrap();
    assert!(export("dist"));
    assert!(!dir.join("dist/assets/removed").exists());
    fs::create_dir(dir.join("authored")).unwrap();
    fs::write(dir.join("authored/game"), "keep").unwrap();
    assert!(!export("authored"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("authored"), dir.join("link")).unwrap();
        assert!(!export("link"));
    }
    assert_eq!(fs::read(dir.join("authored/game")).unwrap(), b"keep");
}

#[test]
fn release_export_reports_and_builds_the_selected_profile() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("src/main.rs"), "fn main(){}").unwrap();
    for (extra, profile) in [
        ("", "release"),
        ("[profile.shipping]\ninherits='release'", "shipping"),
    ] {
        fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[workspace]\n[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n{extra}"
            ),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_amper"))
            .current_dir(dir)
            .env("CARGO_TARGET_DIR", dir.join("target"))
            .args([
                "export",
                std::env::consts::OS,
                "--release",
                "--out",
                profile,
            ])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        assert!(log.contains(&format!("Cargo profile {profile}")));
        assert!(
            dir.join("target")
                .join(profile)
                .join(format!("fixture{}", std::env::consts::EXE_SUFFIX))
                .is_file()
        );
    }
}

#[test]
fn cargo_outputs_created_during_export_are_preserved() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\n[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    fs::write(dir.join("src/main.rs"), "fn main(){}").unwrap();
    for out in ["Cargo.lock", "artifacts"] {
        let result = Command::new(env!("CARGO_BIN_EXE_amper"))
            .current_dir(dir)
            .env(
                "CARGO_TARGET_DIR",
                dir.join(if out == "Cargo.lock" {
                    "first"
                } else {
                    "artifacts"
                }),
            )
            .args(["export", std::env::consts::OS, "--out", out])
            .output()
            .unwrap();
        assert!(!result.status.success(), "{out} was replaced");
        assert!(dir.join("Cargo.lock").is_file());
        if out == "artifacts" {
            assert!(dir.join("artifacts/debug").is_dir());
        }
    }
}

#[test]
fn prebuilt_site_owns_assets() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::create_dir_all(dir.join("site/assets/maps")).unwrap();
    fs::create_dir(dir.join("assets")).unwrap();
    for (path, bytes) in [
        ("site/index.html", "game"),
        ("site/assets/maps/world", "cooked"),
        ("site/assets/data", "release"),
        ("assets/data", "dev"),
        ("assets/source", "private"),
        ("assets/maps", "file"),
    ] {
        fs::write(dir.join(path), bytes).unwrap();
    }
    assert!(
        Command::new(env!("CARGO_BIN_EXE_amper"))
            .current_dir(dir)
            .args(["export", "web", "--from", "site"])
            .status()
            .unwrap()
            .success()
    );
    let out = dir.join("build/web/assets");
    assert_eq!(fs::read(out.join("maps/world")).unwrap(), b"cooked");
    assert_eq!(fs::read(out.join("data")).unwrap(), b"release");
    assert!(!out.join("source").exists());

    fs::write(dir.join("site/.amper-export"), "site metadata").unwrap();
    fs::write(dir.join("site/assets/data"), "changed").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_amper"))
        .current_dir(dir)
        .args(["export", "web", "--from", "site"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains(".amper-export"));
    assert_eq!(fs::read(out.join("data")).unwrap(), b"release");
}

#[test]
fn workspace_assets_follow_explicit_root() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers=['one','two']\nresolver='3'",
    )
    .unwrap();
    for name in ["one", "two"] {
        let package = dir.join(name);
        fs::create_dir_all(package.join("src")).unwrap();
        fs::create_dir(package.join("assets")).unwrap();
        fs::write(package.join("assets/data"), name).unwrap();
        fs::write(
            package.join("Cargo.toml"),
            format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'"),
        )
        .unwrap();
        fs::write(package.join("src/main.rs"), "fn main(){}").unwrap();
    }
    assert!(
        Command::new(env!("CARGO_BIN_EXE_amper"))
            .current_dir(dir)
            .env("CARGO_TARGET_DIR", dir.join("target"))
            .args([
                "export",
                std::env::consts::OS,
                "--package",
                "two",
                "--assets",
                "two/assets",
                "--out",
                "package"
            ])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(fs::read(dir.join("package/assets/data")).unwrap(), b"two");
}
