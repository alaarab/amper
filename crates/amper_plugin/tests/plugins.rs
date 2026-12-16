use amper_edit::{Entity, History, JsonScene, SceneAdapter};
use amper_plugin::*;
use std::{fs, io::Result, path::Path};

fn setup() -> Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    install(
        root.path(),
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/selection"),
    )?;
    Ok(root)
}
#[test]
fn lifecycle() -> Result<()> {
    let tmp = setup()?;
    let root = tmp.path();
    assert!(settings(root)?.is_empty());
    enable(root, "selection", true)?;
    assert!(settings(root)?.contains("selection"));
    let p = root.join("addons/selection");
    let mut r = Registry::default();
    r.reload(&p)?;
    assert_eq!(r.active["selection"].docks.len(), 1);
    r.unload("selection");
    assert!(r.active.is_empty());
    r.reload(&p)?;
    r.reload(&p)?;
    assert_eq!(r.active.len(), 1);
    enable(root, "selection", false)?;
    assert!(settings(root)?.is_empty());
    Ok(())
}
#[test]
fn mismatch_preserves_last_registration() -> Result<()> {
    let tmp = setup()?;
    let p = tmp.path().join("addons/selection");
    let mut r = Registry::default();
    r.reload(&p)?;
    let file = p.join("plugin.json");
    let data = fs::read_to_string(&file)?;
    for bad in [
        data.replace("\"api\": 1", "\"api\": 2"),
        data.replace(">=0.2, <0.4", "^0.4"),
        "{".into(),
    ] {
        fs::write(&file, bad)?;
        assert!(r.reload(&p).is_err());
        assert_eq!(r.active["selection"].tools.len(), 2);
    }
    Ok(())
}
#[test]
fn undo_after_unload() -> Result<()> {
    let tmp = setup()?;
    let mut r = Registry::default();
    r.reload(&tmp.path().join("addons/selection"))?;
    let mut h = History::default();
    let mut s = JsonScene::new(
        Default::default(),
        [("node".into(), Entity::default())].into(),
    );
    r.active["selection"].tools[0].apply(&mut s, &mut h, "node")?;
    r.unload("selection");
    h.undo(&mut s)?;
    assert_eq!(s.read("node"), Some(Entity::default()));
    h.redo(&mut s)?;
    assert_eq!(s.read("node").unwrap().transform.translation.y, 0.25);
    Ok(())
}

#[test]
fn failed_install_does_not_replace_package() -> Result<()> {
    let tmp = setup()?;
    let root = tmp.path();
    assert!(
        install(
            root,
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/selection")
        )
        .is_err()
    );
    assert!(enable(root, "../selection", true).is_err());
    fs::write(root.join("plugins.json"), r#"["../selection"]"#)?;
    assert!(settings(root).is_err());
    Ok(())
}

#[test]
fn property_step_undo() -> Result<()> {
    let tmp = setup()?;
    let mut registry = Registry::default();
    registry.reload(&tmp.path().join("addons/selection"))?;
    let mut node = Entity::default();
    let ext = &registry.active["selection"];
    node.components.insert(
        "Light".into(),
        [(
            "power".into(),
            ext.components["Beacon"].fields["radius"].clone(),
        )]
        .into(),
    );
    let mut scene = JsonScene::new(Default::default(), [("node".into(), node.clone())].into());
    let mut history = History::default();
    ext.tools[1].apply(&mut scene, &mut history, "node")?;
    assert_eq!(
        scene.read("node").unwrap().components["Light"]["power"].value,
        amper_edit::Value::Number(2.25)
    );
    history.undo(&mut scene)?;
    assert_eq!(scene.read("node"), Some(node));
    Ok(())
}

#[test]
fn duplicate_shortcut_is_released_on_unload() -> Result<()> {
    let tmp = setup()?;
    let source = tmp.path().join("addons/selection");
    let second = tmp.path().join("addons/second");
    fs::create_dir(&second)?;
    let data = fs::read_to_string(source.join("plugin.json"))?
        .replace("selection", "second")
        .replace("Beacon", "Marker")
        .replace("power", "range");
    fs::write(second.join("plugin.json"), data)?;
    let mut registry = Registry::default();
    registry.reload(&source)?;
    assert!(registry.reload(&second).is_err());
    registry.unload("selection");
    registry.reload(&second)?;
    Ok(())
}

#[test]
fn broken_package_does_not_hide_siblings() -> Result<()> {
    let tmp = setup()?;
    let root = tmp.path();
    let bad = root.join("addons/broken");
    fs::create_dir(&bad)?;
    fs::write(bad.join("plugin.json"), "{")?;
    assert_eq!(installed(root)?.len(), 2);
    assert!(enable(root, "broken", true).is_err());
    install(
        root,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/diamond"),
    )?;
    let mut registry = Registry::default();
    registry.reload(&root.join("addons/diamond"))?;
    assert_eq!(registry.active["diamond"].gizmos[0].lines.len(), 4);
    Ok(())
}

#[test]
fn reserved_component_collision_preserves_previous_version() -> Result<()> {
    let tmp = setup()?;
    let path = tmp.path().join("addons/selection");
    let mut registry = Registry::default();
    registry.reload(&path)?;
    let file = path.join("plugin.json");
    fs::write(
        &file,
        fs::read_to_string(&file)?.replace("Beacon", "Appearance"),
    )?;
    assert!(
        registry
            .reload_checked(&path, &["Appearance".into()].into())
            .is_err()
    );
    assert!(
        registry.active["selection"]
            .components
            .contains_key("Beacon")
    );
    Ok(())
}

#[test]
fn sequencer_shortcut_is_reserved() -> Result<()> {
    let dir = setup()?;
    let source = dir.path().join("addons/selection");
    let manifest = source.join("plugin.json");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)?.replace("F10", "F9"),
    )?;
    assert!(Registry::default().reload(&source).is_err());
    Ok(())
}

#[test]
fn scripts_register_controls_and_undo() -> Result<()> {
    let mut registry = Registry::default();
    registry.reload(&Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/script_tools"))?;
    let ext = &registry.active["script_tools"];
    assert_eq!(ext.docks[0].buttons[0], ext.tools[0].label);
    assert!(ext.tools[1].property.is_some());
    let mut scene = JsonScene::new(Default::default(), [("a".into(), Entity::default())].into());
    let mut history = History::default();
    ext.tools[0].apply(&mut scene, &mut history, "a")?;
    assert_eq!(scene.read("a").unwrap().transform.translation.y, 0.25);
    ext.tools[1].apply(&mut scene, &mut history, "a")?;
    assert!(matches!(
        scene.read("a").unwrap().components["Placement"]["step"].value,
        amper_edit::Value::Int { value: 500, .. }
    ));
    history.undo(&mut scene)?;
    history.undo(&mut scene)?;
    assert_eq!(scene.read("a").unwrap(), Entity::default());
    Ok(())
}
