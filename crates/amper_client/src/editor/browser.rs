//! Project asset catalogue and bottom dock.
use super::*;
use amper_assets::{AssetEvent, Assets};
use amper_client_core::DataRoot;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
mod cache;
mod imported;
mod preview;
mod studio;

/// A file's name in the project's manifest: relative to the project, with forward slashes.
fn project_name(project: &Path, file: &Path) -> String {
    file.strip_prefix(project)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Synthetic empty root makes the first path segment a child of the prefab.
fn branch_poses<'a>(
    root: &'a Entity,
    children: &'a Document,
) -> impl Iterator<Item = (&'a Entity, glam::Affine3A)> {
    std::iter::once((root, root.transform.affine())).chain(children.iter().map(move |(id, e)| {
        let pose = tree::world(&format!("/{id}"), e, |p| {
            let parent = if p.is_empty() {
                root
            } else {
                children.get(p.strip_prefix('/')?)?
            };
            Some((parent.local, parent.transform))
        });
        (e, pose.affine())
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Mesh,
    Texture,
    Material,
    Prefab,
    Vfx,
    Audio,
    Scene,
    File,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Item {
    kind: Kind,
    path: PathBuf,
}

impl Item {
    fn entity(&self, project: &Path, scene: &Path) -> io::Result<Entity> {
        if self.kind == Kind::Prefab {
            let mut base = scene.parent().unwrap_or(project);
            let mut file = PathBuf::new();
            while !self.path.starts_with(base) {
                let Some(parent) = base.parent() else {
                    return Entity::instance(scene, self.path.clone());
                };
                base = parent;
                file.push("..");
            }
            file.push(self.path.strip_prefix(base).unwrap());
            return Entity::instance(scene, file);
        }
        let mut entity = Entity::default();
        let path = self.path.strip_prefix(project).unwrap_or(&self.path);
        entity
            .components
            .entry(format!("{:?}", self.kind))
            .or_default()
            .insert(
                "path".into(),
                Field {
                    doc: None,
                    kind: "String".into(),
                    range: None,
                    value: Value::Text(path.to_string_lossy().into_owned()),
                },
            );
        Ok(entity)
    }
}

/// Project asset catalogue and dock for browsing, previewing and placing content.
pub struct AssetBrowser {
    project: PathBuf,
    roots: Vec<PathBuf>,
    scenes: Vec<PathBuf>,
    prefabs: Vec<PathBuf>,
    watcher: Assets,
    needs_scan: bool,
    items: Vec<Item>,
    files: Vec<Item>,
    folders: BTreeSet<PathBuf>,
    folder: Option<PathBuf>,
    selected: Option<Item>,
    preview: Option<preview::Preview>,
    material_view: Option<(studio::Settings, Vec2)>,
    capture: Option<Vec<u8>>,
    query: String,
    searching: bool,
    preview_focus: bool,
    scroll: usize,
    tree_scroll: usize,
    pending: Option<cache::Pending>,
    warm: Vec<(String, Vec<u8>)>,
    previews: BTreeMap<PathBuf, Option<String>>,
}
impl AssetBrowser {
    /// Roots are resolved paths, as returned by the project loader.
    pub fn new(project: &Path, manifest: &project::EditorProject) -> io::Result<Self> {
        Self::from_roots(
            project,
            &manifest.asset_roots,
            &manifest.scene_roots,
            &manifest.prefab_dirs,
        )
    }
    /// Watch immediately but defer catalogue traversal until the dock is shown.
    pub fn lazy(project: &Path, manifest: &project::EditorProject) -> io::Result<Self> {
        Self::watch_roots(
            project,
            &manifest.asset_roots,
            &manifest.scene_roots,
            &manifest.prefab_dirs,
        )
    }
    fn from_roots(
        project: &Path,
        assets: &[PathBuf],
        scenes: &[PathBuf],
        prefabs: &[PathBuf],
    ) -> io::Result<Self> {
        let mut browser = Self::watch_roots(project, assets, scenes, prefabs)?;
        browser.scan()?;
        Ok(browser)
    }
    fn watch_roots(
        project: &Path,
        assets: &[PathBuf],
        scenes: &[PathBuf],
        prefabs: &[PathBuf],
    ) -> io::Result<Self> {
        let project = project.canonicalize()?;
        let resolve = |paths: &[PathBuf]| {
            paths
                .iter()
                .map(|p| p.canonicalize())
                .collect::<io::Result<Vec<_>>>()
        };
        let mut roots = resolve(assets)?;
        let scenes = resolve(scenes)?;
        let prefabs = resolve(prefabs)?;
        roots.extend(scenes.iter().chain(&prefabs).cloned());
        roots.sort();
        roots.dedup();
        let mut watcher = Assets::new(DataRoot::new(&project));
        let mut distinct: Vec<PathBuf> = Vec::new();
        for root in roots {
            if !distinct.iter().any(|p| root.starts_with(p)) {
                watcher.watch(&root).map_err(io::Error::other)?;
                distinct.push(root);
            }
        }
        let browser = Self {
            needs_scan: true,
            project,
            roots: distinct,
            scenes,
            prefabs,
            watcher,
            items: vec![],
            files: vec![],
            folders: BTreeSet::new(),
            folder: None,
            selected: None,
            preview: None,
            material_view: None,
            capture: None,
            query: String::new(),
            searching: false,
            preview_focus: false,
            scroll: 0,
            tree_scroll: 0,
            pending: None,
            warm: vec![],
            previews: BTreeMap::new(),
        };
        Ok(browser)
    }
    fn kind(&self, path: &Path) -> Option<Kind> {
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        let (_, ext) = name.rsplit_once('.')?;
        Some(match ext {
            "glb" | "gltf" | "apak" | "zpak" => Kind::Mesh,
            "png" | "ktx2" => Kind::Texture,
            "mat" | "material" => Kind::Material,
            "prefab" => Kind::Prefab,
            "vfx" => Kind::Vfx,
            "ogg" | "wav" | "mp3" | "flac" => Kind::Audio,
            "scene" => Kind::Scene,
            "json" if name.ends_with(".vfx.json") => Kind::Vfx,
            "json" if name.ends_with(".material.json") || name.ends_with(".mat.json") => {
                Kind::Material
            }
            "json" if name.ends_with(".prefab.json") => Kind::Prefab,
            "json" if name.ends_with(".scene.json") => Kind::Scene,
            "json" => {
                return self
                    .scenes
                    .iter()
                    .map(|r| (r, Kind::Scene))
                    .chain(self.prefabs.iter().map(|r| (r, Kind::Prefab)))
                    .filter(|(r, _)| path.starts_with(r))
                    .max_by_key(|(r, _)| r.components().count())
                    .map(|(_, k)| k);
            }
            _ => return None,
        })
    }
    fn scan(&mut self) -> io::Result<()> {
        let mut dirs = self.roots.clone();
        let mut items = Vec::new();
        let mut files = Vec::new();
        let mut folders = BTreeSet::new();
        while let Some(dir) = dirs.pop() {
            folders.insert(dir.clone());
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let ty = entry.file_type()?;
                if ty.is_dir() {
                    if !entry.file_name().to_string_lossy().starts_with('.')
                        && entry.file_name() != "target"
                    {
                        dirs.push(entry.path())
                    }
                } else if ty.is_file()
                    && let Some(kind) = self.kind(&entry.path())
                {
                    items.push(Item {
                        kind,
                        path: entry.path(),
                    })
                } else if ty.is_file() {
                    files.push(Item {
                        kind: Kind::File,
                        path: entry.path(),
                    });
                }
            }
        }
        items.sort();
        if self.selected.as_ref().is_some_and(|s| !items.contains(s)) {
            self.selected = None
        }
        if self.folder.as_ref().is_some_and(|f| !folders.contains(f)) {
            self.folder = None
        }
        files.sort();
        self.needs_scan = false;
        self.files = files;
        self.items = items;
        self.folders = folders;
        Ok(())
    }
    fn invalidate(&mut self, path: &Path) {
        if (self.kind(path) == Some(Kind::Texture) || self.folders.contains(path))
            && let Some(preview) = &mut self.preview
            && preview.is_material()
        {
            preview.invalidate_maps(path);
        }
        self.previews.retain(|p, _| !p.starts_with(path));
        if self.kind(path) == Some(Kind::Mesh) || self.folders.contains(path) || path.is_dir() {
            for item in &self.items {
                if item.kind == Kind::Prefab {
                    self.previews.remove(&item.path);
                }
            }
        }
    }
    fn refresh(&mut self) -> io::Result<()> {
        let mut changed = BTreeSet::new();
        self.watcher.poll(|event| {
            if let AssetEvent::FileChanged(path) = event {
                changed.insert(path);
            }
        });
        let cache = self.project.join(".amper-cache");
        let mut rescan = self.needs_scan;
        let mut refresh = false;
        for path in changed {
            if path.starts_with(&cache) {
                continue;
            }
            let kind = self.kind(&path).unwrap_or(Kind::File);
            let catalogue = if kind == Kind::File {
                &self.files
            } else {
                &self.items
            };
            let item = Item { kind, path };
            let known = catalogue.binary_search(&item).is_ok();
            let path = &item.path;
            let ty = fs::symlink_metadata(path).ok().map(|m| m.file_type());
            let file = ty.is_some_and(|t| t.is_file());
            if known || file || self.folders.contains(path) || ty.is_some_and(|t| t.is_dir()) {
                self.invalidate(path);
                refresh = true;
                // Overwriting an indexed file cannot change its kind or location.
                // Still refresh the active preview, including dependent previews.
                rescan |= !known || !file;
            }
        }
        if rescan {
            self.scan()?;
        }
        if refresh {
            self.refresh_preview()?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Interaction {
    pub(super) picked: Option<String>,
    pub uploads: Vec<(String, Vec<u8>)>,
    pub(super) completions: Vec<String>,
    pub(super) candidate: usize,
    pub(super) thumbnails: BTreeMap<String, String>,
    registered: BTreeSet<String>,
    pub(super) drag: Option<Entity>,
    enter: Option<Entity>,
}
impl Interaction {
    /// Update registered preview images for the overlay and release unused ones.
    ///
    /// # Errors
    ///
    /// Propagates preview image upload failures.
    pub fn upload(&mut self, ui: &mut Ui, frame: &mut DevOverlay) -> io::Result<()> {
        self.registered.retain(|key| {
            if frame.images.iter().any(|(_, name)| name == key) {
                true
            } else {
                ui.unregister_image(key);
                false
            }
        });
        let mut failure = None;
        for (key, rgba) in self.uploads.drain(..) {
            if let Err(e) = ui.register_image(
                &key,
                [if key == studio::KEY {
                    studio::SIDE
                } else {
                    amper_render::thumbnail::SIDE as u32
                }; 2],
                &rgba,
            ) {
                self.registered.remove(&key);
                failure = Some(io::Error::other(e));
            } else {
                self.registered.insert(key);
            }
        }
        frame.images.retain(|(_, key)| {
            !key.starts_with("editor/browser/") || self.registered.contains(key)
        });
        failure.map_or(Ok(()), Err)
    }

    /// Discard both an active drag and a queued keyboard placement.
    pub fn cancel(&mut self) {
        self.drag = None;
        self.enter = None;
    }
    /// Consume keyboard placement at viewport center or a drag released inside the viewport,
    /// paired with its pointer position.
    pub fn take_placement(
        &mut self,
        viewport: Bounds,
        cursor: Option<Vec2>,
        held: bool,
    ) -> Option<(Entity, Vec2)> {
        let origin = Vec2::new(viewport.x, viewport.y);
        let size = Vec2::new(viewport.width, viewport.height);
        if let Some(e) = self.enter.take() {
            self.drag = None;
            return Some((e, origin + size * 0.5));
        }
        if held {
            return None;
        }
        let e = self.drag.take()?;
        let p = cursor?;
        (p.cmpge(origin).all() && p.cmplt(origin + size).all()).then_some((e, p))
    }
}

fn clipped(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_owned();
    }
    s.chars()
        .take(n.saturating_sub(3))
        .chain("...".chars().take(n))
        .collect()
}

const TILE: f32 = 228.;
const LINE: f32 = 23.;
const ROW_HEIGHT: f32 = 108.;

impl EditorPanel<PanelCx<'_>> for AssetBrowser {
    fn unsaved(&self) -> bool {
        self.pending_resource()
    }
    fn save_resource(
        &mut self,
        scene: &mut dyn SceneAdapter,
        history: &mut History,
    ) -> io::Result<()> {
        self.persist_resource(scene, history)
    }
    fn asset_grid_height(&self) -> Option<f32> {
        Some(156.)
    }
    fn inspects_resource(&self) -> bool {
        self.preview.as_ref().is_some_and(|p| p.is_material())
    }
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        // Keep tiles under the pointer through the second click.
        if self.preview.is_some() { 456. } else { 156. }
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, bounds: Bounds) {
        cx.editor.inspector.workspace(&self.project);
        if std::mem::take(&mut cx.editor.browser_refresh) {
            self.pending = None;
            self.previews.clear();
            self.preview = None;
            if let Err(e) = self.scan() {
                cx.editor.status = e.to_string();
            }
        }
        if let Some(path) = cx.editor.browser_request.take() {
            self.folder = path.parent().map(Path::to_owned);
            self.query = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            self.selected = self.items.iter().find(|i| i.path == path).cloned();
            self.scroll = 0;
            cx.editor.browser_filter.clear();
        }

        if let Err(e) = self.refresh() {
            cx.editor.status = e.to_string();
        }
        cx.editor.assets.uploads.append(&mut self.warm);
        let mut bounds = bounds;
        if cx.pressed || !*cx.focused || self.preview.is_none() {
            self.preview_focus = false;
        }
        if self.preview.is_some() {
            let height = (bounds.height - 150.).clamp(0., 300.);
            // The panel hosts both the resource inspector and the file grid.
            // Only a preview control which requested focus receives typing.
            let keys = cx.keys;
            let browser_focus = *cx.focused && !self.preview_focus;
            if !self.preview_focus {
                cx.keys = &[];
            }
            *cx.focused &= self.preview_focus;
            self.show_preview(cx, Bounds { height, ..bounds });
            let was_editing = self.preview_focus;
            self.preview_focus = *cx.focused;
            if !was_editing && !self.preview_focus {
                cx.keys = keys;
            } else {
                cx.keys = &[];
            }
            *cx.focused |= browser_focus;
            bounds.y += height;
            bounds.height -= height;
            if cx
                .resource_bounds
                .is_some_and(|r| cx.cursor.is_some_and(|p| p.x >= r.x))
                && cx.pressed
            {
                self.searching = false;
            }
            if cx
                .cursor
                .is_some_and(|p| p.y < bounds.y || p.x >= bounds.x + bounds.width)
                && cx.editor.assets.drag.is_none()
            {
                cx.cursor = None;
                cx.pressed = false;
                cx.wheel = 0.;
            }
        }
        let mut clicked = None;
        let origin = Vec2::new(bounds.x, bounds.y);
        let size = Vec2::new(bounds.width, bounds.height);
        if size.x < TILE || size.y < LINE {
            return;
        }
        cx.frame.panels.push(Rect::new(origin, size));
        let local = cx.cursor.map(|p| p - origin);
        let tree = if size.x >= TILE * 2. {
            (size.x * 0.28).clamp(96., 190.)
        } else {
            0.
        };
        let cols = (((size.x - tree) / TILE) as usize).max(1);
        let visible = ((size.y - 38.) / ROW_HEIGHT) as usize;
        let mut label = |x, y, text, color| {
            cx.frame
                .labels
                .push((origin + Vec2::new(x, y), text, color))
        };
        if cx.pressed {
            cx.editor.status.clear();
            self.searching = local.is_some_and(|p| p.y < 34.);
            cx.editor.asset_stop = if self.searching {
                AssetStop::Filter
            } else if local.is_some_and(|p| p.x < tree) {
                AssetStop::Folders
            } else {
                AssetStop::Tiles
            };
            *cx.focused = self.searching || cx.editor.asset_stop == AssetStop::Folders;
        }
        if !*cx.focused {
            self.searching = false;
        }
        if !self.preview_focus && *cx.focused && cx.editor.asset_stop == AssetStop::Filter {
            self.searching = true;
        }
        let locked = self.dirty_preview();
        let input = &mut cx.editor.assets;
        if cx.released
            && input.drag.is_some()
            && local.is_none_or(|p| p.y < 0. || p.x < 0. || p.x >= size.x || p.y >= size.y)
        {
            *cx.focused = false;
        }
        let mut movement = 0isize;
        let mut enter = false;
        for key in cx.keys.iter().filter(|k| k.pressed) {
            use winit::keyboard::KeyCode::*;
            if let PhysicalKey::Code(code) = key.physical {
                match code {
                    Tab => {
                        use AssetStop::*;
                        cx.editor.asset_stop = match (cx.editor.asset_stop, cx.editor.shift) {
                            (Filter, true) | (Tiles, false) => {
                                *cx.focused = false;
                                if locked.is_none() {
                                    self.preview = None;
                                }
                                // Keep unsaved resources visible. Skip the obscured scene inspector.
                                let scene_focus = cx.editor.shift && self.preview.is_none();
                                cx.editor.sidebar.focus = !scene_focus;
                                cx.editor.inspector_focus = scene_focus;
                                cx.editor.property_focus = None;
                                cx.editor.focus_step = if scene_focus { -1 } else { 0 };
                                Tiles
                            }
                            (Filter, false) | (Tiles, true) if tree > 0. => Folders,
                            (_, true) => Filter,
                            (_, false) => Tiles,
                        };
                        self.searching = cx.editor.asset_stop == Filter;
                        break;
                    }
                    ArrowUp | ArrowDown if cx.editor.asset_stop == AssetStop::Folders => {
                        let current = self
                            .folders
                            .iter()
                            .position(|p| Some(p) == self.folder.as_ref())
                            .map_or(0, |i| i + 1);
                        let next = current
                            .saturating_add_signed(if code == ArrowUp { -1 } else { 1 })
                            .min(self.folders.len());
                        self.folder = next
                            .checked_sub(1)
                            .and_then(|i| self.folders.iter().nth(i))
                            .cloned();
                        self.scroll = 0;
                        self.selected = None;
                        self.tree_scroll = self
                            .tree_scroll
                            .min(next)
                            .max((next + 1).saturating_sub(((size.y - 38.) / LINE) as usize));
                        continue;
                    }
                    Enter | ArrowRight if cx.editor.asset_stop == AssetStop::Folders => {
                        cx.editor.asset_stop = AssetStop::Tiles;
                        continue;
                    }
                    ArrowUp | ArrowDown | ArrowLeft | ArrowRight
                        if !self.searching || matches!(code, ArrowDown | ArrowUp) =>
                    {
                        self.searching = false;
                        cx.editor.asset_stop = AssetStop::Tiles;
                        movement += match code {
                            ArrowUp => -(cols as isize),
                            ArrowDown => cols as isize,
                            ArrowLeft => -1,
                            _ => 1,
                        };
                        continue;
                    }
                    ShiftLeft | ShiftRight => continue,
                    _ => {}
                }
            }
            match lookup(key.physical, cx.editor.ctrl) {
                Some(Action::Cancel) => {
                    input.cancel();
                    if locked.is_none() {
                        self.preview = None;
                    }
                    cx.editor.sidebar.future = None;
                    *cx.focused = false;
                    self.searching = false;
                    break;
                }
                Some(Action::Confirm) => {
                    enter = true;
                    self.searching = false;
                    *cx.focused = false;
                    break;
                }
                _ if !self.searching => {
                    *cx.focused = false;
                    cx.editor
                        .keys
                        .push((key.clone(), cx.editor.ctrl, cx.editor.shift));
                    continue;
                }
                Some(Action::Erase) => {
                    self.query.pop();
                }
                _ => {
                    if let Some(s) = &key.text {
                        self.query.extend(s.chars().filter(|c| !c.is_control()));
                    }
                }
            }
            self.scroll = 0;
            input.candidate = 0;
            self.selected = None;
        }
        if *cx.focused && self.searching {
            docking::ring(
                &mut cx.frame.images,
                Rect::new(origin, Vec2::new(size.x, 32.)),
            );
        }
        let filter = format!(
            "FileSystem    {}    Filter  {}{}",
            cx.editor.browser_filter,
            self.query,
            if self.searching { "_" } else { "" }
        );
        let mut tip = None;
        let delta = if cx.wheel == 0. {
            0
        } else {
            -cx.wheel.signum() as isize
        };
        if local.is_some_and(|p| p.x < tree) {
            self.tree_scroll = self.tree_scroll.saturating_add_signed(delta);
        } else {
            self.scroll = self.scroll.saturating_add_signed(delta);
        }
        if tree > 0. {
            let n = ((size.y - 38.) / LINE) as usize;
            self.tree_scroll = self
                .tree_scroll
                .min((self.folders.len() + 1).saturating_sub(n));
            for (i, path) in std::iter::once(None)
                .chain(self.folders.iter().map(Some))
                .skip(self.tree_scroll)
                .take(n)
                .enumerate()
            {
                let y = 38. + i as f32 * LINE;
                if cx.pressed && local.is_some_and(|p| p.x < tree && (y..y + LINE).contains(&p.y)) {
                    self.folder = path.cloned();
                    self.scroll = 0;
                    self.selected = None;
                }
                if *cx.focused
                    && cx.editor.asset_stop == AssetStop::Folders
                    && self.folder.as_ref() == path
                {
                    docking::ring(
                        &mut cx.frame.images,
                        Rect::new(origin + Vec2::new(2., y), Vec2::new(tree - 4., LINE)),
                    );
                }
                let title = path.map_or_else(
                    || "All assets".into(),
                    |p| {
                        let depth = p
                            .strip_prefix(&self.project)
                            .unwrap_or(p)
                            .components()
                            .count()
                            .min(5);
                        format!(
                            "{}{}",
                            "  ".repeat(depth),
                            p.file_name().unwrap_or_default().to_string_lossy()
                        )
                    },
                );
                label(
                    8.,
                    y,
                    clipped(&title, ((tree - 12.) / 9.) as usize),
                    if self.folder.as_ref() == path {
                        ACCENT
                    } else {
                        INK
                    },
                );
            }
        }
        let query = self.query.to_lowercase();
        let picker = cx.editor.entry.as_ref().filter(|a| a.asset());
        let relative = |item: &Item| project_name(&self.project, &item.path);
        input.completions.clear();
        let matches: Vec<_> = self
            .items
            .iter()
            .chain(if picker.is_some() {
                self.files.as_slice()
            } else {
                &[]
            })
            .filter(|item| {
                if let Some(entry) = picker {
                    let path = relative(item);
                    return entry.matches_asset(&path) && path.to_lowercase().contains(&query);
                }
                (cx.editor.browser_filter.is_empty()
                    || format!("{:?}", item.kind) == cx.editor.browser_filter)
                    && self
                        .folder
                        .as_ref()
                        .is_none_or(|p| item.path.starts_with(p))
                    && (query.is_empty() || relative(item).to_lowercase().contains(&query))
            })
            .collect();
        if !matches.is_empty()
            && *cx.focused
            && !self.preview_focus
            && cx.editor.asset_stop == AssetStop::Tiles
            && picker.is_none()
            && locked.is_none()
        {
            let current = matches
                .iter()
                .position(|item| Some(*item) == self.selected.as_ref());
            let next = current.map_or(0, |i| {
                if movement == -(cols as isize) && i < cols
                    || movement == cols as isize && i / cols == (matches.len() - 1) / cols
                {
                    i
                } else {
                    i.saturating_add_signed(movement).min(matches.len() - 1)
                }
            });
            if current.is_none() || movement != 0 {
                self.selected = Some(matches[next].clone());
                if movement != 0 {
                    clicked = self.selected.clone();
                }
                let row = next / cols;
                self.scroll = self.scroll.min(row).max((row + 1).saturating_sub(visible));
            }
        }
        let groups: Vec<_> = matches.chunks(cols).collect();
        self.scroll = self.scroll.min(groups.len().saturating_sub(visible));
        if picker.is_some() {
            input
                .completions
                .extend(matches.iter().map(|item| relative(item)));
            if delta == 0 && !input.completions.is_empty() {
                let row = input.candidate.min(input.completions.len() - 1) / cols;
                self.scroll = self.scroll.min(row).max((row + 1).saturating_sub(visible));
            }
        }
        if input.candidate >= input.completions.len() {
            input.candidate = 0;
        }
        if matches.is_empty() {
            label(tree + 4., 38., "No assets".into(), INK);
        }
        let mut referenced: BTreeSet<_> = cx
            .editor
            .selected
            .as_deref()
            .and_then(|id| cx.scene.inspect(id))
            .as_deref()
            .into_iter()
            .flat_map(|e| e.components.values())
            .flat_map(|c| c.values())
            .filter_map(|f| match &f.value {
                Value::Asset { path, .. } => Some(self.project.join(path)),
                _ => None,
            })
            .collect();
        if let Some(preview) = &self.preview {
            referenced.extend(preview.map_paths().cloned());
        }
        let shown: BTreeSet<_> = groups
            .iter()
            .skip(self.scroll)
            .take(visible)
            .flat_map(|row| row.iter().map(|i| &i.path))
            .collect();
        self.previews.retain(|path, key| {
            (shown.contains(path) || referenced.contains(path))
                && key.as_ref().is_none_or(|k| {
                    input.registered.contains(k)
                        || input.uploads.iter().any(|(queued, _)| k == queued)
                })
        });
        if self
            .pending
            .as_ref()
            .is_some_and(|job| job.poll(&mut self.previews, &mut input.uploads))
        {
            self.pending = None;
        }
        input.thumbnails.clear();
        for item in self.items.iter().filter(|i| referenced.contains(&i.path)) {
            if let Some(Some(key)) = self.previews.get(&item.path) {
                input.thumbnails.insert(relative(item), key.clone());
            } else if self.pending.is_none()
                && !self.previews.contains_key(&item.path)
                && matches!(item.kind, Kind::Mesh | Kind::Texture | Kind::Prefab)
            {
                self.previews.insert(item.path.clone(), None);
                self.pending =
                    cache::Pending::start(self.project.clone(), self.roots.clone(), item.clone())
                        .ok();
            }
        }
        for (r, row) in groups.iter().skip(self.scroll).take(visible).enumerate() {
            let top = 38. + r as f32 * ROW_HEIGHT;

            for (c, item) in row.iter().copied().enumerate() {
                let x = tree + c as f32 * TILE;
                label(x + 4., top, format!("{:?}", item.kind), ACCENT);
                let y = top + 22.;
                let hover = local.is_some_and(|p| {
                    (x..x + TILE).contains(&p.x) && (y..top + ROW_HEIGHT).contains(&p.y)
                });
                if cx.pressed
                    && hover
                    && item.kind == Kind::Texture
                    && let Some(p) = self.preview.as_mut().filter(|p| p.is_material())
                {
                    p.controls.texture_drag = Some(item.path.clone());
                } else if cx.pressed
                    && hover
                    && locked.as_ref().is_some_and(|current| current != item)
                {
                    cx.editor.status = "Save or revert the preview first".into();
                } else if cx.pressed && hover {
                    *cx.focused = true;
                    clicked = Some(item.clone());
                    self.selected = Some(item.clone());
                    if cx.editor.entry.as_ref().is_some_and(Entry::asset) {
                        input.picked = Some(relative(item));
                    } else {
                        match item.entity(&self.project, cx.scene.path()) {
                            Ok(e) => input.drag = Some(e),
                            Err(e) => cx.editor.status = e.to_string(),
                        }
                    }
                }
                if hover {
                    let path = item
                        .path
                        .strip_prefix(&self.project)
                        .unwrap_or(&item.path)
                        .to_string_lossy();
                    tip = Some(path.into_owned());
                }
                let highlighted = hover
                    || if picker.is_some() {
                        input
                            .completions
                            .get(input.candidate)
                            .is_some_and(|p| *p == relative(item))
                    } else {
                        self.selected.as_ref() == Some(item)
                    };
                if *cx.focused
                    && !self.preview_focus
                    && cx.editor.asset_stop == AssetStop::Tiles
                    && self.selected.as_ref() == Some(item)
                {
                    docking::ring(
                        &mut cx.frame.images,
                        Rect::new(
                            origin + Vec2::new(x, top),
                            Vec2::new(TILE - 2., ROW_HEIGHT - 2.),
                        ),
                    );
                }
                let color = if highlighted {
                    [1., 0.73, 0.3, 1.]
                } else {
                    INK
                };
                let preview = matches!(
                    item.kind,
                    Kind::Prefab | Kind::Mesh | Kind::Texture | Kind::Material
                );
                if preview && self.pending.is_none() && !self.previews.contains_key(&item.path) {
                    self.previews.insert(item.path.clone(), None);
                    match cache::Pending::start(
                        self.project.clone(),
                        self.roots.clone(),
                        item.clone(),
                    ) {
                        Ok(job) => self.pending = Some(job),
                        Err(e) => cx.editor.status = e.to_string(),
                    }
                }
                if let Some(Some(key)) = self.previews.get(&item.path) {
                    cx.frame.images.push((
                        Rect::new(
                            origin + Vec2::new(x + (TILE - 64.) / 2., y),
                            Vec2::splat(64.),
                        ),
                        key.clone(),
                    ));
                } else {
                    label(x + 8., y + 20., format!("[{:?}]", item.kind), color);
                }
                label(
                    x + 3.,
                    y + 65.,
                    clipped(
                        &item.path.file_name().unwrap_or_default().to_string_lossy(),
                        23,
                    ),
                    color,
                );
            }
        }
        if let Some(path) = tip {
            let width = ((size.x - 20.) / 9.) as usize;
            let chars: Vec<_> = path.chars().collect();
            let lines = chars.chunks(width.max(1));
            let top = 7. - (lines.len().saturating_sub(1) as f32) * 21.;
            if top < 0. {
                cx.frame.panels.push(Rect::new(
                    origin + Vec2::new(0., top - 5.),
                    Vec2::new(size.x, 33. - top),
                ));
            }
            for (i, line) in lines.enumerate() {
                label(10., top + i as f32 * 21., line.iter().collect(), ACCENT);
            }
        } else {
            label(
                10.,
                7.,
                clipped(&filter, ((size.x - 12.) / 9.) as usize),
                if self.searching { ACCENT } else { INK },
            );
        }
        if enter && picker.is_some() {
            input.picked = input.completions.get(input.candidate).cloned();
            if input.picked.is_none() {
                cx.editor.status = "No matching assets".into();
            }
        } else if enter
            && let Some(item) = self
                .selected
                .as_ref()
                .filter(|old| matches.contains(old))
                .or_else(|| matches.first().copied())
        {
            match item.entity(&self.project, cx.scene.path()) {
                Ok(e) => input.enter = Some(e),
                Err(e) => cx.editor.status = e.to_string(),
            }
        }
        cx.editor.browser_file = self.selected.as_ref().map(|i| i.path.clone());
        if let Some(item) = clicked
            && let Err(e) = self.select_preview(Some(item))
        {
            cx.editor.status = e.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_names_fit_and_long_unicode_names_ellipsize() {
        assert_eq!(clipped("copper.material.json", 23), "copper.material.json");
        assert_eq!(clipped("upright.prefab.json", 23), "upright.prefab.json");
        assert_eq!(clipped("両側の塔.prefab.json", 6), "両側の...");
    }

    #[test]
    fn preview_cache_tracks_material_and_branch_pixels() -> io::Result<()> {
        let root = fixture("branch");
        let material = Item {
            kind: Kind::Material,
            path: root.join("red.mat.json"),
        };
        let prefab = Item {
            kind: Kind::Prefab,
            path: root.join("arch.prefab"),
        };
        let read = |item: &Item| cache::load(&root, std::slice::from_ref(&root), item);
        fs::write(&material.path, br#"{"base_color":[1,0,0,1]}"#)?;
        let red = read(&material)?;
        let file = root.join(".amper-cache/thumbs").join(&red.0);
        assert_eq!(fs::read(&file)?, red.1);
        fs::write(&file, b"partial")?;
        assert_eq!(read(&material)?, red);
        fs::write(&material.path, br#"{"base_color":[0,1,0,1]}"#)?;
        let green = read(&material)?;
        assert_ne!(red.0, green.0);
        assert_ne!(red.1, green.1);
        let mut child = Entity::default();
        fs::write(&prefab.path, serde_json::to_vec(&child)?)?;
        let single = read(&prefab)?;
        child.transform.translation.x = 3.;
        fs::write(
            &prefab.path,
            serde_json::to_vec(&serde_json::json!({
                "root":Entity::default(),"children":{"left/beam":child}
            }))?,
        )?;
        let pair = read(&prefab)?;
        assert_ne!(single.1, pair.1);
        assert_eq!(read(&prefab)?, pair);
        fs::remove_dir_all(root)
    }
    fn fixture(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.scratch")
            .join(format!("browser-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }
    #[test]
    fn reload_replaces_pixels_and_reuses_content() {
        let root = fixture("reload");
        let path = root.join("sign.png");
        let write = |rgb: &[u8]| {
            let mut png = png::Encoder::new(fs::File::create(&path).unwrap(), 1, 1);
            png.set_color(png::ColorType::Rgb);
            png.write_header().unwrap().write_image_data(rgb).unwrap();
        };
        write(&[255, 0, 0]);
        let mut browser =
            AssetBrowser::from_roots(&root, std::slice::from_ref(&root), &[], &[]).unwrap();
        let item = browser.items[0].clone();
        let (id, red) = cache::load(&root, &browser.roots, &item).unwrap();
        assert_eq!(&red[..4], &[255, 0, 0, 255]);
        let file = root.join(".amper-cache/thumbs").join(&id);
        assert_eq!(fs::read(&file).unwrap(), red);
        fs::write(&file, b"partial").unwrap();
        assert_eq!(cache::load(&root, &browser.roots, &item).unwrap().1, red);
        browser.previews.insert(path.clone(), Some(id.clone()));
        write(&[0, 255, 0]);
        for _ in 0..600 {
            browser.refresh().unwrap();
            if !browser.previews.contains_key(&path) {
                break;
            }
            // wall-clock: poll backoff for OS watcher delivery under a 60s hang guard
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(
            !browser.previews.contains_key(&path),
            "asset change timed out after 60s"
        );
        let (new_id, green) = cache::load(&root, &browser.roots, &item).unwrap();
        assert_ne!(new_id, id);
        assert_eq!(&green[..4], &[0, 255, 0, 255]);
        write(&[255, 0, 0]);
        assert_eq!(
            cache::load(&root, &browser.roots, &item).unwrap(),
            (id, red)
        );
        drop(browser);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn overlapping_roots_filter_and_place_prefab() {
        let project = fixture("place");
        let prefabs = project.join("objects");
        let scenes = project.join("levels");
        fs::create_dir_all(&prefabs).unwrap();
        fs::create_dir_all(&scenes).unwrap();
        fs::write(
            prefabs.join("arch.json"),
            serde_json::to_vec(&Entity::default()).unwrap(),
        )
        .unwrap();
        let path = scenes.join("a.json");
        fs::write(&path, b"{}").unwrap();
        for file in [
            "unit.glb",
            "icon.png",
            "stone.mat.json",
            "smoke.vfx",
            "sound.wav",
        ] {
            fs::write(project.join(file), []).unwrap();
        }
        let mut browser = AssetBrowser::from_roots(
            &project,
            std::slice::from_ref(&project),
            &[scenes],
            &[prefabs],
        )
        .unwrap();
        assert_eq!(
            browser.items.iter().map(|i| i.kind).collect::<Vec<_>>(),
            [
                Kind::Mesh,
                Kind::Texture,
                Kind::Material,
                Kind::Prefab,
                Kind::Vfx,
                Kind::Audio,
                Kind::Scene
            ]
        );
        browser.prefabs.push(project.clone());
        assert_eq!(browser.kind(&path), Some(Kind::Scene));
        assert_eq!(
            browser.kind(&project.join("test.scene.json")),
            Some(Kind::Scene)
        );
        let mesh_path = project.join("unit.glb");
        let prefab_path = project.join("objects/arch.json");
        for event in [&mesh_path, &project] {
            browser
                .previews
                .insert(mesh_path.clone(), Some("mesh".into()));
            browser
                .previews
                .insert(prefab_path.clone(), Some("prefab".into()));
            browser.invalidate(event);
            assert!(browser.previews.is_empty());
        }
        let mut scene = JsonScene::load(path).unwrap();
        let mut editor = Editor::default();
        let mut frame = DevOverlay::default();
        let bounds = Bounds {
            width: 500.,
            height: 266.,
            ..Default::default()
        };
        browser.searching = true;
        let mut focused = true;
        let keys = [
            KeyStroke::text(winit::keyboard::KeyCode::KeyA, "ARCH", true),
            KeyStroke::text(winit::keyboard::KeyCode::Enter, "", true),
        ];
        browser.show(
            &mut PanelCx {
                resource_bounds: None,
                scene: &mut scene,
                editor: &mut editor,
                frame: &mut frame,
                cursor: None,
                pressed: false,
                held: false,
                released: false,
                keys: &keys,
                focused: &mut focused,
                wheel: 0.,
            },
            bounds,
        );
        let pixels = browser.pending.take().unwrap().wait_for_test();
        assert_eq!(pixels.len(), amper_render::thumbnail::SIDE.pow(2) * 4);
        assert!(!focused);
        let (entity, center) = editor.assets.take_placement(bounds, None, false).unwrap();
        assert_eq!(center, Vec2::new(250., 133.));
        assert_eq!(
            entity.prefab.as_ref().unwrap().file,
            Path::new("../objects/arch.json")
        );
        let mesh = PickMesh::new(Vec::new());
        editor
            .place(&mut scene, entity, (Vec3::Y, -Vec3::Y), |_, _| &mesh)
            .unwrap();
        assert_eq!(scene.ids().len(), 1);
        editor.history.undo(&mut scene).unwrap();
        assert!(scene.ids().is_empty());
        browser.show(
            &mut PanelCx {
                resource_bounds: None,
                scene: &mut scene,
                editor: &mut editor,
                frame: &mut frame,
                cursor: Some(Vec2::new(170., 80.)),
                pressed: true,
                held: true,
                released: false,
                keys: &[],
                focused: &mut focused,
                wheel: 0.,
            },
            bounds,
        );
        assert!(editor.assets.take_placement(bounds, None, true).is_none());
        let point = Vec2::new(100., 50.);
        let (entity, at) = editor
            .assets
            .take_placement(bounds, Some(point), false)
            .unwrap();
        assert_eq!(at, point);
        assert!(entity.prefab.is_some());
        drop(browser);
        fs::remove_dir_all(project).unwrap();
    }
}
