//! Going back where objects hang together: parents, prefabs, and writes that fail halfway.
#![cfg(feature = "live")]
#![allow(clippy::disallowed_methods, reason = "tests write their own rules")]
use amper_edit::{Component, Entity, Field, JsonScene, Prefab, SceneAdapter, Value};
use amper_koob::{Effect, Host, Rules};
use std::{io, path::Path};
#[derive(Default)]
struct Player(Vec<(&'static str, i64)>);
impl Host for Player {
    fn input(&self, a: &str) -> i64 {
        self.0.iter().find(|x| x.0 == a).map_or(0, |a| a.1)
    }
    fn actions(&self) -> Vec<String> {
        self.0.iter().map(|a| a.0.into()).collect()
    }
    fn effect(&mut self, _: &str, _: Effect) {}
}
const SRC: &str = r#"const FLOAT_BITS = 32
interface Ship { thing: int, hull: int }
interface World { scene: Scene, out: Command[], ships: Ship[] }
function start(): World { return { scene: Amper.scene(), out: [], ships: [] } }
function update(world: World, actions: Actions, seconds: number): World {
  const a = Amper.value(actions, "a")
  if (a > 0) world.scene.places[0].position.x += a
  const b = Amper.value(actions, "b")
  if (b != 0) world.scene.places[1].position.x += b
  if (Amper.held(actions, "all")) for (let i = 0; i < world.scene.places.length; i++) world.scene.places[i].position.x += 1
  if (Amper.held(actions, "hurt")) for (const s of world.ships) s.hull--
  if (Amper.held(actions, "spawn")) world.scene = Amper.add(world.scene, { x: 9, y: 0, z: 0 })
  if (Amper.held(actions, "gone")) world.scene = Amper.remove(world.scene, 0)
  return world
}"#;
fn setup() -> (tempfile::TempDir, Rules) {
    let f = tempfile::tempdir().unwrap();
    std::fs::write(f.path().join("rules.koob"), SRC).unwrap();
    let r = Rules::open(f.path()).unwrap();
    (f, r)
}
fn nan() -> Component {
    [(
        "live".to_string(),
        Field {
            kind: "f64".into(),
            value: Value::Number(f64::NAN),
            doc: None,
            range: None,
        },
    )]
    .into()
}
/// An object with a foreign NaN moves. With `spawn` another object comes too.
fn foreign_nan(actions: Vec<(&'static str, i64)>) -> Result<(), String> {
    let (_f, mut r) = setup();
    let mut scene = JsonScene::new(
        "s.json".into(),
        [
            ("a".into(), Entity::default()),
            ("b".into(), Entity::default()),
        ]
        .into(),
    );
    r.tick(&mut scene, &mut Player::default()).unwrap();
    let m = r.save();
    scene
        .entities
        .get_mut("a")
        .unwrap()
        .components
        .insert("Physics".into(), nan());
    r.tick(&mut scene, &mut Player(actions))
        .map_err(|e| format!("tick: {e}"))?;
    r.restore(&m, &mut scene)
        .map_err(|e| format!("restore: {e}"))?;
    assert_eq!(scene.entities["a"].transform.translation.x, 0.);
    Ok(())
}
#[test]
fn a_moved_object_with_a_foreign_nan() {
    assert_eq!(foreign_nan(vec![("a", 5)]), Ok(()));
}
#[test]
fn a_moved_object_with_a_foreign_nan_and_a_spawn() {
    assert_eq!(foreign_nan(vec![("a", 5), ("spawn", 1)]), Ok(()));
}

/// `a` is the root of a prefab, and the rules hold its child still. Both have to be back.
#[test]
fn a_prefab_whose_child_stood_still() {
    let (_f, mut r) = setup();
    let part = |child: Option<&str>| Entity {
        prefab: Some(Prefab {
            source_axes: [None; 3],
            file: "p.json".into(),
            child: child.map(Into::into),
            base: Box::default(),
        }),
        ..Entity::default()
    };
    let mut scene = JsonScene::new(
        "s.json".into(),
        [("a".into(), part(None)), ("a/b".into(), part(Some("b")))].into(),
    );
    r.tick(&mut scene, &mut Player::default()).unwrap();
    let (m, before) = (r.save(), scene.entities.clone());
    r.tick(&mut scene, &mut Player(vec![("a", 5)])).unwrap();
    r.tick(&mut scene, &mut Player(vec![("b", -5)])).unwrap();
    r.restore(&m, &mut scene).unwrap();
    assert_eq!(scene.entities, before);
}
struct Live {
    s: JsonScene,
    left: usize,
    lend: bool,
}
impl Live {
    /// Fails once, so that undoing works.
    fn go(&mut self) -> io::Result<()> {
        if self.left == 0 {
            self.left = usize::MAX;
            return Err(io::Error::other("no"));
        }
        if self.left != usize::MAX {
            self.left -= 1;
        }
        Ok(())
    }
}
impl SceneAdapter for Live {
    fn reflected_document(&self) -> Option<&amper_edit::Document> {
        if self.lend {
            self.s.reflected_document()
        } else {
            None
        }
    }
    fn ids(&self) -> Vec<String> {
        self.s.ids()
    }
    fn read(&self, id: &str) -> Option<Entity> {
        self.s.read(id)
    }
    fn apply(&mut self, id: &str, e: Entity) -> io::Result<()> {
        self.go()?;
        self.s.apply(id, e)
    }
    fn spawn(&mut self, id: &str, e: Entity) -> io::Result<()> {
        self.go()?;
        self.s.spawn(id, e)
    }
    fn remove(&mut self, id: &str) -> io::Result<()> {
        self.go()?;
        self.s.remove(id)
    }
    fn path(&self) -> &Path {
        self.s.path()
    }
    fn encode(&self) -> io::Result<Vec<u8>> {
        self.s.encode()
    }
}
/// Fails after 0, 1, 2 ... writes. Then nothing has changed, and a second try works.
#[test]
fn failing_halfway_then_again() {
    for lend in [false, true] {
        for actions in [
            vec![("all", 1)],
            vec![("all", 1), ("hurt", 1)],
            vec![("all", 1), ("spawn", 1), ("gone", 1), ("hurt", 1)],
        ] {
            let mut fails = 0;
            for left in 0..12 {
                let (_f, mut r) = setup();
                let mut ship = Entity::default();
                ship.components
                    .insert("Ship".into(), r.component("Ship", &["hull"]).unwrap());
                let mut child = ship.clone();
                child.local = true;
                let doc = [
                    ("a".to_string(), ship.clone()),
                    ("a/k".into(), child.clone()),
                    ("a/k/l".into(), child),
                    ("b".into(), ship),
                    ("c".into(), Entity::default()),
                ]
                .into();
                let mut live = Live {
                    s: JsonScene::new("s.json".into(), doc),
                    left: usize::MAX,
                    lend,
                };
                r.tick(&mut live, &mut Player::default()).unwrap();
                let (m, before, hash) = (r.save(), live.s.entities.clone(), r.world().hash());
                r.tick(&mut live, &mut Player(actions.clone())).unwrap();
                r.tick(&mut live, &mut Player(vec![("all", 1)])).unwrap();
                let (now, at) = (live.s.entities.clone(), r.world().hash());
                let after = r.save();
                live.left = left;
                if r.restore(&m, &mut live).is_err() {
                    fails += 1;
                    assert!(
                        live.s.entities == now && r.world().hash() == at,
                        "{actions:?} after {left}"
                    );
                    live.left = usize::MAX;
                    r.restore(&m, &mut live).unwrap();
                }
                live.left = usize::MAX;
                assert_eq!(live.s.entities, before, "{actions:?} after {left}");
                assert_eq!(r.world().hash(), hash);
                r.tick(&mut live, &mut Player(actions.clone())).unwrap();
                r.tick(&mut live, &mut Player(vec![("all", 1)])).unwrap();
                assert_eq!(live.s.entities, now, "replay {actions:?} after {left}");
                assert_eq!(r.world().hash(), at);
                // Forward again to a later moment as well.
                r.restore(&m, &mut live).unwrap();
                r.restore(&after, &mut live).unwrap();
                assert_eq!(live.s.entities, now);
            }
            assert!(fails > 0);
        }
    }
}
