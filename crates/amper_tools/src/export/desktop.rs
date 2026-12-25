mod assets;
mod audio;
mod offline;
pub(crate) mod packs;
mod png_opt;
mod report;
mod textures;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    io::{self, Error},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(super) fn run(platform: &str, flags: &[String]) -> io::Result<()> {
    let mut out = PathBuf::from("build").join(platform);
    let mut from = None;
    let mut dxc = std::env::var_os("AMPER_DXC_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let mut assets = PathBuf::from("assets");
    let mut cargo = Command::new("cargo");
    cargo.args(["build", "--message-format=json-render-diagnostics"]);
    let mut args = flags.iter();
    let mut background = super::LAUNCH_BACKGROUND;
    let mut title = "Game";
    let mut icon = None;
    let mut explicit_target = false;
    let mut seen = BTreeSet::new();
    let mut excluded = BTreeSet::new();
    let mut options = assets::Options::default();
    while let Some(flag) = args.next() {
        if !seen.insert(flag)
            && flag != "--exclude-asset"
            && flag != "--texture"
            && flag != "--music"
        {
            return Err(Error::other(format!("duplicate {flag}")));
        }
        if flag == "--recompress-textures" {
            options.dense = true;
            continue;
        }
        if flag == "--recompress-packs" {
            options.recompress = true;
            continue;
        }
        if flag == "--optimize-png" {
            options.optimize_png = true;
            continue;
        }
        if flag == "--strip-buffer-gaps" {
            options.strip = true;
            continue;
        }
        if flag == "--compress-textures" {
            options.embedded = true;
            continue;
        }
        if flag == "--release" {
            continue;
        }
        if flag == "--no-default-features" {
            cargo.arg(flag);
            continue;
        }
        let value = args
            .next()
            .filter(|s| !s.is_empty() && !s.starts_with('-'))
            .ok_or_else(|| Error::other(format!("missing value for {flag}")))?;
        match flag.as_str() {
            "--launch-background" if platform == "web" => {
                background = super::launch_background(value)?
            }
            "--title" if platform == "web" => title = value,
            "--offline" if platform == "web" => icon = Some(offline::read_icon(Path::new(value))?),
            "--dxc" if platform == "windows" => dxc = Some(value.into()),
            "--exclude-asset" => {
                let path = PathBuf::from(value);
                if !path
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
                    || !excluded.insert(path)
                {
                    return Err(Error::other(format!(
                        "invalid or duplicate asset exclusion {value}"
                    )));
                }
            }
            "--audio-kbps" => {
                options.audio = Some(
                    value
                        .parse::<u32>()
                        .ok()
                        .and_then(|v| v.checked_mul(1000))
                        .and_then(std::num::NonZeroU32::new)
                        .ok_or_else(|| Error::other("expected a positive bitrate in kbps"))?,
                )
            }
            "--music" => {
                if !options.music.insert(value.into()) {
                    return Err(Error::other("duplicate music path"));
                }
            }
            "--texture" => options.add(value)?,
            "--assets" => assets = value.into(),
            "--out" => out = value.into(),
            "--from" => from = Some(PathBuf::from(value)),
            "--bin" | "--package" | "--features" => {
                cargo.args([flag, value]);
            }
            "--target" if target_matches(platform, value) => {
                cargo.args([flag, value]);
                explicit_target = true;
            }
            _ => {
                return Err(Error::other(format!(
                    "invalid {platform} option {flag} {value}"
                )));
            }
        }
    }
    if options.dense && !options.has_textures() {
        return Err(Error::other(
            "--recompress-textures requires --compress-textures or --texture",
        ));
    }
    if !options.music.is_empty() && options.audio.is_none() {
        return Err(Error::other("--music requires --audio-kbps"));
    }
    if from.is_some()
        && seen.iter().any(|arg| {
            !matches!(
                arg.as_str(),
                "--out"
                    | "--from"
                    | "--assets"
                    | "--exclude-asset"
                    | "--texture"
                    | "--compress-textures"
                    | "--strip-buffer-gaps"
                    | "--optimize-png"
                    | "--recompress-packs"
                    | "--recompress-textures"
                    | "--audio-kbps"
                    | "--music"
            )
        })
    {
        return Err(Error::other("--from cannot be combined with build flags"));
    }
    if from.is_none() {
        let profile = if seen.iter().any(|arg| arg.as_str() == "--release") {
            let profile = super::release_profile(Path::new("."))?;
            cargo.args(["--profile", profile]);
            profile
        } else {
            "dev"
        };
        eprintln!("Building {platform} with Cargo profile {profile}");
    }
    let site = platform == "web" && from.is_some();
    if options.enabled()
        || !excluded.is_empty()
        || seen.iter().any(|arg| arg.as_str() == "--assets")
    {
        if site {
            return Err(Error::other("prebuilt sites supply their own assets"));
        }
        if !assets.is_dir() {
            return Err(Error::other("--assets must name a directory"));
        }
    }
    let destination = validate_output(&out, from.as_deref(), &assets)?;
    let stage = tempfile::tempdir_in(destination.parent().unwrap())?;
    let out = stage.path().join("package");
    if platform == "web" {
        if let Some(site) = from {
            if !site.join("index.html").is_file() {
                return Err(Error::other("site needs index.html"));
            }
            copy_tree(&site, &out, Path::new(""), &mut excluded)?;
        } else {
            let _starter = starter_manifest(&mut cargo)?;
            cargo.args(["--target", "wasm32-unknown-unknown"]);
            for backend in ["webgpu", "webgl2"] {
                let mut command = Command::new("cargo");
                command.args(cargo.get_args()).args(["--features", backend]);
                web_rustflags(
                    &mut command,
                    backend,
                    std::env::var_os("CARGO_ENCODED_RUSTFLAGS"),
                    std::env::var_os("RUSTFLAGS"),
                );
                let wasm = build(&mut command)?;
                let dir = out.join(backend);
                fs::create_dir_all(&dir)?;
                if !Command::new("wasm-bindgen")
                    .args(["--target", "web", "--out-name", "game", "--out-dir"])
                    .arg(dir)
                    .arg(wasm)
                    .status()?
                    .success()
                {
                    return Err(Error::other("wasm-bindgen failed"));
                }
            }
            fs::write(
                out.join("game.js"),
                include_str!("../../../../scripts/web-launcher.js"),
            )?;
            fs::write(
                out.join("index.html"),
                web_page(background, title, icon.is_some()),
            )?;
        }
    } else {
        if !explicit_target && platform != std::env::consts::OS {
            cargo.args([
                "--target",
                match platform {
                    "linux" => "x86_64-unknown-linux-gnu",
                    "windows" => "x86_64-pc-windows-gnu",
                    _ => "aarch64-apple-darwin",
                },
            ]);
        }
        let binary = match from {
            Some(path) => path,
            None => build(&mut cargo)?,
        };
        fs::create_dir_all(&out)?;
        let dest = out.join(if platform == "windows" {
            "game.exe"
        } else {
            "game"
        });
        copy_file(&binary, &dest)?;
        if platform == "windows"
            && let Some(dir) = &dxc
        {
            copy_dxc(dir, &out)?;
        }
    }
    if !site && assets.is_dir() {
        copy_tree(&assets, &out.join("assets"), Path::new(""), &mut excluded)?;
        options.process(&out.join("assets"))?;
    }
    if let Some(path) = excluded.first() {
        return Err(Error::other(format!(
            "unmatched --exclude-asset {}",
            path.display()
        )));
    }
    // Reserve only this subtree for shipping game data.
    let tuning = Path::new("data/tuning");
    if tuning.is_symlink() || (tuning.exists() && Path::new("data").is_symlink()) {
        return Err(Error::other("data/tuning must be a local directory"));
    }
    if tuning.is_dir() {
        let destination = out.join(tuning);
        if destination.exists() {
            return Err(Error::other("site already supplies data/tuning"));
        }
        // --exclude-asset paths name asset files only; they are all matched above.
        copy_tree(tuning, &destination, Path::new(""), &mut BTreeSet::new())?;
    }
    if let Some(icon) = icon {
        offline::write(&out, title, background, &icon)?;
    } else if platform == "web" && !site {
        offline::retire(&out)?;
    }
    let marker = out.join(MARKER);
    if marker.try_exists()? {
        if fs::read_to_string(&marker).as_deref().ok() != Some(STAMP) {
            return Err(Error::other(
                "site conflicts with reserved .amper-export marker",
            ));
        }
    } else {
        fs::write(marker, STAMP)?;
    }
    // The old package is kept until the new one is completely written.
    let backup = stage.path().join("previous");
    // Cargo may have created a lockfile or populated its target directory
    // since preflight. Check again and verify the object we actually moved.
    let replaced = destination.try_exists()?;
    if replaced {
        check_package(&destination)?;
        fs::rename(&destination, &backup)?;
    }
    let publish = || {
        if replaced {
            check_package(&backup)?;
        }
        fs::rename(out, &destination)
    };
    if let Err(error) = publish() {
        if replaced && fs::rename(&backup, &destination).is_err() {
            let recovery = stage.keep();
            return Err(Error::other(format!(
                "could not publish export: {error}. Previous package saved in {}",
                recovery.display()
            )));
        }
        return Err(error);
    }
    if platform == "windows" {
        println!(
            "Windows D3D12 shader compiler: {}",
            if dxc.is_some() {
                "DXC"
            } else {
                "FXC. Use --dxc DIR for faster startup (see book/src/export-desktop.md)."
            }
        );
    }
    Ok(())
}

/// Adds the compiler flags one browser backend needs.
///
/// A standalone project does not inherit the engine checkout's web-sys
/// configuration (performance marks and WebTransport). The WebGPU build uses
/// SIMD. The launcher sends a browser without SIMD to the WebGL2 build, so that
/// build stays scalar even when the project turns SIMD on. The flags go last,
/// where they win over the project's own `target-feature`.
fn web_rustflags(
    command: &mut Command,
    backend: &str,
    encoded: Option<OsString>,
    plain: Option<OsString>,
) {
    let flags = [
        "--cfg=web_sys_unstable_apis",
        if backend == "webgpu" {
            // Relaxed SIMD results depend on the player's CPU.
            "-Ctarget-feature=+simd128,-relaxed-simd"
        } else {
            "-Ctarget-feature=-simd128"
        },
    ];
    // Cargo reads one source: either variable replaces every configured flag.
    // Without them, --config adds to the project's list.
    let (name, separator, mut value) = match (encoded, plain) {
        (Some(value), _) => ("CARGO_ENCODED_RUSTFLAGS", "\x1f", value),
        (None, Some(value)) => ("RUSTFLAGS", " ", value),
        (None, None) => {
            command
                .arg("--config")
                .arg(format!("target.wasm32-unknown-unknown.rustflags={flags:?}"));
            return;
        }
    };
    for flag in flags {
        if !value.is_empty() {
            value.push(separator);
        }
        value.push(flag);
    }
    command.env(name, value);
}

#[test]
fn web_builds_use_simd_only_for_webgpu() {
    let simd = "-Ctarget-feature=+simd128,-relaxed-simd";
    let scalar = "-Ctarget-feature=-simd128";
    let web_sys = "--cfg=web_sys_unstable_apis";
    for (backend, feature) in [("webgpu", simd), ("webgl2", scalar)] {
        let mut command = Command::new("cargo");
        web_rustflags(&mut command, backend, None, None);
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        let config =
            format!(r#"target.wasm32-unknown-unknown.rustflags=["{web_sys}", "{feature}"]"#);
        assert_eq!(args, ["--config", &config]);
        assert_eq!(command.get_envs().count(), 0);

        // Cargo prefers the encoded variable. Flags already set stay in front.
        for (encoded, plain, name, expected) in [
            (
                Some("-Cdebuginfo=1\x1f-Ctarget-feature=+relaxed-simd"),
                Some("ignored"),
                "CARGO_ENCODED_RUSTFLAGS",
                format!(
                    "-Cdebuginfo=1\x1f-Ctarget-feature=+relaxed-simd\x1f{web_sys}\x1f{feature}"
                ),
            ),
            (
                Some(""),
                None,
                "CARGO_ENCODED_RUSTFLAGS",
                format!("{web_sys}\x1f{feature}"),
            ),
            (
                None,
                Some("-Cdebuginfo=1"),
                "RUSTFLAGS",
                format!("-Cdebuginfo=1 {web_sys} {feature}"),
            ),
        ] {
            let mut command = Command::new("cargo");
            web_rustflags(
                &mut command,
                backend,
                encoded.map(Into::into),
                plain.map(Into::into),
            );
            let envs: Vec<_> = command.get_envs().collect();
            assert_eq!(envs, [(name.as_ref(), Some(expected.as_ref()))]);
            assert_eq!(command.get_args().count(), 0);
        }
    }
}

fn copy_dxc(dir: &Path, out: &Path) -> io::Result<()> {
    for name in ["dxcompiler.dll", "dxil.dll"] {
        let src = dir.join(name);
        if !src.is_file() {
            return Err(Error::other(format!("missing {}", src.display())));
        }
        copy_file(&src, &out.join(name))?;
    }
    for name in ["LICENSE-LLVM.txt", "LICENSE-MIT.txt", "LICENSE-MS.txt"] {
        if dir.join(name).is_file() {
            copy_file(&dir.join(name), &out.join(name))?;
        }
    }
    Ok(())
}

#[test]
fn dxc_package_requires_both_libraries() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let out = tempfile::tempdir()?;
    fs::write(dir.path().join("dxcompiler.dll"), b"compiler")?;
    assert!(copy_dxc(dir.path(), out.path()).is_err());
    fs::write(dir.path().join("dxil.dll"), b"validator")?;
    fs::write(dir.path().join("LICENSE-MS.txt"), b"terms")?;
    copy_dxc(dir.path(), out.path())?;
    for name in ["dxcompiler.dll", "dxil.dll", "LICENSE-MS.txt"] {
        assert_eq!(
            fs::read(dir.path().join(name))?,
            fs::read(out.path().join(name))?
        );
    }
    Ok(())
}

const MARKER: &str = ".amper-export";
const STAMP: &str = "Amper generated package v1\n";

fn validate_output(out: &Path, from: Option<&Path>, assets: &Path) -> io::Result<PathBuf> {
    let invalid = || {
        Error::other(
            "unsafe export destination: choose a separate empty folder or a previous Amper export",
        )
    };
    let out = std::path::absolute(out)?;
    let name = out.file_name().ok_or_else(invalid)?;
    if out.is_symlink() {
        return Err(invalid());
    }
    let parent = out.parent().ok_or_else(invalid)?;
    fs::create_dir_all(parent)?;
    let dest = parent.canonicalize()?.join(name);
    let project = Path::new(".").canonicalize()?;
    if project.starts_with(&dest)
        || ["assets", "data/tuning", "scenes", "src", ".git"]
            .iter()
            .any(|dir| dest.starts_with(project.join(dir)))
    {
        return Err(invalid());
    }
    for input in [Some(assets), from].into_iter().flatten() {
        if input.exists() {
            let source = input.canonicalize()?;
            if source.starts_with(&dest) || dest.starts_with(source) {
                return Err(invalid());
            }
        }
    }
    if dest.try_exists()? {
        check_package(&dest)?;
    }
    Ok(dest)
}

fn check_package(dest: &Path) -> io::Result<()> {
    let marker = dest.join(MARKER);
    if !dest.symlink_metadata()?.is_dir()
        || (fs::read_dir(dest)?.next().is_some()
            && (marker.is_symlink()
                || !marker.is_file()
                || fs::read_to_string(marker).as_deref().ok() != Some(STAMP)))
    {
        return Err(Error::other(
            "unsafe export destination: existing content does not belong to the exporter",
        ));
    }
    Ok(())
}

fn build(command: &mut Command) -> io::Result<PathBuf> {
    let result = command.stderr(Stdio::inherit()).output()?;
    if !result.status.success() {
        return Err(Error::other("Cargo build failed"));
    }
    let mut bins = result.stdout.split(|&b| b == b'\n').filter_map(|line| {
        let msg: serde_json::Value = serde_json::from_slice(line).ok()?;
        if msg["reason"] != "compiler-artifact" || msg["target"]["kind"][0] != "bin" {
            return None;
        }
        Some(PathBuf::from(msg["executable"].as_str()?))
    });
    let bin = bins
        .next()
        .ok_or_else(|| Error::other("no binary target found"))?;
    if bins.next().is_some() {
        return Err(Error::other("choose one executable with --bin"));
    }
    Ok(bin)
}

fn copy_file(src: &Path, dest: &Path) -> io::Result<()> {
    if !src.is_file()
        || dest.is_symlink()
        || (dest.exists() && src.canonicalize()? == dest.canonicalize()?)
    {
        return Err(Error::other("invalid export file or overlapping paths"));
    }
    fs::copy(src, dest)?;
    Ok(())
}

fn copy_tree(
    src: &Path,
    dest: &Path,
    relative: &Path,
    excluded: &mut BTreeSet<PathBuf>,
) -> io::Result<()> {
    fs::create_dir_all(dest)?;
    if dest.is_symlink()
        || dest.canonicalize()?.starts_with(src.canonicalize()?)
        || src.canonicalize()?.starts_with(dest.canonicalize()?)
    {
        return Err(Error::other("overlapping export directories"));
    }
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let relative = relative.join(entry.file_name());
        if excluded.remove(&relative) {
            continue;
        }
        let to = dest.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &to, &relative, excluded)?;
        } else if kind.is_file() {
            copy_file(&entry.path(), &to)?;
        } else {
            return Err(Error::other(
                "only regular files and directories can be exported",
            ));
        }
    }
    Ok(())
}

fn target_matches(platform: &str, triple: &str) -> bool {
    let mut parts = triple.split('-');
    let os = parts.nth(2);
    match platform {
        "linux" => os == Some("linux") && !parts.any(|part| part.starts_with("android")),
        "windows" => os == Some("windows"),
        "macos" => os == Some("darwin"),
        _ => false,
    }
}

#[test]
fn desktop_triples_exclude_mobile_targets() {
    assert!(target_matches("linux", "aarch64-unknown-linux-gnu"));
    assert!(!target_matches("linux", "aarch64-linux-android"));
    assert!(!target_matches("linux", "armv7-linux-androideabi"));
    assert!(target_matches("windows", "x86_64-pc-windows-msvc"));
    assert!(target_matches("macos", "aarch64-apple-darwin"));
}

/// Older editor starters pin WebGPU in a target dependency. Cargo features
/// are additive, so a second build cannot turn it off. Give Cargo a temporary
/// manifest pointing at the original sources and the same locked dependencies.
fn starter_manifest(cargo: &mut Command) -> io::Result<Option<tempfile::TempDir>> {
    if !Path::new("starter.json").is_file() {
        return Ok(None);
    }
    let manifest = fs::read_to_string("Cargo.toml")?;
    // New starters default to WebGPU for plain cargo build. Disable that
    // default when choosing a backend explicitly, since features add up.
    if manifest
        .lines()
        .any(|line| line.trim() == r#"default = ["webgpu"]"#)
        && !cargo.get_args().any(|arg| arg == "--no-default-features")
    {
        cargo.arg("--no-default-features");
    }
    let pinned = ", features = [\"webgpu\"]";
    if manifest.contains("[features]")
        || !manifest
            .lines()
            .any(|line| line.starts_with("amper_client = ") && line.contains(pinned))
    {
        return Ok(None);
    }
    let stage = tempfile::tempdir()?;
    let path = stage.path().join("Cargo.toml");
    let source = Path::new("src/main.rs").canonicalize()?;
    let relative = ".amper/crates/amper_client";
    let manifest = if manifest.contains(relative) {
        manifest.replace(
            &format!(r#""{relative}""#),
            &serde_json::to_string(&Path::new(relative).canonicalize()?)?,
        )
    } else {
        manifest
    };
    let manifest = format!(
        "{}\n[[bin]]\nname = \"starter\"\npath = {}\n\n[features]\nwebgpu = [\"amper_client/webgpu\"]\nwebgl2 = [\"amper_client/webgl2\"]\n",
        manifest.replace(pinned, ""),
        serde_json::to_string(&source)?
    );
    fs::write(&path, manifest)?;
    if Path::new("Cargo.lock").exists() {
        fs::copy("Cargo.lock", stage.path().join("Cargo.lock"))?;
    }
    cargo.arg("--manifest-path").arg(path);
    if std::env::var_os("CARGO_TARGET_DIR").is_none() {
        cargo.args(["--target-dir", "target"]);
    }
    Ok(Some(stage))
}

#[test]
fn export_excludes_only_explicit_asset_paths() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let assets = root.path().join("input");
    let binary = root.path().join("binary");
    let out = root.path().join("out");
    fs::write(&binary, "game")?;
    fs::create_dir_all(assets.join("source"))?;
    fs::create_dir_all(assets.join("music"))?;
    fs::write(assets.join("source/image.png"), "image")?;
    fs::write(assets.join("music/demo.ogg"), "demo")?;
    fs::write(assets.join("demo.ogg"), [0, 255])?;
    let export = |platform, paths: &[&str]| {
        let mut args = vec![
            "--from".to_owned(),
            binary.display().to_string(),
            "--out".into(),
            out.display().to_string(),
            "--assets".into(),
            assets.display().to_string(),
        ];
        for path in paths {
            args.extend(["--exclude-asset".into(), (*path).into()]);
        }
        run(platform, &args)
    };
    let packaged = out.join("assets");
    export("linux", &[])?;
    assert!(packaged.join("source/image.png").is_file());
    assert!(packaged.join("music/demo.ogg").is_file());
    export("windows", &["source", "music/demo.ogg"])?;
    assert!(!packaged.join("source").exists());
    assert!(!packaged.join("music/demo.ogg").exists());
    assert_eq!(fs::read(packaged.join("demo.ogg"))?, [0, 255]);
    for paths in [
        &["missing"][..],
        &["."],
        &["../binary"],
        &["/source"],
        &["source", "source"],
        &["source", "source/image.png"],
    ] {
        assert!(export("linux", paths).is_err());
        assert!(out.join("game.exe").is_file());
    }
    assert!(assets.join("source/image.png").is_file());
    assert!(export("web", &["source"]).is_err());
    Ok(())
}

fn web_page(background: &str, title: &str, offline: bool) -> String {
    let title = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let page =
    r#"<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover"><title>Game</title><style>html,body,canvas{background:#120f0e}body{margin:0}canvas{display:block;width:100vw;height:100dvh}</style><canvas id="amper" tabindex="0"></canvas><p id="status"></p><script type="module">import init from './game.js';await init();</script>"#
        .replace("#120f0e", background);
    let page = if offline {
        page.replace("<style>", offline::HEAD)
            .replace("await init();", offline::START)
    } else {
        page
    };
    page.replace("<title>Game<", &format!("<title>{title}<"))
}
#[test]
fn generated_page_uses_launch_background() {
    for color in [super::LAUNCH_BACKGROUND, "#427594"] {
        let page = web_page(color, "Game", false);
        assert!(page.contains(&format!("html,body,canvas{{background:{color}}}")));
    }
}
