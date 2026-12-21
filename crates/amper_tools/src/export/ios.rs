use std::{fs, io, path::Path, process::Command};

use serde_json::Value;

// Keep paths relative so the checkout and generated files can move to the Mac together.
fn relative(root: &Path, out: &Path) -> io::Result<String> {
    let base = out
        .ancestors()
        .find(|p| root.starts_with(p))
        .ok_or_else(|| io::Error::other("output must be on the project drive"))?;
    let mut path = std::path::PathBuf::from(".");
    for _ in out.strip_prefix(base).unwrap().components() {
        path.push("..");
    }
    path.push(root.strip_prefix(base).unwrap());
    path.to_str()
        .filter(|p| !p.contains(['\n', '\r']))
        .map(|s| s.replace(std::path::MAIN_SEPARATOR, "/"))
        .ok_or_else(|| io::Error::other("use a UTF-8 project path without newlines"))
}

fn target(root: &Path) -> io::Result<(&'static str, String)> {
    if root
        .join("crates/amper_client/examples/hello_window.rs")
        .is_file()
    {
        return Ok(("example", "hello_window".into()));
    }
    let output = Command::new("cargo")
        .current_dir(root)
        .args(["metadata", "--format-version=1", "--no-deps"])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    let metadata: Value = serde_json::from_slice(&output.stdout)?;
    let manifest = root.join("Cargo.toml");
    let pkg = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|pkg| pkg["manifest_path"].as_str() == manifest.to_str())
        .ok_or_else(|| io::Error::other("run from the game package directory"))?;
    let mut bins = pkg["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["kind"][0] == "bin")
        .filter_map(|t| t["name"].as_str());
    let name = pkg["default_run"]
        .as_str()
        .or_else(|| {
            let first = bins.next()?;
            bins.next().is_none().then_some(first)
        })
        .ok_or_else(|| {
            io::Error::other("provide one game binary or set package.default-run in Cargo.toml")
        })?;
    Ok(("bin", name.to_owned()))
}

pub(super) fn generate(root: &Path, out: &Path, release: bool, background: &str) -> io::Result<()> {
    let root = root.canonicalize()?;
    let (kind, name) = target(&root)?;
    fs::create_dir_all(out)?;
    let dir = out.canonicalize()?;
    if dir.starts_with(root.join("assets")) {
        return Err(io::Error::other(
            "choose an output directory outside assets",
        ));
    }
    let config = if release { "Release" } else { "Debug" };
    let spec = include_str!("ios.yml").replace("@CONFIG@", config);
    let settings = format!("{}\n{kind}\n{name}\n", relative(&root, &dir)?);
    let build = include_str!("ios.sh").replace("@PROFILE@", super::release_profile(&root)?);
    let mut color: Value = serde_json::from_str(include_str!(
        "Launch.xcassets/LaunchBackground.colorset/Contents.json"
    ))?;
    let hex = super::launch_background(background)?.to_ascii_uppercase();
    for (index, channel) in ["red", "green", "blue"].into_iter().enumerate() {
        let start = 1 + index * 2;
        color["colors"][0]["color"]["components"][channel] =
            Value::String(format!("0x{}", &hex[start..start + 2]));
    }
    let color = serde_json::to_string_pretty(&color)?;
    let files = [
        (
            "Launch.xcassets/Contents.json",
            include_str!("Launch.xcassets/Contents.json"),
        ),
        (
            "Launch.xcassets/LaunchBackground.colorset/Contents.json",
            color.as_str(),
        ),
        ("project.yml", spec.as_str()),
        ("build.sh", build.as_str()),
        ("game.txt", &settings),
    ];
    let generated = dir.join(".amper-ios");
    let ours = fs::read_to_string(&generated).is_ok_and(|s| s == "amper export ios\n");
    let overrides = dir.join("Game.xcconfig");
    if overrides.is_symlink() || (overrides.exists() && (!ours || !overrides.is_file())) {
        return Err(io::Error::other("expected an exported Game.xcconfig"));
    }
    let catalogs = [
        "Launch.xcassets",
        "Launch.xcassets/LaunchBackground.colorset",
    ];
    for catalog in catalogs {
        let path = dir.join(catalog);
        if path.is_symlink() || (path.exists() && (!ours || !path.is_dir())) {
            return Err(io::Error::other("expected an exported launch catalog"));
        }
    }
    for (file, _) in files {
        let path = dir.join(file);
        if path.is_symlink() || (path.exists() && (!ours || !path.is_file())) {
            return Err(io::Error::other(format!(
                "refusing to replace {}",
                path.display()
            )));
        }
    }
    if !ours {
        use std::io::Write;
        fs::File::create_new(generated)?.write_all(b"amper export ios\n")?;
    }
    if !overrides.exists() {
        fs::write(overrides, include_str!("ios.xcconfig"))?;
    }
    for catalog in catalogs {
        fs::create_dir_all(dir.join(catalog))?;
    }
    for (file, data) in files {
        fs::write(dir.join(file), data)?;
    }
    println!(
        "Experimental iOS export. Wrote {} ({config}). On macOS run xcodegen generate in that directory.",
        out.join("project.yml").display()
    );
    Ok(())
}

#[test]
fn exports_portable_game_and_switches_scheme() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("my game");
    let out = temp.path().join("ios build");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\n[package]\nname='demo'\nversion='1.0.0'\n[profile.shipping]\ninherits='release'\n",
    )
    .unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
    fs::create_dir_all(&out).unwrap();
    let existing = out.join("build.sh");
    fs::write(&existing, "original").unwrap();
    assert!(generate(&root, &out, false, super::LAUNCH_BACKGROUND).is_err());
    assert_eq!(fs::read_to_string(&existing).unwrap(), "original");
    assert!(!out.join("project.yml").exists());
    fs::remove_file(&existing).unwrap();
    for (release, config) in [(false, "Debug"), (true, "Release")] {
        generate(
            &root,
            &out,
            release,
            if release {
                "#AbCdef"
            } else {
                super::LAUNCH_BACKGROUND
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(out.join("game.txt")).unwrap(),
            "./../my game\nbin\ndemo\n"
        );
        assert!(
            fs::read_to_string(&existing)
                .unwrap()
                .contains("profile=shipping")
        );
        let overrides = out.join("Game.xcconfig");
        let custom = "AMPER_BUNDLE_ID = com.example.demo\nMARKETING_VERSION = 2.3\nCURRENT_PROJECT_VERSION = 42\nINFOPLIST_KEY_UISupportedInterfaceOrientations = UIInterfaceOrientationPortrait";
        if release {
            assert_eq!(fs::read_to_string(overrides).unwrap(), custom);
        } else {
            fs::write(overrides, custom).unwrap();
        }
        let spec = fs::read_to_string(out.join("project.yml")).unwrap();
        assert!(spec.contains(&format!("config: {config}")));
        assert!(spec.contains("build.sh"));
        assert!(spec.contains("UIColorName: LaunchBackground"));
        let color: Value = serde_json::from_slice(
            &fs::read(out.join("Launch.xcassets/LaunchBackground.colorset/Contents.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            color["colors"][0]["color"]["components"]["red"],
            if release { "0xAB" } else { "0x12" }
        );
        let target = spec.split_once("targets:").unwrap().1;
        for key in [
            "MARKETING_VERSION",
            "CURRENT_PROJECT_VERSION",
            "INFOPLIST_KEY_UISupportedInterfaceOrientations",
        ] {
            assert!(spec.contains(key) && !target.contains(key));
        }
        assert!(
            Command::new("sh")
                .arg("-n")
                .arg(out.join("build.sh"))
                .status()
                .unwrap()
                .success()
        );
    }
}

#[cfg(unix)]
#[test]
fn xcode_build_matrix() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("build.sh"),
        include_str!("ios.sh").replace("@PROFILE@", "release"),
    )
    .unwrap();
    assert!(
        Command::new("bash")
            .current_dir(temp.path())
            .args(["-c", include_str!("test-ios.sh")])
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn ios_usage_warns_before_export() {
    let usage = super::run(&["ios".into(), "--unknown".into()]).unwrap_err();
    for step in [
        "experimental",
        "XcodeGen",
        "link",
        "simulator",
        "sign",
        "archive",
    ] {
        assert!(usage.contains(step), "{usage}");
    }
}
