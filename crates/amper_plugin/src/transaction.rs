use super::*;
use amper_edit::{Document, Entity, JsonScene, tree};

#[derive(Deserialize)]
pub enum Operation {
    Sample(String),
    Finish(String),
    Cancel(String),
    Create(String, Entity),
    Delete(String),
    Reparent(String, Option<String>),
    Set(String, String, String, Value),
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Transaction {
    pub operations: Vec<Operation>,
    #[serde(default)]
    pub drag: bool,
}
impl Transaction {
    pub fn apply(self, scene: &mut dyn SceneAdapter, history: &mut History) -> Result<()> {
        match self.operations.as_slice() {
            [Operation::Cancel(key)] => return history.finish_plugin_gesture(scene, key, true),
            [Operation::Finish(key)] => return history.finish_plugin_gesture(scene, key, false),
            _ => {}
        }
        let mut gesture = None;
        let before = snapshot_scene(scene)?;
        let mut doc = before.clone();
        // Track original identities through sequential moves, even when a path is reused.
        let mut paths: std::collections::BTreeMap<_, _> =
            before.keys().map(|id| (id.clone(), id.clone())).collect();
        let mut structural = false;
        let mut displaced = std::collections::BTreeSet::new();
        for op in self.operations {
            match op {
                Operation::Sample(key) if gesture.is_none() && !key.is_empty() => {
                    gesture = Some(key)
                }
                Operation::Finish(_) | Operation::Cancel(_) | Operation::Sample(_) => {
                    return Err(Error::other("Invalid gesture"));
                }
                Operation::Create(id, e) => {
                    if id.split('/').any(|p| {
                        p.is_empty() || matches!(p, "." | "..") || p.contains(['\\', '\0'])
                    }) || !e.opaque.is_empty()
                        || doc.insert(id, e).is_some()
                    {
                        return Err(Error::other("Invalid or occupied node"));
                    }
                }
                Operation::Delete(id) => {
                    let n = doc.len();
                    doc.retain(|p, _| !tree::within(p, &id));
                    paths.retain(|p, _| !tree::within(p, &id));
                    if n == doc.len() {
                        return Err(Error::other("Missing branch"));
                    }
                }
                Operation::Reparent(id, parent) => {
                    let mut staged = JsonScene::new(PathBuf::new(), doc);
                    for (from, to) in tree::move_selection(
                        &mut staged,
                        &mut History::default(),
                        &[id],
                        parent.as_deref(),
                    )? {
                        structural = true;
                        let moved: Vec<_> = paths
                            .keys()
                            .filter(|p| tree::within(p, &from))
                            .cloned()
                            .collect();
                        for path in moved {
                            let original = paths.remove(&path).unwrap();
                            displaced.insert(original.clone());
                            paths.insert(format!("{to}{}", &path[from.len()..]), original);
                        }
                    }
                    doc = staged.entities;
                }
                Operation::Set(id, c, k, v) => {
                    let field = doc
                        .get_mut(&id)
                        .and_then(|e| e.components.get_mut(&c))
                        .and_then(|c| c.get_mut(&k))
                        .ok_or_else(|| Error::other("Missing property"))?;
                    if std::mem::discriminant(&field.value) != std::mem::discriminant(&v) {
                        return Err(Error::other("Wrong property type"));
                    }
                    field.value = v;
                }
            }
        }
        let changes = before
            .keys()
            .chain(doc.keys())
            .filter(|id| before.get(*id) != doc.get(*id))
            .map(|id| (id.clone(), doc.get(id).cloned()))
            .collect();
        if structural {
            let mut moves: Vec<_> = paths
                .into_iter()
                // A returned child still shields its path from an ancestor move.
                .filter(|(_, from)| displaced.contains(from))
                .map(|(to, from)| (from, to))
                .collect();
            moves.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
            return tree::commit_move(scene, history, changes, moves, gesture);
        }
        if let Some(key) = gesture {
            return history.plugin_sample(scene, key, changes);
        }
        history.batch(scene, changes, self.drag)
    }
}
pub fn snapshot_scene(scene: &dyn SceneAdapter) -> Result<Document> {
    scene
        .ids()
        .into_iter()
        .map(|id| {
            Ok((
                id.clone(),
                scene
                    .read(&id)
                    .ok_or_else(|| Error::other("Missing node"))?,
            ))
        })
        .collect()
}
impl Snapshot {
    pub fn transaction(&self, bytes: &[u8]) -> Result<Transaction> {
        let mut t: Transaction = serde_json::from_slice(bytes)?;
        for op in &mut t.operations {
            if let Operation::Sample(key) | Operation::Finish(key) | Operation::Cancel(key) = op {
                *key = format!("{}/{}", self._dir.path().display(), key);
            }
        }
        Ok(t)
    }
    pub fn request(&self, data: serde_json::Value) -> Result<Vec<u8>> {
        let file = tempfile::NamedTempFile::new()?;
        serde_json::to_writer(file.as_file(), &data)?;
        invoke(&self.path, &format!("@{}", file.path().display()))
    }
}
struct Offline;
impl amper_script::Host for Offline {
    fn input(&self, _: &str) -> i64 {
        0
    }
    fn effect(&mut self, _: &str, _: amper_script::Effect) {}
}
pub(super) fn script(src: &str, e: &mut Entity) -> Result<()> {
    let mut runtime = amper_script::Runtime::default();
    runtime.reload(src).map_err(Error::other)?;
    let mut target = e.clone();
    target.components.remove("Script");
    runtime.program().attach(&mut target);
    let mut scene = JsonScene::new(PathBuf::new(), [("target".into(), target)].into());
    runtime
        .tick(&mut scene, &mut Offline)
        .map_err(Error::other)?;
    let mut updated = scene
        .read("target")
        .ok_or_else(|| Error::other("Missing target"))?;
    for (name, field) in updated.components.remove("Script").unwrap_or_default() {
        if let Some((component, key)) = name.split_once("__")
            && !component.is_empty()
            && !key.is_empty()
            && !matches!(component, "Script" | "ScriptResource")
        {
            let fields = updated.components.entry(component.to_owned()).or_default();
            if let Some(old) = fields.get_mut(key) {
                if std::mem::discriminant(&old.value) != std::mem::discriminant(&field.value) {
                    return Err(Error::other("Wrong field type"));
                }
                old.value = field.value;
                if !old.valid() {
                    return Err(Error::other("Invalid property value"));
                }
            } else {
                fields.insert(key.to_owned(), field);
            }
        }
    }
    if let Some(resource) = e.components.get("ScriptResource") {
        updated
            .components
            .insert("ScriptResource".into(), resource.clone());
    }
    if let Some(old) = e.components.get("Script") {
        updated.components.insert("Script".into(), old.clone());
    }
    *e = updated;
    Ok(())
}

#[test]
fn compound_script_create_reparent_delete() -> Result<()> {
    let mut s = JsonScene::new(
        PathBuf::new(),
        [
            ("a".into(), Entity::default()),
            ("b".into(), Entity::default()),
        ]
        .into(),
    );
    let mut h = History::default();
    let mut node = Entity::default();
    script("fn ready() { translate(Vec3(1.0, 0.0, 0.0)); }", &mut node)?;
    assert_eq!(node.transform.translation.x, 1.);
    Transaction {
        operations: vec![
            Operation::Create("a/c".into(), node),
            Operation::Reparent("a/c".into(), Some("b".into())),
            Operation::Delete("a".into()),
        ],
        drag: false,
    }
    .apply(&mut s, &mut h)?;
    assert!(s.read("b/c").is_some());
    h.undo(&mut s)?;
    assert!(s.read("a").is_some() && s.read("b/c").is_none());
    Ok(())
}

#[test]
fn drag_groups_samples_and_rejects_partial_changes() -> Result<()> {
    let mut e = Entity::default();
    e.components.insert(
        "Light".into(),
        serde_json::from_str(r#"{"power":{"kind":"f32","range":[0,10],"value":{"Number":2}}}"#)?,
    );
    let mut s = JsonScene::new(PathBuf::new(), [("a".into(), e.clone())].into());
    let mut history = History::default();
    let set = |n| Operation::Set("a".into(), "Light".into(), "power".into(), Value::Number(n));
    for n in [3., 3., 2.] {
        Transaction {
            operations: vec![Operation::Sample("zero".into()), set(n)],
            drag: false,
        }
        .apply(&mut s, &mut history)?;
        history.end_drag();
    }
    history.finish_plugin_gesture(&mut s, "zero", true)?;
    assert_eq!(s.read("a"), Some(e.clone()));
    for n in [3., 4.] {
        Transaction {
            operations: vec![Operation::Sample("test".into()), set(n)],
            drag: false,
        }
        .apply(&mut s, &mut history)?;
        history.end_drag();
    }
    Transaction {
        operations: vec![Operation::Cancel("test".into())],
        drag: false,
    }
    .apply(&mut s, &mut history)?;
    assert_eq!(s.read("a"), Some(e.clone()));
    for n in [3., 4.] {
        Transaction {
            operations: vec![set(n)],
            drag: true,
        }
        .apply(&mut s, &mut history)?;
    }
    history.end_drag();
    history.undo(&mut s)?;
    assert_eq!(s.read("a"), Some(e.clone()));
    assert!(
        Transaction {
            operations: vec![set(5.), Operation::Delete("absent".into())],
            drag: false
        }
        .apply(&mut s, &mut history)
        .is_err()
    );
    assert_eq!(s.read("a"), Some(e));
    history.plugin_sample(&mut s, "noop".into(), Default::default())?;
    history.redo(&mut s)?;
    assert_eq!(
        s.read("a").unwrap().components["Light"]["power"].value,
        Value::Number(4.)
    );
    Ok(())
}

#[test]
fn reparent_moves_references_and_tracks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scene.json");
    let anim = path.with_extension("anim.json");
    std::fs::write(
        &anim,
        r#"{"clips":{"idle":{"tracks":[{"node":"a/c","property":"visible"}]}}}"#,
    )?;
    let mut watcher = Entity::default();
    watcher
        .components
        .entry("Follow".into())
        .or_default()
        .insert("target".into(), amper_edit::Field::node("a/c", ""));
    let mut s = JsonScene::new(
        path,
        [
            ("a".into(), Entity::default()),
            ("a/c".into(), Entity::default()),
            ("b".into(), watcher),
        ]
        .into(),
    );
    let mut h = History::default();
    Transaction {
        operations: vec![Operation::Reparent("a".into(), Some("b".into()))],
        drag: false,
    }
    .apply(&mut s, &mut h)?;
    assert_eq!(
        s.read("b").unwrap().components["Follow"]["target"].value,
        Value::Text("b/a/c".into())
    );
    assert!(std::fs::read_to_string(&anim)?.contains("b/a/c"));
    h.undo(&mut s)?;
    assert!(s.read("a/c").is_some());
    assert!(!std::fs::read_to_string(&anim)?.contains("b/a/c"));
    Transaction {
        operations: vec![
            Operation::Sample("move".into()),
            Operation::Reparent("a".into(), Some("b".into())),
        ],
        drag: false,
    }
    .apply(&mut s, &mut h)?;
    Transaction {
        operations: vec![Operation::Cancel("move".into())],
        drag: false,
    }
    .apply(&mut s, &mut h)?;
    assert!(!std::fs::read_to_string(anim)?.contains("b/a/c"));
    assert!(s.read("a/c").is_some());
    h.redo(&mut s)?;
    assert!(s.read("b/a/c").is_some());
    Ok(())
}

#[test]
fn undo_rebases_edited_tracks_to_the_most_specific_original_path() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("stage.json");
    let file = path.with_extension("sequence.json");
    let source = r#"{"tracks":[[{"content":{"Activation":["y",true]}}]]}"#;
    std::fs::write(&file, source)?;
    let anim = path.with_extension("anim.json");
    let keys = r#"{"clips":{"Scene":{"tracks":[{"node":"y","property":"visible"}]}}}"#;
    std::fs::write(&anim, keys)?;
    let doc = ["container", "branch", "y"]
        .map(|id| (id.to_owned(), Entity::default()))
        .into();
    JsonScene::new(path.clone(), doc).save()?;
    let mut scene = JsonScene::load_checked(&path)?;
    let mut history = History::default();
    Transaction {
        operations: vec![
            Operation::Reparent("branch".into(), Some("container".into())),
            Operation::Reparent("y".into(), Some("container/branch".into())),
        ],
        drag: false,
    }
    .apply(&mut scene, &mut history)?;
    let draft = scene.sequence_draft().unwrap();
    let pending = draft.pending()?.unwrap();
    let changed = source
        .replace("\"y\"", "\"container/branch/y\"")
        .replace("true", "false");
    draft.edit(&file, &pending, changed.as_bytes())?;
    let timeline = scene.animation_draft().unwrap();
    let tracks = timeline.pending()?.unwrap();
    let changed_keys = keys
        .replace(r#""y""#, r#""container/branch/y""#)
        .replace("visible", "power");
    timeline.edit(&anim, &tracks, changed_keys.as_bytes())?;
    let mut selected = "container/branch/y".to_owned();
    history.undo_selected(&mut scene, std::iter::once(&mut selected))?;
    assert_eq!(
        std::fs::read_to_string(anim)?,
        keys.replace("visible", "power")
    );
    assert_eq!(selected, "y");
    assert_eq!(
        std::fs::read_to_string(file)?,
        source.replace("true", "false")
    );
    Ok(())
}

#[test]
fn child_returning_to_original_path_keeps_both_bindings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scene.json");
    let anim = path.with_extension("anim.json");
    let sequence = path.with_extension("sequence.json");
    let tracks = r#"{"clips":{"Scene":{"tracks":[{"node":"a/c","property":"visible"}]}}}"#;
    let activation = r#"{"tracks":[[{"content":{"Activation":["a/c",true]}}]]}"#;
    std::fs::write(&anim, tracks)?;
    std::fs::write(&sequence, activation)?;
    let mut s = JsonScene::new(
        path,
        ["a", "a/c", "b"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut h = History::default();
    Transaction {
        operations: vec![
            Operation::Reparent("a/c".into(), None),
            Operation::Reparent("a".into(), Some("b".into())),
            Operation::Create("a".into(), Entity::default()),
            Operation::Reparent("c".into(), Some("a".into())),
        ],
        drag: false,
    }
    .apply(&mut s, &mut h)?;
    for undo in [false, true] {
        if undo {
            h.undo(&mut s)?;
        }
        assert!(s.read("a/c").is_some());
        assert_eq!(std::fs::read_to_string(&anim)?, tracks);
        assert_eq!(std::fs::read_to_string(&sequence)?, activation);
    }
    Ok(())
}
