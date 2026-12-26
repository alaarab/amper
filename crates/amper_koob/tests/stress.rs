//! Replay the same scene changes as the built-in rules, with live reloads too.
#![cfg(feature = "live")]
#[path = "stress/model.rs"]
mod model;

#[test]
fn live() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("stress.koob");
    std::fs::write(&file, model::SOURCE).unwrap();
    model::play(folder.path().into(), Some(&file));
}

#[test]
#[ignore = "200,000 ticks, run separately in release mode"]
fn long_live() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("stress.koob"), model::SOURCE).unwrap();
    model::endurance(folder.path().into());
}
