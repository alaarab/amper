//! One screen file is one history entity. The compiler validates a candidate
//! before replacing the live tree, including on undo and redo.
use super::{DataPath, Live, ScreenAssets, Ui};
use crate::{NodeRef, ScreenId};
use amper_edit::{Entity, History, SceneAdapter, patch_json};
use serde_json::Value;
use std::{
    io::{self, Error},
    path::Path,
};

pub(super) struct Prefab {
    pub(super) saved: Vec<u8>,
    current: Vec<u8>,
    history: History,
}

impl Prefab {
    pub(super) fn new(saved: Vec<u8>) -> Self {
        Self {
            current: saved.clone(),
            saved,
            history: History::default(),
        }
    }
}

impl Live {
    // A watcher echo or a theme reload must not roll back later unsaved edits.
    pub(in crate::tree) fn snapshot(
        &self,
        path: &DataPath,
    ) -> Result<(Vec<u8>, DataPath), amper_client_core::Error> {
        let saved = path.read()?.into_owned();
        let bytes = self
            .sources
            .values()
            .find(|s| s.path.as_path() == path.as_path())
            .and_then(|s| s.edits.as_ref())
            .filter(|e| e.saved == saved)
            .map_or(&saved, |e| &e.current);
        let input = DataPath::from_bytes(path.as_path(), bytes.as_slice(), 0);
        Ok((saved, input))
    }
}

struct Preview<'a> {
    ui: &'a mut Ui,
    name: &'a str,
    path: &'a Path,
    provided: &'a ScreenAssets,
    current: &'a mut Vec<u8>,
}

fn entity(opaque: Vec<u8>) -> Entity {
    Entity {
        opaque,
        ..Entity::default()
    }
}

impl SceneAdapter for Preview<'_> {
    fn ids(&self) -> Vec<String> {
        vec![self.name.to_owned()]
    }
    fn read(&self, id: &str) -> Option<Entity> {
        (id == self.name).then(|| entity(self.current.clone()))
    }
    fn apply(&mut self, id: &str, e: Entity) -> io::Result<()> {
        let input = DataPath::from_bytes(self.path, e.opaque.as_slice(), 0);
        self.ui
            .rebuild(id, &input, self.provided)
            .map_err(Error::other)?;
        *self.current = e.opaque;
        Ok(())
    }
    fn spawn(&mut self, _: &str, _: Entity) -> io::Result<()> {
        Err(Error::other("cannot create screens"))
    }
    fn remove(&mut self, _: &str) -> io::Result<()> {
        Err(Error::other("cannot delete screens"))
    }
    fn path(&self) -> &Path {
        self.path
    }
    fn encode(&self) -> io::Result<Vec<u8>> {
        Ok(self.current.clone())
    }
}

impl Ui {
    fn with_prefab(
        &mut self,
        screen: ScreenId,
        action: impl FnOnce(&mut Preview<'_>, &mut History, &mut Vec<u8>) -> io::Result<()>,
    ) -> io::Result<()> {
        let name = self
            .screens
            .get_index(screen.0 as usize)
            .ok_or_else(|| Error::other("unknown screen"))?
            .0
            .clone();
        // Preview loads from memory. Keep the real watcher and source registrations intact.
        let mut live = self
            .live
            .take()
            .ok_or_else(|| Error::other("enable live reload before loading"))?;
        let result = (|| {
            let source = live
                .sources
                .get_mut(&name)
                .ok_or_else(|| Error::other("untracked screen"))?;
            let edits = source
                .edits
                .as_mut()
                .ok_or_else(|| Error::other("embedded screen"))?;
            let mut preview = Preview {
                ui: self,
                name: &name,
                path: source.path.as_path(),
                provided: &source.provided,
                current: &mut edits.current,
            };
            action(&mut preview, &mut edits.history, &mut edits.saved)
        })();
        self.live = Some(live);
        result
    }

    /// Preview one property on a named screen node or fragment placement.
    /// Layout again before picking or inspecting the result.
    pub fn edit_hud(&mut self, node: NodeRef, key: &str, value: Value) -> io::Result<()> {
        let p = self
            .placed_node(node)
            .ok_or_else(|| Error::other("select a visible node"))?;
        let spec = self.spec(p);
        let origin = &spec.origin;
        if spec.name.is_empty() || self.instance(p).repeated.is_some() || origin.via.contains('=') {
            return Err(Error::other("select a named, non-repeated node"));
        }
        if key == "text" && (spec.bind.is_some() || !spec.kind.has_text()) {
            return Err(Error::other("select a widget with literal text"));
        }
        if key == "colour" && spec.colour.is_some() {
            return Err(Error::other("colour is bound to the model"));
        }
        let uses_label = spec.uses_label;
        let own_colour = spec.own_colour;
        let class = self
            .size_class(p.screen)
            .filter(|class| {
                spec.class_fields
                    .iter()
                    .any(|(name, fields)| name == class && fields.iter().any(|field| field == key))
            })
            .map(str::to_owned);
        let placement = origin.placement.clone();
        if placement.is_none() && !origin.via.is_empty() {
            return Err(Error::other("select the fragment root"));
        }
        let pointer = placement.as_ref().unwrap_or(&origin.pointer).clone();
        self.with_prefab(p.screen, |preview, history, _| {
            let doc: Value = serde_json::from_slice(preview.current)?;
            let mut path: Vec<_> = pointer.split('/').skip(1).collect();
            let mut props = doc
                .pointer(&pointer)
                .ok_or_else(|| Error::other("missing widget"))?;
            if placement.is_none() {
                let (kind, body) = props
                    .as_object()
                    .and_then(|o| o.iter().next())
                    .ok_or_else(|| Error::other("missing widget kind"))?;
                path.push(kind);
                props = body;
            }
            let mut value = value;
            match key {
                "text" => path.push(if uses_label { "label" } else { "text" }),
                "colour" if own_colour => path.push(key),
                "size" | "padding" | "anchor" | "font_size" | "colour" => {
                    if let Some(class) = class.as_deref() {
                        path.extend(["size_classes", class]);
                        props = &props["size_classes"][class];
                    }
                    path.push("style");
                    if let Some(token) = props["style"].as_str() {
                        value = serde_json::json!({"extends":token,(key):value});
                    } else {
                        path.push(key);
                    }
                }
                _ => return Err(Error::other("unknown HUD property")),
            }
            let next = patch_json(preview.current, &path, value)?;
            let id = preview.name;
            history.set(preview, id, Some(entity(next)))
        })
    }

    /// Undo the last preview on this screen, including across a save.
    pub fn undo_hud(&mut self, screen: ScreenId) -> io::Result<()> {
        self.with_prefab(screen, |p, h, _| h.undo(p))
    }
    /// Reapply an undone preview.
    pub fn redo_hud(&mut self, screen: ScreenId) -> io::Result<()> {
        self.with_prefab(screen, |p, h, _| h.redo(p))
    }
    /// Atomically save the preview unless another writer changed the source.
    pub fn save_hud(&mut self, screen: ScreenId) -> io::Result<()> {
        self.with_prefab(screen, |p, _, saved| {
            if std::fs::read(p.path)? != *saved {
                return Err(Error::other("file changed on disk, reload first"));
            }
            if *saved != *p.current {
                amper_edit::save_if_unchanged(p.path, saved, p.current)?;
                saved.clone_from(p.current);
            }
            Ok(())
        })
    }
}
