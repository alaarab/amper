//! The editor sees the running World even when a new file fails to load.
#![cfg(feature = "live")]
use amper_edit::rules::Version;
use amper_koob::{Effect, Host, Rules};

struct Player;
impl Host for Player {
    fn input(&self, _: &str) -> i64 {
        0
    }
    fn effect(&mut self, _: &str, _: Effect) {}
}

#[test]
fn inspect_running_rules_across_saves() {
    let folder = tempfile::tempdir().unwrap();
    let nested = folder.path().join("logic");
    std::fs::create_dir(&nested).unwrap();
    let file = nested.join("score.koob");
    std::fs::write(&file, "function points(): int {\n  return 3\n}").unwrap();
    std::fs::write(
        folder.path().join("rules.koob"),
        r#"
interface World { scene: Scene, out: Command[], score: int, names: string[] }
function start(): World { return { scene: Amper.scene(), out: [], score: 0, names: ["one"] } }
function update(world: World, actions: Actions, seconds: number): World {
    world.score += points()
    return world
}"#,
    )
    .unwrap();
    let mut rules = Rules::open(folder.path()).unwrap();
    assert_eq!(rules.inspect().version, Version::Live);
    rules.tick_alone(&mut Player).unwrap();
    let before = rules.inspect();
    assert_eq!(before.world[2], ("score".into(), "3".into()));
    assert_eq!(before.world[3].1, r#"["one"]"#);
    std::fs::write(&file, "function points(): int {\n  return unknown\n}").unwrap();
    rules.poll().unwrap_err();
    assert!(!rules.poll().unwrap());
    rules.tick_alone(&mut Player).unwrap();
    let old = rules.inspect();
    assert_eq!(old.version, Version::Previous);
    assert_eq!(old.world[2].1, "6");
    assert_eq!(
        old.problems[0].location,
        Some(("logic/score.koob".into(), 2))
    );
    assert!(old.problems[0].message.contains("unknown"));
    std::fs::write(&file, "function points(): int { return 1 }").unwrap();
    assert!(rules.poll().unwrap());
    rules.tick_alone(&mut Player).unwrap();
    let fixed = rules.inspect();
    assert!(fixed.problems.is_empty());
    assert_eq!(fixed.version, Version::Live);
    assert_eq!(fixed.world[2].1, "7");
}

#[test]
fn a_folder_that_was_away_leaves_no_problem() {
    let dir = tempfile::tempdir().unwrap();
    let (folder, away) = (dir.path().join("rules"), dir.path().join("away"));
    std::fs::create_dir(&folder).unwrap();
    let code = r#"
interface World { scene: Scene, out: Command[] }
function start(): World { return { scene: Amper.scene(), out: [] } }
function update(world: World, actions: Actions, seconds: number): World { return world }"#;
    let file = folder.join("rules.koob");
    std::fs::write(&file, code).unwrap();
    let mut rules = Rules::open(&*folder).unwrap();
    // Gives back whether `poll` had something to say when the folder was there again.
    let trip = |rules: &mut Rules| {
        std::fs::rename(&folder, &away).unwrap();
        rules.poll().unwrap_err();
        assert_eq!(rules.inspect().problems[0].location, None);
        std::fs::rename(&away, &folder).unwrap();
        (rules.poll().is_err(), rules.inspect())
    };
    let (said, back) = trip(&mut rules);
    assert!(!said && back.problems.is_empty());
    assert_eq!(back.version, Version::Live);
    // A mistake that is still in the files is back too, also one that has no line.
    std::fs::write(&file, code.replace("return world", "return nothing")).unwrap();
    rules.poll().unwrap_err();
    let (said, back) = trip(&mut rules);
    assert!(said);
    assert_eq!(back.version, Version::Previous);
    assert_eq!(back.problems[0].location, Some(("rules.koob".into(), 4)));
    std::fs::write(&file, b"\xff").unwrap();
    rules.poll().unwrap_err();
    let (said, back) = trip(&mut rules);
    assert!(said);
    assert_eq!(back.version, Version::Previous);
    assert_eq!(back.problems.len(), 1);
}

/// `poll` says a mistake once for each change, and the editor sees it for as long as it is there.
fn a_mistake_stays(folder: &std::path::Path) {
    let code = r#"
interface World { scene: Scene, out: Command[], n: int }
function start(): World { return { scene: Amper.scene(), out: [], n: 0 } }
function update(world: World, actions: Actions, seconds: number): World {
    world.n++
    return world
}"#;
    let bad = code.replace("world.n++", "world.n = missing");
    let file = folder.join("rules.koob");
    std::fs::write(&file, code).unwrap();
    let mut rules = Rules::open(folder).unwrap();
    // The same mistake twice, with the mend in between.
    for _ in 0..2 {
        std::fs::write(&file, &bad).unwrap();
        rules.poll().unwrap_err();
        // Long enough for `poll` to ask Koob again in between.
        for _ in 0..150 {
            assert!(!rules.poll().unwrap());
            rules.tick_alone(&mut Player).unwrap();
            let seen = rules.inspect();
            assert_eq!(seen.version, Version::Previous);
            assert_eq!(seen.problems.len(), 1);
            assert_eq!(seen.problems[0].location, Some(("rules.koob".into(), 5)));
        }
        std::fs::write(&file, code).unwrap();
        assert!(rules.poll().unwrap());
        for _ in 0..50 {
            assert!(!rules.poll().unwrap());
            let seen = rules.inspect();
            assert!(seen.problems.is_empty() && seen.version == Version::Live);
        }
    }
    assert_eq!(rules.world().get("n").unwrap().int(), 300);
    // One in a file that is gone again. What runs is then what the files hold, so nothing reloads.
    let extra = folder.join("extra.koob");
    std::fs::write(&extra, "function more(): int { return missing }").unwrap();
    rules.poll().unwrap_err();
    assert!(!rules.poll().unwrap());
    let seen = rules.inspect();
    assert_eq!(seen.problems[0].location, Some(("extra.koob".into(), 1)));
    std::fs::remove_file(&extra).unwrap();
    assert!(!rules.poll().unwrap());
    let seen = rules.inspect();
    assert!(seen.problems.is_empty() && seen.version == Version::Live);
}

#[test]
fn a_mistake_stays_until_it_is_mended() {
    a_mistake_stays(tempfile::tempdir().unwrap().path());
}

#[cfg(unix)]
#[test]
fn a_mistake_stays_until_it_is_mended_in_a_linked_folder() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("rules");
    std::fs::create_dir(dir.path().join("real")).unwrap();
    std::os::unix::fs::symlink("real", &link).unwrap();
    a_mistake_stays(&link);
}
