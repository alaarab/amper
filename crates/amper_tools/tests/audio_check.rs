use std::{fs, path::Path, process::Command};

#[test]
fn headless_command_collects_findings_and_scans_references() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("audio-check");
    fs::create_dir_all(&dir).unwrap();
    let bank = dir.join("sounds.json");
    fs::write(&bank,r#"{"sounds":{"used":{"files":["tone.ogg"],"bus":"ui"},"unused":{"variants":["bad.wav","missing.wav","tone.ogg","clip.wav"],"bus":"music"}}}"#).unwrap();
    fs::write(dir.join("menu.json"), r#"{"press":{"sound":"used"}}"#).unwrap();
    fs::write(dir.join("bad.wav"), b"broken").unwrap();
    fs::write(
        dir.join("tone.ogg"),
        include_bytes!("../../amper_audio/tests/fixtures/tone.ogg"),
    )
    .unwrap();
    let mut wav=b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\x00\x77\x01\0\x02\0\x10\0data\x02\0\0\0".to_vec();
    wav.extend(i16::MIN.to_le_bytes());
    fs::write(dir.join("clip.wav"), wav).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_amper"))
            .arg("audio-check")
            .arg(&dir)
            .output()
            .unwrap()
    };
    let out = run();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!out.status.success());
    for word in [
        "missing file",
        "bad format",
        "clipping",
        "LUFS",
        "unused sound: unused",
    ] {
        assert!(text.contains(word), "{word} in {text}");
    }
    assert!(!text.contains("unused sound: used"));
    assert_eq!(text.matches("tone.ogg").count(), 1);
    fs::write(bank, r#"{"used":{"files":["tone.ogg"],"bus":"ui"}}"#).unwrap();
    let out = run();
    assert!(out.status.success(), "{out:?}");
}
