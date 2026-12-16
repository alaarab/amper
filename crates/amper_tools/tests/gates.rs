#![cfg(not(target_arch = "wasm32"))]

use std::{fs, path::PathBuf, process::Command};

#[test]
fn pack_check_requires_the_validator_unless_explicitly_allowed() {
    let temp = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch/tool-tests")
        .join(std::process::id().to_string());
    fs::create_dir_all(&temp).unwrap();
    let glb = temp.join("empty.glb");
    let doc = br#"{"asset":{"version":"2.0"}}  "#;
    let mut bytes = b"glTF".to_vec();
    for n in [2, (20 + doc.len()) as u32, doc.len() as u32] {
        bytes.extend(n.to_le_bytes());
    }
    bytes.extend(b"JSON");
    bytes.extend(doc);
    fs::write(&glb, bytes).unwrap();
    let run = |flags: &[&str], ci: bool| {
        Command::new(env!("CARGO_BIN_EXE_amper"))
            .env("PATH", &temp)
            .env("CI", if ci { "true" } else { "false" })
            .args(["pack", "--check"])
            .args(flags)
            .arg(&glb)
            .output()
            .unwrap()
    };
    let strict = run(&[], true);
    assert!(!strict.status.success());
    assert!(String::from_utf8_lossy(&strict.stderr).contains("gltf_validator"));
    assert!(!run(&["--allow-missing"], true).status.success());
    let local = run(&["--allow-missing"], false);
    assert!(
        local.status.success(),
        "{}",
        String::from_utf8_lossy(&local.stderr)
    );
}

#[test]
fn motion_gate_requires_every_configured_unit() {
    let missing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/no-motion-assets");
    let run = |flags: &[&str], gates: Option<&std::path::Path>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_amper"));
        command
            .env_remove("CI")
            .env_remove("AMPER_MOTION_GATES")
            .args(["motion", "--gate", "--assets"])
            .arg(&missing)
            .args(flags);
        if let Some(gates) = gates {
            command.env("AMPER_MOTION_GATES", gates);
        }
        command.output().unwrap()
    };
    let default = run(&[], None);
    assert!(!default.status.success());
    let stderr = String::from_utf8_lossy(&default.stderr);
    assert!(
        stderr.contains("missing motion assets for dummy"),
        "{stderr}"
    );

    let roster = ["course-unit-a", "course-unit-b"];
    let mut gates: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/motion/gates.json")).unwrap();
    gates.as_object_mut().unwrap().remove("required_units");
    let path = missing.with_file_name(format!("motion-gates-{}.json", std::process::id()));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for key in ["complete_heroes", "required_units"] {
        gates[key] = serde_json::json!(roster);
        fs::write(&path, serde_json::to_vec(&gates).unwrap()).unwrap();

        let strict = run(&[], Some(&path));
        assert!(!strict.status.success());
        let stderr = String::from_utf8_lossy(&strict.stderr);
        assert!(
            stderr.contains("missing motion assets for course-unit-a, course-unit-b"),
            "{key}: {stderr}"
        );
        gates.as_object_mut().unwrap().remove(key);
    }
    let allowed = run(&["--allow-missing"], Some(&path));
    assert!(!allowed.status.success());
    let stderr = String::from_utf8_lossy(&allowed.stderr);
    assert!(stderr.contains("no configured unit"), "{stderr}");
}

fn motion(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_amper"));
    command.arg("motion").args(args);
    command
}

/// The engine's own gate: the built-in unit on the stand-in course, with no game export.
#[test]
fn stand_in_motion_gate_passes() {
    let output = motion(&["--gate", "--stand-in"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let mixed = motion(&["--gate", "--stand-in", "--assets", "."])
        .output()
        .unwrap();
    assert!(!mixed.status.success());
}

/// A game's CI supplies its export through `AMPER_MOTION_*`; then its gate runs here too.
#[test]
fn ci_runs_the_configured_motion_gate() {
    if !amper_tools::in_ci() || std::env::var_os("AMPER_MOTION_ASSETS").is_none() {
        return;
    }
    let status = motion(&["--gate"]).status().unwrap();
    assert!(status.success(), "motion gate exited with {status}");
}
