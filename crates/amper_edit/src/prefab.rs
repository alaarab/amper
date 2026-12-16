//! Resolve inherited branches and keep the immediate base for inspector and save.
use super::*;

#[derive(Clone, Debug, PartialEq)]
/// Link between a scene instance and the prefab values it inherits.
pub struct Prefab {
    /// Per axis, None uses instance placement. Some uses source coordinates,
    /// with true retaining an explicit override equal to its source.
    pub source_axes: [Option<bool>; 3],
    /// Prefab source located relative to the scene.
    pub file: PathBuf,
    /// Path within the source branch, or `None` for the prefab root.
    pub child: Option<String>,
    /// Resolved source state before this instance's overrides.
    pub base: Box<Entity>,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Stored {
    Plain(Entity),
    Instance {
        prefab: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child: Option<String>,
        overrides: Overrides,
    },
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Overrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    sibling_order: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hidden: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    local: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    removed_components: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    components: BTreeMap<String, Component>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    values: BTreeMap<String, BTreeMap<String, Scalar>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    translation: BTreeMap<String, f32>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    placement: BTreeMap<String, f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rotation: Option<Quat>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    angles: BTreeMap<String, f32>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    scale: BTreeMap<String, f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    opaque: Option<Vec<u8>>,
}
// An inherited override stores just its editable scalar. Schema, bounds
// and choice lists always come from the current prefab.
#[derive(Serialize, Deserialize)]
enum Scalar {
    Number(f64),
    Text(String),
    Bool(bool),
    Choice(String),
    Int(i64),
    Vec2([f32; 2]),
    Vec3([f32; 3]),
    Color([f32; 4]),
    Dictionary(std::collections::BTreeMap<String, crate::Atom>),
    Array(Vec<crate::Atom>),
    Asset(String),
}
impl Scalar {
    fn from_field(f: &Field) -> Self {
        match &f.value {
            Value::Number(v) => Self::Number(*v),
            Value::Int { value, .. } => Self::Int(*value),
            Value::Vec2(v) => Self::Vec2(*v),
            Value::Vec3(v) => Self::Vec3(*v),
            Value::Color(v) => Self::Color(*v),
            Value::Dictionary { items, .. } => Self::Dictionary(items.clone()),
            Value::Array { items, .. } => Self::Array(items.clone()),
            Value::Asset { path, .. } => Self::Asset(path.clone()),
            Value::Group(_) => unreachable!("groups are flattened before storage"),
            Value::Bool(v) => Self::Bool(*v),
            Value::Text(v) => Self::Text(v.clone()),
            Value::Choice { selected, .. } => Self::Choice(selected.clone()),
        }
    }
    fn apply(self, f: &mut Field) -> io::Result<()> {
        match (self, &mut f.value) {
            (Self::Number(v), Value::Number(n)) => *n = v,
            (Self::Int(v), Value::Int { value, .. }) => *value = v,
            (Self::Vec2(v), Value::Vec2(n)) => *n = v,
            (Self::Vec3(v), Value::Vec3(n)) => *n = v,
            (Self::Color(v), Value::Color(n)) => *n = v,
            (Self::Dictionary(v), Value::Dictionary { items, .. }) => *items = v,
            (Self::Array(v), Value::Array { items, .. }) => *items = v,
            (Self::Asset(v), Value::Asset { path, .. }) => *path = v,
            (Self::Bool(v), Value::Bool(b)) => *b = v,
            (Self::Text(v), Value::Text(s))
            | (Self::Choice(v), Value::Choice { selected: s, .. }) => *s = v,
            _ => return Err(io::Error::other("prefab field type changed")),
        }
        Ok(())
    }
}
impl Entity {
    /// Links this node to a prefab child and records its current state as the override baseline.
    pub fn link_child(&mut self, file: PathBuf, child: String) {
        self.detached = false;
        self.prefab = Some(Prefab {
            source_axes: Default::default(),
            file,
            child: Some(child),
            base: Box::new(self.clone()),
        });
    }
    /// Resolves the prefab relative to the scene, validates the whole branch and returns only its linked root.
    ///
    /// # Errors
    /// Fails if the source cannot be resolved or read, or the root or a descendant is invalid.
    pub fn instance(scene: &Path, file: PathBuf) -> io::Result<Self> {
        let (mut e, _) = crate::tree::read_branch(&source_file(scene, &file)?)?;
        if !e.valid() {
            return Err(io::Error::other("invalid prefab"));
        }
        e.prefab = Some(Prefab {
            source_axes: Default::default(),
            child: None,
            file,
            base: Box::new(e.clone()),
        });
        Ok(e)
    }
}
impl Overrides {
    fn has_transform(&self) -> bool {
        !self.translation.is_empty()
            || !self.placement.is_empty()
            || self.rotation.is_some()
            || !self.angles.is_empty()
            || !self.scale.is_empty()
    }
}
impl Stored {
    /// Expands a stored node using cached prefab branches and applies instance overrides.
    ///
    /// # Errors
    /// Fails if a source, child or override cannot be resolved.
    pub fn resolve(
        self,
        path: &Path,
        sources: &mut BTreeMap<PathBuf, (Entity, Document)>,
    ) -> io::Result<Entity> {
        let Self::Instance {
            child,
            prefab,
            overrides: o,
        } = self
        else {
            let Self::Plain(e) = self else { unreachable!() };
            return Ok(e);
        };
        let (root, children) = match sources.entry(prefab.clone()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let file = source_file(path, &prefab)?;
                entry.insert(crate::tree::read_branch(&file).map_err(|err| {
                    io::Error::new(err.kind(), format!("{} — {err}", file.display()))
                })?)
            }
        };
        let base = match &child {
            Some(id) => children.get(id).ok_or_else(|| {
                io::Error::other(format!("Missing child {id} in {}", prefab.display()))
            })?,
            None => root,
        };
        let mut e = base.clone();
        e.prefab = Some(Prefab {
            source_axes: std::array::from_fn(|i| {
                let key = i.to_string();
                let axis = o.translation.get(&key);
                (child.is_some()
                    && !base.local
                    && o.local.is_none()
                    && !o.placement.contains_key(&key))
                .then_some(axis == Some(&base.transform.translation[i]))
            }),
            file: prefab,
            child,
            base: Box::new(base.clone()),
        });
        Self::apply_overrides(e, o)
    }
    fn apply_overrides(mut e: Entity, o: Overrides) -> io::Result<Entity> {
        // Legacy sparse axes are world-space. A frame change is only safe
        // when the override supplies a complete, independent pose.
        if o.has_transform()
            && o.local.unwrap_or(false) != e.local
            && !(o.local.is_some()
                && o.translation.len() == 3
                && o.scale.len() == 3
                && o.rotation.is_some()
                && o.angles.is_empty()
                && o.placement.is_empty())
        {
            return Err(io::Error::other(
                "Prefab Local/World mode conflicts with sparse transform overrides. Restore the source mode and revert the axes before switching.",
            ));
        }
        for c in o.removed_components {
            e.components.remove(&c);
            if o.components.contains_key(&c) {
                return Err(io::Error::other("invalid removed component"));
            }
        }
        for (c, fields) in o.components {
            let component = e.components.entry(c).or_default();
            for (k, f) in fields {
                if let Some(current) = component.get_mut(&k) {
                    if !f.valid() {
                        return Err(io::Error::other("Invalid local field"));
                    }
                    Scalar::from_field(&f).apply(current)?;
                } else {
                    component.insert(k, f);
                }
            }
        }
        for (c, values) in o.values {
            for (k, value) in values {
                let field = e
                    .components
                    .get_mut(&c)
                    .and_then(|v| v.get_mut(&k))
                    .ok_or_else(|| io::Error::other(format!("Missing inherited {c}.{k}. Restore the field or retarget its override in the scene file")))?;
                value.apply(field)?;
            }
        }
        if let Some(local) = o.local {
            e.local = local;
        }
        for (axis, delta) in o.placement {
            if e.local {
                continue;
            }
            let i = axis.parse::<usize>().map_err(io::Error::other)?;
            *e.transform
                .translation
                .as_mut()
                .get_mut(i)
                .ok_or_else(missing)? += delta;
        }
        if let Some(hidden) = o.hidden {
            e.hidden = hidden;
        }
        if let Some(order) = o.sibling_order {
            e.sibling_order = order;
        }
        if let Some(v) = o.opaque {
            e.opaque = v
        }
        if o.angles.is_empty() {
            if let Some(r) = o.rotation {
                e.transform.rotation = r;
            }
        } else {
            let (x, y, z) = e.transform.rotation.to_euler(glam::EulerRot::XYZ);
            let mut a = [x, y, z];
            for (i, n) in o.angles {
                *a.get_mut(i.parse::<usize>().map_err(io::Error::other)?)
                    .ok_or_else(missing)? = n;
            }
            // Euler conversion is lossy. Keep the exact authored quaternion
            // while its unedited axes still agree with the current source.
            e.transform.rotation = o
                .rotation
                .filter(|q| {
                    let (x, y, z) = q.to_euler(glam::EulerRot::XYZ);
                    [x, y, z]
                        .into_iter()
                        .zip(a)
                        .all(|(x, y)| (x - y).abs() < 1e-5)
                })
                .unwrap_or_else(|| Quat::from_euler(glam::EulerRot::XYZ, a[0], a[1], a[2]));
        }
        for (v, axes) in [
            (&mut e.transform.translation, o.translation),
            (&mut e.transform.scale, o.scale),
        ] {
            for (i, n) in axes {
                *v.as_mut()
                    .get_mut(i.parse::<usize>().map_err(io::Error::other)?)
                    .ok_or_else(|| io::Error::other("invalid axis"))? = n
            }
        }
        Ok(e)
    }
    /// Captures a plain entity or the differences from its linked base.
    ///
    /// # Errors
    /// Fails if changes cannot be represented as prefab overrides.
    pub fn snapshot(e: &Entity) -> io::Result<Self> {
        let Some(p) = &e.prefab else {
            return Ok(Self::Plain(e.clone()));
        };
        let b = &p.base;
        let mut o = Overrides::default();
        for (c, fields) in &b.components {
            let Some(current) = e.components.get(c) else {
                o.removed_components.push(c.clone());
                continue;
            };
            if !fields.keys().all(|k| current.contains_key(k)) {
                return Err(io::Error::other("cannot remove inherited fields"));
            }
        }
        for (c, fields) in &e.components {
            if !b.components.contains_key(c) {
                o.components.insert(c.clone(), fields.clone());
                continue;
            }
            for (k, f) in fields {
                if let Some(old) = b.components[c].get(k) {
                    if old != f {
                        let mut checked = old.clone();
                        Scalar::from_field(f).apply(&mut checked)?;
                        if checked != *f {
                            return Err(io::Error::other("cannot change inherited schema"));
                        }
                        o.values
                            .entry(c.clone())
                            .or_default()
                            .insert(k.clone(), Scalar::from_field(f));
                    }
                } else {
                    o.components
                        .entry(c.clone())
                        .or_default()
                        .insert(k.clone(), f.clone());
                }
            }
        }
        let t = e.transform;
        // Equal numbers in different coordinate frames cannot inherit future axis edits.
        let different_frame = e.local != b.local;
        for i in 0..3 {
            if different_frame
                || t.translation[i] != b.transform.translation[i]
                || p.source_axes[i] == Some(true)
            {
                o.translation.insert(i.to_string(), t.translation[i]);
            }
            if different_frame || t.scale[i] != b.transform.scale[i] {
                o.scale.insert(i.to_string(), t.scale[i]);
            }
        }
        if different_frame {
            o.rotation = Some(t.rotation);
        } else if t.rotation != b.transform.rotation {
            let (x, y, z) = t.rotation.to_euler(glam::EulerRot::XYZ);
            let (u, v, w) = b.transform.rotation.to_euler(glam::EulerRot::XYZ);
            for (i, (angle, old)) in [x, y, z].into_iter().zip([u, v, w]).enumerate() {
                if (angle - old).abs() > 1e-5 {
                    o.angles.insert(i.to_string(), angle);
                }
            }
            o.rotation = Some(t.rotation);
            if o.angles.len() == 3 {
                o.angles.clear();
            }
        }
        o.local = (different_frame || (e.local && o.has_transform())).then_some(e.local);
        o.hidden = (e.hidden != b.hidden).then_some(e.hidden);
        o.sibling_order = (e.sibling_order != b.sibling_order).then(|| e.sibling_order.clone());
        o.opaque = (e.opaque != b.opaque).then(|| e.opaque.clone());
        Ok(Self::Instance {
            prefab: p.file.clone(),
            child: p.child.clone(),
            overrides: o,
        })
    }
}

/// Replay each layer's own delta, from the changed ancestor out to the scene.
#[cfg(not(target_arch = "wasm32"))]
fn rebase_link(
    entity: &Entity,
    owner: &Path,
    target: &Path,
    base: &Entity,
    children: &Document,
) -> io::Result<Option<Entity>> {
    let Some(link) = &entity.prefab else {
        return Ok(None);
    };
    let Ok(file) = source_file(owner, &link.file).and_then(|f| f.canonicalize()) else {
        return Ok(None);
    };
    let source = if file == target {
        match &link.child {
            Some(key) => children.get(key).ok_or_else(missing)?,
            None => base,
        }
        .clone()
    } else if let Some(source) = rebase_link(&link.base, &file, target, base, children)? {
        if link.base.local
            && !source.local
            && let Some(name) = &link.child
        {
            // A newly world-space child also inherits the variant's placement.
            let mut cache = Sources::from([(target.to_owned(), (base.clone(), children.clone()))]);
            expand(&file, &std::fs::read(&file)?, &mut Vec::new(), &mut cache)?
                .1
                .remove(name)
                .ok_or_else(missing)?
        } else {
            source
        }
    } else {
        return Ok(None);
    };
    let Stored::Instance {
        prefab,
        child,
        mut overrides,
    } = Stored::snapshot(entity)?
    else {
        unreachable!()
    };
    // Promoting a locally added field makes it inherited on the originating instance.
    for (name, fields) in &mut overrides.components {
        if let Some(inherited) = source.components.get(name) {
            fields.retain(|key, value| inherited.get(key) != Some(value));
        }
    }
    let mut next = source.clone();
    next.prefab = Some(Prefab {
        source_axes: link.source_axes,
        file: prefab,
        child,
        base: Box::new(source),
    });
    let next = Stored::apply_overrides(next, overrides)?;
    if !next.valid() {
        return Err(io::Error::other("Invalid prefab override"));
    }
    Ok(Some(next))
}

/// Rebase only matching instances, including unsaved overrides. Validate all
/// changes before touching the adapter and roll them back on a failed write.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_prefab(
    scene: &mut dyn SceneAdapter,
    path: &Path,
    expected: &[u8],
    bytes: &[u8],
) -> io::Result<usize> {
    save_prefab_with_history(scene, path, expected, bytes, &mut History::default())
}

/// Fully resolved prefab branches as they appeared when leaving a scene tab.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct ParkedPrefabs(Sources);

#[cfg(not(target_arch = "wasm32"))]
impl ParkedPrefabs {
    /// Remember inherited children even if only an ancestor file changes.
    pub fn capture(scene: &dyn SceneAdapter, history: &History) -> io::Result<Self> {
        let mut sources = Sources::new();
        let saved = history
            .undo
            .iter()
            .chain(&history.redo)
            .flat_map(|g| &g.changes)
            .flat_map(|c| c.before.iter().chain(&c.after))
            .filter_map(|e| e.prefab.as_ref().map(|p| p.file.clone()));
        for file in scene
            .ids()
            .into_iter()
            .filter_map(|id| scene.read(&id)?.prefab.map(|p| p.file))
            .chain(saved)
        {
            let path = source_file(scene.path(), &file)?;
            if let std::collections::btree_map::Entry::Vacant(entry) = sources.entry(path.clone()) {
                entry.insert(decode(&path, &std::fs::read(&path)?)?);
            }
        }
        Ok(Self(sources))
    }
    /// Stage every dependent branch and history edit before modifying the parked scene.
    pub fn refresh(&self, scene: &mut dyn SceneAdapter, history: &mut History) -> io::Result<()> {
        if let Some(base) = scene.authored_scene() {
            return self.refresh(base, history);
        }
        let mut changed = vec![];
        for (file, old) in &self.0 {
            let bytes = std::fs::read(file)?;
            if &decode(file, &bytes)? != old {
                changed.push((file, old, bytes));
            }
        }
        if changed.is_empty() {
            return Ok(());
        }
        let original: Document = scene
            .ids()
            .into_iter()
            .map(|id| Ok((id.clone(), scene.read(&id).ok_or_else(missing)?)))
            .collect::<io::Result<_>>()?;
        let mut stage = JsonScene::new(scene.path().to_owned(), original.clone());
        let mut staged = history.clone();
        for (file, old, bytes) in changed {
            reconcile(&mut stage, file, &bytes, &bytes, &mut staged, old.clone())?;
        }
        let keys = original
            .keys()
            .chain(stage.entities.keys())
            .collect::<std::collections::BTreeSet<_>>();
        let edits = keys
            .into_iter()
            .map(|id| Change {
                identity: scene.history_identity(id),
                id: id.clone(),
                before: original.get(id).cloned(),
                after: stage.entities.get(id).cloned(),
            })
            .collect::<Vec<_>>();
        write_group(&edits, scene, true)?;
        *history = staged;
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Publishes a prefab revision and reconciles linked scene nodes and edit history.
///
/// # Errors
/// Fails on invalid revisions, conflicting changes or file and scene update errors.
pub fn save_prefab_with_history(
    scene: &mut dyn SceneAdapter,
    path: &Path,
    expected: &[u8],
    bytes: &[u8],
    history: &mut History,
) -> io::Result<usize> {
    if let Some(base) = scene.authored_scene() {
        return save_prefab_with_history(base, path, expected, bytes, history);
    }
    reconcile(
        scene,
        path,
        expected,
        bytes,
        history,
        decode(path, expected)?,
    )
}
#[cfg(not(target_arch = "wasm32"))]
fn reconcile(
    scene: &mut dyn SceneAdapter,
    path: &Path,
    expected: &[u8],
    bytes: &[u8],
    history: &mut History,
    (previous, inherited): (Entity, Document),
) -> io::Result<usize> {
    let (base, children) = decode(path, bytes)?;
    let mut structure = Vec::new();
    let target = path.canonicalize()?;
    // Resolve structural changes against the draft before writing any file.
    let mut changes = BTreeMap::new();
    if !children.keys().eq(inherited.keys()) {
        let mut cache = Sources::from([(target.clone(), (base.clone(), children.clone()))]);
        let historical = history
            .undo
            .iter()
            .chain(&history.redo)
            .flat_map(|g| &g.changes)
            .flat_map(|c| c.before.iter().chain(&c.after))
            .filter_map(|e| e.prefab.clone());
        for link in scene
            .ids()
            .into_iter()
            .filter_map(|id| scene.read(&id)?.prefab)
            .chain(historical)
        {
            if link.child.is_some() || changes.contains_key(&link.file) {
                continue;
            }
            let file = source_file(scene.path(), &link.file)?.canonicalize()?;
            let (before, after) = if file == target {
                (inherited.clone(), children.clone())
            } else {
                let data = std::fs::read(&file)?;
                (
                    decode(&file, &data)?.1,
                    expand(&file, &data, &mut Vec::new(), &mut cache)?.1,
                )
            };
            let added: Document = after
                .iter()
                .filter(|(k, _)| !before.contains_key(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let removed: std::collections::BTreeSet<_> = before
                .keys()
                .filter(|k| !after.contains_key(*k))
                .cloned()
                .collect();
            changes.insert(link.file, (added, removed));
        }
    }
    let mut edits = Vec::new();
    let mut count = 0;
    for id in scene.ids() {
        let Some(old) = scene.read(&id) else { continue };
        let Some(link) = &old.prefab else { continue };
        let direct = source_file(scene.path(), &link.file)
            .and_then(|f| f.canonicalize())
            .ok()
            .as_ref()
            == Some(&target);
        if let Some((added, removed)) = changes.get(&link.file) {
            if let Some(name) = &link.child {
                if removed.contains(name) {
                    if !id.ends_with(&format!("/{name}")) {
                        return Err(io::Error::other(format!(
                            "Detach renamed child {id} before removing {name}"
                        )));
                    }
                    let mut local = old.clone();
                    local.transform.translation -= prefab_offset(scene, &id);
                    let Stored::Instance { overrides, .. } = Stored::snapshot(&local)? else {
                        unreachable!()
                    };
                    if serde_json::to_value(overrides)? != serde_json::json!({}) {
                        return Err(io::Error::other(format!(
                            "Revert or detach {id} before removing {name}"
                        )));
                    }
                    structure.push(Change {
                        identity: scene.history_identity(&id),
                        id,
                        before: Some(old),
                        after: None,
                    });
                    continue;
                }
            } else {
                for (name, source) in added {
                    let child_id = format!("{id}/{name}");
                    if scene.read(&child_id).is_some() {
                        return Err(io::Error::other(format!(
                            "Child already exists at {child_id}"
                        )));
                    }
                    let mut child = source.clone();
                    child.link_child(link.file.clone(), name.clone());
                    if !child.local {
                        child.transform.translation += scene.world_transform(&id, &old).translation
                            - link.base.transform.translation;
                    }
                    structure.push(Change {
                        identity: scene.history_identity(&child_id),
                        id: child_id,
                        before: None,
                        after: Some(child),
                    });
                }
            }
        }
        let Some(mut next) = rebase_link(&old, scene.path(), &target, &base, &children)? else {
            continue;
        };
        if link.child.is_some() || !direct {
            if link.child.is_some() {
                preserve_placement(scene, &id, &old, &mut next);
            }
            count += usize::from(link.child.is_none());
            edits.push((id, old, next));
            continue;
        }
        // Legacy placements predate explicit child links and use world space.
        // Diff against their placed bases so local edits survive a preview save.
        let offset = scene.world_transform(&id, &old).translation - previous.transform.translation;
        for (name, source) in &children {
            let child_id = format!("{id}/{name}");
            if !inherited.contains_key(name) {
                continue;
            }
            let Some(child) = scene.read(&child_id) else {
                continue;
            };
            if child.prefab.is_some() || child.detached {
                continue;
            }
            let mut prior = inherited[name].clone();
            if !prior.local {
                prior.transform.translation += offset;
            }
            let mut linked = child.clone();
            linked.prefab = Some(Prefab {
                source_axes: Default::default(),
                child: Some(name.clone()),
                file: link.file.clone(),
                base: Box::new(prior),
            });
            let Stored::Instance { overrides, .. } = Stored::snapshot(&linked)? else {
                unreachable!()
            };
            let mut updated = source.clone();
            if !updated.local {
                updated.transform.translation +=
                    scene.world_transform(&id, &next).translation - base.transform.translation;
            }
            let updated = Stored::apply_overrides(updated, overrides)?;
            if !updated.valid() {
                return Err(io::Error::other("Invalid child override"));
            }
            if updated != child {
                edits.push((child_id, child, updated));
            }
        }
        count += 1;
        edits.push((id, old, next));
    }
    // Stage every historical update before touching disk. Never discard half a batch.
    let mut revised = (!changes.is_empty()).then(|| history.clone());
    let staged = revised.as_mut().unwrap_or(history);
    for group in staged
        .undo
        .iter_mut()
        .rev()
        .take_while(|g| g.publication.is_none())
        .chain(
            staged
                .redo
                .iter_mut()
                .rev()
                .take_while(|g| g.publication.is_none()),
        )
    {
        if changes.is_empty() {
            break;
        }
        let mut extra = Vec::new();
        for change in &mut group.changes {
            for (before, slot) in [(true, &mut change.before), (false, &mut change.after)] {
                let Some(entity) = slot.as_ref() else {
                    continue;
                };
                let Some(link) = &entity.prefab else { continue };
                let Some((added, removed)) = changes.get(&link.file) else {
                    continue;
                };
                if let Some(name) = &link.child {
                    if removed.contains(name) {
                        if !change.id.ends_with(&format!("/{name}")) {
                            return Err(io::Error::other(format!(
                                "Removal conflicts with renamed child {} in history",
                                change.id
                            )));
                        }
                        *slot = None;
                    }
                } else {
                    for (name, source) in added {
                        let id = format!("{}/{name}", change.id);
                        let mut child = source.clone();
                        child.link_child(link.file.clone(), name.clone());
                        if !child.local {
                            child.transform.translation +=
                                scene.world_transform(&change.id, entity).translation
                                    - link.base.transform.translation;
                        }
                        let idx = extra
                            .iter()
                            .position(|c: &Change| c.id == id)
                            .unwrap_or_else(|| {
                                extra.push(Change {
                                    identity: scene.history_identity(&id),
                                    id,
                                    before: None,
                                    after: None,
                                });
                                extra.len() - 1
                            });
                        if before {
                            extra[idx].before = Some(child);
                        } else {
                            extra[idx].after = Some(child);
                        }
                    }
                }
            }
        }
        group
            .changes
            .retain(|c| c.before.is_some() || c.after.is_some());
        group
            .changes
            .extend(extra.into_iter().filter(|c| c.before != c.after));
    }
    let mut pending = Vec::new();
    for group in staged
        .undo
        .iter_mut()
        .rev()
        .take_while(|g| g.publication.is_none())
        .chain(
            staged
                .redo
                .iter_mut()
                .rev()
                .take_while(|g| g.publication.is_none()),
        )
    {
        for change in &mut group.changes {
            for slot in change.before.iter_mut().chain(&mut change.after) {
                if let Some(mut next) = rebase_link(slot, scene.path(), &target, &base, &children)?
                {
                    preserve_placement(scene, &change.id, slot, &mut next);
                    pending.push((slot, next));
                } else if let Some((_, _, next)) = edits
                    .iter()
                    .find(|(id, old, _)| id == &change.id && old == slot && old.prefab.is_none())
                {
                    pending.push((slot, next.clone()));
                }
            }
        }
    }
    let mut applied = 0;
    let result = (|| {
        for (id, _, next) in &edits {
            scene.apply(id, next.clone())?;
            applied += 1;
        }
        write_group(&structure, scene, true)?;
        let result = if expected == bytes {
            std::fs::read(path).and_then(|current| {
                if current == expected {
                    Ok(())
                } else {
                    Err(io::Error::other("Prefab changed on disk"))
                }
            })
        } else {
            save_if_unchanged(path, expected, bytes)
        };
        if let Err(err) = result {
            write_group(&structure, scene, false)?;
            return Err(err);
        }
        Ok(())
    })();
    if let Err(error) = result {
        for (id, old, _) in edits[..applied].iter().rev() {
            scene.apply(id, old.clone())?;
        }
        return Err(error);
    }
    for (slot, next) in pending {
        *slot = next;
    }
    for (id, old, next) in &edits {
        if old.local
            && !next.local
            && let Some(link) = &next.prefab
            && let Some(name) = &link.child
            && let Some(root) = id.strip_suffix(name).and_then(|p| p.strip_suffix('/'))
        {
            for (stack, forward) in [(&mut staged.undo, false), (&mut staged.redo, true)] {
                rebase_child_motion(stack, forward, scene, root, id, next);
            }
        }
    }
    if let Some(revised) = revised {
        *history = revised;
    }
    Ok(count)
}

// A local child used to follow its root without a history row. Once published
// in world space, materialize those missing rows on both sides of the cursor.
#[cfg(not(target_arch = "wasm32"))]
fn rebase_child_motion(
    stack: &mut [EditGroup],
    forward: bool,
    scene: &dyn SceneAdapter,
    root: &str,
    id: &str,
    current: &Entity,
) {
    let mut live = current.clone();
    for group in stack
        .iter_mut()
        .rev()
        .take_while(|g| g.publication.is_none())
    {
        let delta = group
            .changes
            .iter()
            .find(|c| c.id == root)
            .and_then(|c| {
                let before = c.before.as_ref()?;
                let after = c.after.as_ref()?;
                Some(
                    scene.world_transform(root, after).translation
                        - scene.world_transform(root, before).translation,
                )
            })
            .unwrap_or_default();
        let movement = if forward { delta } else { -delta };
        if let Some(change) = group.changes.iter_mut().find(|c| c.id == id) {
            let (from, to) = if forward {
                (&mut change.before, &mut change.after)
            } else {
                (&mut change.after, &mut change.before)
            };
            let (Some(from), Some(to)) = (from, to) else {
                break;
            };
            if from.local || to.local {
                break;
            }
            let shift = live.transform.translation - from.transform.translation;
            from.transform.translation = live.transform.translation;
            to.transform.translation += shift + movement;
            live = to.clone();
        } else if movement != Vec3::ZERO {
            let mut other = live.clone();
            other.transform.translation += movement;
            let (before, after) = if forward {
                (live, other.clone())
            } else {
                (other.clone(), live)
            };
            group.changes.push(Change {
                id: id.to_owned(),
                identity: scene.history_identity(id),
                before: Some(before),
                after: Some(after),
            });
            group.changes.sort_by(|a, b| a.id.cmp(&b.id));
            live = other;
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn preview_save_rebases_unsaved_axes_and_rejects_stale_writes() -> io::Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!(".scratch/rebase-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("block.prefab");
    let mut base = Entity::default();
    let old = serde_json::to_vec(&base)?;
    std::fs::write(&path, &old)?;
    let mut scene = JsonScene::new(dir.join("studio.json"), Document::new());
    for i in 1..=3 {
        let mut e = Entity::instance(scene.path(), "block.prefab".into())?;
        e.transform.scale.x = i as f32;
        scene.spawn(&i.to_string(), e)?;
    }
    base.transform.scale.y = 3.;
    let bytes = serde_json::to_vec(&base)?;
    let mut history = History::default();
    history.set(&mut scene, "other", Some(Entity::default()))?;
    let mut other = Entity::default();
    other.transform.translation.x = 5.;
    let mut linked = scene.read("1").unwrap();
    linked.transform.translation.x = 5.;
    history.batch(
        &mut scene,
        [("other".into(), Some(other)), ("1".into(), Some(linked))].into(),
        false,
    )?;
    assert_eq!(
        save_prefab_with_history(&mut scene, &path, &old, &bytes, &mut history)?,
        3
    );
    history.undo(&mut scene)?;
    assert_eq!(scene.read("other"), Some(Entity::default()));
    assert_eq!(scene.entities["1"].transform.scale.y, 3.);
    assert_eq!(scene.entities["1"].transform.translation.x, 0.);
    history.redo(&mut scene)?;
    assert_eq!(scene.entities["1"].transform.translation.x, 5.);
    history.undo(&mut scene)?;
    history.undo(&mut scene)?;
    assert!(scene.read("other").is_none());
    let current = scene.entities.clone();
    assert!(save_prefab(&mut scene, &path, &old, &old).is_err());
    assert_eq!(scene.entities, current);
    assert_eq!(scene.entities["2"].transform.scale.to_array(), [2., 3., 1.]);
    assert_eq!(
        JsonScene::parse(scene.path.clone(), &scene.encode()?)?.entities,
        current
    );
    std::fs::remove_dir_all(dir)
}
#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn collection_overrides_round_trip_without_changing_the_prefab() {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let scene = dir.path().join("scene.json");
    let file = dir.path().join("settings.prefab.json");
    let mut base = Entity::default();
    let settings = base.components.entry("Settings".into()).or_default();
    for (name, value) in [
        ("levels", vec![1_i64].reflect()),
        ("names", BTreeMap::<String, bool>::new().reflect()),
    ] {
        settings.insert(
            name.into(),
            Field {
                kind: name.into(),
                value,
                range: None,
                doc: None,
            },
        );
    }
    let bytes = serde_json::to_vec(&base).unwrap();
    std::fs::write(&file, &bytes).unwrap();
    let mut e = Entity::instance(&scene, "settings.prefab.json".into()).unwrap();
    let fields = e.components.get_mut("Settings").unwrap();
    fields.get_mut("levels").unwrap().value = vec![3_i64, 2].reflect();
    fields.get_mut("names").unwrap().value =
        BTreeMap::from([("active".to_string(), true)]).reflect();
    let saved = serde_json::to_vec(&Stored::snapshot(&e).unwrap()).unwrap();
    assert_eq!(
        serde_json::from_slice::<Stored>(&saved)
            .unwrap()
            .resolve(&scene, &mut BTreeMap::new())
            .unwrap(),
        e
    );
    assert_eq!(std::fs::read(file).unwrap(), bytes);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn preview_branch_save_keeps_placement_and_child_overrides() -> io::Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../.scratch/branch-save-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("arch.prefab");
    let mut child = Entity::default();
    child.transform.translation.x = 2.;
    let branch = |child: &Entity| {
        serde_json::to_vec(&serde_json::json!({
            "root":Entity::default(), "children":{"top/beam":child}
        }))
    };
    let old = branch(&child)?;
    std::fs::write(&path, &old)?;
    let mut scene = JsonScene::new(dir.join("level.json"), Document::new());
    let mut root = Entity::instance(scene.path(), "arch.prefab".into())?;
    root.transform.translation.x = 8.;
    scene.spawn("arch", root)?;
    let mut placed = child.clone();
    placed.transform.translation.x += 8.;
    placed.transform.scale.y = 4.;
    scene.spawn("arch/top/beam", placed)?;
    child.transform.translation.x = 3.;
    child.transform.scale = Vec3::new(2., 2., 1.);
    let new = branch(&child)?;
    assert_eq!(save_prefab(&mut scene, &path, &old, &new)?, 1);
    let t = scene.entities["arch/top/beam"].transform;
    assert_eq!(t.translation.x, 11.);
    assert_eq!(t.scale, Vec3::new(2., 4., 1.));
    let id = "arch/top/beam";
    let mut linked = child.clone();
    linked.link_child("arch.prefab".into(), "top/beam".into());
    scene.apply(id, linked)?;
    let mut history = History::default();
    tree::make_local(&mut scene, &mut history, id)?;
    let local = scene.read(id).unwrap();
    assert!(local.detached);
    child.transform.scale.x = 7.;
    let revised = branch(&child)?;
    save_prefab_with_history(&mut scene, &path, &new, &revised, &mut history)?;
    assert_eq!(scene.read(id).unwrap(), local);
    history.undo(&mut scene)?;
    assert_eq!(scene.entities[id].transform.scale.x, 7.);
    assert!(scene.entities[id].prefab.is_some());
    history.redo(&mut scene)?;
    assert_eq!(scene.read(id).unwrap(), local);
    let current = scene.entities.clone();
    assert!(save_prefab(&mut scene, &path, &old, &old).is_err());
    assert_eq!(scene.entities, current);
    assert_eq!(
        JsonScene::parse(scene.path.clone(), &scene.encode()?)?.entities,
        current
    );
    std::fs::remove_dir_all(dir)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkedBranch {
    root: Stored,
    #[serde(default)]
    children: Storage,
}

pub(super) fn encode(root: &Entity, children: &Document) -> io::Result<Vec<u8>> {
    let mut changes = Storage::new();
    for (id, e) in children {
        // An unmodified child at its original path is already supplied by
        // the enclosing root. Don't freeze the child list in the variant.
        if let Some(link) = &e.prefab
            && let Some(name) = &link.child
            && let Some(owner) = id.strip_suffix(name)
            && let Some(parent) = if owner.is_empty() {
                Some(root)
            } else {
                owner.strip_suffix('/').and_then(|p| children.get(p))
            }
            && let Some(p) = &parent.prefab
            && p.file == link.file
            && p.child.is_none()
        {
            let mut plain = e.clone();
            if !plain.local {
                plain.transform.translation -=
                    parent.transform.translation - p.base.transform.translation;
            }
            plain.prefab = link.base.prefab.clone();
            if plain == *link.base {
                continue;
            }
        }
        let mut item = Stored::snapshot(e)?;
        if let Some(link) = &e.prefab
            && link.child.is_some()
        {
            let parent = owner(id, &link.file, children)
                .and_then(|key| children.get(key))
                .unwrap_or(root);
            if let Some(base) = &parent.prefab
                && base.file == link.file
                && base.child.is_none()
            {
                placement_delta(
                    &mut item,
                    e,
                    parent.transform.translation - base.base.transform.translation,
                )?;
            }
        }
        changes.insert(id.clone(), item);
    }
    let root = Stored::snapshot(root)?;
    let mut bytes = if changes.is_empty() {
        serde_json::to_vec_pretty(&root)?
    } else {
        serde_json::to_vec_pretty(&LinkedBranch {
            root,
            children: changes,
        })?
    };
    bytes.push(b'\n');
    Ok(bytes)
}

/// A prefab reference is relative to the file that holds it. The editor only
/// writes relative paths, so an absolute or rooted one in a scene or prefab
/// file (for example from a downloaded project) is refused rather than read.
pub fn source_file(holder: &Path, prefab: &Path) -> io::Result<PathBuf> {
    if prefab.as_os_str().is_empty()
        || prefab.has_root()
        || prefab.components().any(|c| {
            matches!(
                c,
                std::path::Component::Prefix(_) | std::path::Component::RootDir
            )
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("prefab path {} must be relative", prefab.display()),
        ));
    }
    Ok(holder.with_file_name(prefab))
}

pub(super) fn decode(path: &Path, bytes: &[u8]) -> io::Result<(Entity, Document)> {
    expand(path, bytes, &mut Vec::new(), &mut BTreeMap::new())
}

type Sources = BTreeMap<PathBuf, (Entity, Document)>;

fn expand(
    path: &Path,
    bytes: &[u8],
    stack: &mut Vec<PathBuf>,
    cache: &mut Sources,
) -> io::Result<(Entity, Document)> {
    let canonical = path.canonicalize()?;
    if stack.len() >= 32 || stack.contains(&canonical) {
        return Err(io::Error::other(format!(
            "Cyclic or too deep prefab at {}",
            path.display()
        )));
    }
    stack.push(canonical);
    let branch = match serde_json::from_slice::<Stored>(bytes) {
        Ok(root) => LinkedBranch {
            root,
            children: Storage::new(),
        },
        Err(_) => serde_json::from_slice(bytes)?,
    };
    // A renamed inherited child still points at the same source path.
    let mut renamed = std::collections::BTreeSet::new();
    for (id, item) in &branch.children {
        if let Stored::Instance {
            prefab,
            child: Some(name),
            ..
        } = item
        {
            let mount=tree::ancestors(id).filter(|key|matches!(branch.children.get(*key),Some(Stored::Instance{prefab:file,child:None,..}) if file==prefab)).last();
            let original = mount.map_or_else(|| name.clone(), |prefix| format!("{prefix}/{name}"));
            if *id != original && !branch.children.contains_key(&original) {
                renamed.insert((prefab.clone(), original));
            }
        }
    }
    let mut sources = Sources::new();
    let mut children = Document::new();
    let mut root = None;
    for (id, stored) in std::iter::once((None, branch.root))
        .chain(branch.children.into_iter().map(|(k, v)| (Some(k), v)))
    {
        if let Some(id) = &id
            && id.split('/').any(|p| matches!(p.trim(), "" | "." | ".."))
        {
            return Err(io::Error::other("Invalid prefab child"));
        }
        if let Stored::Instance {
            prefab,
            child,
            overrides,
        } = &stored
        {
            if !sources.contains_key(prefab) {
                let file = source_file(path, prefab)?.canonicalize()?;
                if !cache.contains_key(&file) {
                    let source = expand(&file, &std::fs::read(&file)?, stack, cache)?;
                    cache.insert(file.clone(), source);
                }
                sources.insert(prefab.clone(), cache[&file].clone());
            }
            // A root link includes the whole subtree. Explicit links below it
            // take precedence, so a variant only needs to name changed children.
            if child.is_none() {
                let from = sources[prefab].0.transform.translation;
                let mut delta = glam::Vec3::ZERO;
                for (axis, value) in &overrides.translation {
                    let i = axis.parse::<usize>().map_err(io::Error::other)?;
                    *delta.as_mut().get_mut(i).ok_or_else(missing)? = *value - from[i];
                }
                for (name, source) in &sources[prefab].1 {
                    let key = id
                        .as_ref()
                        .map_or_else(|| name.clone(), |prefix| format!("{prefix}/{name}"));
                    if renamed.contains(&(prefab.clone(), key.clone())) {
                        continue;
                    }
                    let mut e = source.clone();
                    e.link_child(prefab.clone(), name.clone());
                    if !e.local {
                        e.transform.translation += delta;
                    }
                    children.insert(key, e);
                }
            }
        }
        // An explicit link replaces the implicit placed child, including its pose.
        let e = stored.resolve(path, &mut sources)?;
        if let Some(id) = id {
            children.insert(id, e);
        } else {
            root = Some(e);
        }
    }
    stack.pop();
    let root = root.ok_or_else(missing)?;
    if !root.valid() || !children.values().all(Entity::valid) {
        return Err(io::Error::other("Invalid resolved prefab"));
    }
    Ok((root, children))
}

/// Promote one inspector edit to its immediate source, including variant sources.
#[cfg(not(target_arch = "wasm32"))]
pub fn apply_to_prefab(
    scene: &mut dyn SceneAdapter,
    history: &mut History,
    id: &str,
    edit: impl FnOnce(&mut Entity) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(base) = scene.authored_scene() {
        return apply_to_prefab(base, history, id, edit);
    }
    let entity = scene.read(id).ok_or_else(missing)?;
    let link = entity.prefab.ok_or_else(missing)?;
    let path = source_file(scene.path(), &link.file)?;
    let old = std::fs::read(&path)?;
    let (mut root, mut children) = decode(&path, &old)?;
    let target = match &link.child {
        Some(name) => children.get_mut(name).ok_or_else(missing)?,
        None => &mut root,
    };
    if target != link.base.as_ref() {
        return Err(io::Error::other(
            "Prefab changed on disk. Reload before applying.",
        ));
    }
    let source_pose = target.transform;
    edit(target)?;
    if entity.local != link.base.local && target.transform != source_pose {
        return Err(io::Error::other(
            "Match the prefab’s Local/World mode before applying a transform",
        ));
    }
    let bytes = encode(&root, &children)?;
    if bytes == old {
        return Ok(());
    }
    history.end_drag();
    history.close_plugin_gesture();
    // Keep earlier undo entries in the old coordinate space. Undoing publication
    // restores the exact instance overrides before those entries become reachable.
    let before: Vec<_> = scene
        .ids()
        .into_iter()
        .map(|id| {
            let entity = scene.read(&id);
            (id, entity)
        })
        .collect();
    save_prefab_with_history(scene, &path, &old, &bytes, &mut History::default())?;
    let changes = before
        .into_iter()
        .filter_map(|(id, before)| {
            let after = scene.read(&id);
            (before != after).then_some(Change {
                identity: scene.history_identity(&id),
                id,
                before,
                after,
            })
        })
        .collect();
    history.redo.clear();
    history.undo.push(EditGroup {
        publication: Some((path, old, bytes)),
        detached_tracks: None,
        sequence: None,
        changes,
        moved: vec![],
        created_roots: vec![],
    });
    Ok(())
}

/// A named component snapshot that can also be stored as JSON.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentPreset {
    /// Component name used to locate the target fields.
    pub name: String,
    /// Property values stored in the preset.
    pub fields: Component,
}
impl ComponentPreset {
    /// Copies a named component into a reusable preset.
    ///
    /// # Errors
    /// Fails if the component is missing.
    pub fn capture(entity: &Entity, name: &str) -> io::Result<Self> {
        Ok(Self {
            name: name.into(),
            fields: entity.components.get(name).ok_or_else(missing)?.clone(),
        })
    }
    /// Applies preset fields to a copy before updating the entity.
    ///
    /// # Errors
    /// Fails on missing or incompatible fields, an invalid resulting entity or changes
    /// that cannot be stored as prefab overrides.
    pub fn apply(&self, entity: &mut Entity) -> io::Result<()> {
        let mut next = entity.clone();
        if let Some(current) = next.components.get_mut(&self.name) {
            for (key, f) in &self.fields {
                if matches!(f.value, Value::Group(_)) {
                    return Err(io::Error::other("Expected flattened preset fields"));
                }
                Scalar::from_field(f).apply(current.get_mut(key).ok_or_else(missing)?)?;
            }
        } else {
            next.components
                .insert(self.name.clone(), self.fields.clone());
        }
        if !next.valid() {
            return Err(io::Error::other("Invalid preset"));
        }
        Stored::snapshot(&next)?;
        *entity = next;
        Ok(())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn three_levels_propagate_apply_revert_and_keep_renamed_links() -> io::Result<()> {
    std::fs::create_dir_all(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch"))?;
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch)?;
    let path = dir.path().join("scene.json");
    let base = dir.path().join("base");
    let mut lamp = Entity::default();
    let write_base = |e: &Entity| {
        std::fs::write(
            &base,
            encode(
                &Entity::default(),
                &Document::from([("lamp".into(), e.clone())]),
            )?,
        )
    };
    write_base(&lamp)?;
    for (file, parent) in [("mid", "base"), ("top", "mid")] {
        let mut e = Entity::instance(&path, parent.into())?;
        e.transform.scale.x = 3.;
        std::fs::write(dir.path().join(file), encode(&e, &Document::new())?)?;
    }
    let (_, mut children) = tree::read_branch(&dir.path().join("top"))?;
    let mut e = children.remove("lamp").unwrap();
    e.link_child("top".into(), "lamp".into());
    e.transform.scale.z = 4.;
    e.transform.translation.x = 5.;
    let mut scene = JsonScene::new(path.clone(), Document::from([("before".into(), e)]));
    let mut history = History::default();
    crate::selection::move_path(&mut scene, &mut history, "before", "after")?;
    let saved = scene.encode()?;
    lamp.transform.scale.y = 2.;
    let before = std::fs::read(&base)?;
    let after = encode(
        &Entity::default(),
        &Document::from([("lamp".into(), lamp.clone())]),
    )?;
    save_prefab(&mut scene, &base, &before, &after)?;
    assert_eq!(scene.entities["after"].transform.scale.y, 2.);
    let mut scene = JsonScene::parse(path.clone(), &saved)?;
    assert_eq!(scene.encode()?, saved);
    assert_eq!(
        scene.entities["after"].transform.scale,
        Vec3::new(1., 2., 4.)
    );
    let mut publication = History::default();
    let original = scene.read("after");
    apply_to_prefab(&mut scene, &mut publication, "after", |e| {
        e.transform.scale.z = 4.;
        Ok(())
    })?;
    let parked = ParkedPrefabs::capture(&scene, &publication)?;
    parked.refresh(&mut scene, &mut publication)?;
    let published = scene.read("after");
    publication.undo(&mut scene)?;
    assert_eq!(scene.read("after"), original);
    publication.redo(&mut scene)?;
    assert_eq!(scene.read("after"), published);
    let mut e = scene.read("after").unwrap();
    let inherited = e.prefab.as_ref().unwrap().base.transform;
    assert_eq!(inherited.scale, e.transform.scale);
    assert_eq!(inherited.translation.x, 0.);
    e.transform.translation = inherited.translation;
    scene.apply("after", e)?;
    let bytes = scene.encode()?;
    assert!(!String::from_utf8_lossy(&bytes).contains("translation"));
    assert_eq!(JsonScene::parse(path, &bytes)?.encode()?, bytes);
    std::fs::write(base, br#"{"prefab":"top","overrides":{}}"#)?;
    assert!(tree::read_branch(&dir.path().join("top")).is_err());
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn nested_mounts_and_preview_keep_diffs_sparse() -> io::Result<()> {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch)?;
    let put = |name: &str, child: &str, e: Entity| {
        std::fs::write(
            dir.path().join(name),
            encode(&Entity::default(), &Document::from([(child.into(), e)]))?,
        )
    };
    let path = dir.path().join("room");
    put("fixture", "bulb", Entity::default())?;
    put("rig", "lamp", Entity::instance(&path, "fixture".into())?)?;
    put("room", "lights", Entity::instance(&path, "rig".into())?)?;
    let old = std::fs::read(&path)?;
    let (root, children) = decode(&path, &old)?;
    assert_eq!(children.len(), 3);
    assert_eq!(encode(&root, &children)?, old);
    let draft = tree::patch_branch(
        &path,
        &old,
        &["children", "lights/lamp/bulb", "transform", "scale", "0"],
        serde_json::json!(2.0),
    )?;
    let (root, children) = decode(&path, &draft)?;
    assert_eq!(children["lights/lamp/bulb"].transform.scale.x, 2.);
    assert_eq!(encode(&root, &children)?, draft);
    assert!(!String::from_utf8_lossy(&draft).contains("\"lights/lamp\":"));
    Ok(())
}

#[test]
fn presets_round_trip_and_reject_incompatible_targets_atomically() -> io::Result<()> {
    let mut e = Entity::default();
    e.components.entry("Light".into()).or_default().insert(
        "enabled".into(),
        Field {
            kind: "bool".into(),
            value: Value::Bool(true),
            range: None,
            doc: None,
        },
    );
    let bytes = serde_json::to_vec(&ComponentPreset::capture(&e, "Light")?)?;
    let preset: ComponentPreset = serde_json::from_slice(&bytes)?;
    let mut other = Entity::default();
    preset.apply(&mut other)?;
    assert_eq!(other, e);
    other
        .components
        .get_mut("Light")
        .unwrap()
        .get_mut("enabled")
        .unwrap()
        .value = Value::Text("off".into());
    let before = other.clone();
    assert!(preset.apply(&mut other).is_err());
    assert_eq!(other, before);
    Ok(())
}

/// Resolve roots first so inherited additions and renamed child links share
/// one owner. Obsolete empty links can disappear without losing authored edits.
pub(super) fn scene_entities(path: &Path, stored: Storage) -> io::Result<Document> {
    let mut sources = Sources::new();
    let mut doc = Document::new();
    let mut linked = std::collections::BTreeSet::new();
    for (id, item) in stored {
        if let Stored::Instance {
            prefab,
            child: Some(name),
            overrides,
        } = &item
        {
            if let Some(owner) = owner(&id, prefab, &doc) {
                linked.insert((owner.to_owned(), name.clone()));
            }
            if let Some((_, children)) = sources.get(prefab)
                && !children.contains_key(name)
            {
                if serde_json::to_value(overrides)? == serde_json::json!({}) {
                    continue;
                }
                return Err(io::Error::other(format!(
                    "Missing child {name} for {id}. Restore it or retarget the child link in {}",
                    path.display()
                )));
            }
        }
        let mut e = item
            .resolve(path, &mut sources)
            .map_err(|err| io::Error::new(err.kind(), format!("{id}: {err}")))?;
        if let Some(link) = &mut e.prefab
            && link.child.is_some()
        {
            let delta = instance_delta(&id, &link.file, &doc).unwrap_or_default();
            for (i, axis) in link.source_axes.iter_mut().enumerate() {
                // Coincident origins need no distinction unless explicitly pinned.
                if delta[i] == 0. && *axis == Some(false) {
                    *axis = None;
                }
            }
        }
        doc.insert(id, e);
    }
    let mut additions = Document::new();
    for (id, e) in &doc {
        let Some(p) = &e.prefab else { continue };
        if p.child.is_some() {
            continue;
        }
        for (name, source) in &sources[&p.file].1 {
            let key = format!("{id}/{name}");
            if linked.contains(&(id.clone(), name.clone())) || doc.contains_key(&key) {
                continue;
            }
            let mut child = source.clone();
            child.link_child(p.file.clone(), name.clone());
            if !child.local {
                child.transform.translation +=
                    tree::world(id, e, |key| doc.get(key).map(|v| (v.local, v.transform)))
                        .translation
                        - p.base.transform.translation;
            }
            additions.insert(key, child);
        }
    }
    doc.extend(additions);
    Ok(doc)
}
fn owner<'a>(id: &'a str, file: &Path, doc: &Document) -> Option<&'a str> {
    tree::ancestors(id)
        .filter(|key| {
            doc.get(*key)
                .and_then(|e| e.prefab.as_ref())
                .is_some_and(|p| p.child.is_none() && p.file == file)
        })
        .last()
}

fn instance_delta(id: &str, file: &Path, doc: &Document) -> Option<Vec3> {
    let key = owner(id, file, doc)?;
    let base = doc[key].prefab.as_ref()?;
    Some(
        tree::world(key, &doc[key], |p| {
            doc.get(p).map(|v| (v.local, v.transform))
        })
        .translation
            - base.base.transform.translation,
    )
}

pub(super) fn scene_snapshot(id: &str, e: &Entity, doc: &Document) -> io::Result<Stored> {
    let mut item = Stored::snapshot(e)?;
    if let Stored::Instance {
        prefab,
        child: Some(_),
        ..
    } = &item
        && let Some(delta) = instance_delta(id, prefab, doc)
    {
        placement_delta(&mut item, e, delta)?;
    }
    Ok(item)
}

#[cfg(not(target_arch = "wasm32"))]
fn preserve_placement(scene: &dyn SceneAdapter, id: &str, old: &Entity, next: &mut Entity) {
    let (Some(link), Some(updated)) = (&old.prefab, &next.prefab) else {
        return;
    };
    if next.local || updated.base.local || link.child.is_none() || (!old.local && link.base.local) {
        return;
    }
    let Some(parent) = tree::ancestors(id)
        .filter_map(|name| scene.world_entity(name))
        .filter(|e| {
            e.prefab
                .as_ref()
                .is_some_and(|p| p.file == link.file && p.child.is_none())
        })
        .last()
    else {
        return;
    };
    let Some(root) = parent.prefab else { return };
    let delta = parent.transform.translation - root.base.transform.translation;
    if old.local {
        // A newly world-space child now needs the same placement as a fresh instance.
        next.transform.translation += delta;
        return;
    }
    for i in 0..3 {
        if link.source_axes[i].is_none()
            && old.transform.translation[i] == link.base.transform.translation[i] + delta[i]
        {
            next.transform.translation[i] = updated.base.transform.translation[i] + delta[i];
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn structural_updates_follow_placed_roots_and_keep_renames() -> io::Result<()> {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch)?;
    let base = dir.path().join("lamp");
    let path = dir.path().join("scene");
    let mut source = Document::from([("bulb".into(), Entity::default())]);
    let old = encode(&Entity::default(), &source)?;
    std::fs::write(&base, &old)?;
    let mut root = Entity::instance(&path, "lamp".into())?;
    root.transform.translation.x = 7.;
    let mut bulb = Entity::default();
    bulb.link_child("lamp".into(), "bulb".into());
    bulb.transform.translation.x = 7.;
    let mut scene = JsonScene::new(
        path.clone(),
        Document::from([("light".into(), root), ("light/glow".into(), bulb)]),
    );
    let bytes = scene.encode()?;
    source.get_mut("bulb").unwrap().transform.translation.x = 2.;
    source.insert("shade".into(), Entity::default());
    let new = encode(&Entity::default(), &source)?;
    save_prefab(&mut scene, &base, &old, &new)?;
    assert_eq!(scene.entities["light/glow"].transform.translation.x, 9.);
    assert_eq!(scene.entities.len(), 3);
    assert_eq!(scene.entities, JsonScene::parse(path, &bytes)?.entities);
    let file = tree::save_branch(&scene, "light")?;
    let variant = dir.path().join(file);
    let (_, children) = tree::read_branch(&variant)?;
    assert_eq!(children.keys().collect::<Vec<_>>(), ["glow", "shade"]);
    assert_eq!(children["glow"].transform.translation.x, 9.);
    assert_eq!(children["shade"].transform.translation.x, 7.);
    source.get_mut("bulb").unwrap().transform.translation.x = 4.;
    std::fs::write(&base, encode(&Entity::default(), &source)?)?;
    assert_eq!(
        tree::read_branch(&variant)?.1["glow"]
            .transform
            .translation
            .x,
        11.
    );
    Ok(())
}

/// Translation inherited from the enclosing placed instance in world space.
pub fn prefab_offset(scene: &dyn SceneAdapter, id: &str) -> glam::Vec3 {
    let Some(link) = scene.read(id).filter(|e| !e.local).and_then(|e| e.prefab) else {
        return glam::Vec3::ZERO;
    };
    if link.child.is_none() {
        return glam::Vec3::ZERO;
    }
    let mut delta = tree::ancestors(id)
        .filter_map(|key| scene.world_entity(key))
        .filter_map(|e| {
            let parent = e.prefab?;
            (parent.child.is_none() && parent.file == link.file)
                .then_some(e.transform.translation - parent.base.transform.translation)
        })
        .last()
        .unwrap_or_default();
    for i in 0..3 {
        if link.source_axes[i].is_some() {
            delta[i] = 0.;
        }
    }
    delta
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn creation_history_tracks_new_children_through_a_variant() -> io::Result<()> {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch)?;
    let path = dir.path().join("scene");
    let file = dir.path().join("lamp");
    let old = encode(&Entity::default(), &Document::new())?;
    std::fs::write(&file, &old)?;
    let variant = Entity::instance(&path, "lamp".into())?;
    std::fs::write(dir.path().join("desk"), encode(&variant, &Document::new())?)?;
    let mut scene = JsonScene::new(path.clone(), Document::new());
    let mut h = History::default();
    h.set(
        &mut scene,
        "desk",
        Some(Entity::instance(&path, "desk".into())?),
    )?;
    let new = encode(
        &Entity::default(),
        &Document::from([("lamp".into(), Entity::default())]),
    )?;
    h.undo(&mut scene)?;
    save_prefab_with_history(&mut scene, &file, &old, &new, &mut h)?;
    h.redo(&mut scene)?;
    assert_eq!(scene.entities.len(), 2);
    h.undo(&mut scene)?;
    assert!(scene.entities.is_empty());
    h.redo(&mut scene)?;
    assert_eq!(scene.entities.len(), 2);
    save_prefab_with_history(&mut scene, &file, &new, &old, &mut h)?;
    assert_eq!(scene.entities.len(), 1);
    h.undo(&mut scene)?;
    assert!(scene.entities.is_empty());
    Ok(())
}

fn placement_delta(item: &mut Stored, e: &Entity, delta: glam::Vec3) -> io::Result<()> {
    if e.local || e.prefab.as_ref().is_some_and(|p| p.base.local) {
        return Ok(());
    }
    let Stored::Instance { overrides, .. } = item else {
        return Ok(());
    };
    let link = e.prefab.as_ref().ok_or_else(missing)?;
    let source = link.base.transform.translation;
    for axis in 0..3 {
        if delta[axis] == 0. || link.source_axes[axis].is_some() {
            continue;
        }
        overrides.placement.insert(axis.to_string(), delta[axis]);
        if source[axis] + delta[axis] == e.transform.translation[axis] {
            overrides.translation.remove(&axis.to_string());
        } else {
            // An absolute override wins over this delta on load. Retain the
            // placement frame for later Apply and Revert on that same axis.
            overrides
                .translation
                .insert(axis.to_string(), e.transform.translation[axis]);
        }
    }
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn parked_variant_reconciles_inherited_children() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scene");
    let file = dir.path().join("lamp");
    let old = encode(&Entity::default(), &Document::new())?;
    std::fs::write(&file, &old)?;
    let variant = Entity::instance(&path, "lamp".into())?;
    std::fs::write(dir.path().join("desk"), encode(&variant, &Document::new())?)?;
    let mut scene = JsonScene::new(path.clone(), Document::new());
    let mut history = History::default();
    history.set(
        &mut scene,
        "desk",
        Some(Entity::instance(&path, "desk".into())?),
    )?;
    let parked = ParkedPrefabs::capture(&scene, &history)?;
    std::fs::write(
        &file,
        encode(
            &Entity::default(),
            &Document::from([("bulb".into(), Entity::default())]),
        )?,
    )?;
    parked.refresh(&mut scene, &mut history)?;
    assert!(scene.read("desk/bulb").is_some());
    history.undo(&mut scene)?;
    assert!(scene.entities.is_empty());
    history.redo(&mut scene)?;
    let parked = ParkedPrefabs::capture(&scene, &history)?;
    std::fs::write(&file, old)?;
    parked.refresh(&mut scene, &mut history)?;
    assert_eq!(scene.entities.len(), 1);
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn local_prefab_publish_and_reload() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().join("lamp");
    let path = dir.path().join("scene");
    let mut local = serde_json::to_value(Entity::default())?;
    local["local"] = true.into();
    local["transform"]["translation"] = serde_json::json!([1, 0, 0]);
    let mut source =
        serde_json::json!({"root":Entity::default(),"children":{"arm":local,"arm/bulb":local}});
    let old = serde_json::to_vec(&source)?;
    std::fs::write(&base, &old)?;
    let bytes = br#"{"lamp":{"prefab":"lamp","overrides":{"translation":{"0":10},"scale":{"0":2},"rotation":[0,0,1,0]}}}"#;
    let mut scene = JsonScene::parse(path.clone(), bytes)?;
    let id = "lamp/arm/bulb";
    let mut history = History::default();
    let mut root = scene.read("lamp").unwrap();
    root.transform.translation.x = 20.;
    root.transform.scale.x = 3.;
    root.transform.rotation = Quat::IDENTITY;
    history.batch(&mut scene, [("lamp".into(), Some(root))].into(), false)?;
    assert_eq!(
        scene.world_entity(id).unwrap().transform.translation,
        Vec3::X * 26.
    );
    history.undo(&mut scene)?;
    assert_eq!(scene.entities[id].transform.translation, Vec3::X);
    let mut bulb = scene.read(id).unwrap();
    bulb.transform.translation.y = 3.;
    scene.apply(id, bulb)?;
    let saved = scene.encode()?;
    source["children"]["arm/bulb"]["transform"]["translation"][0] = 2.into();
    save_prefab(&mut scene, &base, &old, &serde_json::to_vec(&source)?)?;
    assert_eq!(
        scene.entities[id].transform.translation,
        Vec3::new(2., 3., 0.)
    );
    assert_eq!(
        scene.world_entity(id).unwrap().transform.translation,
        Vec3::new(4., -3., 0.)
    );
    assert_eq!(scene.entities, JsonScene::parse(path, &saved)?.entities);
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn local_legacy_placed_variant_preserves_bytes() -> io::Result<()> {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch)?;
    let mut child = Entity::default();
    child.transform.translation.x = 4.;
    std::fs::write(
        dir.path().join("lamp"),
        encode(&Entity::default(), &[("bulb".into(), child)].into())?,
    )?;
    std::fs::write(
        dir.path().join("variant"),
        br#"{"root":{"prefab":"lamp","overrides":{"scale":{"1":2}}}}"#,
    )?;
    let bytes = br#"{
  "a": {"prefab":"variant","overrides":{"translation":{"0":10}}},
  "a/bulb": {"prefab":"variant","child":"bulb","overrides":{"placement":{"0":10},"translation":{"1":3}}}
}
"#;
    let scene = JsonScene::parse(dir.path().join("scene"), bytes)?;
    assert_eq!(
        scene.world_entity("a/bulb").unwrap().transform.translation,
        Vec3::new(14., 3., 0.)
    );
    assert_eq!(scene.encode()?, bytes);
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn local_source_switch_rejects_sparse_world_override() -> io::Result<()> {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch)?;
    let file = dir.path().join("base");
    let path = dir.path().join("scene");
    let mut root = Entity::default();
    root.transform.translation.x = 10.;
    let mut c = Entity::default();
    c.transform.translation.x = 14.;
    let old = encode(&root, &[("c".into(), c.clone())].into())?;
    std::fs::write(&file, &old)?;
    let bytes=br#"{"a":{"prefab":"base","overrides":{}},"a/c":{"prefab":"base","child":"c","overrides":{"translation":{"0":15}}}}"#;
    let mut scene = JsonScene::parse(path.clone(), bytes)?;
    c.local = true;
    c.transform.translation.x = 4.;
    let new = encode(&root, &[("c".into(), c)].into())?;
    assert!(save_prefab(&mut scene, &file, &old, &new).is_err());
    assert_eq!(
        scene.world_entity("a/c").unwrap().transform.translation.x,
        15.
    );
    assert_eq!(std::fs::read(&file)?, old);
    std::fs::write(file, new)?;
    assert!(JsonScene::parse(path, bytes).is_err());
    Ok(())
}

#[test]
fn local_instance_root_toggle_keeps_world_child() -> io::Result<()> {
    let mut parent = Entity::default();
    parent.transform.translation.x = 10.;
    let mut root = Entity::default();
    root.transform.translation.x = 14.;
    root.prefab = Some(Prefab {
        source_axes: Default::default(),
        file: "base".into(),
        child: None,
        base: Box::new(root.clone()),
    });
    let mut child = Entity::default();
    child.transform.translation.x = 16.;
    child.link_child("base".into(), "c".into());
    let mut scene = JsonScene::new(
        Default::default(),
        [
            ("p".into(), parent),
            ("p/a".into(), root.clone()),
            ("p/a/c".into(), child),
        ]
        .into(),
    );
    root.local = true;
    root.transform = scene.switched_transform("p/a")?;
    let mut history = History::default();
    history.batch(
        &mut scene,
        [("p/a".into(), Some(root.clone()))].into(),
        false,
    )?;
    assert_eq!(scene.entities["p/a/c"].transform.translation.x, 16.);
    assert_eq!(prefab_offset(&scene, "p/a/c"), Vec3::ZERO);
    root.transform.translation.x += 1.;
    history.batch(&mut scene, [("p/a".into(), Some(root))].into(), false)?;
    assert_eq!(scene.entities["p/a/c"].transform.translation.x, 17.);
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn local_publish_world_placement() -> io::Result<()> {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch)?;
    let file = dir.path().join("base");
    let path = dir.path().join("scene");
    let mut root = Entity::default();
    root.transform.translation.x = 10.;
    let mut c = Entity {
        local: true,
        ..Default::default()
    };
    c.transform.translation.x = 4.;
    let old = encode(&root, &[("c".into(), c.clone())].into())?;
    std::fs::write(&file, &old)?;
    let bytes=br#"{"a":{"prefab":"base","overrides":{"translation":{"0":20}}},"a/c":{"prefab":"base","child":"c","overrides":{}},"b":{"prefab":"base","overrides":{"translation":{"0":30}}}}"#;
    let mut scene = JsonScene::parse(path.clone(), bytes)?;
    let mut history = History::default();
    let mut child = scene.read("a/c").unwrap();
    child.hidden = true;
    history.set(&mut scene, "a/c", Some(child))?;
    c.local = false;
    c.transform.translation.x = 14.;
    let new = encode(&root, &[("c".into(), c)].into())?;
    save_prefab_with_history(&mut scene, &file, &old, &new, &mut history)?;
    let check = |s: &JsonScene| {
        assert_eq!(s.world_entity("a/c").unwrap().transform.translation.x, 24.);
        assert_eq!(s.world_entity("b/c").unwrap().transform.translation.x, 34.);
    };
    check(&scene);
    history.undo(&mut scene)?;
    check(&scene);
    history.redo(&mut scene)?;
    check(&scene);
    // The original explicit link has no placement. Only the published
    // scene records the offset that preserves the former live attachment.
    let original = JsonScene::parse(path.clone(), bytes)?;
    assert_eq!(original.entities["a/c"].transform.translation.x, 14.);
    assert_eq!(original.entities["b/c"].transform.translation.x, 34.);
    check(&JsonScene::parse(path, &scene.encode()?)?);
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn source_mode_fixture(dir: &Path) -> io::Result<Vec<u8>> {
    let mut root = Entity::default();
    root.transform.translation.x = 10.;
    let mut c = Entity {
        local: true,
        ..Default::default()
    };
    c.transform.translation.x = 4.;
    std::fs::write(
        dir.join("base"),
        encode(&root, &[("c".into(), c.clone())].into())?,
    )?;
    c.local = false;
    c.transform.translation.x = 14.;
    encode(&root, &[("c".into(), c)].into())
}
#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn local_review_variant_placement() -> io::Result<()> {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch)?;
    let new = source_mode_fixture(dir.path())?;
    let variant = dir.path().join("variant");
    std::fs::write(&variant,br#"{"root":{"prefab":"base","overrides":{"translation":{"0":20}}},"children":{"c":{"prefab":"base","child":"c","overrides":{"hidden":true}}}}"#)?;
    let mut scene = JsonScene::parse(
        dir.path().join("scene"),
        br#"{"a":{"prefab":"variant","overrides":{}}}"#,
    )?;
    let file = dir.path().join("base");
    save_prefab(&mut scene, &file, &std::fs::read(&file)?, &new)?;
    let (_, children) = tree::read_branch(&variant)?;
    assert_eq!(children["c"].transform.translation.x, 14.);
    assert!(children["c"].hidden);
    assert_eq!(
        scene.world_entity("a/c").unwrap().transform.translation.x,
        14.
    );
    Ok(())
}
#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn local_review_root_move_history() -> io::Result<()> {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch)?;
    let new = source_mode_fixture(dir.path())?;
    let mut scene = JsonScene::parse(
        dir.path().join("scene"),
        br#"{"a":{"prefab":"base","overrides":{"translation":{"0":20}}}}"#,
    )?;
    let file = dir.path().join("base");
    let mut h = History::default();
    let mut a = scene.read("a").unwrap();
    a.transform.translation.x = 30.;
    h.set(&mut scene, "a", Some(a))?;
    save_prefab_with_history(&mut scene, &file, &std::fs::read(&file)?, &new, &mut h)?;
    assert_eq!(scene.entities["a/c"].transform.translation.x, 34.);
    h.undo(&mut scene)?;
    assert_eq!(scene.entities["a/c"].transform.translation.x, 24.);
    h.redo(&mut scene)?;
    assert_eq!(scene.entities["a/c"].transform.translation.x, 34.);
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn local_round3_legacy_links() -> io::Result<()> {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch)?;
    let mut c = Entity::default();
    c.transform.translation.x = 4.;
    std::fs::write(
        dir.path().join("base"),
        encode(&Entity::default(), &[("c".into(), c.clone())].into())?,
    )?;
    std::fs::write(dir.path().join("variant"),br#"{"root":{"prefab":"base","overrides":{"translation":{"0":20}}},"children":{"c":{"prefab":"base","child":"c","overrides":{}}}}"#)?;
    let bytes = br#"{
  "a": {"prefab":"base","overrides":{"translation":{"0":10}}},
  "a/c": {"prefab":"base","child":"c","overrides":{}},
  "b": {"prefab":"variant","overrides":{}},
  "b/c": {"prefab":"variant","child":"c","overrides":{}},
  "z": {"prefab":"base","overrides":{"translation":{"0":10,"1":2}}},
  "z/c": {"prefab":"base","child":"c","overrides":{"translation":{"0":4},"placement":{"1":2}}}
}
"#;
    let mut scene = JsonScene::parse(dir.path().join("scene"), bytes)?;
    assert_eq!(scene.entities.len(), 6);
    assert_eq!(prefab_offset(&scene, "a/c"), Vec3::ZERO);
    for (name, x) in [
        ("a", 10.),
        ("a/c", 4.),
        ("b", 20.),
        ("b/c", 4.),
        ("z", 10.),
        ("z/c", 4.),
    ] {
        let mut expected = Transform::default();
        expected.translation.x = x;
        if name.starts_with('z') {
            expected.translation.y = 2.;
        }
        assert_eq!(
            scene.world_entity(name).unwrap().transform,
            expected,
            "{name}"
        );
    }
    assert_eq!(scene.encode()?, bytes);
    scene.entities.get_mut("a").unwrap().hidden = true;
    let saved = scene.encode()?;
    c.transform.translation.x = 7.;
    std::fs::write(
        dir.path().join("base"),
        encode(&Entity::default(), &[("c".into(), c)].into())?,
    )?;
    let reopened = JsonScene::parse(scene.path, &saved)?;
    assert_eq!(reopened.entities["z/c"].transform.translation.x, 4.);
    for id in ["a/c", "b/c"] {
        assert_eq!(reopened.entities[id].transform.translation.x, 7.);
    }
    Ok(())
}
