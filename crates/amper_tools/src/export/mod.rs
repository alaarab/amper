#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod desktop;
mod ios;
mod server;

use std::path::Path;

fn release_profile(dir: &Path) -> std::io::Result<&'static str> {
    let output = std::process::Command::new("cargo")
        .current_dir(dir)
        .args(["locate-project", "--workspace", "--message-format", "plain"])
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    let path = String::from_utf8(output.stdout).map_err(std::io::Error::other)?;
    let doc = toml_edit::Document::parse(std::fs::read_to_string(path.trim_end())?)
        .map_err(std::io::Error::other)?;
    Ok(
        if doc.get("profile").and_then(|p| p.get("shipping")).is_some() {
            "shipping"
        } else {
            "release"
        },
    )
}

#[test]
fn export_uses_workspace_profile_from_member() {
    let root = tempfile::tempdir().unwrap();
    let member = root.path().join("game");
    std::fs::create_dir_all(member.join("src")).unwrap();
    std::fs::write(member.join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(
        member.join("Cargo.toml"),
        "[package]\nname='game'\nversion='0.1.0'",
    )
    .unwrap();
    for (extra, expected) in [
        ("# [profile.shipping]", "release"),
        ("[profile.shipping]\ninherits='release'", "shipping"),
    ] {
        std::fs::write(
            root.path().join("Cargo.toml"),
            format!("[workspace]\nmembers=['game']\n{extra}"),
        )
        .unwrap();
        assert_eq!(release_profile(&member).unwrap(), expected);
    }
}

const LAUNCH_BACKGROUND: &str = "#120f0e";

fn launch_background(value: &str) -> std::io::Result<&str> {
    if value.len() == 7
        && value.starts_with('#')
        && value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
    {
        Ok(value)
    } else {
        Err(std::io::Error::other(
            "expected a launch background of the form #RRGGBB",
        ))
    }
}

#[test]
fn validate_launch_background() {
    assert_eq!(launch_background(LAUNCH_BACKGROUND).unwrap(), "#120f0e");
    assert!(launch_background("#01AcFe").is_ok());
    for invalid in ["black", "#123", "#112233;", "#11223g"] {
        assert!(launch_background(invalid).is_err());
    }
}

const USAGE: &str = "usage: amper export <linux|windows|macos|web> [--release] [--out DIR] [--assets DIR] [--exclude-asset PATH]... [--audio-kbps N] [--music PATH]... [--recompress-packs] [--strip-buffer-gaps] [--optimize-png] [--compress-textures] [--recompress-textures] [--texture color|data|normal:PATH]... [--package NAME] [--bin NAME] [--features LIST] [--target TRIPLE] [--from BINARY_OR_SITE] [--dxc DIR (Windows only, defaults to AMPER_DXC_DIR)] [--title TEXT (web only)] [--offline ICON.png (web only)]\n       amper export ios [--release] [--out DIR] [--launch-background COLOR]\n--launch-background sets the generated web or iOS launch color (#RRGGBB, default #120f0e).\n--title names the generated web page. --offline makes it installable and playable without a connection. It takes a 512 by 512 PNG icon.\n--exclude-asset skips an exact file or directory relative to the asset root. Repeat for distinct paths. Unmatched paths fail. Unavailable for web --from.\niOS export is experimental. Unverified steps include XcodeGen generation, linking, simulator boot, install and launch, device signing and launch, Metal rendering, rotation, safe areas, touch, suspend and resume, audio, version and orientation settings, archive creation and validation.";

pub fn run(args: &[String]) -> Result<(), String> {
    if args.first().map(String::as_str) == Some("server") {
        return server::run(args);
    }
    if matches!(args, [flag] | [_, flag] if flag == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let (platform, flags) = args.split_first().ok_or(USAGE)?;
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(platform.as_str(), "linux" | "windows" | "macos" | "web") {
        return desktop::run(platform, flags).map_err(|e| format!("export {platform}: {e}"));
    }
    let mut background = None;
    let mut release = false;
    let mut out = None;
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--launch-background" if background.is_none() => {
                background =
                    Some(launch_background(flags.next().ok_or(USAGE)?).map_err(|e| e.to_string())?)
            }
            "--release" if !release => release = true,
            "--out" if out.is_none() => {
                let path = flags
                    .next()
                    .filter(|s| !s.is_empty() && !s.starts_with('-'))
                    .ok_or(USAGE)?;
                out = Some(Path::new(path));
            }
            _ => return Err(format!("unexpected export argument {flag}\n{USAGE}")),
        }
    }
    match platform.as_str() {
        "ios" => ios::generate(
            Path::new("."),
            out.unwrap_or(Path::new("build/ios")),
            release,
            background.unwrap_or(LAUNCH_BACKGROUND),
        )
        .map_err(|e| format!("export ios: {e}")),
        _ => Err(format!("unknown export platform {platform}\n{USAGE}")),
    }
}

#[test]
fn rejects_bad_export_arguments() {
    for line in [
        "",
        "unknown",
        "ios --out",
        "ios --out --release",
        "ios --release --release",
        "ios --out a --out b",
        "ios -v",
    ] {
        assert!(
            run(&line
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>())
            .is_err(),
            "{line}"
        );
    }
}
