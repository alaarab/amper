//! Export a game-owned, server-only Cargo binary from the current workspace.
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
};

const USAGE: &str = "amper export server [--package NAME] [--target x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu] [--out FILE]";

/// Build the requested server binary for a Linux target and stage it in the export directory.
///
/// # Errors
///
/// Reports invalid arguments, dependency checks, build failures and staging errors.
pub fn run(args: &[String]) -> Result<(), String> {
    let mut args = args.iter().map(String::as_str);
    if args.next() != Some("server") {
        return Err(USAGE.into());
    }
    let mut package = "amper_server";
    let mut target = match std::env::consts::ARCH {
        "aarch64" => "aarch64-unknown-linux-gnu",
        _ => "x86_64-unknown-linux-gnu",
    };
    let mut out = "dist/server";
    while let Some(flag) = args.next() {
        if flag == "--help" {
            println!("{USAGE}");
            return Ok(());
        }
        let value = args.next().ok_or(USAGE)?;
        match flag {
            "--package" => package = value,
            "--target"
                if matches!(
                    value,
                    "x86_64-unknown-linux-gnu" | "aarch64-unknown-linux-gnu"
                ) =>
            {
                target = value
            }
            "--out" => out = value,
            _ => return Err(USAGE.into()),
        }
    }
    build(package, target, Path::new(out)).map_err(|e| e.to_string())
}

fn build(package: &str, target: &str, out: &Path) -> std::io::Result<()> {
    use std::io::Error;
    let deps = Command::new("cargo")
        .args([
            "tree",
            "--locked",
            "--no-default-features",
            "--edges",
            "normal,build",
            "--prefix",
            "none",
            "--target",
            target,
            "-p",
            package,
        ])
        .stderr(Stdio::inherit())
        .output()?;
    if !deps.status.success() {
        return Err(Error::other("cannot inspect server dependencies"));
    }
    for name in String::from_utf8_lossy(&deps.stdout)
        .lines()
        .filter_map(|l| l.split_whitespace().next())
    {
        if client_dependency(name) {
            return Err(Error::other(format!(
                "{package} pulls in {name} for {target}. Disable client dependencies in the server package."
            )));
        }
    }
    let profile = super::release_profile(Path::new("."))?;
    eprintln!("Building {package} for {target} with Cargo profile {profile}");
    let mut child = Command::new("cargo")
        .args([
            "build",
            "--locked",
            "--profile",
            profile,
            "--no-default-features",
            "--target",
            target,
            "-p",
            package,
            "--bin",
            package,
            "--message-format=json-render-diagnostics",
        ])
        .env("CARGO_PROFILE_RELEASE_STRIP", "symbols")
        .stdout(Stdio::piped())
        .spawn()?;
    let mut artifact = None;
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let Ok(line) = line else { break };
        if let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line)
            && msg["reason"] == "compiler-artifact"
            && msg["target"]["name"] == package
            && let Some(path) = msg["executable"].as_str()
        {
            artifact = Some(path.to_owned());
        }
    }
    if !child.wait()?.success() {
        return Err(Error::other("server build failed"));
    }
    let src = artifact.ok_or_else(|| Error::other("missing server executable"))?;
    let dir = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    let bytes = std::fs::copy(src, tmp.path())?;
    tmp.persist(out)?;
    println!("{} ({target}, {bytes} bytes)", out.display());
    Ok(())
}

fn client_dependency(name: &str) -> bool {
    include_str!("../client-dependencies.txt")
        .lines()
        .any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(['-', '_']))
        })
}
#[cfg(test)]
mod tests {
    #[test]
    fn reject_client_dependencies() {
        for name in [
            "wgpu-core",
            "amper_client_core",
            "winit",
            "alsa-sys",
            "ash",
            "raw-window-handle",
        ] {
            assert!(super::client_dependency(name));
        }
        for name in ["amper_net", "amper_core", "ashley", "libm"] {
            assert!(!super::client_dependency(name));
        }
    }
}
