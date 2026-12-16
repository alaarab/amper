#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = amper_edit::tree::parse_branch(data);
    // Scene parsing and the on-disk prefab decoder both follow prefab links to
    // files. Only inputs whose decoded strings cannot name another folder reach
    // them, and their base is a private temporary directory, so no read leaves it.
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) else {
        return;
    };
    if !confined(&value) {
        return;
    }
    thread_local!(static DIR: tempfile::TempDir = tempfile::tempdir().unwrap());
    DIR.with(|dir| {
        // Each input starts from an empty folder, so a run never reads the last
        // input's file and a saved crash reproduces on its own.
        let path = dir.path().join("fuzz.prefab.json");
        let _ = std::fs::remove_file(&path);
        let _ = amper_edit::JsonScene::parse(dir.path().join("scene.json"), data);
        std::fs::write(&path, data).unwrap();
        let _ = amper_edit::tree::read_branch(&path);
    });
});

fn confined(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(s) => !s.contains("..") && !s.contains(['/', '\\', ':']),
        serde_json::Value::Array(items) => items.iter().all(confined),
        serde_json::Value::Object(map) => map.iter().all(|(k, v)| confined(&serde_json::Value::String(k.clone())) && confined(v)),
        _ => true,
    }
}
