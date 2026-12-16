//! Scene paths group world entities and define the parents of local entities.
use crate::{History, SceneAdapter};
pub mod order;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Error},
};

/// Tests whether a path is the root itself or one of its descendants, respecting slash
/// boundaries.
pub fn within(id: &str, root: &str) -> bool {
    id == root
        || id
            .strip_prefix(root)
            .is_some_and(|tail| tail.starts_with('/'))
}
/// Visits strict ancestor paths from the outermost folder inward, including implicit folders.
pub fn ancestors(id: &str) -> impl Iterator<Item = &str> {
    id.match_indices('/').map(|(i, _)| &id[..i])
}
/// The nearest explicit ancestor. Folder-only path segments have no pose.
pub fn parent(id: &str, mut exists: impl FnMut(&str) -> bool) -> Option<&str> {
    id.rmatch_indices('/')
        .map(|(i, _)| &id[..i])
        .find(|p| exists(p))
}

/// Resolve a chain without recursion, stopping at the first world-space entity.
pub fn world(
    id: &str,
    e: &crate::Entity,
    lookup: impl FnMut(&str) -> Option<(bool, crate::Transform)>,
) -> crate::Transform {
    if !e.local {
        return e.transform;
    }
    parent_pose(id, lookup).map_or(e.transform, |pose| pose.compose(e.transform))
}

fn parent_pose(
    id: &str,
    mut lookup: impl FnMut(&str) -> Option<(bool, crate::Transform)>,
) -> Option<crate::Transform> {
    let mut chain = Vec::new();
    for (i, _) in id.rmatch_indices('/') {
        if let Some((local, t)) = lookup(&id[..i]) {
            chain.push(t);
            if !local {
                break;
            }
        }
    }
    chain.into_iter().rev().reduce(crate::Transform::compose)
}

/// Convert a viewport selection back to authored coordinates. Resolve selected
/// parents from the same sample so a group drag never moves children twice.
pub fn localize(scene: &dyn SceneAdapter, changes: &mut BTreeMap<String, Option<crate::Entity>>) {
    let mut parents = BTreeMap::new();
    for (id, item) in changes.iter() {
        if !item.as_ref().is_some_and(|e| e.local) {
            continue;
        }
        let pose = parent_pose(id, |p| match changes.get(p) {
            Some(item) => item.as_ref().map(|e| (false, e.transform)),
            None => scene.parent_frame(p),
        });
        if let Some(pose) = pose {
            parents.insert(id.clone(), pose);
        }
    }
    for (id, pose) in parents {
        if let Some(Some(e)) = changes.get_mut(&id) {
            e.transform = e.transform.relative_to(pose);
        }
    }
}

fn occupied(ids: &[String]) -> BTreeSet<String> {
    ids.iter()
        .flat_map(|id| ancestors(id).chain([id.as_str()]))
        .map(str::to_owned)
        .collect()
}
fn unique(names: &BTreeSet<String>, base: String) -> String {
    if !names.contains(&base) {
        return base;
    }
    (2..=names.len() + 1)
        .map(|i| format!("{base}_{i}"))
        .find(|name| !names.contains(name))
        .unwrap()
}
/// Chooses a free path under the optional parent, disambiguating occupied names.
pub fn available(ids: &[String], parent: Option<&str>, leaf: &str) -> String {
    unique(
        &occupied(ids),
        parent.map_or_else(|| leaf.to_owned(), |p| format!("{p}/{leaf}")),
    )
}
/// Chooses an unused child named from `node`, at the root for an empty parent.
pub fn child(ids: &[String], parent: &str) -> String {
    available(ids, (!parent.is_empty()).then_some(parent), "node")
}
/// Copies an authored subtree keyed from its final root segment.
///
/// # Errors
/// Fails if an enumerated entity cannot be read.
pub fn branch(scene: &dyn SceneAdapter, id: &str) -> io::Result<crate::Document> {
    let scene = scene.authored_view().unwrap_or(scene);
    let start = id.rfind('/').map_or(0, |i| i + 1);
    scene
        .ids()
        .into_iter()
        .filter(|path| within(path, id))
        .map(|path| {
            Ok((
                path[start..].into(),
                scene.read(&path).ok_or_else(crate::missing)?,
            ))
        })
        .collect()
}
/// Plans source and destination paths under a new parent or the scene root without mutating the
/// scene.
///
/// # Errors
/// Rejects missing paths and moves into a selected subtree.
pub fn reparent(
    ids: &[String],
    selection: &[String],
    parent: Option<&str>,
) -> io::Result<Vec<(String, String)>> {
    let mut names = occupied(ids);
    let mut moves = Vec::new();
    if parent.is_some_and(|p| !names.contains(p)) {
        return Err(Error::other("Missing destination"));
    }
    for from in selection {
        if !names.contains(from) || parent.is_some_and(|p| within(p, from)) {
            return Err(Error::other("Invalid destination"));
        }
        if selection
            .iter()
            .any(|other| other != from && within(from, other))
        {
            continue;
        }
        let leaf = from.rsplit('/').next().unwrap();
        let base = parent.map_or_else(|| leaf.to_owned(), |p| format!("{p}/{leaf}"));
        if base != *from {
            let to = unique(&names, base);
            names.insert(to.clone());
            moves.push((from.clone(), to));
        }
    }
    Ok(moves)
}

/// Renames a whole subtree in one reversible edit.
///
/// # Errors
/// Fails for missing sources, invalid or occupied destinations, or rejected edits.
pub fn rename(
    scene: &mut dyn SceneAdapter,
    history: &mut History,
    from: &str,
    to: &str,
) -> io::Result<()> {
    if to.split('/').any(|s| matches!(s.trim(), "" | "." | ".."))
        || (from != to && within(to, from))
    {
        return Err(Error::other("Invalid destination path"));
    }
    let ids = scene.ids();
    if !ids.iter().any(|id| within(id, from)) {
        return Err(Error::other("Missing selection"));
    }
    if from == to {
        return Ok(());
    }
    if ids.iter().any(|id| within(id, to) && !within(id, from)) {
        return Err(Error::other("Path already in use"));
    }
    apply(scene, history, vec![(from.into(), to.into())])
}

/// Moves branches in hierarchy order and supplies old and new paths for selection updates.
///
/// # Errors
/// Fails on invalid moves or rejected scene changes.
pub fn move_selection(
    scene: &mut dyn SceneAdapter,
    history: &mut History,
    selection: &[String],
    parent: Option<&str>,
) -> io::Result<Vec<(String, String)>> {
    let mut moves = reparent(&scene.ids(), selection, parent)?;
    if moves.is_empty() {
        return Ok(moves);
    }
    let ranks = order::positions_for(scene, &scene.ids());
    moves.sort_by(|a, b| order::compare(&a.0, &b.0, &ranks));
    let mut rows = order::siblings(scene, &moves[0].1);
    rows.retain(|id| !moves.iter().any(|(from, _)| from == id));
    rows.extend(moves.iter().map(|(_, dest)| dest.clone()));
    apply_ordered(scene, history, moves.clone(), &order::row_ranks(rows))?;
    Ok(moves)
}

fn apply(
    scene: &mut dyn SceneAdapter,
    history: &mut History,
    moves: Vec<(String, String)>,
) -> io::Result<()> {
    apply_ordered(scene, history, moves, &BTreeMap::new())
}

fn apply_ordered(
    scene: &mut dyn SceneAdapter,
    history: &mut History,
    moves: Vec<(String, String)>,
    order: &BTreeMap<String, i64>,
) -> io::Result<()> {
    let mut changes = BTreeMap::new();
    if !moves.is_empty() {
        scene.check_structure()?;
    }
    let mut additions = BTreeMap::new();
    let prior = if moves.is_empty() {
        BTreeMap::new()
    } else {
        order::positions_for(scene, &scene.ids())
    };
    for id in scene.ids() {
        if let Some((from, to)) = moves.iter().find(|(from, _)| within(&id, from)) {
            let tail = &id[from.len()..];
            let dest = format!("{to}{tail}");
            let mut e = scene.read(&id).ok_or_else(crate::missing)?;
            if from.rsplit_once('/').map(|v| v.0) != to.rsplit_once('/').map(|v| v.0) {
                if e.local && !ancestors(&id).any(|p| within(p, from) && scene.inspect(p).is_some())
                {
                    let world = scene.world_transform(&id, &e);
                    let target = parent(&dest, |p| scene.inspect(p).is_some())
                        .and_then(|p| scene.world_entity(p));
                    e.local = target.is_some();
                    e.transform = target.map_or(world, |p| world.relative_to(p.transform));
                }
                e.sibling_order.truncate(tail.matches('/').count());
            }
            order::assign(&dest, &mut e, &prior);
            order::assign(&dest, &mut e, order);
            if additions.insert(dest, Some(e)).is_some() {
                return Err(Error::other("Duplicate destination"));
            }
            changes.insert(id, None);
        } else if !order.is_empty() {
            let mut e = scene.read(&id).ok_or_else(crate::missing)?;
            let before = e.sibling_order.clone();
            order::assign(&id, &mut e, order);
            if before != e.sibling_order {
                changes.insert(id, Some(e));
            }
        }
    }
    if changes.is_empty() {
        return Ok(());
    }
    if additions
        .keys()
        .any(|id| !changes.contains_key(id) && scene.read(id).is_some())
    {
        return Err(Error::other("Path already in use"));
    }
    changes.extend(additions);
    // Include references in the structural edit so undo restores both paths together.
    for id in scene
        .ids()
        .into_iter()
        .chain(changes.keys().cloned())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let mut e = match changes.get(&id) {
            Some(Some(e)) => e.clone(),
            Some(None) => continue,
            None => scene.read(&id).ok_or_else(crate::missing)?,
        };
        let mut updated = false;
        for f in e.components.values_mut().flat_map(|c| c.values_mut()) {
            if f.node_component().is_some()
                && let crate::Value::Text(path) = &mut f.value
                && let Some((from, to)) = moves.iter().find(|(from, _)| within(path, from))
            {
                path.replace_range(..from.len(), to);
                updated = true;
            }
        }
        if updated {
            changes.insert(id, Some(e));
        }
    }
    commit_move(scene, history, changes, moves, None)
}

/// Publish a staged structural transaction together with its target migrations.
pub fn commit_move(
    scene: &mut dyn SceneAdapter,
    history: &mut History,
    changes: BTreeMap<String, Option<crate::Entity>>,
    moves: Vec<(String, String)>,
    gesture: Option<String>,
) -> io::Result<()> {
    if moves.is_empty() {
        if let Some(key) = gesture {
            return history.plugin_sample(scene, key, changes);
        }
        return history.batch(scene, changes, false);
    }
    #[cfg(not(target_arch = "wasm32"))]
    let animation = Sidecar::Animation.migrate(scene, &moves)?;
    #[cfg(not(target_arch = "wasm32"))]
    let sequence = Sidecar::Sequence.migrate(scene, &moves)?;
    if gesture.is_some() && gesture == history.plugin_gesture && history.gesture_changed {
        return Err(Error::other("Gesture targets changed"));
    }
    let mut staged = History::default();
    staged.batch_inner(scene, changes, false, true)?;
    let Some(mut group) = staged.undo.pop() else {
        return Ok(());
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        group.publication = animation;
        group.sequence = sequence;
        if let Err(err) = write_pair(scene, group.publication.as_ref(), group.sequence.as_ref()) {
            crate::write_group(&group.changes, scene, false)?;
            return Err(err);
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    mark_destinations(scene, &moves);
    group.moved = moves;
    history.close_plugin_gesture();
    history.end_drag();
    if let Some(key) = gesture {
        history.plugin_gesture = Some(key);
        history.gesture_changed = true;
    } else {
        history.redo.clear();
    }
    history.undo.push(group);
    Ok(())
}

/// The checked scene and its F8 panel share one sidecar. Keep node changes
/// pending until scene save, so closing without saving discards both.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default, Clone)]
pub struct AnimationDraft(std::sync::Arc<std::sync::Mutex<AnimationState>>);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct AnimationState {
    // Capture each edited binding once, including any unresolved original.
    authored: BTreeMap<Binding, Option<String>>,
    disk: Option<Vec<u8>>,
    pending: Option<Vec<u8>>,
    // A destination may have belonged to another entity at the last save.
    changed_paths: BTreeSet<String>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(serde::Deserialize, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Binding {
    node: String,
    component: Option<String>,
    property: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl AnimationDraft {
    fn lock(&self) -> io::Result<std::sync::MutexGuard<'_, AnimationState>> {
        self.0
            .lock()
            .map_err(|_| Error::other("Animation edit interrupted"))
    }

    pub(super) fn mark_path(&self, id: &str) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .changed_paths
            .insert(id.to_owned());
    }

    /// Remember the original F8 track before its first edit at an unsaved path.
    pub fn record_binding(
        &self,
        node: String,
        component: Option<String>,
        property: String,
        previous: Option<&[u8]>,
    ) -> io::Result<()> {
        let mut state = self.lock()?;
        let binding = Binding {
            node,
            component,
            property,
        };
        if state.authored.contains_key(&binding) {
            return Ok(());
        }
        let mut original = None;
        if let Some(source) = previous {
            for raw in scene_tracks(source)?.1 {
                if serde_json::from_str::<Binding>(raw.get())? == binding {
                    original = Some(raw.get().to_owned());
                    break;
                }
            }
        }
        state.authored.insert(binding, original);
        Ok(())
    }

    /// Paths assigned to new or moved entities since the last scene save.
    pub fn changed_paths(&self) -> io::Result<BTreeSet<String>> {
        Ok(self.lock()?.changed_paths.clone())
    }

    /// A pending sidecar needs saving even when the scene itself is clean.
    pub fn is_pending(&self) -> bool {
        self.lock().map_or(true, |state| state.pending.is_some())
    }

    /// Returns the serialized animation changes awaiting a save.
    pub fn pending(&self) -> io::Result<Option<Vec<u8>>> {
        Ok(self.lock()?.pending.clone())
    }

    /// Keep a sequence in the scene's namespace until its new paths are saved.
    pub fn stage(
        &self,
        file: &std::path::Path,
        expected: Option<&[u8]>,
        next: &[u8],
    ) -> io::Result<()> {
        let mut state = self.lock()?;
        if let Some(pending) = &state.pending {
            if Some(pending.as_slice()) != expected {
                return Err(Error::other("Timeline changed. Reopen it."));
            }
        } else {
            match expected {
                Some(old) if std::fs::read(file)? != old => {
                    return Err(Error::other("Timeline changed outside editor"));
                }
                None if file.try_exists()? => return Err(Error::other("Timeline already exists")),
                _ => {}
            }
            state.disk = expected.map(<[u8]>::to_vec);
        }
        state.pending = Some(next.to_vec());
        Ok(())
    }

    /// Records the bytes written when the animation file was created.
    pub fn created(&self, source: &[u8]) -> io::Result<()> {
        self.lock()?.disk = Some(source.to_vec());
        Ok(())
    }

    /// Timeline edits retain their own undo stack. Record the version written
    /// here so scene history can distinguish a new key from an external write.
    pub fn edit(&self, file: &std::path::Path, expected: &[u8], next: &[u8]) -> io::Result<()> {
        let mut state = self.lock()?;
        if let Some(pending) = &mut state.pending {
            if pending != expected {
                return Err(Error::other("Animation changed. Reopen the timeline."));
            }
            *pending = next.to_vec();
        } else {
            crate::save_if_unchanged(file, expected, next)?;
            state.disk = Some(next.to_vec());
        }
        Ok(())
    }

    pub(super) fn save(
        &self,
        file: &std::path::Path,
        write: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let mut state = self.lock()?;
        let Some(next) = &state.pending else {
            write()?;
            state.changed_paths.clear();
            return Ok(());
        };
        publish(file, state.disk.as_deref(), next)?;
        if let Err(error) = write() {
            if let Some(original) = &state.disk {
                crate::save_if_unchanged(file, next, original)?;
            } else if std::fs::read(file)? == *next {
                std::fs::remove_file(file)?;
            }
            return Err(error);
        }
        state.changed_paths.clear();
        state.disk = state.pending.take();
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn publish(file: &std::path::Path, original: Option<&[u8]>, next: &[u8]) -> io::Result<()> {
    if let Some(original) = original {
        return crate::save_if_unchanged(file, original, next);
    }
    use std::io::Write;
    let mut temp = tempfile::NamedTempFile::new_in(file.parent().ok_or_else(crate::missing)?)?;
    temp.write_all(next)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(file)?;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
type TrackEdit = (std::path::PathBuf, Vec<u8>, Vec<u8>);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
enum Sidecar {
    Animation,
    Sequence,
}

#[cfg(not(target_arch = "wasm32"))]
impl Sidecar {
    fn draft(self, scene: &dyn SceneAdapter) -> Option<&AnimationDraft> {
        match self {
            Self::Animation => scene.animation_draft(),
            Self::Sequence => scene.sequence_draft(),
        }
    }
    fn path(self, scene: &dyn SceneAdapter) -> std::path::PathBuf {
        scene.path().with_extension(match self {
            Self::Animation => "anim.json",
            Self::Sequence => "sequence.json",
        })
    }
    fn source(self, scene: &dyn SceneAdapter) -> io::Result<Vec<u8>> {
        if let Some(draft) = self.draft(scene)
            && let Some(pending) = draft.pending()?
        {
            return Ok(pending);
        }
        std::fs::read(self.path(scene))
    }
    fn write(
        self,
        scene: &dyn SceneAdapter,
        file: &std::path::Path,
        expected: &[u8],
        next: &[u8],
    ) -> io::Result<()> {
        let Some(draft) = self.draft(scene) else {
            return crate::save_if_unchanged(file, expected, next);
        };
        let mut state = draft.lock()?;
        if let Some(pending) = &state.pending {
            if pending != expected {
                return Err(Error::other("Timeline changed during move"));
            }
        } else {
            if std::fs::read(file)? != expected {
                return Err(Error::other("Timeline changed outside editor"));
            }
            state.disk = Some(expected.to_vec());
        }
        // A second move or undo can restore a clean scene. Persist intervening
        // key edits in its saved namespace before the close prompt disappears.
        let original = state.disk.as_deref();
        if Some(next) == original {
            state.pending = None;
        } else if std::fs::read(scene.path())? == scene.encode()?
            && (!matches!(self, Self::Animation)
                || animation_targets_present(scene, next, &state.authored)?)
        {
            publish(file, original, next)?;
            state.disk = Some(next.to_vec());
            state.pending = None;
        } else {
            state.pending = Some(next.to_vec());
        }
        Ok(())
    }

    fn migrate(
        self,
        scene: &dyn SceneAdapter,
        moves: &[(String, String)],
    ) -> io::Result<Option<TrackEdit>> {
        if scene.path().file_name().is_none() {
            return Ok(None);
        }
        let before = match self.source(scene) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(remap_targets(&before, moves, self)?.map(|after| (self.path(scene), before, after)))
    }
    fn replay(
        self,
        scene: &dyn SceneAdapter,
        edit: Option<&TrackEdit>,
        moves: &[(String, String)],
        forward: bool,
    ) -> io::Result<Option<TrackEdit>> {
        if let Some((file, before, after)) = edit {
            let (expected, next) = if forward {
                (before, after)
            } else {
                (after, before)
            };
            if self.source(scene)? == *expected {
                return Ok(Some((file.clone(), expected.clone(), next.clone())));
            }
        }
        // Only rebase keys authored by this session.
        if let Some(draft) = self.draft(scene) {
            let state = draft.lock()?;
            if let Some(current) = state.pending.as_ref().or(state.disk.as_ref()) {
                let updated =
                    remap_targets(current, moves, self)?.unwrap_or_else(|| current.clone());
                return Ok(Some((self.path(scene), current.clone(), updated)));
            }
        }
        if edit.is_some() {
            return Err(Error::other("Timeline changed outside editor"));
        }
        Ok(None)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn write_pair(
    scene: &dyn SceneAdapter,
    animation: Option<&TrackEdit>,
    sequence: Option<&TrackEdit>,
) -> io::Result<()> {
    if let Some((file, before, after)) = animation {
        Sidecar::Animation.write(scene, file, before, after)?;
    }
    if let Some((file, before, after)) = sequence
        && let Err(e) = Sidecar::Sequence.write(scene, file, before, after)
    {
        if let Some((file, before, after)) = animation {
            Sidecar::Animation.write(scene, file, after, before)?;
        }
        return Err(e);
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn mark_destinations(scene: &dyn SceneAdapter, moves: &[(String, String)]) {
    if let Some(draft) = scene.animation_draft() {
        let mut state = draft.0.lock().unwrap_or_else(|e| e.into_inner());
        state.authored = std::mem::take(&mut state.authored)
            .into_iter()
            .map(|(mut binding, original)| {
                if let Some((from, to)) = moves
                    .iter()
                    .filter(|(from, _)| within(&binding.node, from))
                    .max_by_key(|(from, _)| from.len())
                {
                    binding.node.replace_range(..from.len(), to);
                }
                (binding, original)
            })
            .collect();
    }
    if let Some(draft) = scene.sequence_draft() {
        for (from, to) in moves {
            if from != to {
                draft.mark_path(to);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn replay_tracks(
    scene: &dyn SceneAdapter,
    group: &crate::EditGroup,
    forward: bool,
) -> io::Result<()> {
    let inverse;
    let moves = if forward {
        &group.moved
    } else {
        inverse = group
            .moved
            .iter()
            .map(|(a, b)| (b.clone(), a.clone()))
            .collect();
        &inverse
    };
    let animation = Sidecar::Animation.replay(scene, group.publication.as_ref(), moves, forward)?;
    let sequence = Sidecar::Sequence.replay(scene, group.sequence.as_ref(), moves, forward)?;
    write_pair(scene, animation.as_ref(), sequence.as_ref())?;
    mark_destinations(scene, moves);
    Ok(())
}

// A removal can be Delete, undo of Create, or redo of Delete. Keep the
// detached tracks on that history entry so reusing a path cannot adopt them.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn replay_entity_tracks(
    scene: &dyn SceneAdapter,
    changes: &[crate::Change],
    detached: &mut Option<(Vec<u8>, Vec<u8>)>,
    forward: bool,
) -> io::Result<()> {
    let Some(draft) = scene.animation_draft() else {
        return Ok(());
    };
    if let Some((without, with)) = detached {
        draft.stage(&Sidecar::Animation.path(scene), Some(without), with)?;
        *detached = None;
        return Ok(());
    }
    let removed: BTreeSet<_> = changes
        .iter()
        .filter(|c| {
            if forward {
                c.after.is_none() && c.before.is_some()
            } else {
                c.before.is_none() && c.after.is_some()
            }
        })
        .map(|c| c.id.as_str())
        .collect();
    if removed.is_empty() {
        return Ok(());
    }
    let (with, authored) = {
        let state = draft.lock()?;
        if state.authored.is_empty() {
            return Ok(());
        }
        let Some(bytes) = state.pending.as_ref().or(state.disk.as_ref()) else {
            return Ok(());
        };
        (bytes.clone(), state.authored.clone())
    };
    let mut edits = vec![];
    let (array, tracks) = scene_tracks(&with)?;
    if let Some(array) = array {
        let mut kept = vec![];
        let mut changed = false;
        for track in tracks {
            let binding: Binding = serde_json::from_str(track.get())?;
            if removed.contains(binding.node.as_str())
                && let Some(original) = authored.get(&binding)
            {
                changed |= original.as_deref() != Some(track.get());
                kept.extend(original.as_deref());
            } else {
                kept.push(track.get());
            }
        }
        if changed {
            let start = array.get().as_ptr() as usize - with.as_ptr() as usize;
            edits.push((
                start..start + array.get().len(),
                format!("[{}]", kept.join(", ")).into_bytes(),
            ));
        }
    }
    if let Some(without) = apply_edits(&with, edits) {
        draft.stage(&Sidecar::Animation.path(scene), Some(&with), &without)?;
        *detached = Some((without, with));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn scene_tracks(
    source: &[u8],
) -> io::Result<(
    Option<&serde_json::value::RawValue>,
    Vec<&serde_json::value::RawValue>,
)> {
    use serde_json::value::RawValue;
    #[derive(serde::Deserialize)]
    struct Animation<'a> {
        #[serde(borrow)]
        clips: BTreeMap<String, Clip<'a>>,
    }
    #[derive(serde::Deserialize)]
    struct Clip<'a> {
        #[serde(borrow)]
        tracks: Option<&'a RawValue>,
    }
    let doc: Animation = serde_json::from_slice(source)?;
    let array = doc.clips.get("Scene").and_then(|clip| clip.tracks);
    let tracks = array
        .map(|raw| serde_json::from_str(raw.get()))
        .transpose()?
        .unwrap_or_default();
    Ok((array, tracks))
}

// Undoing a creation removes the row without a path migration. Keep the
// pending keys recoverable by redo, but never publish them without their row.
#[cfg(not(target_arch = "wasm32"))]
fn animation_targets_present(
    scene: &dyn SceneAdapter,
    bytes: &[u8],
    authored: &BTreeMap<Binding, Option<String>>,
) -> io::Result<bool> {
    let Some(paths) = scene.sequence_draft() else {
        return Ok(true);
    };
    let changed = paths.changed_paths()?;
    for raw in scene_tracks(bytes)?.1 {
        let binding: Binding = serde_json::from_str(raw.get())?;
        if changed.contains(&binding.node)
            && let Some(original) = authored.get(&binding)
            && original.as_deref() != Some(raw.get())
            && scene.inspect(&binding.node).is_none()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn check_pending_animation(scene: &dyn SceneAdapter) -> io::Result<()> {
    let Some(draft) = scene.animation_draft() else {
        return Ok(());
    };
    let state = draft.lock()?;
    if let Some(bytes) = &state.pending
        && !animation_targets_present(scene, bytes, &state.authored)?
    {
        return Err(Error::other(
            "Missing animation target. Restore the entity or remove its keys in F8.",
        ));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn remap_targets(
    before: &[u8],
    moves: &[(String, String)],
    kind: Sidecar,
) -> io::Result<Option<Vec<u8>>> {
    use serde::Deserialize;
    use serde_json::value::RawValue;
    #[derive(Deserialize)]
    struct Animation<'a> {
        #[serde(borrow)]
        clips: BTreeMap<String, Clip<'a>>,
    }
    #[derive(Deserialize)]
    struct Clip<'a> {
        #[serde(default, borrow)]
        tracks: Vec<Track<'a>>,
    }
    #[derive(Deserialize)]
    struct Track<'a> {
        #[serde(borrow)]
        node: &'a RawValue,
        component: Option<String>,
        property: String,
    }
    #[derive(Deserialize)]
    struct Sequence<'a> {
        #[serde(borrow)]
        tracks: Vec<Vec<Segment<'a>>>,
    }
    #[derive(Deserialize)]
    struct Segment<'a> {
        #[serde(borrow)]
        content: Content<'a>,
    }
    #[derive(Deserialize)]
    enum Content<'a> {
        Property(#[serde(borrow)] Track<'a>),
        Animation {
            #[serde(borrow)]
            entity: &'a RawValue,
        },
        Activation(#[serde(borrow)] &'a RawValue, serde::de::IgnoredAny),
        Nested(#[serde(borrow)] Sequence<'a>),
        Camera(serde::de::IgnoredAny),
        Audio(serde::de::IgnoredAny),
        Event(serde::de::IgnoredAny),
        Signal(serde::de::IgnoredAny),
        Subtitle(serde::de::IgnoredAny),
    }
    let mut edits = Vec::new();
    let mut rewrite = |raw: &RawValue| -> io::Result<String> {
        let token = raw.get();
        let mut node: String = serde_json::from_str(token)?;
        if let Some((from, to)) = moves
            .iter()
            .filter(|(from, _)| within(&node, from))
            .max_by_key(|(from, _)| from.len())
            && from != to
        {
            node.replace_range(..from.len(), to);
            let start = token.as_ptr() as usize - before.as_ptr() as usize;
            edits.push((start..start + token.len(), serde_json::to_vec(&node)?));
        }
        Ok(node)
    };
    match kind {
        Sidecar::Animation => {
            let doc: Animation<'_> = serde_json::from_slice(before)?;
            for clip in doc.clips.into_values() {
                let mut targets = BTreeSet::new();
                for track in clip.tracks {
                    if !targets.insert((rewrite(track.node)?, track.component, track.property)) {
                        return Err(Error::other("Duplicate animation target after move"));
                    }
                }
            }
        }
        Sidecar::Sequence => {
            let mut stack = vec![serde_json::from_slice::<Sequence<'_>>(before)?];
            while let Some(seq) = stack.pop() {
                for segment in seq.tracks.into_iter().flatten() {
                    match segment.content {
                        Content::Property(t) => {
                            rewrite(t.node)?;
                        }
                        Content::Activation(node, _) | Content::Animation { entity: node } => {
                            rewrite(node)?;
                        }
                        Content::Nested(seq) => stack.push(seq),
                        _ => {}
                    }
                }
            }
        }
    }
    Ok(apply_edits(before, edits))
}

#[cfg(not(target_arch = "wasm32"))]
fn apply_edits(
    before: &[u8],
    mut edits: Vec<(std::ops::Range<usize>, Vec<u8>)>,
) -> Option<Vec<u8>> {
    if edits.is_empty() {
        return None;
    }
    // Clip names need not occur in sorted order in the authored file.
    edits.sort_by_key(|(range, _)| range.start);
    let mut after = Vec::with_capacity(before.len());
    let mut cursor = 0;
    for (range, text) in edits {
        after.extend_from_slice(&before[cursor..range.start]);
        after.extend(text);
        cursor = range.end;
    }
    after.extend_from_slice(&before[cursor..]);
    Some(after)
}

#[test]
fn move_folders_and_overlapping_selection() {
    let ids = ["a/x", "a/x/y", "b/x", "c/x/file", "c/x_2", "c/node/file"].map(str::to_owned);
    let selected = ["a/x", "a/x/y", "b/x"].map(str::to_owned);
    assert_eq!(child(&ids, "c"), "c/node_2");
    for target in ["a/x", "a/x/y"] {
        assert!(reparent(&ids, &selected, Some(target)).is_err())
    }
    assert!(!within("ab", "a"));
    let moves = reparent(&ids, &selected, Some("c")).unwrap();
    assert_eq!(
        moves,
        [
            ("a/x".into(), "c/x_3".into()),
            ("b/x".into(), "c/x_4".into())
        ]
    );
    let mut scene = crate::JsonScene::new(
        Default::default(),
        ids.iter()
            .map(|id| (id.clone(), Default::default()))
            .collect(),
    );
    let mut history = History::default();
    apply(&mut scene, &mut history, moves).unwrap();
    assert!(scene.read("c/x_3/y").is_some());
    let mut paths = ["c/x_3/y".to_owned(), "c/x_4".to_owned()];
    history.undo_selected(&mut scene, paths.iter_mut()).unwrap();
    assert_eq!(paths, ["a/x/y", "b/x"]);
    assert_eq!(
        scene.ids().into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from(ids.clone())
    );
    assert_eq!(reparent(&ids, &selected, None).unwrap()[1].1, "x_2");
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Branch {
    root: crate::Entity,
    children: crate::Document,
}

/// Reads a prefab root and its descendant document from disk.
///
/// # Errors
/// Fails on unreadable, malformed or unresolved branch data.
pub fn read_branch(path: &std::path::Path) -> io::Result<(crate::Entity, crate::Document)> {
    crate::prefab::decode(path, &std::fs::read(path)?)
}

/// Decode the same world-space branch from a preview draft or a project file.
pub fn parse_branch(bytes: &[u8]) -> io::Result<(crate::Entity, crate::Document)> {
    if let Ok(entity) = serde_json::from_slice::<crate::Entity>(bytes) {
        if !entity.valid() {
            return Err(Error::other("Invalid prefab root"));
        }
        return Ok((entity, Default::default()));
    }
    let branch: Branch = serde_json::from_slice(bytes)?;
    if !branch.root.valid() {
        return Err(Error::other("Invalid prefab root"));
    }
    if branch.children.iter().any(|(id, e)| {
        !e.valid()
            || id
                .split('/')
                .any(|part| matches!(part.trim(), "" | "." | ".."))
    }) {
        return Err(Error::other("Invalid prefab child"));
    }
    Ok((branch.root, branch.children))
}

/// Writes the authored subtree to a new prefab JSON file beside the scene and returns its
/// filename. Child keys are relative to the subtree root.
///
/// # Errors
/// Fails if the branch cannot be read or encoded, no filename is free, or the file cannot
/// be created, written or synced.
pub fn save_branch(scene: &dyn SceneAdapter, id: &str) -> io::Result<String> {
    use std::io::Write;
    let scene = scene.authored_view().unwrap_or(scene);
    let root = scene.read(id);
    let mut children = crate::Document::new();
    for path in scene.ids() {
        if path != id && within(&path, id) {
            children.insert(
                path[id.len() + 1..].into(),
                scene.read(&path).ok_or_else(crate::missing)?,
            );
        }
    }
    if root.is_none() && children.is_empty() {
        return Err(crate::missing());
    }
    let root = root.unwrap_or_default();
    let bytes = crate::prefab::encode(&root, &children)?;
    let stem: String = id
        .rsplit('/')
        .next()
        .unwrap()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    for i in 1..=1000 {
        let name = if i == 1 {
            format!("{stem}.prefab.json")
        } else {
            format!("{stem}_{i}.prefab.json")
        };
        let path = scene.path().with_file_name(&name);
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(&bytes).and_then(|_| file.sync_all()) {
                    let _ = std::fs::remove_file(path);
                    return Err(error);
                }
                return Ok(name);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(Error::other("No free prefab name"))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn branch_export_preserves_relative_paths_and_existing_files() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let scene = crate::JsonScene::new(
        dir.path().join("studio.json"),
        ["a", "a/b/c", "ab"]
            .map(|id| (id.into(), Default::default()))
            .into(),
    );
    let name = save_branch(&scene, "a")?;
    assert_ne!(save_branch(&scene, "a")?, name);
    let instance = crate::Entity::instance(scene.path(), name.clone().into())?;
    assert!(instance.prefab.is_some());
    let (_, children) = read_branch(&dir.path().join(name))?;
    assert_eq!(children.keys().collect::<Vec<_>>(), ["b/c"]);
    Ok(())
}

/// Export linked selections as variants. Keep the file on undo so redo can reuse the link.
pub fn export_instance(
    scene: &mut dyn SceneAdapter,
    history: &mut History,
    id: &str,
) -> io::Result<String> {
    if scene.read(id).is_none() {
        return Err(Error::other("Export requires an entity root"));
    }
    let file = save_branch(scene, id)?;
    let path = scene.path().with_file_name(&file);
    let result = (|| {
        let root = crate::Entity::instance(scene.path(), file.clone().into())?;
        let (_, children) = read_branch(&path)?;
        let mut items = BTreeMap::from([(id.to_owned(), Some(root))]);
        for (relative, mut child) in children {
            child.link_child(file.clone().into(), relative.clone());
            items.insert(format!("{id}/{relative}"), Some(child));
        }
        history.batch(scene, items, false)
    })();
    if let Err(error) = result {
        std::fs::remove_file(path)?;
        return Err(error);
    }
    Ok(file)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn export_links_descendants_and_round_trips() -> io::Result<()> {
    use crate::{Entity, JsonScene};
    let dir = std::env::temp_dir().join(format!("amper-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let mut scene = JsonScene::new(dir.join("scene.json"), Default::default());
    for id in ["stage", "stage/rig/lamp"] {
        scene.spawn(id, Entity::default())?
    }
    let before = scene.encode()?;
    let mut history = History::default();
    assert!(export_instance(&mut scene, &mut history, "stage/rig").is_err());
    let name = export_instance(&mut scene, &mut history, "stage")?;
    let loaded = JsonScene::parse(scene.path.clone(), &scene.encode()?)?;
    let variant = export_instance(&mut scene, &mut history, "stage")?;
    assert_ne!(name, variant);
    history.undo(&mut scene)?;
    std::fs::remove_file(dir.join(variant))?;
    assert_eq!(scene.entities, loaded.entities);
    assert_eq!(
        loaded.entities["stage/rig/lamp"]
            .prefab
            .as_ref()
            .unwrap()
            .child
            .as_deref(),
        Some("rig/lamp")
    );
    history.undo(&mut scene)?;
    assert_eq!(before, scene.encode()?);
    history.redo(&mut scene)?;
    assert_eq!(scene.entities, loaded.entities);
    make_local(&mut scene, &mut history, "stage")?;
    assert!(scene.entities.values().all(|e| e.prefab.is_none()));
    history.undo(&mut scene)?;
    assert_eq!(scene.entities, loaded.entities);
    std::fs::remove_file(dir.join(name))?;
    std::fs::remove_dir(dir)
}

/// Detach the selected source subtree without touching nested instances.
pub fn make_local(scene: &mut dyn SceneAdapter, history: &mut History, id: &str) -> io::Result<()> {
    let owner = scene
        .read(id)
        .and_then(|e| e.prefab)
        .ok_or_else(|| Error::other("Select a prefab instance"))?;
    let mut items = BTreeMap::new();
    for path in scene.ids().into_iter().filter(|p| within(p, id)) {
        let mut entity = scene.read(&path).ok_or_else(crate::missing)?;
        let Some(link) = &entity.prefab else { continue };
        if path != id {
            let relative = &path[id.len() + 1..];
            let source = owner.child.as_ref().map_or_else(
                || relative.to_string(),
                |prefix| format!("{prefix}/{relative}"),
            );
            if link.file != owner.file || link.child.as_ref() != Some(&source) {
                continue;
            }
        }
        entity.detached = link.child.is_some();
        entity.prefab = None;
        items.insert(path, Some(entity));
    }
    history.batch(scene, items, false)
}

#[test]
fn canceled_transform_preserves_redo() -> io::Result<()> {
    let mut scene = crate::JsonScene::new(Default::default(), Default::default());
    let mut h = History::default();
    let original = crate::Entity::default();
    scene.spawn("a", original.clone())?;
    let mut first = original.clone();
    first.transform.translation.x = 2.;
    h.set(&mut scene, "a", Some(first.clone()))?;
    h.undo(&mut scene)?;
    let mut moved = original.clone();
    moved.transform.translation.y = 1.;
    h.drag(&mut scene, "a", moved)?;
    h.drag(&mut scene, "a", original)?;
    h.end_drag();
    h.redo(&mut scene)?;
    assert_eq!(scene.read("a"), Some(first));
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn link_and_local_preserve_other_text() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let raw = serde_json::to_string(&crate::Entity::default())?;
    let untouched = format!("  \"other\" :   {}", raw.replace("1.0", "1.0000"));
    let bytes = format!("{{\n{untouched},\n \"box\":{raw}\n}}");
    let path = dir.path().join("stage.json");
    let mut scene = crate::JsonScene::parse(path.clone(), bytes.as_bytes())?;
    let mut history = History::default();
    export_instance(&mut scene, &mut history, "box")?;
    let linked = scene.encode()?;
    assert!(std::str::from_utf8(&linked).unwrap().contains(&untouched));
    let mut scene = crate::JsonScene::parse(path, &linked)?;
    make_local(&mut scene, &mut history, "box")?;
    assert!(
        std::str::from_utf8(&scene.encode()?)
            .unwrap()
            .contains(&untouched)
    );
    Ok(())
}

// Scene transforms are world-space. Compute every sample from the press
// snapshot so cancellation is exact and repeated snaps do not accumulate drift.
impl History {
    pub(super) fn instance_motion(
        &self,
        scene: &dyn SceneAdapter,
        items: &mut BTreeMap<String, Option<crate::Entity>>,
        drag: bool,
    ) {
        let previous = self.undo.last().filter(|_| drag && self.drag);
        let original = |id: &str| {
            previous
                .and_then(|group| {
                    group
                        .changes
                        .binary_search_by(|c| c.id.as_str().cmp(id))
                        .ok()
                        .and_then(|i| group.changes[i].before.clone())
                })
                .or_else(|| scene.read(id))
        };
        let mut roots = BTreeMap::new();
        for (id, after) in items.iter() {
            let Some(after) = after else { continue };
            let Some(link) = after.prefab.as_ref().filter(|p| p.child.is_none()) else {
                continue;
            };
            let Some(before) = original(id) else { continue };
            if before
                .prefab
                .as_ref()
                .is_some_and(|p| p.child.is_none() && p.file == link.file)
                && (before.transform != after.transform || previous.is_some())
            {
                // Changing coordinate systems is not a placement gesture.
                if before.local != after.local {
                    continue;
                }
                // Only selected parents have gesture snapshots. Unselected
                // ancestors must supply the same live frame at both endpoints.
                let from = world(id, &before, |p| match items.get(p) {
                    Some(_) => original(p).map(|e| (e.local, e.transform)),
                    None => scene.parent_frame(p),
                });
                let to = world(id, after, |p| match items.get(p) {
                    Some(e) => e.as_ref().map(|e| (e.local, e.transform)),
                    None => scene.parent_frame(p),
                });
                roots.insert(id.clone(), (link.file.clone(), from, to));
            }
        }
        if roots.is_empty() {
            return;
        }
        for id in scene.ids() {
            if items.contains_key(&id) || !ancestors(&id).any(|p| roots.contains_key(p)) {
                continue;
            }
            let Some(mut child) = original(&id) else {
                continue;
            };
            let Some(link) = child.prefab.as_ref() else {
                continue;
            };
            let Some(source) = link.child.as_deref() else {
                continue;
            };
            let Some(root) = id.strip_suffix(source).and_then(|p| p.strip_suffix('/')) else {
                continue;
            };
            let Some((file, from, to)) = roots.get(root) else {
                continue;
            };
            if child.local || file != &link.file {
                continue;
            }
            if from != to {
                let pose = &mut child.transform;
                if from.rotation == to.rotation && from.scale == to.scale {
                    pose.translation += to.translation - from.translation;
                } else {
                    let local = from.affine().inverse().transform_point3(pose.translation);
                    pose.translation = to.affine().transform_point3(local);
                    // Measure stretch along the child's own axes in the root basis.
                    // TRS cannot represent shear, so keep orientation and axis lengths.
                    let relative = from.rotation.inverse() * pose.rotation;
                    let stretch = to.scale / from.scale;
                    if stretch.x == stretch.y && stretch.y == stretch.z {
                        pose.scale *= stretch.x;
                    } else {
                        for (i, axis) in glam::Vec3::AXES.into_iter().enumerate() {
                            let direction = relative * axis;
                            let scaled = direction * stretch;
                            pose.scale[i] *= scaled.length().copysign(direction.dot(scaled));
                        }
                    }
                    pose.rotation = (to.rotation * relative).normalize();
                }
            }
            items.insert(id, Some(child));
        }
    }
}
#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn root_motion_carries_owned_children_and_cancels_exactly() -> io::Result<()> {
    use crate::{Entity, JsonScene};
    use glam::{Quat, Vec3};
    let dir = tempfile::tempdir()?;
    let mut scene = JsonScene::new(dir.path().join("studio.json"), Default::default());
    let mut h = History::default();
    scene.spawn("box", Entity::default())?;
    let mut lid = Entity::default();
    lid.transform.translation = Vec3::X;
    lid.transform.rotation = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
    scene.spawn("box/lid", lid)?;
    export_instance(&mut scene, &mut h, "box")?;
    let before = scene.entities.clone();
    let root = scene.read("box").unwrap();
    let mut stretch = root.clone();
    stretch.transform.scale.x = 3.;
    h.drag(&mut scene, "box", stretch)?;
    let size = scene.read("box/lid").unwrap().transform.scale;
    assert!(size.abs_diff_eq(Vec3::new(1., 3., 1.), 0.0001));
    let mut moved = root.clone();
    moved.transform.translation = Vec3::Y;
    moved.transform.rotation = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
    moved.transform.scale = Vec3::splat(2.);
    h.drag(&mut scene, "box", moved.clone())?;
    let lid = scene.read("box/lid").unwrap();
    assert!(lid.transform.translation.abs_diff_eq(Vec3::Y * 3., 0.0001));
    assert_eq!(lid.transform.scale, Vec3::splat(2.));
    h.drag(&mut scene, "box", root)?;
    assert_eq!(scene.entities, before);
    h.set(&mut scene, "box", Some(moved))?;
    let loaded = JsonScene::parse(scene.path.clone(), &scene.encode()?)?;
    assert_eq!(loaded.entities, scene.entities);
    h.undo(&mut scene)?;
    assert_eq!(scene.entities, before);
    Ok(())
}

/// Materialize a preview without changing the source links.
pub fn preview_branch(path: &std::path::Path, bytes: &[u8]) -> io::Result<Vec<u8>> {
    if parse_branch(bytes).is_ok() {
        return Ok(bytes.to_vec());
    }
    let (root, children) = crate::prefab::decode(path, bytes)?;
    Ok(serde_json::to_vec(&Branch { root, children })?)
}

/// Convert a resolved numeric preview edit back into a sparse source edit.
pub fn patch_branch(
    path: &std::path::Path,
    bytes: &[u8],
    keys: &[&str],
    value: serde_json::Value,
) -> io::Result<Vec<u8>> {
    if parse_branch(bytes).is_ok() {
        return crate::patch_json(bytes, keys, value);
    }
    let (mut root, mut children) = crate::prefab::decode(path, bytes)?;
    let (target, local) = match keys {
        ["root", rest @ ..] => (&mut root, rest),
        ["children", name, rest @ ..] => {
            (children.get_mut(*name).ok_or_else(crate::missing)?, rest)
        }
        _ => return Err(crate::missing()),
    };
    let edited = crate::patch_json(&serde_json::to_vec(target)?, local, value)?;
    let mut next: crate::Entity = serde_json::from_slice(&edited)?;
    next.prefab = target.prefab.take();
    *target = next;
    crate::prefab::encode(&root, &children)
}

#[test]
fn local_reparent_and_group_move_preserve_offsets() -> io::Result<()> {
    use crate::{Entity, JsonScene};
    use glam::{Quat, Vec3};
    let mut a = Entity::default();
    a.transform.rotation = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
    a.transform.scale.x = 2.;
    let mut b = Entity::default();
    b.transform.translation.x = 8.;
    let mut child = Entity {
        local: true,
        ..Default::default()
    };
    child.transform.translation.x = 1.;
    let mut scene = JsonScene::new(
        Default::default(),
        [
            ("a".into(), a),
            ("b".into(), b),
            ("a/c".into(), child.clone()),
        ]
        .into(),
    );
    let mut history = History::default();
    let mut items = BTreeMap::new();
    for id in ["a", "a/c"] {
        let mut e = scene.world_entity(id).unwrap();
        e.transform.translation += Vec3::X;
        items.insert(id.into(), Some(e));
    }
    localize(&scene, &mut items);
    history.batch(&mut scene, items, false)?;
    let expected = Vec3::new(1., 2., 0.);
    let check = |scene: &JsonScene, id: &str| {
        assert!(
            scene
                .world_entity(id)
                .unwrap()
                .transform
                .translation
                .abs_diff_eq(expected, 0.00001)
        )
    };
    check(&scene, "a/c");
    move_selection(&mut scene, &mut history, &["a/c".into()], Some("b"))?;
    check(&scene, "b/c");
    history.undo(&mut scene)?;
    check(&scene, "a/c");
    history.undo(&mut scene)?;
    assert_eq!(scene.entities["a/c"], child);
    Ok(())
}

#[test]
fn local_opt_in_preserves_legacy_bytes() -> io::Result<()> {
    let bytes = include_bytes!("../../../examples/editor/scenes/studio.json");
    let scene = crate::JsonScene::parse(Default::default(), bytes)?;
    assert_eq!(scene.encode()?, bytes);
    assert_eq!(scene.world_entity("stage/block"), scene.read("stage/block"));
    Ok(())
}

#[test]
fn local_invalid_inherited_scale_rejects_parent_edit() {
    let mut child = crate::Entity {
        local: true,
        ..Default::default()
    };
    child.transform.scale.x = 2.;
    let mut root = crate::Entity::default();
    let mut scene = crate::JsonScene::new(
        Default::default(),
        [("a".into(), root.clone()), ("a/b".into(), child)].into(),
    );
    root.transform.scale.x = f32::MAX;
    assert!(
        History::default()
            .batch(&mut scene, [("a".into(), Some(root))].into(), false)
            .is_err()
    );
    assert_eq!(scene.entities["a"].transform.scale.x, 1.);
    scene.entities.get_mut("a").unwrap().transform.scale.x = f32::MAX;
    assert!(scene.encode().is_err());
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn rename_keeps_sidecar_tokens_and_refuses_stale_undo() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut scene = crate::JsonScene::new(
        dir.path().join("stage.json"),
        [("rig/arm".into(), Default::default())].into(),
    );
    let file = dir.path().join("stage.anim.json");
    let source = r#"{"clips":{"z":{"tracks":[{"node":"rig/arm","property":"Position"}]},"a":{"tracks":[{"node":"rig/arm","property":"Scale"},{"node":"rigid","property":"Scale"}]}},"fps":30, "version":2}"#;
    std::fs::write(&file, source)?;
    let mut history = History::default();
    rename(&mut scene, &mut history, "rig", "cast/lead")?;
    let next = source.replace("rig/arm", "cast/lead/arm");
    assert_eq!(std::fs::read_to_string(&file)?, next);
    std::fs::write(&file, format!("{next}\n"))?;
    assert!(history.undo(&mut scene).is_err());
    assert!(scene.read("cast/lead/arm").is_some());
    std::fs::write(&file, next)?;
    history.undo(&mut scene)?;
    assert_eq!(std::fs::read_to_string(&file)?, source);
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn discard_animated_rename_and_reopen() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("stage.json");
    let file = path.with_extension("anim.json");
    let before = r#"{"clips":{"Scene":{"tracks":[{"node":"actor","property":"Position"}]}},"version":2,"fps":30}"#;
    crate::JsonScene::new(path.clone(), [("actor".into(), Default::default())].into()).save()?;
    std::fs::write(&file, before)?;
    {
        let mut scene = crate::JsonScene::load_checked(&path)?;
        rename(&mut scene, &mut History::default(), "actor", "lead")?;
    }
    let mut scene = crate::JsonScene::load_checked(&path)?;
    assert!(scene.read("actor").is_some());
    assert_eq!(std::fs::read_to_string(&file)?, before);
    let mut history = History::default();
    rename(&mut scene, &mut history, "actor", "lead")?;
    scene.save()?;
    assert_eq!(
        std::fs::read_to_string(&file)?,
        before.replace("actor", "lead")
    );
    history.undo(&mut scene)?;
    scene.save()?;
    assert_eq!(std::fs::read_to_string(&file)?, before);
    Ok(())
}
