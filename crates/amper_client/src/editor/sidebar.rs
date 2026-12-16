//! Scene tree rows, hierarchy operations and warning navigation.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(super) const EDGE: f32 = 294.;
fn sidebar_split(size: Vec2) -> f32 {
    (size.y * 0.59).floor()
}
const ROW: f32 = 24.;
const INDENT: f32 = 16.;
fn indent(depth: usize, max_depth: usize) -> f32 {
    let pitch = 56. / max_depth.saturating_sub(4).max(8) as f32;
    depth.min(4) as f32 * INDENT + depth.saturating_sub(4) as f32 * pitch
}
const TOP: f32 = 94.;
const TILE: f32 = 54.;

#[derive(Default)]
pub(super) struct Sidebar {
    pub hover: bool,
    pub(super) visibility: Option<String>,
    pub focus: bool,
    uploaded: bool,
    pub(super) menu: bool,
    menu_offset: usize,
    menu_cursor: Option<usize>,
    can_paste: bool,
    pub cursor: Option<Vec2>,
    pub copy_path: Option<String>,
    follow: bool,
    pub anchor: Option<String>,
    pub caret: Option<String>,
    pub range_base: Option<Vec<String>>,
    press: Option<Press>,
    target: Option<String>,
    expand_at: Option<(String, f64)>,
    scroll_at: f64,
    pub(super) future: Option<String>,
    drop_line: Option<(f32, f32)>,
    pub(super) closed: BTreeSet<String>,
    pub(super) editable: BTreeSet<String>,
    pub query: String,
    pub searching: bool,
    last: Option<(String, f64)>,
    tree_scroll: usize,
    layout: Option<std::sync::Arc<TreeLayout>>,
    palette_scroll: usize,
    thumbnails: BTreeMap<String, String>,
}

struct TreeLayout {
    query: String,
    ids: Vec<String>,
    ranks: BTreeMap<String, i64>,
    closed: BTreeSet<String>,
    nodes: Vec<Node>,
    last_child: BTreeMap<String, usize>,
}

struct Node {
    depth: usize,
    max_depth: usize,
    id: String,
    folder: bool,
    dim: bool,
}
impl Editor {
    /// First visible placement row in window pixels.
    pub fn first_palette_tile(size: Vec2) -> Rect {
        Rect::new(
            Vec2::new(14., sidebar_split(size) + 42.),
            Vec2::new(EDGE - 14., TILE),
        )
    }

    fn kind(&self, id: &str, entity: Option<&Entity>) -> IconKind {
        entity.map_or(IconKind::Group, |e| {
            if let Some(icon) = e.components.keys().find_map(|k| self.plugin_icons.get(k)) {
                return *icon;
            }
            self.icon_kind.map_or_else(
                || {
                    if e.components.contains_key("Light") {
                        IconKind::Light
                    } else if e.components.contains_key("Mesh") {
                        IconKind::Mesh
                    } else if e.prefab.is_some() {
                        IconKind::Prefab
                    } else {
                        IconKind::Entity
                    }
                },
                |f| f(id, e),
            )
        })
    }

    /// Replace the scene tree search query and reset scrolling.
    pub fn filter_tree(&mut self, query: &str) {
        self.sidebar.query = query.into();
        self.sidebar.reset_scroll();
    }
    pub(super) fn tree_target(
        &mut self,
        s: &dyn SceneAdapter,
        p: Vec2,
        size: Vec2,
    ) -> Option<String> {
        if !over_tree(p, size) || p.y < TOP {
            return None;
        }
        let i = ((p.y - TOP) / ROW) as usize;
        if i >= ((sidebar_split(size) - TOP - 14.) / ROW) as usize {
            return None;
        }
        self.tree_layout(s)
            .nodes
            .get(self.sidebar.tree_scroll + i)
            .map(|n| n.id.clone())
    }
    /// Keep surviving rows in selection order when an external edit replaces the scene.
    pub fn reloaded_selection(&mut self, scene: &dyn SceneAdapter) {
        // The old selection is already unique. Build the implicit folder index
        // only if a selected row isn't an entity in the replacement.
        let mut selection = std::mem::take(&mut self.others);
        selection.extend(self.selected.take());
        let mut folders = None;
        selection.retain(|id| {
            scene.inspect(id).is_some()
                || folders
                    .get_or_insert_with(|| {
                        let mut paths = BTreeSet::new();
                        for path in scene.ids() {
                            paths.extend(tree::ancestors(&path).map(str::to_owned));
                        }
                        paths
                    })
                    .contains(id)
        });
        self.reloaded();
        self.selected = selection.pop();
        self.others = selection;
        self.sidebar.anchor = self.selected.clone();
        self.scroll = 0;
    }

    /// A scene replacement must wait for the complete pointer gesture.
    pub fn tree_pressed(&self) -> bool {
        self.sidebar.press.is_some()
    }

    fn nodes(&self, scene: &dyn SceneAdapter) -> Vec<Node> {
        let ids = scene.ids();
        let ranks = tree::order::positions_for(scene, &ids);
        self.build_nodes(scene, &ids, &ranks)
    }

    fn tree_layout(&mut self, scene: &dyn SceneAdapter) -> std::sync::Arc<TreeLayout> {
        // Scenes can be replaced with another document at the same edit revision.
        // Plain text filters only depend on paths. Component and state filters
        // must reflect changes even for scene adapters without revisions.
        let cacheable = self.sidebar.query.split_whitespace().all(|word| {
            !word.contains(':')
                && !word.eq_ignore_ascii_case("locked")
                && !word.eq_ignore_ascii_case("warning")
        });
        if cacheable
            && let Some(layout) = &self.sidebar.layout
            && layout.query == self.sidebar.query
            && layout.closed == self.sidebar.closed
            && layout.ranks.is_empty()
            && scene.matches_unranked_ids(&layout.ids)
        {
            return layout.clone();
        }
        let ids = scene.ids();
        let ranks = tree::order::positions_for(scene, &ids);
        if cacheable
            && let Some(layout) = &self.sidebar.layout
            && layout.ids == ids
            && layout.ranks == ranks
            && layout.query == self.sidebar.query
            && layout.closed == self.sidebar.closed
        {
            return layout.clone();
        }
        let nodes = self.build_nodes(scene, &ids, &ranks);
        let last_child = nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| n.id.rsplit_once('/').map(|(p, _)| (p.to_owned(), i)))
            .collect();
        let layout = std::sync::Arc::new(TreeLayout {
            query: self.sidebar.query.clone(),
            ids,
            ranks,
            nodes,
            last_child,
            closed: self.sidebar.closed.clone(),
        });
        self.sidebar.layout = cacheable.then(|| layout.clone());
        layout
    }

    fn build_nodes(
        &self,
        scene: &dyn SceneAdapter,
        ids: &[String],
        ranks: &BTreeMap<String, i64>,
    ) -> Vec<Node> {
        let query = self.sidebar.query.to_lowercase();
        let words: Vec<_> = query.split_whitespace().collect();
        let mut nodes = BTreeMap::new();
        for id in ids {
            for (depth, path) in tree::ancestors(id).chain([id.as_str()]).enumerate() {
                let node = nodes.entry(path.to_owned()).or_insert_with(|| Node {
                    id: path.into(),
                    depth,
                    max_depth: 0,
                    folder: false,
                    dim: false,
                });
                node.folder |= path != id;
                if words.is_empty() && self.sidebar.closed.contains(path) {
                    break;
                }
            }
        }
        if !words.is_empty() {
            let mut keep = BTreeSet::new();
            let inspect = words
                .iter()
                .any(|w| w.contains(':') || matches!(*w, "locked" | "warning"));
            for node in nodes.values_mut() {
                let id = &node.id;
                let entity = if inspect { scene.read(id) } else { None };
                let prefab = entity.as_ref().and_then(|e| e.prefab.as_ref());
                let name = id.rsplit('/').next().unwrap().to_lowercase();
                node.dim = !words.iter().all(|word| {
                    if let Some(component) = word.strip_prefix("component:") {
                        return entity.as_ref().is_some_and(|e| {
                            e.components
                                .keys()
                                .any(|key| key.eq_ignore_ascii_case(component))
                        });
                    }
                    if matches!(*word, "locked" | "locked:true" | "locked:false") {
                        if entity.is_none() {
                            return false;
                        }
                        let locked = self.locked.contains(id)
                            || tree::ancestors(id).any(|p| self.locked.contains(p));
                        return locked != word.ends_with(":false");
                    }
                    if matches!(*word, "warning" | "warning:true" | "warning:false") {
                        if entity.is_none() {
                            return false;
                        }
                        let warning = entity
                            .as_ref()
                            .is_some_and(|e| self.accept.is_some_and(|accept| !accept(e)));
                        return warning != word.ends_with(":false");
                    }
                    if let Some(kind) = word.strip_prefix("type:") {
                        return (kind == "prefab" && prefab.is_some())
                            || format!("{:?}", self.kind(id, entity.as_ref()))
                                .eq_ignore_ascii_case(kind);
                    }
                    if let Some(path) = word.strip_prefix("prefab:") {
                        return prefab.is_some_and(|p| {
                            p.file.to_string_lossy().to_lowercase().contains(path)
                        });
                    }
                    name.contains(word) || (word.contains('/') && id.to_lowercase().contains(word))
                });
                if !node.dim {
                    keep.extend(tree::ancestors(id).chain([id.as_str()]).map(str::to_owned));
                }
            }
            nodes.retain(|id, node| {
                node.folder = false;
                keep.contains(id)
            });
            for id in keep {
                if let Some((parent, _)) = id.rsplit_once('/')
                    && let Some(n) = nodes.get_mut(parent)
                {
                    n.folder = true;
                }
            }
        }
        let mut ordered: Vec<_> = nodes.into_values().collect();
        let max_depth = ordered.iter().map(|n| n.depth).max().unwrap_or_default();
        for n in &mut ordered {
            n.max_depth = max_depth;
        }
        ordered.sort_by(|a, b| tree::order::compare(&a.id, &b.id, ranks));
        ordered
    }
}
impl Sidebar {
    pub(super) fn reset_scroll(&mut self) {
        self.tree_scroll = 0;
    }
    fn toggle(&mut self, id: &str) {
        toggle(&mut self.closed, id)
    }
    fn double(&mut self, id: &str, now: f64) -> bool {
        if self
            .last
            .take()
            .is_some_and(|(old, t)| old == id && (0.0..=0.35).contains(&(now - t)))
        {
            return true;
        }
        self.last = Some((id.into(), now));
        false
    }
}
pub(super) fn exists(s: &dyn SceneAdapter, id: &str) -> bool {
    s.read(id).is_some() || s.ids().iter().any(|path| tree::within(path, id))
}
pub(super) fn over_tree(p: Vec2, size: Vec2) -> bool {
    (14.0..EDGE).contains(&p.x) && (14.0..sidebar_split(size) - 10.).contains(&p.y)
}
impl Sidebar {
    pub(super) fn reveal(&mut self, id: &str) {
        self.query.clear();
        for p in tree::ancestors(id) {
            self.closed.remove(p);
        }
        self.follow = true;
    }
}
impl Editor {
    /// Whether the scene tree owns keyboard navigation.
    pub fn tree_keys(&self) -> bool {
        self.sidebar.focus
    }
    pub(super) fn begin_rename(&mut self) {
        if let Some(id) = &self.selected {
            self.sidebar.reveal(id);
            self.rename = Some((id.clone(), id.clone()));
        }
    }
    fn visible_anchor(nodes: &[Node], id: &str) -> Option<usize> {
        nodes.iter().rposition(|n| tree::within(id, &n.id))
    }

    fn choose_row(&mut self, nodes: &[Node], node: &Node) {
        self.sidebar.caret = None;
        if !self.shift {
            self.sidebar.range_base = None;
            self.choose(Some(node.id.clone()));
            self.sidebar.anchor = self.selected.clone();
            return;
        }
        let position = |id: &str| Self::visible_anchor(nodes, id);
        let end = position(&node.id).unwrap();
        let start = self
            .sidebar
            .anchor
            .as_deref()
            .and_then(position)
            .or_else(|| self.selected.as_deref().and_then(position))
            .unwrap_or(end);
        self.sidebar.anchor = Some(nodes[start].id.clone());
        if self.ctrl && self.sidebar.range_base.is_none() {
            self.sidebar.range_base = Some(self.selection().cloned().collect());
        } else if !self.ctrl {
            self.sidebar.range_base = None;
        }
        let range = &nodes[start.min(end)..=start.max(end)];
        let mut seen = BTreeSet::new();
        self.others = self
            .sidebar
            .range_base
            .iter()
            .flatten()
            .chain(range.iter().map(|n| &n.id))
            .filter(|id| **id != node.id && seen.insert(id.as_str()))
            .cloned()
            .collect();
        self.selected = Some(node.id.clone());
        self.scroll = 0;
    }
    pub(super) fn step_order(&mut self, s: &mut dyn SceneAdapter, down: bool) -> io::Result<()> {
        let ids: Vec<_> = self.selection().cloned().collect();
        tree::order::step(s, &mut self.history, &ids, down)?;
        self.sidebar.follow = true;
        Ok(())
    }

    pub(super) fn navigate(
        &mut self,
        s: &dyn SceneAdapter,
        code: winit::keyboard::KeyCode,
    ) -> bool {
        use winit::keyboard::KeyCode::*;
        match code {
            Space => {
                if let Some(id) = self.sidebar.caret.take() {
                    self.sidebar.range_base = None;
                    self.choose(Some(id));
                    self.sidebar.anchor = self.selected.clone();
                }
                return true;
            }
            Enter | NumpadEnter => {
                self.frame_request = self
                    .sidebar
                    .caret
                    .as_ref()
                    .or(self.selected.as_ref())
                    .and_then(|id| s.world_entity(id))
                    .map(|e| e.transform);
                return true;
            }
            ArrowUp | ArrowDown | ArrowLeft | ArrowRight => {}
            _ => return false,
        }
        let layout = self.tree_layout(s);
        let nodes = &layout.nodes;
        let current = self
            .sidebar
            .caret
            .as_deref()
            .or(self.selected.as_deref())
            .and_then(|id| Self::visible_anchor(nodes, id));
        let index = if let Some(i) = current {
            let node = &nodes[i];
            let folded =
                self.sidebar.query.trim().is_empty() && self.sidebar.closed.contains(&node.id);
            match code {
                ArrowUp => i.saturating_sub(1),
                ArrowDown => (i + 1).min(nodes.len() - 1),
                ArrowLeft if node.folder && !folded && self.sidebar.query.trim().is_empty() => {
                    self.sidebar.toggle(&node.id);
                    return true;
                }
                ArrowLeft => node
                    .id
                    .rsplit_once('/')
                    .and_then(|(parent, _)| nodes.iter().position(|n| n.id == parent))
                    .unwrap_or(i),
                ArrowRight if node.folder && folded => {
                    self.sidebar.toggle(&node.id);
                    return true;
                }
                ArrowRight if node.folder => i + 1,
                _ => i,
            }
        } else {
            0
        };
        if let Some(n) = nodes.get(index) {
            if !self.shift && !self.others.is_empty() {
                self.sidebar.caret = Some(n.id.clone());
            } else {
                self.choose_row(nodes, n);
            }
            self.sidebar.follow = true;
        }
        true
    }
}
#[derive(Clone, Copy, Debug)]
/// Scene tree glyph chosen for an entity row.
pub enum IconKind {
    /// Generic scene object without a specialized icon.
    Entity,
    /// Container grouping related scene objects.
    Group,
    /// Instance of a reusable prefab.
    Prefab,
    /// Object represented by renderable geometry.
    Mesh,
    /// Scene object representing a light source.
    Light,
}
const MUTED: [f32; 4] = [0.56, 0.64, 0.75, 1.];
const EYE: f32 = EDGE - 52.;
const LOCK: f32 = EDGE - 28.;
impl Node {
    fn icon_x(&self) -> f32 {
        46. + indent(self.depth, self.max_depth)
    }
}
fn toggle(set: &mut BTreeSet<String>, id: &str) {
    if !set.remove(id) {
        set.insert(id.into());
    }
}
impl Sidebar {
    pub(super) fn upload(&mut self, ui: &mut Ui) {
        if self.uploaded {
            return;
        }
        let normal = [177, 202, 230, 255];
        let gold = [255, 197, 90, 255];
        // One bit per pixel at the overlay's native size.
        #[rustfmt::skip]
        let icons=[
            ("Entity",normal,[0x0180,0x03c0,0x0660,0x0c30,0x1818,0x300c,0x6006,0xc003,0xc003,0x6006,0x300c,0x1818,0x0c30,0x0660,0x03c0,0x0180]),
            ("Group",gold,[0,0,0x7e00,0xff00,0xffff,0xffff,0,0x7ffe,0xffff,0xffff,0xffff,0xffff,0xffff,0x7ffe,0,0]),
            ("editable",[90,235,156,255],[0,0x003c,0x007e,0x00e7,0x01c3,0x0383,0x071e,0x0e3c,0x3c70,0x78e0,0xc1c0,0xc380,0xe700,0x7e00,0x3c00,0]),
            ("owner",[189,167,255,255],[0,0x003c,0x007e,0x00e7,0x01c3,0x0383,0x071e,0x0e3c,0x3c70,0x78e0,0xc1c0,0xc380,0xe700,0x7e00,0x3c00,0]),
            ("Prefab",[191,153,255,255],[0x180,0x7e0,0x1ff8,0x7ffe,0xffff,0x7ffe,0x1ff8,0xc7e3,0xf18f,0xfc3f,0xfe7f,0x7e7e,0x3e7c,0x1e78,0x0660,0]),
            ("Mesh",[78,213,235,255],[0,0x0180,0x03c0,0x0660,0x0660,0x0c30,0x0c30,0x1818,0x1ff8,0x33cc,0x366c,0x6666,0x6c36,0xffff,0xffff,0]),
            ("Light",gold,[0x180,0x180,0x2184,0x300c,0x0ff0,0x1ff8,0x1ff8,0xdffb,0xdffb,0x1ff8,0x1ff8,0x0ff0,0x300c,0x2184,0x180,0x180]),
            ("eye",normal,[0,0,0,0x07e0,0x1ff8,0x381c,0x6666,0xc3c3,0xc3c3,0x6666,0x381c,0x1ff8,0x07e0,0,0,0]),
            ("hidden",[255,135,130,255],[0,6,12,0x07f8,0x1ff8,0x387c,0x66e6,0xc1c3,0xc383,0x6766,0x3e1c,0x1ff8,0x1fe0,0x3000,0x6000,0]),
            ("open",[137,160,188,255],[0,0x03c0,0x0660,0x0c30,0x0c30,0x0c00,0x0c00,0x1ff8,0x3ffc,0x300c,0x300c,0x300c,0x300c,0x3ffc,0x1ff8,0]),
            ("locked",gold,[0,0x03c0,0x0660,0x0c30,0x0c30,0x0c30,0x0c30,0x1ff8,0x3ffc,0x3e7c,0x3e7c,0x3e7c,0x3ffc,0x3ffc,0x1ff8,0]),
            ("warning",gold,[0,0x180,0x3c0,0x3c0,0x7e0,0xe70,0xe70,0x1e78,0x1e78,0x3ffc,0x3ffc,0x7e7e,0x7e7e,0xffff,0,0]),
            ("down",normal,[0,0,0,0,0,0,0x1ff8,0xff0,0x7e0,0x3c0,0x180,0,0,0,0,0]),
            ("right",normal,[0,0,0x400,0x600,0x700,0x780,0x7c0,0x7e0,0x7c0,0x780,0x700,0x600,0x400,0,0,0]),
            ("add",normal,[0,0x180,0x180,0x180,0x180,0x180,0x180,0x7ffe,0x7ffe,0x180,0x180,0x180,0x180,0x180,0x180,0]),
            ("menu",normal,[0,0x380,0x380,0x380,0,0,0x380,0x380,0x380,0,0,0x380,0x380,0x380,0,0]),
            ("search",normal,[0,0xf80,0x1fc0,0x3060,0x6030,0x6030,0x6030,0x6030,0x3060,0x1ff0,0xfb8,0x1c,0xe,7,2,0]),
            ("field",[31,43,59,255],[0xffff;16]),
            ("guide",[66,85,106,255],[0xffff;16]),
            ("selected",[31,76,99,255],[0xffff;16]),
            ("line",[64,220,255,255],[0xffff;16]),
            ("active",[38,99,135,255],[0xffff;16]),
            ("drop",[255,188,83,255],[0xffff;16])
        ];
        for (key, color, bits) in icons {
            let mut pixels = Vec::new();
            for row in bits {
                for i in (0..16).rev() {
                    pixels.extend(if row & (1 << i) != 0 { color } else { [0; 4] });
                }
            }
            if ui
                .register_image(&format!("editor/tree/{key}"), [16, 16], &pixels)
                .is_err()
            {
                return;
            }
        }
        self.uploaded = true;
    }
}
fn thumbnail(read: impl Fn(&str) -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    use crate::assets::{Texture, TextureUsage};
    let mip = [
        "review/draft.png",
        "review/turn_00.png",
        "gameview/gameview.png",
        "review/sheet.png",
    ]
    .into_iter()
    .find_map(|file| {
        let bytes = read(file)?;
        Texture::from_png(String::new(), TextureUsage::Color, &bytes)
            .ok()?
            .mips
            .pop()
    })?;
    let mut pixels = vec![0; 48 * 48 * 4];
    for y in 0..48 {
        for x in 0..48 {
            let i = (y * 48 + x) * 4;
            let j = ((y * mip.height as usize / 48) * mip.width as usize
                + x * mip.width as usize / 48)
                * 4;
            pixels[i..i + 4].copy_from_slice(&mip.bytes[j..j + 4]);
        }
    }
    Some(pixels)
}
impl Editor {
    /// Register an asset and optionally use its art output as a preview.
    pub fn add_asset(&mut self, ui: &mut Ui, name: String, entity: Entity, out: &Path) {
        let key = format!("editor/{name}");
        if let Some(rgba) = thumbnail(|file| std::fs::read(out.join(file)).ok())
            && ui.register_image(&key, [48, 48], &rgba).is_ok()
        {
            self.sidebar.thumbnails.insert(name.clone(), key);
        }
        self.palette.push((name, entity));
    }
    pub(super) fn sidebar(
        &mut self,
        s: &dyn SceneAdapter,
        size: Vec2,
        press: Option<Vec2>,
        now: f64,
    ) -> DevOverlay {
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(clippy::disallowed_methods, reason = "opt-in editor CPU timing")]
        let started = {
            static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            ENABLED
                .get_or_init(|| std::env::var_os("AMPER_TIME_SIDEBAR").is_some())
                .then(std::time::Instant::now)
        };
        let mut frame = DevOverlay::default();
        let palette = Self::first_palette_tile(size);
        let split = sidebar_split(size);
        for (y, h) in [(14., split - 24.), (split, size.y - split - 14.)] {
            frame.panels.push(Rect::new(
                Vec2::new(14., y),
                Vec2::new(EDGE - 14., h.max(0.)),
            ));
        }
        if self.chooser.is_some() {
            self.child_list(&mut frame, size);
            return frame;
        }
        let mut label = |x, y, text, color| frame.labels.push((Vec2::new(x, y), text, color));
        let layout = self.tree_layout(s);
        let nodes = &layout.nodes;
        let reserve = if let Some(paste) = &self.branches.preview {
            44. + preview_count(size.y, paste.lines.len()) as f32 * ROW
        } else {
            14.
        };
        let count = ((split - TOP - reserve) / ROW) as usize;
        let tiles = ((size.y - split - 62.) / TILE) as usize;
        let side = &mut self.sidebar;
        side.tree_scroll = side.tree_scroll.min(nodes.len().saturating_sub(count));
        if std::mem::take(&mut side.follow)
            && let Some(i) = nodes
                .iter()
                .position(|n| Some(&n.id) == side.caret.as_ref().or(self.selected.as_ref()))
        {
            side.tree_scroll = side.tree_scroll.min(i).max((i + 1).saturating_sub(count));
        }
        let scroll = side.tree_scroll;
        let menu = side.menu;
        self.accessible_scene = nodes
            .iter()
            .enumerate()
            .filter(|_| !menu)
            .map(|(i, n)| {
                let y = TOP + (i as f32 - scroll as f32).clamp(0., count as f32) * ROW;
                let scale = self.dock_scale;
                crate::ui::accessibility::SceneItem {
                    disclosure: (n.icon_x() - 20.).into(),
                    bounds: crate::ui::accesskit::Rect::new(
                        0.,
                        (y * scale).into(),
                        (EDGE * scale).into(),
                        ((y + if (scroll..scroll + count).contains(&i) {
                            ROW
                        } else {
                            0.
                        }) * scale)
                            .into(),
                    ),
                    name: n.id.clone(),
                    selected: self.selected(&n.id),
                    visible: !self.authored_hidden.contains(&n.id),
                    locked: self.locked.contains(&n.id),
                    open: n.folder.then(|| !self.sidebar.closed.contains(&n.id)),
                }
            })
            .collect();
        let side = &mut self.sidebar;
        side.palette_scroll = side
            .palette_scroll
            .min(self.palette.len().saturating_sub(tiles));
        if let Some(p) = press {
            self.placing = None;
            let toolbar = (52.0..84.).contains(&p.y);
            if toolbar && (EDGE - 70.0..EDGE - 40.).contains(&p.x) && !side.query.is_empty() {
                side.query.clear();
                side.reset_scroll();
            }
            side.searching = toolbar && (52.0..EDGE - 40.).contains(&p.x);
            if toolbar && p.x >= EDGE - 40. {
                side.menu_cursor = None;
                side.menu_offset = 0;
                side.menu = !side.menu;
            } else if p.y >= TOP && p.y < split {
                let i = ((p.y - TOP) / ROW) as usize;
                if i < count
                    && let Some(node) = nodes.get(i + side.tree_scroll)
                {
                    if let Some(e) = s.read(&node.id)
                        && self.accept.is_some_and(|accept| !accept(&e))
                        && {
                            let right = if e.prefab.is_some() { EYE - 22. } else { EYE };
                            (right - 22.0..right).contains(&p.x)
                        }
                    {
                        self.focus_warning(s, &node.id);
                        return frame;
                    }
                    if p.x >= LOCK {
                        toggle(&mut self.locked, &node.id);
                    } else if p.x >= EYE {
                        if s.inspect(&node.id).is_some()
                            && !self.shift
                            && !self.hidden.contains(&node.id)
                        {
                            side.visibility = Some(node.id.clone());
                        } else {
                            toggle(&mut self.hidden, &node.id);
                        }
                    } else if (EYE - 22.0..EYE).contains(&p.x)
                        && let Some(prefab) = s.read(&node.id).and_then(|e| e.prefab)
                    {
                        side.copy_path = Some(prefab.file.display().to_string());
                    } else if node.folder && p.x < node.icon_x() {
                        if side.query.trim().is_empty() {
                            side.toggle(&node.id);
                        }
                    } else {
                        let icon = p.x < node.icon_x() + 20.;
                        let double = side.double(&format!("{icon}/{}", node.id), now);
                        let collapse = !self.shift && self.selected(&node.id);
                        if !collapse || double {
                            self.choose_row(nodes, node);
                        }
                        if double {
                            if icon {
                                self.frame_request = s.world_entity(&node.id).map(|e| e.transform);
                            } else {
                                self.begin_rename();
                            }
                        } else {
                            self.sidebar.press = Some(Press {
                                id: node.id.clone(),
                                start: p,
                                moving: false,
                                collapse,
                                toggle: self.ctrl,
                            });
                        }
                    }
                }
            } else if p.y >= palette.min.y {
                let i = ((p.y - palette.min.y) / TILE) as usize;
                let index = i + side.palette_scroll;
                if i < tiles && index < self.palette.len() {
                    self.placing = Some(index)
                }
            }
        }
        let mut tip = None;
        let side = &self.sidebar;
        let mut tile = |key: &str, x, y, w, h| {
            frame.images.push((
                Rect::new(Vec2::new(x, y), Vec2::new(w, h)),
                format!("editor/tree/{key}"),
            ))
        };
        if self.tree_keys() {
            tile("line", 18., 18., EDGE - 22., 2.);
        }
        tile("field", 52., 54., EDGE - 92., 28.);
        tile("add", 26., 60., 16., 16.);
        if side.query.is_empty() {
            tile("search", EDGE - 64., 60., 16., 16.);
        } else {
            label(EDGE - 61., 57., "×".into(), ACCENT);
        }
        tile("menu", EDGE - 27., 60., 16., 16.);
        let placeholder = !side.menu && side.query.is_empty() && !side.searching;
        let mut query = if side.menu {
            tail(self.selected.as_deref().unwrap_or("Scene"), EDGE - 144.)
        } else {
            tail(&side.query, EDGE - 144.)
        };
        if side.searching {
            query.push('_');
        }
        label(
            60.,
            57.,
            if placeholder {
                "Filter nodes".into()
            } else {
                query
            },
            if placeholder { MUTED } else { INK },
        );
        if side.menu {
            let page = side.menu_page(size.y);
            if page.len() < MENU.len() {
                let y = TOP + page.len() as f32 * ROW;
                tile("selected", 18., y, EDGE - 22., ROW);
                let action = if page.end == MENU.len() {
                    "Back to top"
                } else {
                    "More actions"
                };
                label(
                    30.,
                    y + 1.,
                    format!(
                        "{action}    {}–{} / {}",
                        page.start + 1,
                        page.end,
                        MENU.len()
                    ),
                    INK,
                );
            }
            for (i, (text, command)) in MENU[page.clone()].iter().enumerate() {
                let enabled = self.menu_enabled(s, *command);
                let y = TOP + i as f32 * ROW;
                tile(
                    if enabled
                        && side.menu_cursor.map_or_else(
                            || {
                                side.cursor
                                    .is_some_and(|p| p.x < EDGE && (y..y + ROW).contains(&p.y))
                            },
                            |index| index == page.start + i,
                        )
                    {
                        "selected"
                    } else {
                        "field"
                    },
                    18.,
                    y,
                    EDGE - 22.,
                    ROW,
                );
                let text = if matches!(command, Command::Editable)
                    && self
                        .selected
                        .as_deref()
                        .and_then(|id| Self::owner_root(s, id))
                        .is_some_and(|id| side.editable.contains(id))
                {
                    "✓ Editable Children"
                } else {
                    text
                };
                let color = if enabled { INK } else { [0.45, 0.51, 0.6, 1.] };
                let (title, hint) = text.split_once("    ").unwrap_or((text, ""));
                label(30., y + 1., title.into(), color);
                if !hint.is_empty() {
                    label(
                        174.,
                        y + 1.,
                        hint.into(),
                        if enabled { MUTED } else { color },
                    );
                }
            }
        }
        let last_child = &layout.last_child;
        for (i, node) in nodes
            .iter()
            .skip(side.tree_scroll)
            .take(if side.menu { 0 } else { count })
            .enumerate()
        {
            let y = TOP + i as f32 * ROW;
            if self.selected.as_ref() == Some(&node.id) {
                tile("active", 18., y, EDGE - 22., ROW);
                tile("line", 18., y, 3., ROW);
            } else if self.selected(&node.id) {
                tile("selected", 18., y, EDGE - 22., ROW);
            }
            if self.tree_keys() && side.caret.as_ref() == Some(&node.id) {
                for dy in [0., ROW - 1.] {
                    tile("line", 18., y + dy, EDGE - 22., 1.);
                }
            }
            if side.target.as_ref() == Some(&node.id)
                || side
                    .future
                    .as_deref()
                    .and_then(|id| id.rsplit_once('/'))
                    .is_some_and(|(p, _)| p == node.id)
            {
                for dy in [0., ROW - 2.] {
                    tile("drop", 18., y + dy, EDGE - 22., 2.);
                }
                for x in [18., EDGE - 6.] {
                    tile("drop", x, y, 2., ROW);
                }
            }
            let color = if node.dim || !self.visible(&node.id) {
                MUTED
            } else {
                INK
            };
            let index = i + side.tree_scroll;
            let depth = node.depth;
            for (level, parent) in tree::ancestors(&node.id).enumerate() {
                let x = 34. + indent(level, node.max_depth);
                let direct = level + 1 == depth;
                let more = last_child.get(parent).is_some_and(|last| *last > index);
                if direct || more {
                    tile("guide", x, y, 1., if more { ROW } else { ROW / 2. });
                }
                if direct {
                    let end = node.icon_x() - if node.folder { 17. } else { 4. };
                    tile("guide", x, y + ROW / 2., (end - x).max(1.), 1.);
                }
            }
            let y = y + 1.;
            let mut image = |x, key: &str| tile(key, x, y + 3., 16., 16.);
            let x = node.icon_x();
            let entity = s.read(&node.id);
            let kind = self.kind(&node.id, entity.as_ref());
            image(x, &format!("{kind:?}"));
            let mut end = EYE;
            if let Some(e) = entity {
                let mut badge = |key: &str, reason: &dyn Fn() -> String| {
                    end -= 22.;
                    image(end + 3., key);
                    if side.cursor.is_some_and(|p| {
                        (end..end + 22.).contains(&p.x) && (y - 1.0..y - 1. + ROW).contains(&p.y)
                    }) {
                        tip = Some((y - 1., reason()));
                    }
                };
                if let Some(prefab) = &e.prefab {
                    if let Some(child) = &prefab.child {
                        badge(
                            if self.protected_child(s, &node.id) {
                                "owner"
                            } else {
                                "editable"
                            },
                            &|| format!("Owner {} · {child}", prefab.file.display()),
                        );
                    } else {
                        badge("Prefab", &|| format!("Copy {}", prefab.file.display()));
                    }
                }
                if self.accept.is_some_and(|accept| !accept(&e)) {
                    badge("warning", &|| {
                        self.rejection_reason
                            .map_or_else(|| "Host rejected entity".into(), |why| why(&e))
                    });
                }
            }
            image(
                EYE + 4.,
                if self.visible(&node.id) {
                    "eye"
                } else {
                    "hidden"
                },
            );
            image(
                LOCK + 4.,
                if self.locked.contains(&node.id) {
                    "locked"
                } else {
                    "open"
                },
            );
            if node.folder && side.query.trim().is_empty() {
                image(
                    x - 20.,
                    if side.query.trim().is_empty() && side.closed.contains(&node.id) {
                        "right"
                    } else {
                        "down"
                    },
                );
            }
            let x = x + 21.;

            let title = if let Some((id, path)) = &self.rename
                && id == &node.id
            {
                format!("{}_", tail(path, end - x - 12.))
            } else {
                let text = node.id.rsplit('/').next().unwrap();
                let mut width = 0.;
                let mut title = String::new();
                for c in text.chars() {
                    width += glyph_width(c);
                    if width > end - x - 3. {
                        title.pop();
                        title.push('…');
                        break;
                    }
                    title.push(c);
                }
                title
            };
            label(x, y, title, color);
        }
        if let Some((x, y)) = side.drop_line {
            tile("drop", x, y - 1., EDGE - 6. - x, 2.);
            tile("drop", x - 2., y - 3., 6., 6.);
        }
        label(
            30.,
            28.,
            side.future.as_ref().map_or_else(
                || {
                    if !side.query.trim().is_empty() {
                        match nodes.iter().filter(|n| !n.dim).count() {
                            1 => "1 match".into(),
                            n => format!("{n} matches"),
                        }
                    } else {
                        format!("HIERARCHY    /    {}", self.selection().count())
                    }
                },
                |path| format!("+ {}", tail(path, 216.)),
            ),
            ACCENT,
        );
        if let Some(paste) = &self.branches.preview {
            let y = split - reserve + 2.;
            let visible = preview_count(size.y, paste.lines.len());
            let start = paste.offset.min(paste.lines.len() - visible);
            tile("field", 18., y, EDGE - 22., reserve - 14.);
            for (i, line) in paste.lines.iter().skip(start).take(visible).enumerate() {
                label(28., y + 2. + i as f32 * ROW, line.clone(), ACCENT);
            }
            let hint = if visible == paste.lines.len() {
                "Enter paste    Esc cancel".to_owned()
            } else {
                format!(
                    "Up/Down {}–{}/{}    Enter / Esc",
                    start + 1,
                    start + visible,
                    paste.lines.len()
                )
            };
            label(28., y + visible as f32 * ROW + 2., hint, INK);
        }
        if side.target.as_deref() == Some("") {
            label(
                42.,
                TOP + nodes.len().saturating_sub(side.tree_scroll) as f32 * ROW,
                "Move to root".into(),
                ACCENT,
            );
        }
        label(30., split + 14., "PLACEMENT".into(), ACCENT);
        for (i, (name, _)) in self
            .palette
            .iter()
            .enumerate()
            .skip(side.palette_scroll)
            .take(tiles)
        {
            let y = palette.min.y + (i - side.palette_scroll) as f32 * TILE;
            let armed = self.placing == Some(i);
            if let Some(key) = side.thumbnails.get(name) {
                frame
                    .images
                    .push((Rect::new(Vec2::new(30., y), Vec2::splat(48.)), key.clone()));
            } else {
                label(43., y + 12., "+".into(), ACCENT)
            }
            label(
                88.,
                y + 12.,
                if armed {
                    "Click surface".into()
                } else {
                    name.chars().take(16).collect()
                },
                if armed { ACCENT } else { INK },
            );
        }
        if let Some(path) = &side.future
            && tail(path, 216.) != *path
        {
            tip = Some((split - ROW, format!("Drop at {path}")));
        }
        if let Some((row, tip)) = tip {
            let mut lines = vec![String::new()];
            let mut width = 0.;
            for c in tip.chars() {
                if c == '\n' || width + glyph_width(c) > EDGE - 56. {
                    lines.push(String::new());
                    width = 0.;
                }
                if !c.is_control() {
                    lines.last_mut().unwrap().push(c);
                    width += glyph_width(c);
                }
            }
            let height = lines.len() as f32 * ROW;
            let top = if row + ROW + height < split - 10. {
                row + ROW
            } else {
                (row - height).max(18.)
            };
            frame
                .labels
                .retain(|(p, _, _)| p.y < top || p.y >= top + height);
            frame.images.push((
                Rect::new(Vec2::new(18., top), Vec2::new(EDGE - 22., height)),
                "editor/tree/field".into(),
            ));
            for (i, line) in lines.into_iter().enumerate() {
                frame.labels.push((
                    Vec2::new(28., top + 1. + i as f32 * ROW),
                    line,
                    [1., 0.8, 0.4, 1.],
                ));
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(started) = started {
            eprintln!(
                "amper:sidebar {:.3}ms rows={} labels={}",
                started.elapsed().as_secs_f64() * 1000.,
                nodes.len(),
                frame.labels.len()
            );
        }
        frame
    }
    pub(super) fn scroll_side(&mut self, y: f32, height: f32, wheel: f32) {
        if let Some(paste) = &mut self.branches.preview {
            if wheel != 0. {
                let visible = preview_count(height, paste.lines.len());
                paste.offset = paste
                    .offset
                    .saturating_add_signed(-wheel.signum() as isize)
                    .min(paste.lines.len() - visible);
            }
            return;
        }
        if self.sidebar.menu {
            if wheel != 0. {
                let visible = self.sidebar.menu_page(height).len();
                self.sidebar.menu_cursor = None;
                self.sidebar.menu_offset = self
                    .sidebar
                    .menu_offset
                    .saturating_add_signed(-wheel.signum() as isize)
                    .min(MENU.len() - visible);
            }
            return;
        }
        let offset = if y < height * 0.59 {
            &mut self.sidebar.tree_scroll
        } else {
            &mut self.sidebar.palette_scroll
        };
        if wheel != 0. {
            *offset = offset.saturating_add_signed(-wheel.signum() as isize)
        }
    }
}

#[test]
fn collapse_search_select_and_frame() {
    let mut scene = JsonScene::new(
        Default::default(),
        [
            ("A/B".into(), Entity::default()),
            ("A/C".into(), Entity::default()),
        ]
        .into(),
    );
    let mut e = Editor::default();
    let size = Vec2::new(1280., 720.);
    e.sidebar(&scene, size, Some(Vec2::new(30., 100.)), 0.);
    assert_eq!(e.nodes(&scene).len(), 1);
    scene
        .entities
        .entry("A".into())
        .or_default()
        .transform
        .translation
        .x = 5.;
    scene.entities.get_mut("A/B").unwrap().local = true;
    e.sidebar.query = "b".into();
    assert_eq!(e.nodes(&scene).len(), 2);
    for now in [1., 1.2] {
        e.sidebar(&scene, size, Some(Vec2::new(60., 128.)), now);
    }
    assert_eq!(e.selected.as_deref(), Some("A/B"));
    assert_eq!(e.frame_request, Some(scene.entities["A"].transform));
    e.palette.push(("sample".into(), Entity::default()));
    let frame = e.sidebar(&scene, size, Some(Vec2::new(80., 480.)), 2.);
    assert_eq!(e.placing, Some(0));
    assert!(
        frame
            .images
            .iter()
            .all(|(_, k)| k.starts_with("editor/tree/"))
    );
}

#[test]
fn finds_art_output_and_falls_back() {
    let pixels = thumbnail(|file| {
        (file == "review/draft.png")
            .then(|| include_bytes!("../../../../tests/art/bobbin/reference.png").to_vec())
    })
    .unwrap();
    assert_eq!(pixels.len(), 48 * 48 * 4);
    assert!(thumbnail(|_| None).is_none());
}

#[test]
fn subtree_order_recent_selection_and_scroll() {
    let mut e = Editor::default();
    let scene = JsonScene::new(
        Default::default(),
        ["a", "a-2", "a/child"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let nodes = e.nodes(&scene);
    assert_eq!(nodes[1].id, "a/child");
    e.shift = true;
    for id in ["z", "a", "m"] {
        e.choose(Some(id.into()))
    }
    e.shift = false;
    e.ctrl = true;
    e.choose(Some("m".into()));
    assert_eq!(e.selected.as_deref(), Some("a"));
    e.scroll_side(100., 720., -1.);
    e.scroll_side(500., 720., -1.);
    assert_eq!((e.sidebar.tree_scroll, e.sidebar.palette_scroll), (1, 1));
}
struct Press {
    id: String,
    start: Vec2,
    moving: bool,
    collapse: bool,
    toggle: bool,
}
impl Sidebar {
    pub(super) fn cancel(&mut self) {
        self.menu = false;
        self.caret = None;
        self.range_base = None;
        self.press = None;
        self.expand_at = None;
        self.scroll_at = 0.;
        self.target = None;
        self.drop_line = None;
        self.last = None;
    }
    pub(super) fn dragging(&self) -> bool {
        self.press.as_ref().is_some_and(|p| p.moving)
    }
}
impl Editor {
    // Include session flags in the same path mapping as the selection.
    fn with_paths<T>(
        &mut self,
        f: impl FnOnce(&mut History, &mut dyn Iterator<Item = &mut String>) -> T,
    ) -> T {
        self.sidebar.range_base = None;
        let mut editable: Vec<_> = std::mem::take(&mut self.sidebar.editable)
            .into_iter()
            .collect();
        let mut offsets: Vec<_> = std::mem::take(&mut self.inspector.offsets)
            .into_iter()
            .collect();
        let mut hidden: Vec<_> = std::mem::take(&mut self.hidden).into_iter().collect();
        let mut locked: Vec<_> = std::mem::take(&mut self.locked).into_iter().collect();
        let mut closed: Vec<_> = std::mem::take(&mut self.sidebar.closed)
            .into_iter()
            .collect();
        let result = f(
            &mut self.history,
            &mut self
                .selected
                .iter_mut()
                .chain(&mut self.others)
                .chain(&mut self.inspector.visits)
                .chain(&mut self.inspector.displayed)
                .chain(offsets.iter_mut().map(|(id, _)| id))
                .chain(&mut hidden)
                .chain(&mut editable)
                .chain(&mut locked)
                .chain(&mut closed)
                .chain(&mut self.sidebar.anchor)
                .chain(&mut self.sidebar.caret),
        );
        self.inspector.offsets.extend(offsets);
        self.hidden.extend(hidden);
        self.sidebar.editable.extend(editable);
        self.locked.extend(locked);
        self.sidebar.closed.extend(closed);
        result
    }
    pub(super) fn follow_selection(&mut self, s: &dyn SceneAdapter) {
        self.sidebar.range_base = None;
        self.sidebar.caret = None;
        let Some(id) = self.selected.as_ref().filter(|id| exists(s, id)) else {
            return;
        };
        let retain = !self.sidebar.query.is_empty() && self.nodes(s).iter().any(|n| n.id == *id);
        let query = std::mem::take(&mut self.sidebar.query);
        self.reveal_pick();
        if retain {
            self.sidebar.query = query;
        }
    }
    pub(super) fn tree_history(&mut self, s: &mut dyn SceneAdapter, redo: bool) -> io::Result<()> {
        let created = if redo {
            self.history.redo_roots().to_vec()
        } else {
            Vec::new()
        };
        self.with_paths(|history, ids| {
            if redo {
                history.redo_selected(s, ids)
            } else {
                history.undo_selected(s, ids)
            }
        })?;
        self.invalidate_editor_drafts();
        if !created.is_empty() {
            self.select_many(created);
        }
        self.follow_selection(s);
        Ok(())
    }
    pub(super) fn remap_tree(&mut self, moves: &[(String, String)]) {
        if moves.is_empty() {
            return;
        }
        self.with_paths(|_, ids| {
            for id in ids {
                if let Some((from, to)) = moves.iter().find(|(from, _)| tree::within(id, from)) {
                    amper_edit::selection::remap(std::iter::once(id), from, to);
                }
            }
        });
        if let Some(id) = &self.selected {
            self.sidebar.reveal(id);
        }
    }
    pub(super) fn drag_hover(&mut self, size: Vec2, cursor: Option<Vec2>, now: f64) {
        let side = &mut self.sidebar;
        let Some(p) = cursor.filter(|p| side.dragging() && over_tree(*p, size) && p.y >= TOP)
        else {
            side.expand_at = None;
            side.scroll_at = 0.;
            return;
        };
        let rows = ((size.y * 0.59 - TOP - 14.) / ROW).floor();
        if now >= side.scroll_at && (p.y < TOP + 12. || p.y > TOP + rows * ROW - 12.) {
            side.tree_scroll =
                side.tree_scroll
                    .saturating_add_signed(if p.y < TOP + 12. { -1 } else { 1 });
            side.scroll_at = now + 0.12;
        }
        let Some(id) = side.target.as_ref().filter(|id| side.closed.contains(*id)) else {
            side.expand_at = None;
            return;
        };
        if let Some((prior, deadline)) = &side.expand_at
            && prior == id
        {
            if now >= *deadline {
                side.closed.remove(id);
                side.expand_at = None;
            }
        } else {
            side.expand_at = Some((id.clone(), now + 0.55));
        }
    }
    pub(super) fn tree_drag(
        &mut self,
        s: &mut dyn SceneAdapter,
        size: Vec2,
        cursor: Option<Vec2>,
        held: bool,
    ) {
        self.sidebar.target = None;
        self.sidebar.drop_line = None;
        let Some(mut press) = self.sidebar.press.take() else {
            return;
        };
        if cursor.is_some_and(|p| p.distance(press.start) > 4.) {
            press.moving = true;
        }
        if press.moving {
            self.sidebar.last = None;
            if let Some(p) = cursor.filter(|p| over_tree(*p, size) && p.y >= TOP) {
                let layout = self.tree_layout(s);
                let nodes = &layout.nodes;
                let row = ((p.y - TOP) / ROW) as usize;
                let count = ((sidebar_split(size) - TOP - 14.) / ROW) as usize;
                if row >= count {
                    if held {
                        self.sidebar.press = Some(press);
                    }
                    return;
                }
                let index = row + self.sidebar.tree_scroll;
                let node = nodes.get(index);
                let y = TOP + row as f32 * ROW;
                let edge = if p.y < y + ROW * 0.25 {
                    Some(y)
                } else if p.y >= y + ROW * 0.75 {
                    Some(y + ROW)
                } else {
                    None
                };
                let line = node.zip(edge).map(|(n, edge_y)| {
                    let descendants = if edge_y > y {
                        nodes[index + 1..]
                            .iter()
                            .take_while(|child| tree::within(&child.id, &n.id))
                            .count()
                    } else {
                        0
                    };
                    (
                        n.icon_x(),
                        (edge_y + descendants as f32 * ROW).min(TOP + count as f32 * ROW),
                    )
                });
                let target = node.and_then(|n| {
                    if line.is_some() {
                        n.id.rsplit_once('/').map(|(parent, _)| parent)
                    } else {
                        Some(n.id.as_str())
                    }
                });
                let selection: Vec<_> = if self.selected(&press.id) {
                    self.selection().cloned().collect()
                } else {
                    vec![press.id.clone()]
                };
                if !node.is_some_and(|n| selection.iter().any(|root| tree::within(&n.id, root))) {
                    if held {
                        if line.is_some() {
                            self.sidebar.drop_line = line;
                        } else {
                            self.sidebar.target = Some(target.unwrap_or_default().into());
                        }
                    } else {
                        if let Err(error) = selection
                            .iter()
                            .try_for_each(|id| Self::require_structure(s, id))
                        {
                            self.status = error.to_string();
                            return;
                        }
                        let result = if let Some((n, edge_y)) = node.zip(edge) {
                            tree::order::insert(s, &mut self.history, &selection, &n.id, edge_y > y)
                        } else {
                            tree::move_selection(s, &mut self.history, &selection, target)
                        };
                        match result {
                            Ok(moves) => self.remap_tree(&moves),
                            Err(err) => self.status = err.to_string(),
                        }
                    }
                }
            }
        } else if !held && press.collapse {
            self.sidebar.caret = None;
            self.sidebar.range_base = None;
            self.update_selection(|selection, _| {
                selection.ctrl = press.toggle;
                selection.shift = false;
                selection.choose(Some(press.id.clone()));
            });
            self.sidebar.anchor = self.selected.clone();
        }
        if held {
            self.sidebar.press = Some(press);
        }
    }
}

#[test]
fn drag_selected_branches_and_undo() {
    let mut scene = JsonScene::new(
        Default::default(),
        ["a", "a/b", "c", "d"]
            .into_iter()
            .map(|id| (id.into(), Entity::default()))
            .collect(),
    );
    let mut e = Editor {
        active: true,
        ..Default::default()
    };
    e.choose(Some("a".into()));
    e.shift = true;
    e.choose(Some("c".into()));
    e.shift = false;
    e.inspector.visits.push("a/b".into());
    e.inspector.offsets.insert("a/b".into(), 4);
    e.hidden.insert("a/b".into());
    e.locked.insert("c".into());
    let size = Vec2::new(1280., 720.);
    e.sidebar(&scene, size, Some(Vec2::new(90., 100.)), 0.);
    let target = Some(Vec2::new(90., 178.));
    e.tree_drag(&mut scene, size, target, true);
    assert_eq!(e.sidebar.target.as_deref(), Some("d"));
    e.tree_drag(&mut scene, size, target, false);
    assert_eq!(scene.ids(), ["d", "d/a", "d/a/b", "d/c"]);
    assert_eq!(e.inspector.visits, ["d/a/b"]);
    assert_eq!(e.inspector.offsets["d/a/b"], 4);
    assert!(!e.visible("d/a/b"));
    assert!(e.locked.contains("d/c"));
    e.tree_history(&mut scene, false).unwrap();
    assert_eq!(scene.ids(), ["a", "a/b", "c", "d"]);
    assert_eq!(e.selection().collect::<Vec<_>>(), ["a", "c"]);
    assert_eq!(e.inspector.visits, ["a/b"]);
    assert_eq!(e.inspector.offsets["a/b"], 4);
    assert!(!e.visible("a/b"));
    assert!(e.locked.contains("c"));
}

#[test]
fn row_controls_rename_and_root_drop() {
    let mut scene = JsonScene::new(
        Default::default(),
        [
            ("room/box".into(), Entity::default()),
            ("box".into(), Entity::default()),
        ]
        .into(),
    );
    let mut e = Editor {
        active: true,
        ..Default::default()
    };
    let size = Vec2::new(1280., 720.);
    for (x, y, now) in [
        (EYE + 8., 130., 0.),
        (LOCK + 8., 160., 1.),
        (95., 160., 2.),
        (95., 160., 2.2),
    ] {
        let point = Some(Vec2::new(x, y));
        e.sidebar(&scene, size, point, now);
        if let Some(id) = e.sidebar.visibility.take() {
            e.set_visibility(&mut scene, &id).unwrap();
        }
        e.tree_drag(&mut scene, size, point, false);
    }
    assert!(!e.visible("room/box"));
    assert!(e.locked.contains("room/box"));
    assert_eq!(e.rename.as_ref().unwrap().0, "room/box");
    e.cancel();
    e.sidebar(&scene, size, Some(Vec2::new(95., 160.)), 4.);
    e.tree_drag(&mut scene, size, Some(Vec2::new(95., 280.)), false);
    assert_eq!(scene.ids(), ["box", "box_2"]);
    assert!(e.visible("box_2"));
    assert!(e.locked.contains("box_2"));
}

#[test]
fn prefab_and_rejection_badges_share_a_row() {
    let entity = Entity {
        prefab: Some(Prefab {
            source_axes: Default::default(),
            child: None,
            file: "lamp.json".into(),
            base: Box::default(),
        }),
        ..Default::default()
    };
    let scene = JsonScene::new(Default::default(), [("lamp".into(), entity)].into());
    let mut editor = Editor {
        accept: Some(|_| false),
        rejection_reason: Some(|_| "Missing mesh".into()),
        ..Default::default()
    };
    editor.sidebar.cursor = Some(Vec2::new(EYE - 30., TOP + 10.));
    let frame = editor.sidebar(
        &scene,
        Vec2::new(1200., 800.),
        Some(Vec2::new(EYE - 10., TOP + 10.)),
        0.,
    );
    assert!(
        frame
            .labels
            .iter()
            .any(|(_, label, _)| label == "Missing mesh")
    );
    assert_eq!(editor.sidebar.copy_path.as_deref(), Some("lamp.json"));
}

use winit::keyboard::KeyCode;
#[derive(Clone, Copy)]
enum Command {
    Terrain,
    Shortcut(KeyCode),
    Sibling,
    Root,
    Save,
    Local,
    Source,
    Editable,
    Path,
    Fold(bool),
}
const MENU: [(&str, Command); 19] = [
    ("Add child    Ctrl+N", Command::Shortcut(KeyCode::KeyN)),
    ("Rename    F2", Command::Shortcut(KeyCode::F2)),
    ("Duplicate    Ctrl+D", Command::Shortcut(KeyCode::KeyD)),
    ("Copy    Ctrl+C", Command::Shortcut(KeyCode::KeyC)),
    ("Cut    Ctrl+X", Command::Shortcut(KeyCode::KeyX)),
    ("Paste child    Ctrl+V", Command::Shortcut(KeyCode::KeyV)),
    ("Paste sibling    Ctrl+Shift+V", Command::Sibling),
    ("Delete", Command::Shortcut(KeyCode::Delete)),
    ("Move up    Ctrl+Up", Command::Shortcut(KeyCode::ArrowUp)),
    (
        "Move down    Ctrl+Down",
        Command::Shortcut(KeyCode::ArrowDown),
    ),
    ("Make root", Command::Root),
    ("Export and link prefab", Command::Save),
    ("Inspect prefab source", Command::Source),
    ("Make Local", Command::Local),
    ("Editable Children", Command::Editable),
    ("Copy path", Command::Path),
    ("Expand all", Command::Fold(false)),
    ("Collapse all", Command::Fold(true)),
    ("Add Terrain", Command::Terrain),
];
impl Sidebar {
    fn menu_page(&self, height: f32) -> std::ops::Range<usize> {
        let slots = (((height * 0.59).floor() - 14. - TOP) / ROW) as usize;
        let visible = if slots >= MENU.len() {
            MENU.len()
        } else {
            slots.saturating_sub(1).max(1)
        };
        let first = self.menu_offset.min(MENU.len() - visible);
        first..first + visible
    }
    fn menu_action(&mut self, height: f32, row: usize) -> Option<Command> {
        let page = self.menu_page(height);
        if row == page.len() && page.len() < MENU.len() {
            self.menu = true;
            self.menu_offset = if page.end == MENU.len() {
                0
            } else {
                page.end.min(MENU.len() - page.len())
            };
            return None;
        }
        MENU[page].get(row).map(|entry| entry.1)
    }
}
impl Editor {
    pub(super) fn eligible_shortcut(
        &mut self,
        s: &dyn SceneAdapter,
        cx: &mut PresentCx<'_>,
        key: KeyCode,
        ctrl: bool,
    ) -> bool {
        use KeyCode::*;
        let command = match key {
            KeyV if ctrl => {
                self.refresh_paste(cx);
                if self.shift {
                    Command::Sibling
                } else {
                    Command::Shortcut(KeyV)
                }
            }
            KeyN | KeyC | KeyX if ctrl => Command::Shortcut(key),
            F2 | KeyD | Delete => Command::Shortcut(key),
            _ => return true,
        };
        self.menu_enabled(s, command)
    }
    fn menu_enabled(&self, s: &dyn SceneAdapter, command: Command) -> bool {
        if matches!(command, Command::Terrain) {
            return self.terrain_menu;
        }
        if matches!(
            command,
            Command::Shortcut(
                KeyCode::KeyX
                    | KeyCode::KeyC
                    | KeyCode::KeyD
                    | KeyCode::Delete
                    | KeyCode::F2
                    | KeyCode::ArrowUp
                    | KeyCode::ArrowDown
            )
        ) && self
            .branch_roots()
            .iter()
            .any(|id| Self::require_structure(s, id).is_err())
        {
            return false;
        }
        if !self.can_run_local(s, &command) {
            return false;
        }
        let single = self.others.is_empty();
        let valid = self.selected.is_some() && self.selection().all(|id| exists(s, id));
        match command {
            Command::Shortcut(KeyCode::KeyN) => single && (self.selected.is_none() || valid),
            Command::Shortcut(KeyCode::KeyV) => {
                single && self.sidebar.can_paste && (self.selected.is_none() || valid)
            }
            Command::Sibling => single && valid && self.sidebar.can_paste,
            Command::Shortcut(KeyCode::KeyD) => {
                valid
                    && self.accept.is_none_or(|accept| {
                        s.ids()
                            .iter()
                            .filter(|id| self.selection().any(|root| tree::within(id, root)))
                            .all(|id| s.read(id).is_some_and(|e| accept(&e)))
                    })
            }
            Command::Shortcut(KeyCode::F2) | Command::Save | Command::Path => single && valid,
            Command::Shortcut(key @ (KeyCode::ArrowUp | KeyCode::ArrowDown)) => {
                valid
                    && tree::order::step_plan(
                        s,
                        &self.selection().cloned().collect::<Vec<_>>(),
                        key == KeyCode::ArrowDown,
                    )
                    .is_some()
            }
            Command::Root => valid && self.selection().any(|id| id.contains('/')),
            Command::Fold(true) => s.ids().iter().any(|id| id.contains('/')),
            Command::Fold(false) => !self.sidebar.closed.is_empty(),
            _ => valid,
        }
    }
    pub(super) fn check_menu_clipboard(&mut self, cx: &mut PresentCx<'_>) {
        if self.sidebar.menu {
            self.refresh_paste(cx);
        }
    }
    fn refresh_paste(&mut self, cx: &mut PresentCx<'_>) {
        self.sidebar.can_paste = self
            .branch_text(cx)
            .and_then(|text| {
                branches::read_transfer(&text)
                    .ok()
                    .map(|transfer| transfer.doc)
            })
            .is_some_and(|doc| {
                !doc.is_empty()
                    && doc.iter().all(|(id, e)| {
                        id.split('/')
                            .all(|part| !matches!(part.trim(), "" | "." | ".."))
                            && self.accept.is_none_or(|accept| accept(e))
                    })
            });
    }
    pub(super) fn context_menu(&mut self, s: &dyn SceneAdapter, size: Vec2, cursor: Option<Vec2>) {
        self.sidebar.menu = false;
        let Some(p) = cursor.filter(|p| over_tree(*p, size) && p.y >= TOP) else {
            return;
        };
        let layout = self.tree_layout(s);
        let nodes = &layout.nodes;
        if ((p.y - TOP) / ROW).floor() >= (((size.y * 0.59).floor() - TOP - 14.) / ROW).floor() {
            return;
        }
        let Some(node) = nodes.get(self.sidebar.tree_scroll + ((p.y - TOP) / ROW) as usize) else {
            return;
        };
        if self.drag.is_some() || self.scrub.is_some() {
            return;
        }
        self.sidebar.searching = false;
        self.entry = None;
        self.rename = None;
        if !self.selection().any(|id| id == &node.id) {
            self.select_many([node.id.clone()]);
        } else {
            self.cancel();
        }
        self.sidebar.focus = true;
        self.sidebar.menu_cursor = None;
        self.sidebar.menu_offset = 0;
        self.sidebar.menu = true;
    }
    fn focus_menu_target(&mut self, s: &dyn SceneAdapter) -> bool {
        if let Some(id) = self.sidebar.caret.take() {
            if !self.nodes(s).iter().any(|n| n.id == id) {
                return false;
            }
            if !self.selection().any(|selected| selected == &id) {
                self.select_many([id]);
            }
        }
        self.sidebar.focus = true;
        true
    }
    pub(super) fn menu_key(
        &mut self,
        s: &mut dyn SceneAdapter,
        cx: &mut PresentCx<'_>,
        code: KeyCode,
    ) -> io::Result<bool> {
        use KeyCode::*;
        if code == ContextMenu
            && self.tree_keys()
            && self.selected.is_some()
            && !self.editing_text()
            && self.drag.is_none()
            && self.scrub.is_none()
            && !self.sidebar.dragging()
        {
            if !self.focus_menu_target(s) {
                return Ok(true);
            }
            self.sidebar.menu = true;
            self.sidebar.menu_offset = 0;
            self.sidebar.menu_cursor = None;
            self.check_menu_clipboard(cx);
            return Ok(true);
        }
        if !self.sidebar.menu {
            return Ok(false);
        }
        let size = Vec2::new(cx.size[0] as f32, cx.size[1] as f32);
        let page = self.sidebar.menu_page(size.y);
        if matches!(code, ArrowUp | ArrowDown) {
            let down = code == ArrowDown;
            let mut index =
                self.sidebar
                    .menu_cursor
                    .unwrap_or(if down { MENU.len() - 1 } else { 0 });
            for _ in 0..MENU.len() {
                index = (index + if down { 1 } else { MENU.len() - 1 }) % MENU.len();
                if self.menu_enabled(s, MENU[index].1) {
                    self.sidebar.menu_cursor = Some(index);
                    self.sidebar.menu_offset = page
                        .start
                        .min(index)
                        .max((index + 1).saturating_sub(page.len()));
                    break;
                }
            }
        } else if matches!(code, Enter | NumpadEnter)
            && let Some(index) = self.sidebar.menu_cursor
            && page.contains(&index)
        {
            let p = Vec2::new(60., TOP + (index - page.start) as f32 * ROW + ROW / 2.);
            self.menu_press(s, cx, p, size)?;
        }
        Ok(true)
    }
    fn can_run_local(&self, s: &dyn SceneAdapter, command: &Command) -> bool {
        if matches!(command, Command::Editable) {
            return self
                .selected
                .as_deref()
                .and_then(|id| Self::owner_root(s, id))
                .is_some();
        }
        if matches!(command, Command::Save) {
            return self.selected.as_deref().and_then(|id| s.read(id)).is_some();
        }
        !matches!(command, Command::Local | Command::Source)
            || self
                .selected
                .as_deref()
                .and_then(|id| s.read(id))
                .is_some_and(|e| e.prefab.is_some())
    }
    pub(super) fn menu_press(
        &mut self,
        s: &mut dyn SceneAdapter,
        cx: &mut PresentCx<'_>,
        p: Vec2,
        size: Vec2,
    ) -> io::Result<bool> {
        if !std::mem::take(&mut self.sidebar.menu) {
            return Ok(false);
        }
        if !over_tree(p, size) || p.y < TOP {
            return Ok(true);
        }
        let Some(command) = self
            .sidebar
            .menu_action(size.y, ((p.y - TOP) / ROW) as usize)
        else {
            return Ok(true);
        };
        if !self.menu_enabled(s, command) {
            return Ok(true);
        }
        match command {
            Command::Sibling | Command::Shortcut(KeyCode::KeyV) => {
                let text = self.branch_text(cx).ok_or_else(stale)?;
                self.paste_branches(s, &text, matches!(command, Command::Sibling))?;
            }
            Command::Terrain => self.add_terrain = self.terrain_menu,
            Command::Shortcut(key) => self.shortcut(s, cx, KeyStroke::text(key, "", true), true)?,
            Command::Fold(collapse) => {
                self.sidebar.closed.clear();
                if collapse {
                    self.sidebar.query.clear();
                    self.sidebar.closed.extend(
                        s.ids()
                            .iter()
                            .flat_map(|id| tree::ancestors(id).map(str::to_owned)),
                    );
                }
            }
            Command::Root => {
                for id in self.selection() {
                    Self::require_structure(s, id)?;
                }
                let ids = self.selection().cloned().collect::<Vec<_>>();
                let moves = tree::move_selection(s, &mut self.history, &ids, None)?;
                self.remap_tree(&moves);
            }
            Command::Path => cx
                .clipboard
                .copy(self.selected.as_deref().ok_or_else(stale)?),
            Command::Editable => {
                let id = self.selected.as_deref().ok_or_else(stale)?;
                let root = Self::owner_root(s, id).ok_or_else(stale)?;
                toggle(&mut self.sidebar.editable, root);
                self.status = if self.sidebar.editable.contains(root) {
                    "Child overrides enabled"
                } else {
                    "Children read only"
                }
                .into();
            }
            Command::Source => {
                let id = self.selected.clone().ok_or_else(stale)?;
                let link = s.read(&id).and_then(|e| e.prefab).ok_or_else(stale)?;
                let file = s.path().with_file_name(&link.file);
                let (root, children) = tree::read_branch(&file)?;
                let source = match &link.child {
                    Some(child) => children.get(child).ok_or_else(stale)?,
                    None => &root,
                };
                self.select_many([id]);
                self.inspector.source = Some(format!(
                    "Source · Esc to close\n{}\n{}",
                    link.file.display(),
                    serde_json::to_string_pretty(source)?
                ));
                self.status = "Prefab source · read only".into();
            }
            Command::Local => {
                tree::make_local(
                    s,
                    &mut self.history,
                    self.selected.as_deref().ok_or_else(stale)?,
                )?;
                self.status = "Made local".into();
            }
            Command::Save => {
                let name = tree::export_instance(
                    s,
                    &mut self.history,
                    self.selected.as_deref().ok_or_else(stale)?,
                )?;
                self.status = format!("Linked {name}");
            }
        }
        Ok(true)
    }

    pub(super) fn place_branch(
        &mut self,
        s: &mut dyn SceneAdapter,
        root: Entity,
        children: Document,
        origin: Vec3,
    ) -> io::Result<()> {
        let ids = s.ids();
        let name = (1..=ids.len() + 1)
            .map(|i| format!("item-{i:04}"))
            .find(|id| !ids.iter().any(|p| tree::within(p, id)))
            .unwrap();
        let source = root.prefab.as_ref().map(|p| p.file.clone());
        let delta = root.transform.translation - origin;
        let mut items = BTreeMap::from([(name.clone(), Some(root))]);
        for (id, mut child) in children {
            if let Some(file) = &source {
                child.link_child(file.clone(), id.clone());
            }
            if !child.local {
                child.transform.translation += delta;
            }
            items.insert(format!("{name}/{id}"), Some(child));
        }
        if self
            .accept
            .is_some_and(|accept| items.values().flatten().any(|e| !accept(e)))
        {
            return Err(io::Error::other("Incompatible entity"));
        }
        self.history.batch(s, items, false)?;
        self.select_many([name]);
        Ok(())
    }
}

impl Editor {
    pub(super) fn insert_tree(
        &mut self,
        s: &mut dyn SceneAdapter,
        doc: Document,
        roots: &[String],
        selected: Vec<String>,
        after: Option<&str>,
    ) -> io::Result<()> {
        let mut items = BTreeMap::new();
        let destinations: BTreeMap<_, _> =
            roots.iter().map(String::as_str).zip(&selected).collect();
        for (path, mut e) in doc {
            if path.split('/').any(|p| matches!(p.trim(), "" | "." | "..")) {
                return Err(io::Error::other("Invalid clipboard path"));
            }
            let (root, tail) = path
                .split_once('/')
                .map_or((path.as_str(), String::new()), |(r, t)| {
                    (r, format!("/{t}"))
                });
            let dest = destinations.get(root).ok_or_else(stale)?;
            e.sibling_order.truncate(tail.matches('/').count());

            if self.accept.is_some_and(|accept| !accept(&e)) {
                return Err(io::Error::other("Incompatible entity"));
            }
            items.insert(format!("{dest}{tail}"), Some(e));
        }
        if let Some(anchor) = after {
            let placements = selected
                .iter()
                .map(|dest| (anchor.to_owned(), dest.clone()))
                .collect::<Vec<_>>();
            tree::order::stage_after(s, &mut items, &placements)?;
        } else {
            tree::order::stage_append(s, &mut items, &selected)?;
        }
        self.history.create_branches(s, items, &selected)?;
        self.select_many(selected);
        if let Some(id) = &self.selected {
            self.sidebar.reveal(id);
        }
        Ok(())
    }
}
#[test]
fn context_duplicate_and_place_are_atomic() -> io::Result<()> {
    let mut scene = JsonScene::new(
        Default::default(),
        ["a", "a/b", "a/b/c"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut editor = Editor::default();
    editor.context_menu(
        &scene,
        Vec2::new(1200., 800.),
        Some(Vec2::new(120., TOP + ROW + 5.)),
    );
    assert!(editor.sidebar.menu);
    assert_eq!(editor.selected.as_deref(), Some("a/b"));
    let doc = tree::branch(&scene, "a/b")?;
    editor.insert_tree(
        &mut scene,
        doc,
        &["b".into()],
        vec!["a/b_2".into()],
        Some("a/b"),
    )?;
    assert_eq!(scene.entities["a/b_2/c"].transform.translation, Vec3::ZERO);
    editor.tree_history(&mut scene, false)?;
    assert_eq!(scene.ids().len(), 3);
    editor.place_branch(
        &mut scene,
        Entity::default(),
        [("child".into(), Entity::default())].into(),
        Vec3::Y,
    )?;
    assert_eq!(
        scene.entities["item-0001/child"].transform.translation,
        -Vec3::Y
    );
    editor.tree_history(&mut scene, false)?;
    assert_eq!(scene.ids().len(), 3);
    Ok(())
}

#[test]
fn edge_drops_choose_the_parent_and_middle_chooses_the_row() {
    for (offset, destination) in [(2., "b/a"), (22., "b/a"), (12., "b/c/a")] {
        let mut scene = JsonScene::new(
            Default::default(),
            ["a", "b/c"].map(|id| (id.into(), Entity::default())).into(),
        );
        let mut editor = Editor {
            active: true,
            ..Default::default()
        };
        let size = Vec2::new(1200., 800.);
        editor.sidebar(&scene, size, Some(Vec2::new(100., TOP + 10.)), 0.);
        let p = Some(Vec2::new(100., TOP + 2. * ROW + offset));
        editor.tree_drag(&mut scene, size, p, true);
        assert_eq!(editor.sidebar.drop_line.is_some(), offset != 12.);
        editor.tree_drag(&mut scene, size, p, false);
        assert!(scene.read(destination).is_some());
    }
}

#[test]
fn filter_keeps_dimmed_ancestors_and_combines_predicates() {
    let lamp = Entity {
        prefab: Some(Prefab {
            source_axes: Default::default(),
            child: None,
            file: "Kit/Lamp.json".into(),
            base: Box::default(),
        }),
        ..Default::default()
    };
    let scene = JsonScene::new(
        Default::default(),
        [
            ("rig/key".into(), lamp),
            ("rig/fill".into(), Entity::default()),
        ]
        .into(),
    );
    let mut editor = Editor {
        icon_kind: Some(|_, _| IconKind::Light),
        ..Default::default()
    };
    editor.sidebar.closed.insert("rig".into());
    for q in [
        "KEY",
        "prefab:",
        "prefab:lamp type:LIGHT",
        "type:prefab key",
    ] {
        editor.sidebar.query = q.into();
        let nodes = editor.nodes(&scene);
        assert_eq!(nodes.len(), 2);
        assert!(nodes[0].dim && !nodes[1].dim);
        editor.sidebar(
            &scene,
            Vec2::splat(900.),
            Some(Vec2::new(32., TOP + 8.)),
            0.,
        );
        assert!(editor.sidebar.closed.contains("rig"));
        assert_eq!(nodes[1].id, "rig/key");
    }
    editor.sidebar.query = "type:group".into();
    assert!(!editor.nodes(&scene)[0].folder);
}

fn glyph_width(c: char) -> f32 {
    match c {
        'i' | 'l' | 't' | ' ' | '.' | '/' | ':' => 6.,
        'a'..='z' | '0'..='9' if c != 'w' && c != 'm' => 10.5,
        _ => 17.,
    }
}
pub(super) fn tail(text: &str, mut width: f32) -> String {
    let mut start = text.len();
    for (i, c) in text.char_indices().rev() {
        width -= glyph_width(c);
        if width < 0. {
            break;
        }
        start = i;
    }
    text[start..].into()
}

#[test]
fn pick_opens_only_its_ancestors() {
    let mut editor = Editor::default();
    editor.sidebar.closed = ["stage".into(), "stage/set".into(), "rig".into()].into();
    editor.sidebar.query = "rig".into();
    editor.choose(Some("stage/set/block".into()));
    editor.reveal_pick();
    assert_eq!(editor.sidebar.closed, ["rig".into()].into());
    assert!(editor.sidebar.follow && editor.sidebar.query.is_empty());
}

#[test]
fn menu_requires_valid_targets() {
    let scene = JsonScene::new(
        Default::default(),
        [("a/b".into(), Entity::default())].into(),
    );
    let mut e = Editor::default();
    assert!(!e.menu_enabled(&scene, Command::Shortcut(KeyCode::Delete)));
    e.select_many(["a".into()]);
    assert!(!e.menu_enabled(&scene, Command::Root));
    assert!(!e.menu_enabled(&scene, Command::Shortcut(KeyCode::KeyV)));
    e.select_many(["a/b".into()]);
    assert!(e.menu_enabled(&scene, Command::Root));
}

#[test]
fn deep_branches_leave_space_for_names_and_badges() {
    assert!(indent(8, 12) > indent(7, 12) && indent(16, 18) > indent(15, 18));
    assert!(46. + indent(100, 100) + 21. + 44. < EYE);
    let mut e = Entity::default();
    e.components.insert("Light".into(), Component::default());
    assert!(matches!(
        Editor::default().kind("a", Some(&e)),
        IconKind::Light
    ));
}

#[test]
fn range_reverses_over_visible_rows() {
    let scene = JsonScene::new(
        Default::default(),
        ["a", "b/hidden", "c", "d"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut e = Editor::default();
    e.sidebar.closed.insert("b".into());
    let nodes = e.nodes(&scene);
    e.choose_row(&nodes, &nodes[2]);
    e.shift = true;
    e.choose_row(&nodes, &nodes[0]);
    assert_eq!(e.selection().collect::<Vec<_>>(), ["b", "c", "a"]);
    e.navigate(&scene, KeyCode::ArrowDown);
    assert_eq!(e.selection().collect::<Vec<_>>(), ["c", "b"]);
    e.choose_row(&nodes, &nodes[3]);
    assert_eq!(e.selection().collect::<Vec<_>>(), ["c", "d"]);
}

#[test]
fn ctrl_arrows_keep_paths_and_move_whole_branches() -> io::Result<()> {
    let mut scene = JsonScene::new(
        Default::default(),
        ["a", "a/child", "b", "c"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut e = Editor::default();
    e.select_many(["a".into()]);
    e.step_order(&mut scene, true)?;
    assert_eq!(
        e.nodes(&scene)
            .into_iter()
            .map(|n| n.id)
            .collect::<Vec<_>>(),
        ["b", "a", "a/child", "c"]
    );
    assert_eq!(e.selected.as_deref(), Some("a"));
    e.tree_history(&mut scene, false)?;
    assert_eq!(e.nodes(&scene)[0].id, "a");
    Ok(())
}

#[test]
fn context_preserves_selection_and_checks_secondary_targets() {
    let mut scene = JsonScene::new(
        Default::default(),
        ["a", "b", "c"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    scene.entities.get_mut("a").unwrap().opaque.push(1);
    let mut e = Editor {
        accept: Some(|e| e.opaque.is_empty()),
        ..Default::default()
    };
    e.select_many(["a".into(), "b".into()]);
    let size = Vec2::new(1000., 600.);
    e.context_menu(&scene, size, Some(Vec2::new(90., TOP + 10.)));
    assert!(!e.menu_enabled(&scene, Command::Shortcut(KeyCode::KeyD)));
    assert!(!e.menu_enabled(&scene, Command::Path));
    assert!(e.menu_enabled(&scene, Command::Shortcut(KeyCode::Delete)));
    e.cancel();
    assert_eq!(e.selection().collect::<Vec<_>>(), ["a", "b"]);
    e.context_menu(&scene, size, Some(Vec2::new(90., TOP + 2. * ROW + 10.)));
    assert_eq!(e.selection().collect::<Vec<_>>(), ["c"]);
}

#[test]
fn short_menu_scrolls_and_clicks_through_to_last_action() {
    let mut editor = Editor::default();
    editor.sidebar.menu = true;
    let side = &mut editor.sidebar;
    let page = side.menu_page(600.);
    assert!(TOP + (page.len() + 1) as f32 * ROW < 600. * 0.59 - 10.);
    assert!(side.menu_action(600., page.len()).is_none());
    assert!(matches!(
        side.menu_action(600., page.len() - 1),
        Some(Command::Fold(true))
    ));
    assert!(side.menu_action(600., page.len()).is_none());
    assert!(matches!(
        side.menu_action(600., page.len() - 1),
        Some(Command::Terrain)
    ));
    editor.scroll_side(120., 600., 1.);
    assert_eq!(editor.sidebar.tree_scroll, 0);
    assert_eq!(editor.sidebar.menu_page(600.).end, MENU.len() - 1);
    assert!(editor.sidebar.menu_page(900.).len() < MENU.len());
    assert_eq!(editor.sidebar.menu_page(1080.), 0..MENU.len());
}

#[test]
fn folded_anchor_and_additive_range_reversal() {
    let scene = JsonScene::new(
        Default::default(),
        ["a", "b/x", "c", "d", "e"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut e = Editor::default();
    e.select_many(["a".into(), "b/x".into()]);
    e.sidebar.closed.insert("b".into());
    e.shift = true;
    e.ctrl = true;
    e.navigate(&scene, KeyCode::ArrowDown);
    assert_eq!(e.selected.as_deref(), Some("c"));
    let nodes = e.nodes(&scene);
    e.choose_row(&nodes, &nodes[4]);
    e.choose_row(&nodes, &nodes[2]);
    assert_eq!(e.selection().collect::<Vec<_>>(), ["a", "b/x", "b", "c"]);
}

fn preview_count(height: f32, total: usize) -> usize {
    (((height * 0.59 - TOP - 44.) / ROW) as usize)
        .clamp(1, 5)
        .min(total)
}

pub(super) fn preview_lines(paths: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let mut line = if paths.len() > 1 {
            format!("{}. ", index + 1)
        } else {
            String::new()
        };
        let mut width: f32 = line.chars().map(glyph_width).sum();
        for c in path.chars() {
            if width + glyph_width(c) > EDGE - 52. {
                lines.push(line);
                line = "  ".into();
                width = 12.;
            }
            line.push(c);
            width += glyph_width(c);
        }
        lines.push(line);
    }
    lines
}

#[test]
fn preview_preserves_long_paths() {
    let paths = ["very_long_name/".repeat(8), "second".into()];
    let lines = preview_lines(&paths);
    assert!(lines.len() > 5);
    assert_eq!(
        lines.join("").replace(' ', ""),
        format!("1.{}2.second", paths[0])
    );
}

#[test]
fn dragging_scrolls_and_opens_a_fold_after_a_pause() {
    let mut e = Editor::default();
    e.sidebar.press = Some(Press {
        id: "x".into(),
        start: Vec2::ZERO,
        moving: true,
        collapse: false,
        toggle: false,
    });
    e.sidebar.closed.insert("b".into());
    e.sidebar.target = Some("b".into());
    let size = Vec2::new(1200., 600.);
    let p = Some(Vec2::new(100., 150.));
    e.drag_hover(size, p, 1.);
    assert!(e.sidebar.closed.contains("b"));
    e.drag_hover(size, p, 1.6);
    assert!(!e.sidebar.closed.contains("b"));
    e.drag_hover(size, Some(Vec2::new(100., 330.)), 2.);
    assert_eq!(e.sidebar.tree_scroll, 1);
}

#[test]
fn cursor_can_leave_multi_selection_without_replacing_it() {
    let scene = JsonScene::new(
        Default::default(),
        ["a", "b", "c"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut e = Editor::default();
    e.select_many(["a".into(), "b".into()]);
    e.navigate(&scene, KeyCode::ArrowDown);
    assert_eq!(e.selection().collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(e.sidebar.caret.as_deref(), Some("c"));
    e.navigate(&scene, KeyCode::Space);
    assert_eq!(e.selection().collect::<Vec<_>>(), ["c"]);
}

#[test]
fn deferred_toggle_discards_previous_range() {
    let s = JsonScene::new(
        Default::default(),
        ["a", "b", "c", "d", "e"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut e = Editor {
        active: true,
        ..Default::default()
    };
    let mut s = s;
    let nodes = e.nodes(&s);
    e.select_many(["a".into(), "c".into()]);
    e.ctrl = true;
    e.shift = true;
    e.choose_row(&nodes, &nodes[3]);
    e.shift = false;
    let size = Vec2::new(1000., 700.);
    let p = Some(Vec2::new(110., TOP + 10.));
    e.sidebar(&s, size, p, 1.);
    e.tree_drag(&mut s, size, p, false);
    assert!(!e.selected("a"));
    e.shift = true;
    e.choose_row(&nodes, &nodes[4]);
    assert!(!e.selected("a"));
    assert!(e.selected("c") && e.selected("d") && e.selected("e"));
}

#[test]
fn replacement_click_resets_focus_and_menu_resolves_unselected_cursor() {
    let mut s = JsonScene::new(
        Default::default(),
        ["a", "b", "c"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut e = Editor {
        active: true,
        ..Default::default()
    };
    e.select_many(["a".into(), "b".into()]);
    e.navigate(&s, KeyCode::ArrowDown);
    let size = Vec2::new(1000., 700.);
    let p = Some(Vec2::new(110., TOP + 10.));
    e.sidebar(&s, size, p, 1.);
    e.tree_drag(&mut s, size, p, false);
    e.navigate(&s, KeyCode::Space);
    assert_eq!(e.selection().collect::<Vec<_>>(), ["a"]);
    e.select_many(["a".into(), "b".into()]);
    e.navigate(&s, KeyCode::ArrowDown);
    assert!(e.focus_menu_target(&s));
    assert_eq!(e.selection().collect::<Vec<_>>(), ["c"]);
}
#[cfg(not(target_arch = "wasm32"))]
impl Editor {
    /// Preview a unique prefab child path beneath the proposed parent without inserting an
    /// entity.
    ///
    /// # Errors
    ///
    /// Rejects files without a usable JSON or prefab name.
    pub fn preview_parent(
        &mut self,
        s: &dyn SceneAdapter,
        parent: &str,
        file: &Path,
    ) -> io::Result<String> {
        let stem = file
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| {
                let lower = n.to_ascii_lowercase();
                [".prefab.json", ".prefab", ".json"]
                    .into_iter()
                    .find(|ext| lower.ends_with(ext))
                    .map(|ext| &n[..n.len() - ext.len()])
            })
            .filter(|n| !matches!(n.trim(), "" | "." | ".."))
            .ok_or_else(|| io::Error::other("Invalid prefab name"))?;
        let path = tree::available(&s.ids(), Some(parent), stem);
        self.sidebar.target = Some(parent.into());
        self.sidebar.future = Some(path.clone());
        Ok(path)
    }
    pub(super) fn prefab_drop(
        &mut self,
        s: &mut dyn SceneAdapter,
        size: Vec2,
        cursor: Option<Vec2>,
        held: bool,
    ) -> io::Result<()> {
        let Some(file) = self
            .assets
            .drag
            .as_ref()
            .and_then(|e| e.prefab.as_ref())
            .map(|p| p.file.clone())
        else {
            return Ok(());
        };
        self.sidebar.future = None;
        let Some(p) = cursor.filter(|p| over_tree(*p, size) && p.y >= TOP) else {
            return Ok(());
        };
        let row = ((p.y - TOP) / ROW) as usize;
        let count = (((size.y * 0.59).floor() - TOP - 14.) / ROW) as usize;
        if row >= count || self.sidebar.menu || self.chooser.is_some() {
            return Ok(());
        }
        let Some(node) = self
            .tree_layout(s)
            .nodes
            .get(self.sidebar.tree_scroll + row)
            .map(|n| n.id.clone())
        else {
            return Ok(());
        };
        let path = self.preview_parent(s, &node, &file)?;
        if !held {
            self.sidebar.future = None;
            self.assets.drag = None;
            let (mut root, children) = tree::read_branch(&s.path().with_file_name(&file))?;
            root.prefab = Some(Prefab {
                source_axes: Default::default(),
                file: file.clone(),
                base: Box::new(root.clone()),
                child: None,
            });
            let leaf = path.rsplit('/').next().unwrap();
            let mut doc = Document::from([(leaf.to_string(), root)]);
            doc.extend(children.into_iter().map(|(id, mut e)| {
                e.link_child(file.clone(), id.clone());
                (format!("{leaf}/{id}"), e)
            }));
            self.insert_tree(s, doc, &[leaf.to_owned()], vec![path], None)?;
        }
        Ok(())
    }
}
#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn parent_drop_uses_preview_and_one_undo() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("amper-drop-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let mut s = JsonScene::new(dir.join("scene.json"), Document::new());
    for id in ["box", "box/lid", "stage", "stage/box"] {
        s.spawn(id, Entity::default())?;
    }
    let name = tree::save_branch(&s, "box")?;
    for file in ["crate.PREFAB", "crate.json", "crate.Prefab.JSON"] {
        assert_eq!(
            Editor::default().preview_parent(&s, "stage", Path::new(file))?,
            "stage/crate"
        );
    }
    let mut editor = Editor::default();
    editor.assets.drag = Some(Entity::instance(s.path(), name.clone().into())?);
    let size = Vec2::new(1440., 900.);
    editor.prefab_drop(
        &mut s,
        Vec2::new(1440., 267.),
        Some(Vec2::new(110., TOP + 2. * ROW)),
        true,
    )?;
    assert!(editor.sidebar.future.is_none());
    let cursor = Some(Vec2::new(110., TOP + 2.5 * ROW));
    editor.prefab_drop(&mut s, size, cursor, true)?;
    let path = editor.sidebar.future.clone().unwrap();
    assert!(path.starts_with("stage/box") && path != "stage/box");
    editor.prefab_drop(&mut s, size, cursor, false)?;
    assert!(s.read(&path).unwrap().prefab.is_some());
    assert!(s.read(&format!("{path}/lid")).is_some());
    assert_eq!(
        s.read(&format!("{path}/lid"))
            .unwrap()
            .prefab
            .unwrap()
            .child
            .as_deref(),
        Some("lid")
    );
    editor.history.undo(&mut s)?;
    assert_eq!(s.ids().len(), 4);
    std::fs::remove_file(dir.join(name))?;
    std::fs::remove_dir(dir)
}
#[test]
fn component_lock_and_warning_filter() {
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components.insert("Light".into(), Component::new());
    scene.spawn("rig/key", e).unwrap();
    scene.spawn("other", Entity::default()).unwrap();
    let mut editor = Editor {
        accept: Some(|e| !e.components.contains_key("Light")),
        ..Default::default()
    };
    editor.locked.insert("rig".into());
    editor.filter_tree("component:LIGHT locked warning");
    let nodes = editor.nodes(&scene);
    assert_eq!(nodes.len(), 2);
    assert!(nodes[0].dim && !nodes[1].dim);
    editor.sidebar(
        &scene,
        Vec2::splat(900.),
        Some(Vec2::new(32., TOP + 8.)),
        0.,
    );
    assert!(editor.sidebar.closed.is_empty());
    editor.filter_tree("warning:false locked:false");
    assert_eq!(editor.nodes(&scene)[0].id, "other");
}
impl Editor {
    /// Select a readable rejected entity and reveal the offending field when the host identifies
    /// one.
    pub fn focus_warning(&mut self, s: &dyn SceneAdapter, id: &str) {
        let Some(e) = s.read(id) else { return };
        self.select_many([id.into()]);
        self.status = self
            .rejection_reason
            .map_or_else(|| "Host rejected entity".into(), |why| why(&e));
        self.warning_focus = None;
        if let Some((c, k)) = self.rejected_field.and_then(|field| field(&e)) {
            self.inspector.filter.clear();
            self.inspector.changed_only = false;
            self.folded_components.remove(&c);
            for (i, _) in k.match_indices('.') {
                self.groups.insert((c.clone(), k[..i].to_owned()));
            }
            self.warning_focus = Some(Row::Field(c, k));
            self.seek_warning = true;
        }
    }
}
#[test]
fn warning_opens_nested_field() {
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components.entry("Light".into()).or_default().insert(
        "lamp.power".into(),
        Field {
            doc: None,
            kind: "f32".into(),
            range: None,
            value: Value::Number(-1.),
        },
    );
    scene.spawn("key", e).unwrap();
    editor.folded_components.insert("Light".into());
    editor.inspector.filter = "unrelated".into();
    editor.inspector.changed_only = true;
    editor.accept = Some(|_| false);
    editor.rejected_field = Some(|_| Some(("Light".into(), "lamp.power".into())));
    editor.sidebar(
        &scene,
        Vec2::splat(900.),
        Some(Vec2::new(EYE - 11., TOP + 12.)),
        0.,
    );
    let layout = editor.layout(&scene, Mat4::IDENTITY, Vec2::splat(900.), 3);
    assert!(
        layout
            .rows
            .iter()
            .skip(editor.scroll)
            .take(3)
            .any(|(r, _, _)| Some(r) == editor.warning_focus.as_ref())
    );
}

// A session flag permits overrides. Source structure stays under prefab control.
impl Editor {
    fn owner_root<'a>(s: &dyn SceneAdapter, id: &'a str) -> Option<&'a str> {
        let link = s.read(id)?.prefab?;
        if link.child.is_none() {
            return Some(id);
        }
        tree::ancestors(id)
            .filter(|ancestor| {
                s.read(ancestor)
                    .and_then(|e| e.prefab)
                    .is_some_and(|p| p.child.is_none() && p.file == link.file)
            })
            .last()
    }
    pub(super) fn protected_child(&self, s: &dyn SceneAdapter, id: &str) -> bool {
        s.read(id)
            .and_then(|e| e.prefab)
            .is_some_and(|p| p.child.is_some())
            && Self::owner_root(s, id).is_none_or(|owner| !self.sidebar.editable.contains(owner))
    }
    pub(super) fn require_structure(s: &dyn SceneAdapter, id: &str) -> io::Result<()> {
        s.check_structure()?;
        if s.ids().iter().filter(|p| tree::within(p, id)).any(|p| {
            s.read(p)
                .and_then(|e| e.prefab)
                .is_some_and(|link| link.child.is_some())
                && Self::owner_root(s, p).is_none_or(|root| !tree::within(root, id))
        }) {
            return Err(io::Error::other("Make the branch local first"));
        }
        Ok(())
    }
}
#[test]
fn editable_children_only_unlocks_overrides() -> io::Result<()> {
    let mut scene = JsonScene::new(Default::default(), Default::default());
    let root = Entity {
        prefab: Some(Prefab {
            source_axes: Default::default(),
            file: "a.prefab".into(),
            child: None,
            base: Box::default(),
        }),
        ..Default::default()
    };
    let mut child = Entity::default();
    child.link_child("a.prefab".into(), "rig/lamp".into());
    scene.spawn("a", root)?;
    scene.spawn("a/rig/lamp", child)?;
    let mut editor = Editor::default();
    assert!(editor.protected_child(&scene, "a/rig/lamp"));
    editor.sidebar.editable.insert("a".into());
    assert!(!editor.protected_child(&scene, "a/rig/lamp"));
    assert!(Editor::require_structure(&scene, "a/rig").is_err());
    Editor::require_structure(&scene, "a")
}

#[test]
fn duplicate_linked_roots_in_one_step() -> io::Result<()> {
    let mut scene = JsonScene::new(Default::default(), Default::default());
    for id in ["left/box", "right/box"] {
        let root = Entity {
            prefab: Some(Prefab {
                source_axes: Default::default(),
                file: "box.prefab".into(),
                base: Box::default(),
                child: None,
            }),
            ..Default::default()
        };
        let mut child = Entity::default();
        child.link_child("box.prefab".into(), "lid".into());
        scene.spawn(id, root)?;
        scene.spawn(&format!("{id}/lid"), child)?;
    }
    let mut editor = Editor::default();
    editor.select_many(["left/box".into(), "left/box/lid".into(), "right/box".into()]);
    editor.duplicate_branches(&mut scene, Vec3::X)?;
    assert_eq!(scene.ids().len(), 8);
    for id in ["left/box_2", "right/box_2"] {
        let child = scene.read(&format!("{id}/lid")).unwrap();
        assert_eq!(child.prefab.unwrap().child.as_deref(), Some("lid"));
        assert_eq!(child.transform.translation, Vec3::X);
    }
    editor.history.undo(&mut scene)?;
    assert_eq!(scene.ids().len(), 4);
    Ok(())
}

#[test]
fn authored_visibility_survives_save_and_undo() -> io::Result<()> {
    let mut scene = JsonScene::new(
        Default::default(),
        [("stage".into(), Entity::default())].into(),
    );
    let mut editor = Editor::default();
    editor.set_visibility(&mut scene, "stage")?;
    assert!(!editor.visible("stage/box"));
    let saved = JsonScene::parse(Default::default(), &scene.encode()?)?;
    assert!(saved.entities["stage"].hidden);
    editor.tree_history(&mut scene, false)?;
    editor.sync_visibility(&scene);
    assert!(editor.visible("stage/box"));
    Ok(())
}

#[test]
#[allow(clippy::disallowed_methods, reason = "measure editor wall time")]
fn scroll_ten_thousand_rows() {
    let scene = JsonScene::new(
        Default::default(),
        (0..10_000)
            .map(|i| (format!("group{}/item{i}", i / 100), Entity::default()))
            .collect(),
    );
    let mut editor = Editor::default();
    let size = Vec2::new(1280., 720.);
    editor.sidebar(&scene, size, None, 0.);
    let start = std::time::Instant::now();
    for i in 1..=30 {
        editor.sidebar.tree_scroll = i * 300;
        let frame = editor.sidebar(&scene, size, None, i as f64);
        assert!((1..100).contains(&frame.labels.len()));
    }
    eprintln!("10k sidebar per frame {:?}", start.elapsed() / 30);
}

#[test]
fn layout_invalidates_on_rank_filter_collapse_and_scene_replacement() {
    let mut scene = JsonScene::new(
        Default::default(),
        [
            ("a/b".into(), Entity::default()),
            ("c".into(), Entity::default()),
        ]
        .into(),
    );
    let mut editor = Editor::default();
    let first = editor.tree_layout(&scene);
    assert!(std::sync::Arc::ptr_eq(&first, &editor.tree_layout(&scene)));
    scene.entities.get_mut("c").unwrap().sibling_order = vec![-1];
    assert_eq!(editor.tree_layout(&scene).nodes[0].id, "c");
    editor.sidebar.closed.insert("a".into());
    assert_eq!(editor.tree_layout(&scene).nodes.len(), 2);
    editor.filter_tree("b");
    assert_eq!(editor.tree_layout(&scene).nodes[1].id, "a/b");
    editor.filter_tree("");
    let empty = JsonScene::new(Default::default(), Default::default());
    assert!(editor.tree_layout(&empty).nodes.is_empty());
}
