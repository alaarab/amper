//! Exercise option parsing, file loading and reporting through the actual binary.
use std::{fs, path::Path, process::Command};

#[test]
fn foot_presets_check_the_whole_table_then_bind_the_selected_unit() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("graph-presets");
    fs::create_dir_all(&dir).unwrap();
    let graph = dir.join("graph.json");
    let table = dir.join("feet.json");
    let model =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/art/bobbin/export/bobbin.glb");
    fs::write(&graph,r#"{"graph":"bobbin","layers":[{"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}}]}"#).unwrap();
    let run = |json: &str, args: &[&str]| {
        fs::write(&table, json).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_amper"))
            .arg("anim-graph")
            .arg(&graph)
            .arg("--model")
            .arg(&model)
            .arg("--foot-presets")
            .arg(&table)
            .args(args)
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (output.status.success(), text)
    };
    let (ok, text) = run(r#"{"FootPlacement":{"Units":{"unused":{"Reach":0}}}}"#, &[]);
    assert!(
        !ok && text.contains(r#"FootPlacement Units "unused": "Reach""#),
        "{text}"
    );
    assert!(
        text.contains("foot placement limits: Default and all units"),
        "{text}"
    );
    let custom = r#"{"FootPlacement":{"Units":{"custom":{"Pelvis":"custom_hip"}}}}"#;
    let (ok, text) = run(custom, &[]);
    assert!(
        ok && text.contains("foot placement limits: Default and all units"),
        "{text}"
    );
    assert!(!text.contains("not checked"), "{text}");
    let (ok, text) = run(custom, &["--foot-placement", "custom"]);
    assert!(
        !ok && text.contains(r#"no bone named "custom_hip""#),
        "{text}"
    );
    assert!(
        text.contains(r#"rig presets: foot placement "custom""#),
        "{text}"
    );
    assert!(!text.contains("uses its Default"), "{text}");
}
