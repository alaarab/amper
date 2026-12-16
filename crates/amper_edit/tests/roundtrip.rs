#![cfg(not(target_arch = "wasm32"))]
use amper_edit::*;
use glam::{Quat, Vec3};
use proptest::prelude::*;
use proptest::test_runner::TestCaseResult;

fn entity(n: i16) -> Entity {
    let field = Field {
        doc: None,
        kind: "f64".into(),
        range: None,
        value: Value::Number(f64::from(n) / 7.),
    };
    Entity {
        sibling_order: Default::default(),
        local: n % 2 != 0,
        hidden: false,
        detached: false,
        prefab: None,
        opaque: vec![],
        components: [("Light".into(), [("power".into(), field)].into())].into(),
        transform: Transform {
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            translation: Vec3::ZERO,
        },
    }
}

proptest! {
    #[test]
    fn authored_history(
        seeds in prop::collection::vec((any::<i16>(), any::<bool>()), 1..9),
        ops in prop::collection::vec((0u8..9, any::<u8>(), any::<i16>()), 1..50),
    ) {
        check_history(seeds, ops)?;
    }
}

fn check_history(seeds: Vec<(i16, bool)>, ops: Vec<(u8, u8, i16)>) -> TestCaseResult {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scene.json");
    let mut doc = Document::new();
    for (i, (n, instance)) in seeds.into_iter().enumerate() {
        let mut e = entity(n);
        if instance {
            let file = format!("base{i}.json");
            std::fs::write(
                dir.path().join(&file),
                serde_json::to_string_pretty(&e)
                    .unwrap()
                    .replace("1.0,", "1.000e0,"),
            )
            .unwrap();
            e = Entity::instance(&path, file.into()).unwrap();
            e.transform.translation.x = 1.;
        }
        doc.insert(format!("item{i}"), e);
    }
    let bytes = JsonScene::new(path.clone(), doc).encode().unwrap();
    let source = format!(
        " \t{}\r\n",
        String::from_utf8(bytes)
            .unwrap()
            .replace(": 1.0\n", ": 1.000e0\n")
            .replace(" 1.0,", " 1.000e0,")
    );
    std::fs::write(&path, &source).unwrap();
    let mut scene = JsonScene::load_checked(&path).unwrap();
    let mut history = History::default();
    for (i, &(op, index, n)) in ops.iter().enumerate() {
        match op {
            7 => {
                history.undo(&mut scene).unwrap();
                continue;
            }
            8 => {
                history.redo(&mut scene).unwrap();
                continue;
            }
            _ => {}
        }
        let ids = scene.ids();
        if ids.is_empty() {
            continue;
        }
        let mut id = ids[usize::from(index) % ids.len()].clone();
        let mut e = scene.read(&id).unwrap();
        match op {
            0 => {
                if let Some(light) = e.components.get_mut("Light") {
                    light.get_mut("power").unwrap().value = Value::Number(f64::from(n) / 13.);
                }
            }
            1 => e.transform.translation.y = f32::from(n) / 11.,
            2 => {
                let target = &ids[usize::from(n.unsigned_abs()) % ids.len()];
                let parent = (!tree::within(target, &id)).then_some(target.as_str());
                tree::move_selection(&mut scene, &mut history, &[id], parent).unwrap();
                continue;
            }
            3 => {
                e.components.insert("Marker".into(), Component::new());
            }
            4 => {
                e.components.remove("Light");
            }
            5 => id = format!("copy{i}"),
            6 => {
                history.set(&mut scene, &id, None).unwrap();
                continue;
            }
            _ => unreachable!(),
        }
        history.set(&mut scene, &id, Some(e)).unwrap();
    }
    let saved = scene.save().unwrap();
    let loaded = JsonScene::load(&path).unwrap();
    prop_assert_eq!(scene.ids(), loaded.ids());
    for id in scene.ids() {
        prop_assert_eq!(scene.read(&id), loaded.read(&id));
    }
    prop_assert_eq!(saved, loaded.save().unwrap());
    for _ in &ops {
        history.undo(&mut scene).unwrap();
    }
    prop_assert_eq!(scene.save().unwrap(), source.into_bytes());
    Ok(())
}

#[test]
fn undo_restores_explicit_default_override() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scene.json");
    std::fs::write(
        dir.path().join("base.json"),
        serde_json::to_vec(&entity(4)).unwrap(),
    )
    .unwrap();
    let source = br#"{ "lamp": {"prefab":"base.json","overrides":{"translation":{"0":0.000e0}}} }"#;
    let mut scene = JsonScene::parse(path, source).unwrap();
    let mut history = History::default();
    let mut lamp = scene.read("lamp").unwrap();
    lamp.transform.translation.x = 2.;
    history.set(&mut scene, "lamp", Some(lamp)).unwrap();
    assert_ne!(scene.save().unwrap(), source);
    history.undo(&mut scene).unwrap();
    assert_eq!(scene.save().unwrap(), source);
}
