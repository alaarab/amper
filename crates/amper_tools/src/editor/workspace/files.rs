use super::*;
use serde_json::json;
pub(super) fn list(root: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut dirs = vec![root.to_owned()];
    let mut all = vec![];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let e = entry?;
            let ty = e.file_type()?;
            if ty.is_dir()
                && !e.file_name().to_string_lossy().starts_with('.')
                && e.file_name() != "target"
            {
                dirs.push(e.path());
            }
            if ty.is_file() {
                all.push(e.path());
            }
        }
    }
    all.sort();
    Ok(all)
}
pub(super) fn scenes(w: &Workspace, d: &Desktop) -> Result<Vec<Row>, Error> {
    let mut rows = vec![];
    let mut seen = BTreeSet::new();
    for dir in &d.editor.project.as_ref().unwrap().scene_roots {
        for p in list(&dir.canonicalize()?)? {
            if matches!(ext(&p), "json" | "scene")
                && p != w.manifest
                && seen.insert(p.clone())
                && ![
                    ".blockout.json",
                    ".shader.json",
                    ".sequence.json",
                    ".mesh.json",
                    ".collision.json",
                    ".material.json",
                    ".prefab.json",
                    ".graph.json",
                ]
                .iter()
                .any(|suffix| p.to_string_lossy().ends_with(suffix))
            {
                rows.push(Row::new(
                    w.relative(&p),
                    if p == d.scene.path() {
                        "Current"
                    } else {
                        "Open"
                    },
                    Op::Open(p),
                ));
            }
        }
    }
    Ok(rows)
}
pub(super) fn ext(p: &Path) -> &str {
    p.extension().and_then(|s| s.to_str()).unwrap_or_default()
}
pub(super) fn rows(w: &Workspace, d: &Desktop) -> Vec<Row> {
    let mut rows = vec![];
    if let Some((old, _, _)) = &w.last_move {
        rows.push(Row::new("Undo last move", w.relative(old), Op::UndoMove));
    }
    if let Some(file) = &d.editor.browser_file {
        let name = w.relative(file);
        rows.push(Row::new(&name, "Rename / move", Op::Edit(name.clone())));
        rows.push(Row::new("Toggle favourite", name.clone(), Op::Star(name)));
        if d.editor
            .project
            .as_ref()
            .unwrap()
            .scene_roots
            .iter()
            .any(|r| file.starts_with(r))
        {
            rows.push(Row::new("Open as scene", "New tab", Op::Open(file.clone())));
        }
    }
    for name in favourites(w) {
        rows.push(Row::new(
            &name,
            "Favourite",
            Op::Reveal(w.root().join(&name)),
        ));
    }
    for kind in [
        "", "Scene", "Texture", "Mesh", "Audio", "Material", "Prefab", "Vfx",
    ] {
        rows.push(Row::new(
            if kind.is_empty() { "All types" } else { kind },
            if d.editor.browser_filter == kind {
                "Active"
            } else {
                "Filter"
            },
            Op::Filter(kind),
        ));
    }
    rows
}
fn favourites(w: &Workspace) -> BTreeSet<String> {
    serde_json::from_value(w.settings["favourites"].clone()).unwrap_or_default()
}
pub(super) fn star(w: &mut Workspace, name: String) -> Result<(), Error> {
    let mut fav = favourites(w);
    if !fav.remove(&name) {
        fav.insert(name);
    }
    w.store("favourites", json!(fav))
}
fn relative(base: &Path, target: &Path) -> PathBuf {
    let common = base.ancestors().find(|p| target.starts_with(p)).unwrap();
    let mut path = PathBuf::new();
    for _ in base.strip_prefix(common).unwrap().components() {
        path.push("..");
    }
    path.push(target.strip_prefix(common).unwrap());
    path
}
struct Move<'a> {
    project: &'a Path,
    old: &'a Path,
    new: &'a Path,
    roots: &'a [PathBuf],
    document: &'a Path,
}
impl Move<'_> {
    fn asset_target(&self, name: &str, after: bool) -> Option<PathBuf> {
        for root in self.roots {
            let path = Path::new(name);
            let relative = path
                .strip_prefix(root.file_name().unwrap_or_default())
                .unwrap_or(path);
            for candidate in [root.join(path), root.join(relative)] {
                if after && candidate == self.new && candidate.starts_with(root) {
                    return Some(candidate);
                }
                if after && candidate == self.old {
                    continue;
                }
                if let Ok(file) = candidate.canonicalize()
                    && file.starts_with(root)
                    && file.is_file()
                {
                    return Some(file);
                }
            }
        }
        None
    }
    fn remap(&self, name: &str, base: &Path) -> Option<String> {
        if base.join(name).canonicalize().ok()?.as_path() != self.old {
            return None;
        }
        Some(if Path::new(name).is_absolute() {
            unix(self.new)
        } else {
            unix(&relative(base, self.new))
        })
    }
    fn references(
        &self,
        value: &Value,
        path: &mut Vec<String>,
        changes: &mut Vec<(Vec<String>, String)>,
    ) -> Result<(), Error> {
        match value {
            Value::Object(map) => {
                for (key, v) in map {
                    path.push(key.clone());
                    self.references(v, path, changes)?;
                    path.pop();
                }
            }
            Value::Array(items) => {
                for (i, v) in items.iter().enumerate() {
                    path.push(i.to_string());
                    self.references(v, path, changes)?;
                    path.pop();
                }
            }
            Value::String(s) => {
                // Only resource fields have path semantics. Text in an arbitrary
                // gameplay property is never remapped just because it matches.
                let key = path.last().map(String::as_str).unwrap_or_default();
                let parent = path
                    .iter()
                    .rev()
                    .nth(1)
                    .map(String::as_str)
                    .unwrap_or_default();
                let component = path
                    .iter()
                    .rev()
                    .nth(2)
                    .map(String::as_str)
                    .unwrap_or_default();
                let name = s.replace('\\', "/");
                let local = self.document.parent().unwrap();
                let material = matches!(ext(self.document), "material" | "mat")
                    || unix(self.document).ends_with(".material.json")
                    || unix(self.document).ends_with(".mat.json");
                let asset = (key == "path" && parent == "Asset")
                    || (key == "Text"
                        && parent == "value"
                        && matches!(
                            component,
                            "asset" | "path" | "texture" | "model" | "material" | "scene"
                        )
                        && path.iter().any(|k| k == "components"));
                if asset
                    && self
                        .asset_target(&name, false)
                        .is_some_and(|p| p != self.old)
                    && self.asset_target(&name, true).as_deref() == Some(self.new)
                {
                    return Err(format!(
                        "Destination would shadow {name} in {}",
                        self.document.display()
                    )
                    .into());
                }
                let next = if path.first().is_some_and(|k| k == "editor_settings")
                    && matches!(parent, "favourites" | "autoloads")
                {
                    self.remap(&name, self.project)
                } else if (key == "uri"
                    && ext(self.document) == "gltf"
                    && matches!(component, "images" | "buffers"))
                    || key == "prefab"
                    || (key == "path" && parent == "prefab")
                    || (material
                        && matches!(
                            key,
                            "texture" | "base_color_texture" | "normal_texture" | "path"
                        ))
                {
                    // Prefab links in a scene are relative to it; a rooted one is refused
                    // on load, so never resolve it here either.
                    let prefab = key == "prefab" || (key == "path" && parent == "prefab");
                    if prefab && amper_edit::prefab_source(self.document, Path::new(&name)).is_err()
                    {
                        None
                    } else {
                        self.remap(&name, local)
                    }
                } else if asset && self.roots.is_empty() {
                    self.remap(&name, self.project)
                } else if asset && self.asset_target(&name, false).as_deref() == Some(self.old) {
                    let mut options = vec![];
                    for root in self.roots {
                        if let Ok(short) = self.new.strip_prefix(root) {
                            options.push(unix(short));
                            if let Some(folder) = root.file_name() {
                                options.push(unix(&Path::new(folder).join(short)));
                            }
                        }
                    }
                    Some(
                        options
                            .into_iter()
                            .find(|n| self.asset_target(n, true).as_deref() == Some(self.new))
                            .ok_or("Destination is shadowed by another asset root")?,
                    )
                } else {
                    None
                };
                if let Some(next) = next {
                    changes.push((path.clone(), next));
                }
            }
            _ => {}
        }
        Ok(())
    }
}
fn unix(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}
fn relocate<T>(
    root: &Path,
    old: &Path,
    new: &Path,
    roots: &[PathBuf],
    validate: impl FnOnce() -> Result<T, Error>,
) -> Result<T, Error> {
    if !old.starts_with(root)
        || !new.starts_with(root)
        || old.is_symlink()
        || !old.is_file()
        || new.try_exists()?
        || new.is_symlink()
        || ext(old) != ext(new)
    {
        return Err("Choose an unused project path with the same extension".into());
    }
    if roots.iter().any(|r| old.starts_with(r)) && !roots.iter().any(|r| new.starts_with(r)) {
        return Err("Keep assets inside a declared asset root".into());
    }
    let side = old.with_extension("anim.json");
    let dest = new.with_extension("anim.json");
    let model = matches!(ext(old).to_ascii_lowercase().as_str(), "glb" | "gltf");
    if model && (dest.try_exists()? || dest.is_symlink() || side.is_symlink()) {
        return Err("Animation sidecar destination occupied or unsafe".into());
    }
    let paired = model && side.try_exists()?;
    if paired && !side.is_file() {
        return Err("Expected an animation sidecar file".into());
    }
    let leaf = old
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("Invalid asset name")?;
    let mut writes = vec![];
    for file in list(root)? {
        if matches!(ext(&file), "amp" | "rhai" | "lua" | "rs" | "js" | "ts")
            && fs::read_to_string(&file)?.contains(leaf)
        {
            return Err(format!(
                "Check reference to {leaf} in {} before moving",
                file.display()
            )
            .into());
        }
        if !matches!(
            ext(&file),
            "json" | "mat" | "material" | "prefab" | "scene" | "vfx" | "gltf"
        ) {
            continue;
        }
        let bytes = fs::read(&file)?;
        let doc: Value =
            serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", file.display()))?;
        let mut changes = vec![];
        Move {
            project: root,
            old,
            new,
            roots,
            document: &file,
        }
        .references(&doc, &mut vec![], &mut changes)?;
        let mut imports = doc
            .pointer("/editor_settings/imports")
            .and_then(Value::as_object)
            .cloned();
        let old_name = unix(old.strip_prefix(root)?);
        let new_name = unix(new.strip_prefix(root)?);
        let remap = imports.as_mut().and_then(|map| map.remove(&old_name));
        if changes.is_empty() && remap.is_none() {
            continue;
        }
        let mut updated = bytes.clone();
        for (keys, target) in changes {
            updated = amper_edit::patch_json(
                &updated,
                &keys.iter().map(String::as_str).collect::<Vec<_>>(),
                json!(target),
            )?;
        }
        if let (Some(mut map), Some(mode)) = (imports.take(), remap) {
            map.insert(new_name, mode);
            updated = amper_edit::patch_json(
                &updated,
                &["editor_settings", "imports"],
                Value::Object(map),
            )?;
        }
        writes.push((
            if file == old {
                new.to_owned()
            } else if paired && file == side {
                dest.clone()
            } else {
                file
            },
            bytes,
            updated,
        ));
    }
    // Link first so a concurrent creator cannot be overwritten.
    fs::hard_link(old, new)?;
    if paired && let Err(e) = fs::hard_link(&side, &dest) {
        fs::remove_file(new)?;
        return Err(e.into());
    }
    let mut done = 0;
    let result = (|| -> Result<T, Error> {
        for (file, before, after) in &writes {
            amper_edit::save_if_unchanged(file, before, after)?;
            done += 1;
        }
        let state = validate()?;
        if paired {
            fs::remove_file(&side)?;
        }
        if let Err(e) = fs::remove_file(old) {
            if paired {
                fs::hard_link(&dest, &side)?;
            }
            return Err(e.into());
        }
        Ok(state)
    })();
    if let Err(e) = &result {
        let mut failures = Vec::new();
        for (file, before, after) in writes[..done].iter().rev() {
            if let Err(err) = amper_edit::save_if_unchanged(file, after, before) {
                failures.push(err.to_string());
            }
        }
        if failures.is_empty() {
            if paired {
                if !side.try_exists()? {
                    return Err("Rollback incomplete. Preserve both sidecars.".into());
                }
                fs::remove_file(&dest)?;
            }
            fs::remove_file(new)?;
        } else {
            return Err(format!("{e}. Rollback incomplete: {}", failures.join(", ")).into());
        }
    }
    result
}
pub(super) fn move_file(w: &mut Workspace, d: &mut Desktop, name: &str) -> Result<(), Error> {
    let old = d
        .editor
        .browser_file
        .as_ref()
        .ok_or("Select a file first")?
        .to_owned();
    let old = &old;
    if d.scene_changed()
        || w.dirty()
        || d.editor.panels.iter().any(|p| p.unsaved())
        || d.editor.pending_field()
    {
        return Err("Save all changes before moving files".into());
    }
    if old == &w.manifest || old == d.scene.path() || w.tabs.iter().any(|t| t.scene.path() == old) {
        return Err("Close this scene before moving it".into());
    }
    if old.canonicalize()? != *old || !old.starts_with(w.root()) || Path::new(name).is_absolute() {
        return Err("Choose a project-relative asset path".into());
    }
    let raw = w.root().join(name);
    let new = raw
        .parent()
        .ok_or("Missing folder")?
        .canonicalize()?
        .join(raw.file_name().ok_or("Missing name")?);
    if old.parent() != new.parent()
        && matches!(
            ext(old),
            "json" | "scene" | "prefab" | "material" | "mat" | "gltf"
        )
    {
        return Err("Keep documents with relative dependencies in their folder".into());
    }
    if !d
        .editor
        .project
        .as_ref()
        .unwrap()
        .asset_roots
        .iter()
        .chain(&d.editor.project.as_ref().unwrap().scene_roots)
        .chain(&d.editor.project.as_ref().unwrap().prefab_dirs)
        .any(|r| r.canonicalize().is_ok_and(|root| new.starts_with(root)))
    {
        return Err("Choose a folder in a declared project root".into());
    }
    if w.importing.is_some() {
        return Err("Finish importing before moving files".into());
    }
    let roots: Vec<_> = d
        .editor
        .project
        .as_ref()
        .unwrap()
        .asset_roots
        .iter()
        .filter_map(|r| r.canonicalize().ok())
        .collect();
    let (project, scene, others) = relocate(w.root(), old, &new, &roots, || {
        let project = Workspace::new(w.manifest.clone())?;
        let scene = JsonScene::load_checked(d.scene.path())?;
        let others = w
            .tabs
            .iter()
            .map(|t| JsonScene::load_checked(t.scene.path()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((project, scene, others))
    })?;
    w.source = project.source;
    w.settings = project.settings;
    d.scene = Box::new(scene);
    d.editor.reloaded();
    w.revision = None;
    for (tab, scene) in w.tabs.iter_mut().zip(others) {
        tab.scene = Box::new(scene);
        tab.history = Default::default();
        tab.sources = Default::default();
    }
    d.viewport.refresh_imports(w.root());
    d.editor.browser_refresh = true;
    w.last_move = fs::metadata(&new)
        .and_then(|m| m.modified())
        .ok()
        .map(|stamp| (old.clone(), new.clone(), stamp));
    d.editor.browser_request = Some(new);
    Ok(())
}
#[test]
fn move_updates_relative_paths_and_refuses_collisions() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::create_dir(root.join("art"))?;
    let old = root.join("a.png");
    let new = root.join("art/b.png");
    fs::write(&old, b"abc")?;
    let doc = root.join("art/room.json");
    fs::write(
        &doc,
        r#"{"asset":"../a.png", "Asset":{"path":"a.png"},"gameplay":"a.png"}"#,
    )?;
    assert!(
        relocate(root, &old, &new, &[], || Err::<(), Error>(
            "failed reload".into()
        ))
        .is_err()
    );
    assert!(old.is_file() && !new.exists());
    relocate(root, &old, &new, &[], || Ok(()))?;
    assert_eq!(
        fs::read_to_string(doc)?,
        r#"{"asset":"../a.png", "Asset":{"path":"art/b.png"},"gameplay":"a.png"}"#
    );
    fs::write(&old, b"other")?;
    assert!(relocate(root, &old, &new, &[], || Ok(())).is_err());
    assert_eq!(fs::read(new)?, b"abc");
    Ok(())
}

#[test]
fn root_relative_references_are_rewritten_without_touching_strings() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let art = root.join("models");
    fs::create_dir(&art)?;
    let src = art.join("oak.glb");
    fs::write(&src, b"model")?;
    let scene = root.join("level.json");
    fs::write(
        &scene,
        r#"{"Asset":{"path":"oak.glb"},"metadata":{"path":"oak.glb"},"note":"oak.glb"}"#,
    )?;
    relocate(
        root,
        &src,
        &art.join("tree.glb"),
        std::slice::from_ref(&art),
        || Ok(()),
    )?;
    assert_eq!(
        fs::read_to_string(scene)?,
        r#"{"Asset":{"path":"tree.glb"},"metadata":{"path":"oak.glb"},"note":"oak.glb"}"#
    );
    Ok(())
}

#[test]
fn shadowed_source_and_cross_root_moves() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let roots = [root.join("first"), root.join("second")];
    for folder in &roots {
        fs::create_dir(folder)?;
        fs::write(folder.join("tree.glb"), b"data")?;
    }
    let doc = root.join("scene.json");
    let original = r#"{"Asset":{"path":"tree.glb"},"model":"tree.glb"}"#;
    fs::write(&doc, original)?;
    relocate(
        root,
        &roots[1].join("tree.glb"),
        &roots[1].join("oak.glb"),
        &roots,
        || Ok(()),
    )?;
    assert_eq!(fs::read_to_string(&doc)?, original);
    let src = roots[0].join("tree.glb");
    assert!(relocate(root, &src, &root.join("tree.glb"), &roots, || Ok(())).is_err());
    relocate(root, &src, &roots[1].join("pine.glb"), &roots, || Ok(()))?;
    assert_eq!(
        fs::read_to_string(doc)?,
        r#"{"Asset":{"path":"pine.glb"},"model":"tree.glb"}"#
    );
    Ok(())
}

#[test]
fn prevent_destination_shadowing_and_detached_sidecars() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let roots = [root.join("art"), root.join("models")];
    for dir in &roots {
        fs::create_dir(dir)?;
    }
    let source = roots[0].join("oak.glb");
    fs::write(&source, b"model")?;
    fs::write(roots[1].join("tree.glb"), b"other")?;
    fs::write(root.join("scene.json"), r#"{"Asset":{"path":"tree.glb"}}"#)?;
    let attempt = |name: &str| relocate(root, &source, &roots[0].join(name), &roots, || Ok(()));
    assert!(attempt("tree.glb").is_err());
    fs::write(source.with_extension("anim.json"), b"{}")?;
    let script = root.join("test.rhai");
    fs::write(&script, "let model = \"oak.glb\";")?;
    assert!(attempt("pine.glb").is_err());
    assert_eq!(fs::read(&source)?, b"model");
    fs::remove_file(script)?;
    let pine = roots[0].join("pine.glb");
    assert!(
        relocate(root, &source, &pine, &roots, || Err::<(), Error>(
            "rollback".into()
        ))
        .is_err()
    );
    assert!(source.with_extension("anim.json").exists());
    assert!(!pine.with_extension("anim.json").exists());
    attempt("pine.glb")?;
    assert_eq!(fs::read(pine.with_extension("anim.json"))?, b"{}");
    assert!(!source.with_extension("anim.json").exists());
    Ok(())
}

#[test]
fn rename_relinks_closed_variants() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let old = root.join("lamp.prefab.json");
    let new = root.join("light.prefab.json");
    fs::write(&old, b"{}")?;
    let variant = root.join("variant.prefab.json");
    fs::write(&variant, r#"{"prefab":"lamp.prefab.json","overrides":{}}"#)?;
    let rooted = root.join("rooted.prefab.json");
    let absolute = serde_json::to_string(&old)?;
    let rooted_text = format!(r#"{{"prefab":{absolute},"overrides":{{}}}}"#);
    fs::write(&rooted, &rooted_text)?;
    relocate(root, &old, &new, &[], || Ok(()))?;
    assert_eq!(
        fs::read_to_string(variant)?,
        r#"{"prefab":"light.prefab.json","overrides":{}}"#
    );
    // A rooted prefab link is never resolved or rewritten.
    assert_eq!(fs::read_to_string(rooted)?, rooted_text);
    Ok(())
}

#[cfg(windows)]
#[test]
fn rename_ignores_drive_relative_prefab_links() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let old = root.join("lamp.prefab.json");
    fs::write(&old, b"{}")?;
    let drive = root.join("drive.prefab.json");
    let text = r#"{"prefab":"C:lamp.prefab.json","overrides":{}}"#;
    fs::write(&drive, text)?;
    relocate(root, &old, &root.join("light.prefab.json"), &[], || Ok(()))?;
    assert_eq!(fs::read_to_string(drive)?, text);
    Ok(())
}
