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
