use amper_edit::*;
#[derive(Edit)]
enum Surface {
    Stone,
    Glass,
}
#[derive(Edit)]
struct Look {
    #[edit(range(-1,1))]
    warmth: f32,
    surface: Surface,
    enabled: bool,
}
fn entity() -> Entity {
    let fields = Look {
        warmth: 0.25,
        surface: Surface::Stone,
        enabled: true,
    }
    .fields();
    assert_eq!(fields["warmth"].range, Some([-1., 1.]));
    assert_eq!(fields["warmth"].kind, "f32");
    assert_eq!(
        Surface::Glass.reflect(),
        Value::Choice {
            selected: "Glass".into(),
            variants: vec!["Stone".into(), "Glass".into()]
        }
    );
    Entity {
        components: [("look".into(), fields)].into(),
        ..Default::default()
    }
}
#[test]
fn stable_text_and_minimal_edit() {
    let scene = JsonScene::new(
        Default::default(),
        [("z".into(), entity()), ("a".into(), entity())].into(),
    );
    let bytes = scene.encode().unwrap();
    let mut loaded = JsonScene::parse(Default::default(), &bytes).unwrap();
    assert_eq!(loaded.encode().unwrap(), bytes);
    assert_eq!(loaded.ids(), ["a", "z"]);
    loaded
        .entities
        .get_mut("a")
        .unwrap()
        .components
        .get_mut("look")
        .unwrap()
        .get_mut("warmth")
        .unwrap()
        .value = Value::Number(-0.5);
    assert_eq!(
        String::from_utf8(loaded.encode().unwrap()).unwrap(),
        String::from_utf8(bytes)
            .unwrap()
            .replacen("0.25", "-0.5", 1)
    );
}
#[test]
fn undo_redo_create_duplicate_field_drag_delete() {
    let mut s = JsonScene::parse(Default::default(), b"{}").unwrap();
    let mut h = History::default();
    let mut states = vec![s.encode().unwrap()];
    let mut e = entity();
    for id in ["a", "b", "b"] {
        h.set(&mut s, id, Some(e.clone())).unwrap();
        states.push(s.encode().unwrap());
        if id == "b" {
            e.components
                .get_mut("look")
                .unwrap()
                .get_mut("enabled")
                .unwrap()
                .value = Value::Bool(false)
        }
    }
    for x in [1., 0., 2., 3.] {
        e.transform.translation.x = x;
        h.drag(&mut s, "b", e.clone()).unwrap();
    }
    states.push(s.encode().unwrap());
    h.set(&mut s, "a", None).unwrap();
    states.push(s.encode().unwrap());
    for expected in states.iter().rev().skip(1) {
        h.undo(&mut s).unwrap();
        assert_eq!(&s.encode().unwrap(), expected)
    }
    for expected in states.iter().skip(1) {
        h.redo(&mut s).unwrap();
        assert_eq!(&s.encode().unwrap(), expected)
    }
}

#[test]
fn preserves_authored_spacing_and_decimals() {
    let text = r#"{ "item": { "transform": { "scale":[1,1,1], "translation":[0.00, 0, 0], "rotation":[0,0,0,1] }, "components":{} } }"#;
    let mut scene = JsonScene::parse(Default::default(), text.as_bytes()).unwrap();
    assert_eq!(scene.encode().unwrap(), text.as_bytes());
    scene
        .entities
        .get_mut("item")
        .unwrap()
        .transform
        .translation
        .z = 1.5;
    assert_eq!(
        scene.encode().unwrap(),
        text.replace(", 0]", ", 1.5]").as_bytes()
    );
}

#[test]
fn duplicate_ids_and_invalid_edits_are_rejected() {
    let e = serde_json::to_string(&entity()).unwrap();
    let bytes = format!(r#"{{"id":{e},"id":{e}}}"#);
    assert!(JsonScene::parse(Default::default(), bytes.as_bytes()).is_err());
    let mut s = JsonScene::new(Default::default(), Document::new());
    let mut h = History::default();
    h.set(&mut s, "id", Some(entity())).unwrap();
    h.undo(&mut s).unwrap();
    let mut bad = entity();
    bad.transform.scale.x = 0.;
    assert!(h.set(&mut s, "id", Some(bad)).is_err());
    let mut bad = entity();
    bad.components
        .get_mut("look")
        .unwrap()
        .get_mut("warmth")
        .unwrap()
        .value = Value::Number(2.);
    assert!(h.set(&mut s, "id", Some(bad)).is_err());
    h.redo(&mut s).unwrap();
    assert_eq!(s.read("id"), Some(entity()));
}

#[test]
fn alias_validation_and_adapter_snapshot() {
    type Count = u8;
    #[derive(Edit)]
    #[edit(crate_path=amper_edit)]
    struct Counters {
        count: Count,
        total: std::primitive::i16,
    }
    let fields = Counters {
        count: 3,
        total: 10,
    }
    .fields();
    assert_eq!(fields["count"].kind, "u8");
    assert_eq!(fields["total"].kind, "i16");
    let mut e = entity();
    e.components.insert("counters".into(), fields);
    e.opaque = b"unexposed component".to_vec();
    let mut s = JsonScene::new(Default::default(), [("first".into(), e.clone())].into());
    let mut h = History::default();
    h.set(&mut s, "second", Some(e.clone())).unwrap();
    h.set(&mut s, "first", None).unwrap();
    h.undo(&mut s).unwrap();
    assert_eq!(s.read("first"), s.read("second"));
    for n in [0.5, 256.] {
        e.components
            .get_mut("counters")
            .unwrap()
            .get_mut("count")
            .unwrap()
            .value = Value::Number(n);
        assert!(h.set(&mut s, "first", Some(e.clone())).is_err());
    }
    s.entities.get_mut("first").unwrap().opaque.clear();
    assert!(h.redo(&mut s).is_err());
    s.entities.insert("first".into(), s.read("second").unwrap());
    h.redo(&mut s).unwrap();
    h.undo(&mut s).unwrap();
    h.set(&mut s, "second", None).unwrap();
    h.redo(&mut s).unwrap();
    assert!(s.read("first").is_some());
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn sparse_instance_and_group_undo() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scene.json");
    std::fs::write(dir.path().join("base.json"), serde_json::to_vec(&entity())?)?;
    let mut scene = JsonScene::parse(
        path.clone(),
        br#"{"a":{"prefab":"base.json","overrides":{}}}"#,
    )?;
    let original = scene.encode()?;
    let mut h = History::default();
    for x in [1., 2.] {
        let mut e = scene.read("a").unwrap();
        e.transform.translation.x = x;
        h.batch(&mut scene, [("a".into(), Some(e))].into(), true)?;
    }
    let bytes = scene.encode()?;
    assert!(!String::from_utf8_lossy(&bytes).contains("look"));
    assert_eq!(JsonScene::parse(path, &bytes)?.entities, scene.entities);
    h.undo(&mut scene)?;
    assert_eq!(scene.encode()?, original);
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn instance_inherits_metadata_and_keeps_empty_components() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("layout.json");
    let base = dir.path().join("base.json");
    let mut template = entity();
    std::fs::write(&base, serde_json::to_vec(&template)?)?;
    let mut e = Entity::instance(&path, "base.json".into())?;
    e.components.insert("Tag".into(), Component::new());
    e.components
        .get_mut("look")
        .unwrap()
        .get_mut("warmth")
        .unwrap()
        .value = Value::Number(0.75);
    let s = JsonScene::new(path.clone(), [("a".into(), e)].into());
    let bytes = s.save()?;
    assert!(!String::from_utf8_lossy(&bytes).contains("range"));
    assert_eq!(s.entities, JsonScene::load(&path)?.entities);
    template
        .components
        .get_mut("look")
        .unwrap()
        .get_mut("warmth")
        .unwrap()
        .range = Some([0., 1.]);
    template.transform.translation.x = 5.;
    std::fs::write(&base, serde_json::to_vec(&template)?)?;
    let mut loaded = JsonScene::load(&path)?;
    let e = loaded.entities.get_mut("a").unwrap();
    assert_eq!(e.transform.translation.x, 5.);
    assert_eq!(e.components["look"]["warmth"].range, Some([0., 1.]));
    assert_eq!(e.components["look"]["warmth"].value, Value::Number(0.75));
    e.components = template.components.clone();
    loaded.save()?;
    assert_eq!(JsonScene::load(&path)?.entities, loaded.entities);
    loaded
        .entities
        .get_mut("a")
        .unwrap()
        .components
        .get_mut("look")
        .unwrap()
        .remove("warmth");
    assert!(loaded.encode().is_err());
    loaded.entities.get_mut("a").unwrap().components.clear();
    let removed = loaded.encode()?;
    assert_eq!(JsonScene::parse(path, &removed)?.entities, loaded.entities);
    Ok(())
}

#[test]
fn clipboard_rejects_duplicate_ids_and_references() {
    let e = serde_json::to_string(&entity()).unwrap();
    assert!(JsonScene::clipboard(&format!(r#"{{"a":{e},"a":{e}}}"#)).is_err());
    assert!(JsonScene::clipboard(r#"{"x":{"prefab":"external","overrides":{}}}"#).is_err());
    assert!(JsonScene::clipboard("invalid").is_err());
}

#[test]
fn failed_batch_rolls_back_prior_spawns() {
    let mut s = JsonScene::new(Default::default(), Document::new());
    let mut h = History::default();
    let mut invalid = entity();
    invalid.transform.scale.x = 0.;
    assert!(
        h.batch(
            &mut s,
            [("a".into(), Some(entity())), ("z".into(), Some(invalid))].into(),
            false
        )
        .is_err()
    );
    assert!(s.ids().is_empty());
    h.undo(&mut s).unwrap();
    assert!(s.ids().is_empty());
}

#[test]
fn rich_fields_round_trip_and_patch_one_axis() {
    #[derive(Edit)]
    struct Light {
        /// Output power.
        /// Measured in watts.
        power: i64,
    }
    #[derive(Edit)]
    struct Display {
        light: Light,
        offset: glam::Vec3,
        size: [f32; 2],
        #[edit(color)]
        tint: [f32; 4],
        #[edit(asset("glb", "png"))]
        mesh: String,
    }
    let fields = Display {
        light: Light { power: 5 },
        offset: glam::Vec3::ZERO,
        size: [2.; 2],
        tint: [1.; 4],
        mesh: "box.glb".into(),
    }
    .fields();
    assert_eq!(
        fields["light.power"].value,
        Value::Int { value: 5, step: 1 }
    );
    assert_eq!(
        fields["light.power"].doc.as_deref(),
        Some("Output power.\nMeasured in watts.")
    );
    assert!(
        !serde_json::to_value(&fields["size"])
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("doc")
    );
    assert_eq!(fields["size"].value, Value::Vec2([2.; 2]));
    let mut e = Entity::default();
    e.components.insert("Display".into(), fields);
    let mut scene = JsonScene::new(Default::default(), [("a".into(), e.clone())].into());
    let bytes = scene.encode().unwrap();
    scene = JsonScene::parse(Default::default(), &bytes).unwrap();
    e.components
        .get_mut("Display")
        .unwrap()
        .get_mut("offset")
        .unwrap()
        .value = Value::Vec3([0., 3., 0.]);
    scene.apply("a", e.clone()).unwrap();
    let edited = scene.encode().unwrap();
    assert_eq!(
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .zip(String::from_utf8(edited.clone()).unwrap().lines())
            .filter(|(a, b)| a != b)
            .count(),
        1
    );
    assert_eq!(
        JsonScene::parse(Default::default(), &edited)
            .unwrap()
            .read("a"),
        Some(e)
    );
}

#[test]
fn unit_metadata_round_trips_and_old_fields_omit_it() {
    #[derive(Edit)]
    struct Travel {
        #[edit(unit = "m", range(0, 10))]
        distance: f32,
        count: u8,
    }
    let fields = Travel {
        distance: 3.,
        count: 1,
    }
    .fields();
    let json = serde_json::to_value(&fields).unwrap();
    assert_eq!(json["distance"]["unit"], "m");
    assert!(json["count"].get("unit").is_none());
    assert_eq!(serde_json::from_value::<Component>(json).unwrap(), fields);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn scene_refuses_rooted_prefab_paths() -> std::io::Result<()> {
    // A downloaded project must not make the editor read files outside it
    // through an absolute prefab reference, even one that is a valid prefab.
    let dir = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let base = outside.path().join("base.json");
    std::fs::write(&base, serde_json::to_vec(&entity())?)?;
    let scene = format!(
        r#"{{"a":{{"prefab":{},"overrides":{{}}}}}}"#,
        serde_json::to_string(&base)?
    );
    let error = JsonScene::parse(dir.path().join("scene.json"), scene.as_bytes())
        .err()
        .expect("absolute prefab path accepted");
    assert!(error.to_string().contains("must be relative"), "{error}");
    std::fs::write(dir.path().join("base.json"), serde_json::to_vec(&entity())?)?;
    JsonScene::parse(
        dir.path().join("scene.json"),
        br#"{"a":{"prefab":"base.json","overrides":{}}}"#,
    )?;
    Ok(())
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn dependency_discovery_skips_rooted_prefab_paths() -> std::io::Result<()> {
    // After a failed reload the editor watches a scene's inputs; a rooted
    // reference must not add a path outside the project to that list.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scene.json");
    let outside = if cfg!(windows) {
        r"C:\\outside.json"
    } else {
        "/outside.json"
    };
    std::fs::write(
        &path,
        format!(
            r#"{{"a":{{"prefab":"base.json","overrides":{{}}}},"b":{{"prefab":"{outside}","overrides":{{}}}}}}"#
        ),
    )?;
    assert_eq!(
        JsonScene::prefab_inputs(&path)?,
        vec![dir.path().join("base.json")]
    );
    Ok(())
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn nested_prefab_variants_refuse_rooted_paths() -> std::io::Result<()> {
    // A variant on disk that inherits from a rooted path is refused by the
    // decoder the editor uses for prefab files, not only by scene loading.
    let dir = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let base = outside.path().join("base.json");
    std::fs::write(&base, serde_json::to_vec(&entity())?)?;
    let variant = dir.path().join("variant.prefab.json");
    std::fs::write(
        &variant,
        format!(
            r#"{{"prefab":{},"overrides":{{}}}}"#,
            serde_json::to_string(&base)?
        ),
    )?;
    let error = amper_edit::tree::read_branch(&variant).expect_err("rooted nested prefab accepted");
    assert!(error.to_string().contains("must be relative"), "{error}");
    Ok(())
}

#[test]
fn prefab_paths_must_be_relative() {
    let scene = std::path::Path::new("project/scene.json");
    for bad in ["", "/etc/hosts"] {
        assert!(
            prefab_source(scene, std::path::Path::new(bad)).is_err(),
            "{bad}"
        );
    }
    #[cfg(windows)]
    for bad in [
        r"C:lamp.prefab.json",
        r"C:\lamp.prefab.json",
        r"\\server\share\a.json",
    ] {
        assert!(
            prefab_source(scene, std::path::Path::new(bad)).is_err(),
            "{bad}"
        );
    }
    for good in ["lamp.prefab.json", "../shared/lamp.prefab.json"] {
        assert!(
            prefab_source(scene, std::path::Path::new(good)).is_ok(),
            "{good}"
        );
    }
}

#[test]
fn moving_many_is_all_or_nothing() {
    use amper_edit::{Entity, JsonScene, SceneAdapter, Transform};
    let at = |x| Transform::at(glam::Vec3::new(x, 0., 0.));
    let all = ["a", "a!", "a/child", "b", "c"].map(|id| (id.to_owned(), Entity::default()));
    let mut scene = JsonScene::new("game.json".into(), all.into());
    let before = scene.entities.clone();
    let mut flat = Transform::default();
    flat.scale.x = 0.;
    // A parent, an entity that isn't there, a pose that can't be, and the wrong order.
    for bad in [
        [("a", at(1.)), ("c", at(2.))],
        [("b", at(1.)), ("bb", at(2.))],
        [("b", at(1.)), ("c", flat)],
        [("c", at(1.)), ("b", at(2.))],
    ] {
        assert!(!scene.move_many(&bad));
        assert_eq!(scene.entities, before);
    }
    let revision = scene.edit_revision();
    assert!(scene.move_many(&[("a!", at(1.)), ("c", at(2.))]));
    assert_eq!(scene.entities["a!"].transform, at(1.));
    assert_eq!(scene.entities["b"], before["b"]);
    assert_eq!(scene.entities["c"].transform, at(2.));
    assert_ne!(scene.edit_revision(), revision);
}
