//! `amper third-party`: the registry crates in `Cargo.lock` and their licences, as `docs/third-party-crates.md`.

use std::{collections::BTreeMap, fmt::Write, fs, path::Path, process::Command};

const LIST: &str = "docs/third-party-crates.md";

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let check = match args {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => return Err("usage: amper third-party [--check]".into()),
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--locked",
            "--all-features",
            "--format-version",
            "1",
        ])
        .current_dir(&root)
        .output()
        .map_err(|error| format!("cargo metadata: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    let list = render(&metadata)?;
    let path = root.join(LIST);
    if !check {
        return fs::write(&path, list).map_err(|error| format!("{LIST}: {error}"));
    }
    let current = fs::read_to_string(&path).map_err(|error| format!("{LIST}: {error}"))?;
    check_list(&current, &list)
}

fn check_list(current: &str, list: &str) -> Result<(), String> {
    if current.replace("\r\n", "\n") != list {
        let old: Vec<_> = current.lines().collect();
        for line in list.lines().filter(|line| !old.contains(line)) {
            eprintln!("+ {line}");
        }
        for line in old
            .iter()
            .filter(|line| !list.lines().any(|new| new == **line))
        {
            eprintln!("- {line}");
        }
        return Err(format!(
            "{LIST} is stale: run `cargo run -p amper_tools --bin amper -- third-party` and review the licences"
        ));
    }
    Ok(())
}

fn render(metadata: &serde_json::Value) -> Result<String, String> {
    let packages = metadata["packages"]
        .as_array()
        .ok_or("cargo metadata has no packages")?;
    let mut rows = Vec::new();
    let mut licences = BTreeMap::<&str, usize>::new();
    for package in packages {
        // Include the patched crates alongside registry crates, skipping Amper's own.
        let Some(source) = package["source"]
            .as_str()
            .or_else(|| match package["name"].as_str() {
                Some("wgpu-hal") => Some("vendored and patched in `vendor/wgpu-hal`"),
                Some("opus-decoder") => Some("vendored and patched in `vendor/opus-decoder`"),
                _ => None,
            })
        else {
            continue;
        };
        let text = |key: &str| package[key].as_str();
        let name = text("name").ok_or("package without a name")?;
        let version = text("version").ok_or("package without a version")?;
        let licence = match (text("license"), text("license_file")) {
            (Some(licence), _) => licence,
            (None, Some(_)) => "see the crate's licence file",
            (None, None) => "NONE DECLARED",
        };
        let origin = if source == "registry+https://github.com/rust-lang/crates.io-index" {
            "crates.io"
        } else {
            source
        };
        *licences.entry(licence).or_default() += 1;
        rows.push((name, version, licence, origin));
    }
    rows.sort_unstable();
    let mut out = format!(
        "# Third-party crates\n\n\
         Generated from `Cargo.lock` by `cargo run -p amper_tools --bin amper -- third-party`; CI fails when it is\n\
         stale. It lists every locked registry crate for every target, so a given build links a subset. Vendored\n\
         source ports are in [third-party.md](third-party.md); the licence policy is `deny.toml`.\n\n\
         {} crates.\n\n## Licences\n\n| Licence | Crates |\n| --- | ---: |\n",
        rows.len()
    );
    for (licence, count) in &licences {
        writeln!(out, "| {licence} | {count} |").unwrap();
    }
    out.push_str(
        "\n## Crates\n\n| Crate | Version | Licence | Source |\n| --- | --- | --- | --- |\n",
    );
    for (name, version, licence, origin) in rows {
        writeln!(out, "| {name} | {version} | {licence} | {origin} |").unwrap();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_accepts_a_windows_checkout() {
        let list = render(&serde_json::json!({"packages":[]})).unwrap();
        assert!(check_list(&list.replace('\n', "\r\n"), &list).is_ok());
        assert!(check_list(&list.replace("0 crates", "1 crate"), &list).is_err());
    }
}
