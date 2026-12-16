use super::*;
use std::collections::BTreeMap;

// Only exact entity paths in this transaction move. External links stay intact.
fn retarget<'a>(entities: impl Iterator<Item = &'a mut Entity>, paths: &BTreeMap<String, String>) {
    for e in entities {
        for field in e.components.values_mut().flat_map(|c| c.values_mut()) {
            if field.node_component().is_some()
                && let Value::Text(id) = &mut field.value
                && let Some(dest) = paths.get(id)
            {
                id.clone_from(dest);
            }
        }
    }
}
impl Editor {
    pub(super) fn branch_roots(&self) -> Vec<&str> {
        self.selection()
            .filter(|id| {
                !self
                    .selection()
                    .any(|ancestor| ancestor != *id && tree::within(id, ancestor))
            })
            .map(String::as_str)
            .collect()
    }

    pub(super) fn duplicate_branches(
        &mut self,
        s: &mut dyn SceneAdapter,
        offset: Vec3,
    ) -> io::Result<()> {
        let mut ids = s.ids();
        let mut selected = Vec::new();
        let mut changes = BTreeMap::new();
        let mut placements = Vec::new();
        let mut paths = BTreeMap::new();
        let mut sources = self.branch_roots();
        let order = tree::order::positions_for(s, &ids);
        sources.sort_by(|a, b| tree::order::compare(a, b, &order));
        let mut anchors = BTreeMap::new();
        for id in &sources {
            anchors.insert(id.rsplit_once('/').map(|(p, _)| p), *id);
        }
        for id in sources {
            Self::require_structure(s, id)?;
            let (parent, leaf) = id
                .rsplit_once('/')
                .map_or((None, id), |(p, n)| (Some(p), n));
            let dest = tree::available(&ids, parent, leaf);
            let branch = tree::branch(s, id)?;
            if branch.is_empty() {
                return Err(stale());
            }
            for (relative, mut entity) in branch {
                if self.accept.is_some_and(|accept| !accept(&entity)) {
                    return Err(io::Error::other("Incompatible entity"));
                }
                let tail = &relative[leaf.len()..];
                if !entity.local {
                    entity.transform.translation += offset;
                } else if let Some(p) =
                    tree::parent(&format!("{id}{tail}"), |p| s.inspect(p).is_some()).and_then(|p| {
                        if tree::within(p, id) {
                            None
                        } else {
                            s.world_entity(p)
                        }
                    })
                {
                    entity.transform.translation +=
                        (p.transform.rotation.inverse() * offset) / p.transform.scale;
                } else if tail.is_empty() {
                    entity.transform.translation += offset;
                }
                let target = format!("{dest}{tail}");
                paths.insert(format!("{id}{tail}"), target.clone());
                changes.insert(target, Some(entity));
            }
            ids.push(dest.clone());
            placements.push((anchors[&parent].to_owned(), dest.clone()));
            selected.push(dest);
        }
        retarget(changes.values_mut().flatten(), &paths);
        tree::order::stage_after(s, &mut changes, &placements)?;
        self.history.create_branches(s, changes, &selected)?;
        self.select_many(selected);
        self.reveal_pick();
        Ok(())
    }
}

#[test]
fn duplicate_forest_preserves_ownership_and_undo() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("amper-duplicate-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("scene.json");
    std::fs::write(
        dir.join("box.json"),
        serde_json::to_vec(&Entity::default())?,
    )?;
    let instance = Entity::instance(&path, "box.json".into())?;
    let mut scene = JsonScene::new(
        path,
        [
            ("a/box".into(), instance.clone()),
            ("a/box/nested/item".into(), Entity::default()),
            ("b/box".into(), Entity::default()),
        ]
        .into(),
    );
    let mut editor = Editor::default();
    editor.select_many(["a/box", "a/box/nested", "b/box"].map(str::to_owned));
    editor.duplicate_branches(&mut scene, Vec3::ZERO)?;
    assert_eq!(scene.entities["a/box_2"].transform, instance.transform);
    assert_eq!(scene.entities["a/box_2"].prefab, instance.prefab);
    assert!(scene.read("a/box_2/nested/item").is_some());
    assert!(scene.read("b/box_2").is_some());
    assert_eq!(scene.ids().len(), 6);
    editor.tree_history(&mut scene, false)?;
    assert_eq!(scene.ids().len(), 3);
    editor.select_many([]);
    editor.tree_history(&mut scene, true)?;
    assert_eq!(
        editor.selection().collect::<Vec<_>>(),
        ["a/box_2", "b/box_2"]
    );
    assert_eq!(scene.entities["a/box_2"].prefab, instance.prefab);
    assert_eq!(tree::order::siblings(&scene, "a/box"), ["a/box", "a/box_2"]);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

// Keep the original scene roots separate from the short names used for insertion.
// The document still goes through the resolved-only parser. No clipboard path is opened.
fn portable_text(names: &[String], sources: &[String], doc: &Document) -> io::Result<String> {
    Ok(serde_json::to_string_pretty(&(
        "amper-branches-v1",
        names,
        sources,
        doc,
    ))?)
}

pub(super) struct Transfer {
    pub(super) doc: Document,
    roots: Vec<String>,
    sources: Vec<String>,
}

pub(super) fn read_transfer(text: &str) -> io::Result<Transfer> {
    type Wire<'a> = (
        &'a str,
        Vec<String>,
        Vec<String>,
        &'a serde_json::value::RawValue,
    );
    let (roots, sources, body) = if text.trim_start().starts_with('[') {
        let (version, names, paths, raw): Wire<'_> = serde_json::from_str(text)?;
        if version != "amper-branches-v1"
            || names.is_empty()
            || names.len() != paths.len()
            || paths.iter().any(|p| {
                p.split('/')
                    .any(|part| matches!(part.trim(), "" | "." | ".."))
            })
        {
            return Err(io::Error::other("Invalid branch origins"));
        }
        (names, paths, raw.get())
    } else {
        (Vec::new(), Vec::new(), text)
    };
    let doc = JsonScene::clipboard(body)?;
    let actual: std::collections::BTreeSet<_> =
        doc.keys().map(|k| k.split('/').next().unwrap()).collect();
    if roots.is_empty() {
        let roots = actual.into_iter().map(str::to_owned).collect();
        return Ok(Transfer {
            doc,
            roots,
            sources,
        });
    }
    if actual.len() != roots.len() || actual != roots.iter().map(String::as_str).collect() {
        return Err(io::Error::other(
            "Clipboard roots do not match the document",
        ));
    }
    Ok(Transfer {
        doc,
        roots,
        sources,
    })
}

#[derive(Default)]
pub(super) struct BranchClipboard {
    local: Option<(String, Document)>,
    stale_clipboard: Option<String>,
    sequence: Vec<String>,
    sources: Vec<String>,
    pub preview: Option<Paste>,
}
pub(super) struct Paste {
    parent: Option<String>,
    after: Option<String>,
    doc: Document,
    roots: Vec<String>,
    pub destinations: Vec<String>,
    pub lines: Vec<String>,
    pub offset: usize,
}

impl Editor {
    pub(super) fn branch_text(&mut self, cx: &mut PresentCx<'_>) -> Option<String> {
        self.branches.text(cx.clipboard.paste())
    }
    pub(super) fn copy_branches(
        &mut self,
        s: &mut dyn SceneAdapter,
        cx: &mut PresentCx<'_>,
        cut: bool,
    ) -> io::Result<()> {
        let mut doc = Document::new();
        let mut names = Vec::new();
        let mut removed = BTreeMap::new();
        let mut sources = self.branch_roots();
        let order = tree::order::positions_for(s, &s.ids());
        sources.sort_by(|a, b| tree::order::compare(a, b, &order));
        let source_paths: Vec<_> = sources.iter().map(|id| id.to_string()).collect();
        for root in sources {
            Self::require_structure(s, root)?;
            let leaf = root.rsplit('/').next().unwrap();
            let dest = tree::available(&names, None, leaf);
            for (path, mut e) in tree::branch(s, root)? {
                let tail = &path[leaf.len()..];
                if e.local
                    && !tree::ancestors(&path).any(|p| {
                        tree::within(p, leaf)
                            && s.inspect(&format!("{root}{}", &p[leaf.len()..])).is_some()
                    })
                {
                    e.transform = s.world_transform(&format!("{root}{tail}"), &e);
                }
                doc.insert(format!("{dest}{tail}"), e);
                removed.insert(format!("{root}{tail}"), None);
            }
            names.push(dest);
        }
        if doc.is_empty() {
            return Err(stale());
        }
        let text = portable_text(&names, &source_paths, &doc)?;
        let previous = cx.clipboard.paste();
        cx.clipboard.copy(&text);
        let observed = cx.clipboard.paste();
        self.branches.stale_clipboard = if observed.as_ref() == Some(&text) {
            None
        } else {
            observed.or(previous)
        };
        self.branches.sources = source_paths;
        self.branches.sequence = names;
        self.branches.local = Some((text, doc));
        if cut {
            self.history.batch(s, removed, false)?;
            self.sidebar.caret = None;
            self.selected = None;
            self.sidebar.anchor = None;
            self.others.clear();
        }
        self.status = if cut {
            "Cut branches"
        } else {
            "Copied branches"
        }
        .into();
        Ok(())
    }

    pub(super) fn paste_branches(
        &mut self,
        s: &mut dyn SceneAdapter,
        text: &str,
        sibling: bool,
    ) -> io::Result<()> {
        let Transfer {
            mut doc,
            roots,
            sources,
        } = match &self.branches.local {
            Some((original, doc)) if text == original => Transfer {
                doc: doc.clone(),
                roots: self.branches.sequence.clone(),
                sources: self.branches.sources.clone(),
            },
            _ => read_transfer(text)?,
        };
        let after = if sibling {
            Some(
                self.selected
                    .clone()
                    .filter(|id| sidebar::exists(s, id))
                    .ok_or_else(stale)?,
            )
        } else {
            None
        };
        let parent = if sibling {
            self.selected
                .as_deref()
                .and_then(|id| id.rsplit_once('/'))
                .map(|(p, _)| p.to_owned())
        } else {
            self.selected.clone()
        };
        if parent.as_ref().is_some_and(|p| !sidebar::exists(s, p)) || doc.is_empty() {
            return Err(stale());
        }
        let mut ids = s.ids();
        let mut destinations = Vec::new();
        let mut collision = false;
        for root in &roots {
            let dest = tree::available(&ids, parent.as_deref(), root);
            collision |= dest.rsplit('/').next() != Some(root);
            ids.push(dest.clone());
            destinations.push(dest);
        }
        // Legacy documents have no origins. Preserve their references verbatim.
        if !sources.is_empty() {
            let paths: BTreeMap<_, _> = roots
                .iter()
                .map(String::as_str)
                .zip(sources.iter().zip(&destinations))
                .collect();
            let mut mapping = BTreeMap::new();
            for path in doc.keys() {
                let root = path.split('/').next().ok_or_else(stale)?;
                let (from, to) = paths.get(root).ok_or_else(stale)?;
                let tail = &path[root.len()..];
                if mapping
                    .insert(format!("{from}{tail}"), format!("{to}{tail}"))
                    .is_some()
                {
                    return Err(io::Error::other("Duplicate clipboard origin"));
                }
            }
            retarget(doc.values_mut(), &mapping);
        }
        // Transfer roots travel in world coordinates. Internal edges stay local.
        let target = parent.as_deref().and_then(|id| {
            s.world_entity(id).or_else(|| {
                tree::parent(id, |p| s.inspect(p).is_some()).and_then(|p| s.world_entity(p))
            })
        });
        let keys = doc
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        for (id, e) in &mut doc {
            if e.local && !tree::ancestors(id).any(|p| keys.contains(p)) {
                if let Some(p) = &target {
                    e.transform = e.transform.relative_to(p.transform);
                } else {
                    e.local = false;
                }
            }
        }
        if collision {
            self.status = format!("Paste {} branches? Enter / Esc", destinations.len());
            let paths = if roots.len() > 1 {
                let sources = if sources.is_empty() { &roots } else { &sources };
                sources
                    .iter()
                    .zip(&destinations)
                    .map(|(from, to)| format!("{from} -> {to}"))
                    .collect()
            } else {
                destinations.clone()
            };
            self.branches.preview = Some(Paste {
                roots,
                parent,
                after,
                doc,
                lines: sidebar::preview_lines(&paths),
                offset: 0,
                destinations,
            });
            return Ok(());
        }
        self.insert_tree(s, doc, &roots, destinations, after.as_deref())
    }
    pub(super) fn confirm_paste(&mut self, s: &mut dyn SceneAdapter) -> io::Result<()> {
        let Some(paste) = self.branches.preview.take() else {
            return Ok(());
        };
        if paste.destinations.iter().any(|id| sidebar::exists(s, id))
            || paste
                .parent
                .as_ref()
                .is_some_and(|p| !sidebar::exists(s, p))
        {
            return Err(stale());
        }
        self.status.clear();
        self.insert_tree(
            s,
            paste.doc,
            &paste.roots,
            paste.destinations,
            paste.after.as_deref(),
        )
    }
}

#[test]
fn collision_waits_for_confirmation() -> io::Result<()> {
    let mut scene = JsonScene::new(
        Default::default(),
        [("a/b".into(), Entity::default())].into(),
    );
    let mut editor = Editor::default();
    editor.select_many(["a/b".into()]);
    let text = serde_json::to_string(&tree::branch(&scene, "a/b")?)?;
    editor.paste_branches(&mut scene, &text, true)?;
    assert_eq!(scene.ids().len(), 1);
    assert_eq!(
        editor.branches.preview.as_ref().unwrap().destinations,
        ["a/b_2"]
    );
    editor.confirm_paste(&mut scene)?;
    assert!(scene.read("a/b_2").is_some());
    editor.tree_history(&mut scene, false)?;
    editor.select_many(["a/b".into()]);
    editor.paste_branches(&mut scene, &text, false)?;
    assert!(scene.read("a/b/b").is_some());
    Ok(())
}

#[test]
fn paste_sibling_uses_anchor_while_preserving_undo() -> io::Result<()> {
    let mut scene = JsonScene::new(
        Default::default(),
        ["a", "z", "zz"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut editor = Editor::default();
    let text = serde_json::to_string(&tree::branch(&scene, "a")?)?;
    assert!(editor.paste_branches(&mut scene, &text, true).is_err());
    editor.select_many(["z".into()]);
    editor.paste_branches(&mut scene, &text, true)?;
    editor.cancel();
    assert_eq!(scene.ids().len(), 3);
    editor.paste_branches(&mut scene, &text, true)?;
    editor.confirm_paste(&mut scene)?;
    assert_eq!(tree::order::siblings(&scene, "z"), ["a", "z", "a_2", "zz"]);
    editor.tree_history(&mut scene, false)?;
    assert_eq!(tree::order::siblings(&scene, "z"), ["a", "z", "zz"]);
    editor.tree_history(&mut scene, true)?;
    assert_eq!(tree::order::siblings(&scene, "z"), ["a", "z", "a_2", "zz"]);
    Ok(())
}

impl BranchClipboard {
    fn text(&mut self, system: Option<String>) -> Option<String> {
        if let Some(value) = system
            && self.stale_clipboard.as_ref() != Some(&value)
        {
            self.stale_clipboard = None;
            return Some(value);
        }
        self.local.as_ref().map(|(text, _)| text.clone())
    }
}
#[test]
fn failed_system_write_keeps_branch_until_clipboard_changes() {
    let mut c = BranchClipboard {
        local: Some(("branch".into(), Document::new())),
        stale_clipboard: Some("old".into()),
        ..Default::default()
    };
    assert_eq!(c.text(None).as_deref(), Some("branch"));
    assert_eq!(c.text(Some("old".into())).as_deref(), Some("branch"));
    assert_eq!(c.text(Some("external".into())).as_deref(), Some("external"));
    assert_eq!(c.text(Some("old".into())).as_deref(), Some("old"));
}

#[test]
fn preview_order_uses_roots_instead_of_full_paths() -> io::Result<()> {
    let mut scene = JsonScene::new(
        Default::default(),
        ["a/x", "a-1", "z"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut e = Editor::default();
    e.select_many(["z".into()]);
    let doc: Document = ["a/x", "a-1"]
        .map(|id| (id.into(), Entity::default()))
        .into();
    e.paste_branches(&mut scene, &serde_json::to_string(&doc)?, true)?;
    let plan = e.branches.preview.as_ref().unwrap().destinations.clone();
    e.confirm_paste(&mut scene)?;
    assert_eq!(&tree::order::siblings(&scene, "z")[3..], plan);
    Ok(())
}

#[test]
fn paste_children_preserves_group_order_and_appends() -> io::Result<()> {
    let mut scene = JsonScene::new(
        Default::default(),
        ["p/c", "p/d"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut editor = Editor::default();
    editor.select_many(["p/d".into()]);
    editor.step_order(&mut scene, false)?;
    editor.select_many(["p".into()]);
    let doc: Document = ["a", "b"].map(|id| (id.into(), Entity::default())).into();
    let text = serde_json::to_string(&doc)?;
    editor.branches.local = Some((text.clone(), doc));
    editor.branches.sequence = vec!["b".into(), "a".into()];
    editor.paste_branches(&mut scene, &text, false)?;
    assert_eq!(
        tree::order::siblings(&scene, "p/a"),
        ["p/d", "p/c", "p/b", "p/a"]
    );
    Ok(())
}

#[test]
fn copies_retarget_only_entities_in_the_same_transaction() -> io::Result<()> {
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components.insert(
        "Wiring".into(),
        [
            ("own".into(), Field::node("set/rig/key", "")),
            ("other".into(), Field::node("set/light", "")),
            ("external".into(), Field::node("rig/key", "")),
        ]
        .into(),
    );
    scene.spawn("set/rig/controller", e)?;
    for id in ["set/rig/key", "set/light", "rig/key", "dest"] {
        scene.spawn(id, Entity::default())?;
    }
    let mut editor = Editor::default();
    editor.select_many(["set/rig".into(), "set/light".into()]);
    editor.duplicate_branches(&mut scene, Vec3::ZERO)?;
    let check = |s: &JsonScene, path: &str, key: &str, light: &str| {
        let fields = &s.entities[path].components["Wiring"];
        for (field, target) in [("own", key), ("other", light), ("external", "rig/key")] {
            assert_eq!(fields[field].value, Value::Text(target.into()));
        }
    };
    check(
        &scene,
        "set/rig_2/controller",
        "set/rig_2/key",
        "set/light_2",
    );
    editor.tree_history(&mut scene, false)?;
    assert!(scene.read("set/rig_2/controller").is_none());
    let mut doc = tree::branch(&scene, "set/rig")?;
    doc.extend(tree::branch(&scene, "set/light")?);
    let text = serde_json::to_string(&doc)?;
    editor.branches.local = Some((text.clone(), doc));
    editor.branches.sequence = vec!["rig".into(), "light".into()];
    editor.branches.sources = vec!["set/rig".into(), "set/light".into()];
    editor.select_many(["dest".into()]);
    editor.paste_branches(&mut scene, &text, false)?;
    check(&scene, "dest/rig/controller", "dest/rig/key", "dest/light");
    editor.tree_history(&mut scene, false)?;
    editor.tree_history(&mut scene, true)?;
    check(&scene, "dest/rig/controller", "dest/rig/key", "dest/light");
    check(&scene, "set/rig/controller", "set/rig/key", "set/light");
    let portable = portable_text(
        &editor.branches.sequence,
        &editor.branches.sources,
        &editor.branches.local.as_ref().unwrap().1,
    )?;
    let mut fresh = Editor::default();
    fresh.select_many(["dest".into()]);
    fresh.paste_branches(&mut scene, &portable, false)?;
    assert!(scene.read("dest/rig_2/controller").is_none());
    fresh.confirm_paste(&mut scene)?;
    check(
        &scene,
        "dest/rig_2/controller",
        "dest/rig_2/key",
        "dest/light_2",
    );
    fresh.tree_history(&mut scene, false)?;
    assert!(scene.read("dest/rig_2/controller").is_none());
    fresh.tree_history(&mut scene, true)?;
    check(
        &scene,
        "dest/rig_2/controller",
        "dest/rig_2/key",
        "dest/light_2",
    );
    fresh.select_many(["dest".into()]);
    fresh.paste_branches(&mut scene, &text, false)?;
    fresh.confirm_paste(&mut scene)?;
    check(&scene, "dest/rig_3/controller", "set/rig/key", "set/light");
    Ok(())
}
