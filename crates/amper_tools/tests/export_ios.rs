#[test]
fn ios_help_lists_unverified_steps() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_amper"))
        .args(["export", "ios", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for step in [
        "experimental",
        "XcodeGen",
        "linking",
        "simulator boot, install and launch",
        "device signing and launch",
        "Metal",
        "touch",
        "resume",
        "archive creation and validation",
    ] {
        assert!(help.contains(step), "{help}");
    }
}
