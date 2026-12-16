//! JSON scene queries and persisted edits from the command line.

use amper_edit::{Entity, History, JsonScene, SceneAdapter};
use std::io;

/// Execute a scene operation, printing query results as JSON or saving mutations to the source
/// file.
///
/// # Errors
///
/// Reports invalid operations and scene loading, serialization or save errors.
pub fn run(args: &[String]) -> io::Result<()> {
    if args == ["--help"] {
        println!("amper {}", usage());
        return Ok(());
    }
    let [command, path, rest @ ..] = args else {
        return Err(usage());
    };
    let mut scene = JsonScene::load(path)?;
    if let Some(value) = execute(&mut scene, command, rest)? {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        scene.save()?;
    }
    Ok(())
}
fn usage() -> io::Error {
    io::Error::other(
        "scene list FILE | get FILE ID [POINTER] | set FILE ID POINTER JSON | add FILE ID [JSON | --prefab PATH] | remove FILE ID | move FILE ID X Y Z",
    )
}
fn execute(
    s: &mut dyn SceneAdapter,
    cmd: &str,
    args: &[String],
) -> io::Result<Option<serde_json::Value>> {
    if cmd == "list" && args.is_empty() {
        return Ok(Some(serde_json::to_value(s.ids())?));
    }
    let [id, rest @ ..] = args else {
        return Err(usage());
    };
    let current = s.read(id);
    let after = if cmd == "add" {
        if current.is_some() {
            return Err(io::Error::other("duplicate id"));
        }
        Some(match rest {
            [] => Entity::default(),
            [json] => serde_json::from_str(json)?,
            [flag, file] if flag == "--prefab" => Entity::instance(s.path(), file.into())?,
            _ => return Err(usage()),
        })
    } else {
        let mut e = current.ok_or_else(|| io::Error::other("unknown entity"))?;
        let missing = || io::Error::other("unknown JSON pointer");
        match (cmd, rest) {
            ("get", []) => return Ok(Some(serde_json::to_value(e)?)),
            ("get", [ptr]) => {
                return Ok(Some(
                    serde_json::to_value(e)?
                        .pointer(ptr)
                        .ok_or_else(missing)?
                        .clone(),
                ));
            }
            ("remove", []) => None,
            ("move", [x, y, z]) => {
                for (i, n) in [x, y, z].into_iter().enumerate() {
                    e.transform.translation[i] = n.parse().map_err(io::Error::other)?
                }
                Some(e)
            }
            ("set", [ptr, json]) => {
                let parts: Vec<_> = ptr.split('/').collect();
                if !matches!(
                    parts.as_slice(),
                    ["", "transform", "translation" | "scale", "0" | "1" | "2"]
                        | ["", "transform", "rotation"]
                        | ["", "components", _, _, "value", "Bool" | "Number" | "Text"]
                        | ["", "components", _, _, "value", "Choice", "selected"]
                        | ["", "components", _, _, "value", "Int", "value"]
                        | ["", "components", _, _, "value", "Asset", "path"]
                        | ["", "components", _, _, "value", "Vec2" | "Vec3" | "Color"]
                        | [
                            "",
                            "components",
                            _,
                            _,
                            "value",
                            "Vec2" | "Vec3" | "Color",
                            "0" | "1" | "2" | "3"
                        ]
                ) {
                    return Err(io::Error::other(
                        "expected editable transform or component value",
                    ));
                }
                let mut value = serde_json::to_value(&e)?;
                *value.pointer_mut(ptr).ok_or_else(missing)? = serde_json::from_str(json)?;
                let mut edited: Entity = serde_json::from_value(value)?;
                edited.prefab = e.prefab;
                Some(edited)
            }
            _ => return Err(usage()),
        }
    };
    History::default().set(s, id, after)?;
    Ok(None)
}
#[test]
fn commands_match_overlay_bytes() {
    let mut s = JsonScene::new(Default::default(), Default::default());
    let mut overlay = JsonScene::new(Default::default(), Default::default());
    let mut h = History::default();
    let call = |s: &mut JsonScene, cmd, args: &[&str]| {
        execute(
            s,
            cmd,
            &args.iter().map(|v| v.to_string()).collect::<Vec<_>>(),
        )
        .unwrap()
    };
    call(&mut s, "add", &["tree"]);
    assert_eq!(
        call(&mut s, "list", &[]).unwrap(),
        serde_json::json!(["tree"])
    );
    call(&mut s, "move", &["tree", "1", "2", "3"]);
    call(&mut s, "set", &["tree", "/transform/scale/0", "1.25"]);
    assert_eq!(
        call(&mut s, "get", &["tree", "/transform/scale/0"]).unwrap(),
        1.25
    );
    let mut e = Entity::default();
    e.transform.translation = [1., 2., 3.].into();
    e.transform.scale.x = 1.25;
    h.set(&mut overlay, "tree", Some(e)).unwrap();
    assert_eq!(s.encode().unwrap(), overlay.encode().unwrap());
    call(&mut s, "remove", &["tree"]);
    assert!(s.ids().is_empty());
}

#[cfg(unix)]
#[test]
fn saved_instance_matches_inspector_and_rejects_invalid_edit() -> io::Result<()> {
    use amper_edit::{Field, Value};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("layout.json");
    let mut base = Entity::default();
    base.components.insert(
        "Paint".into(),
        [(
            "weight".into(),
            Field {
                doc: None,
                kind: "f32".into(),
                range: Some([0., 1.]),
                value: Value::Number(0.25),
            },
        )]
        .into(),
    );
    std::fs::write(dir.path().join("base.json"), serde_json::to_vec(&base)?)?;
    std::fs::write(&path, b"{}\n")?;
    let call = |cmd: &str, tail: &[&str]| {
        let mut args = vec![
            cmd.to_owned(),
            path.to_string_lossy().into_owned(),
            "A/B".into(),
        ];
        args.extend(tail.iter().map(|s| s.to_string()));
        run(&args)
    };
    call("add", &["--prefab", "base.json"])?;
    call("move", &["1.25", "0", "-1"])?;
    let ptr = "/components/Paint/weight/value/Number";
    call("set", &[ptr, "0.8"])?;
    let mut overlay = JsonScene::new(path.clone(), Default::default());
    let mut e = Entity::instance(&path, "base.json".into())?;
    e.transform.translation = [1.25, 0., -1.].into();
    e.components
        .get_mut("Paint")
        .unwrap()
        .get_mut("weight")
        .unwrap()
        .value = Value::Number(0.8);
    History::default().set(&mut overlay, "A/B", Some(e))?;
    assert_eq!(std::fs::read(&path)?, overlay.encode()?);
    assert!(call("set", &[ptr, "2"]).is_err());
    assert!(call("set", &["/components/Paint/weight/range", "null"]).is_err());
    assert!(call("set", &["/components/Unknown/weight/value/Number", "1"]).is_err());
    assert_eq!(std::fs::read(&path)?, overlay.encode()?);
    Ok(())
}

#[test]
fn editor_sets_vector_axis_and_nested_integer() {
    use amper_edit::Edit;
    #[derive(Edit)]
    struct Settings {
        count: i64,
    }
    #[derive(Edit)]
    struct Display {
        settings: Settings,
        offset: [f32; 3],
    }
    let mut e = Entity::default();
    e.components.insert(
        "Display".into(),
        Display {
            settings: Settings { count: 2 },
            offset: [0.; 3],
        }
        .fields(),
    );
    let mut scene = JsonScene::new(Default::default(), [("a".into(), e)].into());
    for key in ["settings.count/value/Int/value", "offset/value/Vec3/1"] {
        let args = ["a".into(), format!("/components/Display/{key}"), "7".into()];
        execute(&mut scene, "set", &args).unwrap();
    }
    let fields = &scene.entities["a"].components["Display"];
    assert_eq!(
        fields["settings.count"].value,
        amper_edit::Value::Int { value: 7, step: 1 }
    );
    assert_eq!(
        fields["offset"].value,
        amper_edit::Value::Vec3([0., 7., 0.])
    );
}
