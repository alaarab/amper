//! TileMap bottom dock. History stores only cells touched by a gesture.
use super::*;
mod physics;
pub(super) mod scene;
mod tileset;
mod viewport2d;
use amper_2d::tilemap::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};
const TOOLS: [&str; 9] = [
    "Paint", "Line", "Rect", "Bucket", "Pick", "Erase", "Terrain", "Copy", "Stamp",
];
#[derive(Default)]
struct Patch {
    guides: Option<Vec<(usize, f32)>>,
    physics: Option<(usize, Option<physics::Fixture>)>,
    created: Option<(Id, Id, Option<Tile>)>,
    definition: Option<tileset::Change>,
    node: Option<usize>,
    transform: Option<amper_2d::Transform2D>,
    clipboard: Option<Vec<(Cell, Id)>>,
    clipboard_paths: BTreeMap<Cell, u8>,
    layer: usize,
    cells: BTreeMap<Cell, Option<Id>>,
    links: BTreeMap<Cell, Option<u8>>,
}
struct Tiles {
    draft: Draft,
    physics: physics::Preview,
    nodes: scene::Nodes,
    shared: Option<scene::Shared>,
    scene_atlas: Option<Atlas>,
    atlases: BTreeMap<Id, Atlas>,
    clock: std::time::Instant,
    path: PathBuf,
    source: String,
    map: TileMap,
    layer: usize,
    id: Id,
    tool: usize,
    start: Option<Cell>,
    origin: Cell,
    keyboard_cursor: bool,
    pointer: Option<Vec2>,
    anchor: Option<Cell>,
    last: Cell,
    view: viewport2d::View,
    edit: tileset::Edit,
    pending: Patch,
    undo: Vec<Patch>,
    redo: Vec<Patch>,
    dirty: bool,
    map_changed: bool,
    status: String,
    pattern: Vec<(Cell, Id)>,
    path_mode: bool,
    random: bool,
    seed: u32,
    route: BTreeMap<Cell, u8>,
    terrain: usize,
}
pub(super) fn open(path: PathBuf, editing: bool) -> Result<Panel, Error> {
    let mut tiles = load(path)?;
    tiles.edit.open = editing;
    Ok(Box::new(tiles))
}
fn load(path: PathBuf) -> Result<Tiles, Error> {
    let source = std::fs::read_to_string(&path)?;
    let map: TileMap = serde_json::from_str(&source)?;
    map.validate()?;
    if map.layers.is_empty() {
        return Err("TileMap needs a layer".into());
    }
    if map.set.tiles.is_empty() {
        return Err("TileSet needs a tile".into());
    }
    make(path, source, map)
}
fn make(path: PathBuf, source: String, map: TileMap) -> Result<Tiles, Error> {
    let id = map.set.tiles.keys().next().copied().unwrap_or_default();
    let pattern = map
        .patterns
        .get("Clipboard")
        .or_else(|| map.patterns.values().next())
        .cloned()
        .unwrap_or_default();
    let mut atlases = BTreeMap::new();
    for (&key, name) in &map.set.atlases {
        atlases.insert(key, Atlas::read(path.parent().unwrap().join(name))?);
    }
    for (id, tile) in &map.set.tiles {
        let atlas = &atlases[&tile.atlas];
        if tile
            .regions()
            .any(|[x, y, w, h]| x + w > atlas.width || y + h > atlas.height)
        {
            return Err(format!("Tile {id} lies outside its atlas").into());
        }
    }
    Ok(Tiles {
        draft: Draft::default(),
        physics: Default::default(),
        nodes: Default::default(),
        shared: None,
        scene_atlas: None,
        atlases,
        clock: std::time::Instant::now(),
        path,
        source,
        id,
        pattern,
        path_mode: false,
        random: false,
        seed: 1,
        route: Default::default(),
        layer: 0,
        tool: 0,
        start: None,
        origin: [0; 2],
        keyboard_cursor: false,
        pointer: None,
        anchor: None,
        last: [0; 2],
        edit: Default::default(),
        view: viewport2d::View::new(&map),
        map,
        pending: Patch::default(),
        undo: vec![],
        redo: vec![],
        dirty: false,
        map_changed: false,
        status: String::new(),
        terrain: 0,
    })
}
fn bounded(a: Cell, b: Cell) -> bool {
    (u64::from(a[0].abs_diff(b[0])) + 1).saturating_mul(u64::from(a[1].abs_diff(b[1])) + 1) <= 65536
}
fn line(a: Cell, b: Cell, grid: &Grid) -> Vec<Cell> {
    let [x, y] = a;
    let [dx, dy] = [
        i64::from(b[0]) - i64::from(x),
        i64::from(b[1]) - i64::from(y),
    ];
    let mut n = dx.abs().max(dy.abs()).max(1);
    if matches!(grid, Grid::Hex) {
        n = n.max((dx + dy).abs())
    }
    if n > 65535 {
        return vec![];
    }
    let a = Vec2::from_array(grid.center(a));
    let b = Vec2::from_array(grid.center(b));
    (0..=n)
        .map(|i| grid.pick(a.lerp(b, i as f32 / n as f32).to_array()))
        .collect()
}
impl Tiles {
    fn save(&mut self) -> std::io::Result<()> {
        if self.start.is_some() || self.view.dragging() || self.physics.drag.is_some() {
            return Err(std::io::Error::other("Finish the gesture before saving"));
        }

        if self.map_changed
            && !self.source.is_empty()
            && std::fs::read_to_string(&self.path)? != self.source
        {
            return Err(std::io::Error::other("File changed on disk"));
        }
        if let Some(nodes) = &self.shared {
            nodes.borrow_mut().save()?;
        } else {
            self.nodes.save()?;
        }
        if self.source.is_empty() || !self.map_changed {
            self.dirty = false;
            return Ok(());
        }
        if std::fs::read_to_string(&self.path)? != self.source {
            return Err(std::io::Error::other("File changed on disk"));
        }
        let s = serde_json::to_string_pretty(&self.map)? + "\n";
        let tmp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        std::fs::write(tmp.path(), &s)?;
        tmp.persist(&self.path)?;
        self.source = s;
        self.map_changed = false;
        self.dirty = false;
        Ok(())
    }
    fn history(&mut self, redo: bool) {
        if self.physics.drag.is_some() || self.view.dragging() || self.start.is_some() {
            return;
        }
        let Some(mut patch) = (if redo { &mut self.redo } else { &mut self.undo }).pop() else {
            return;
        };
        if let Some(old) = &mut patch.clipboard {
            std::mem::swap(&mut patch.clipboard_paths, &mut self.map.clipboard_paths);
            self.pattern = std::mem::replace(
                old,
                self.map
                    .patterns
                    .get("Clipboard")
                    .cloned()
                    .unwrap_or_default(),
            );
            self.store_pattern();
        }
        if let Some((id, prev, slot)) = &mut patch.created {
            if let Some(tile) = slot.take() {
                self.map.set.tiles.insert(*id, tile);
                self.id = *id;
            } else {
                *slot = self.map.set.tiles.remove(id);
                self.id = *prev;
            }
            self.edit = Default::default();
            self.edit.open = true;
        }
        if let Some(change) = &mut patch.definition {
            change.swap(self);
        }
        self.draft = Draft::default();
        self.nodes.selected = patch.node;
        self.physics.reset();
        if let Some((i, state)) = &mut patch.physics {
            self.nodes.selected = Some(*i);
            self.nodes.items[*i].fixture_changed = true;
            std::mem::swap(state, &mut self.nodes.items[*i].fixture);
        }
        if let Some(old) = &mut patch.guides {
            std::mem::swap(old, &mut self.view.guides);
            self.nodes.guides = Some(self.view.guides.clone());
        } else {
            self.map_changed |= patch.node.is_none();
        }
        self.layer = patch.layer;
        let l = &mut self.map.layers[self.layer];
        if let Some(old) = &mut patch.transform {
            self.nodes.selected = patch.node;
            if let Some(i) = patch.node {
                std::mem::swap(old, &mut self.nodes.items[i].node.transform);
            } else {
                std::mem::swap(old, &mut l.node.transform);
            }
        }
        for (&p, id) in &mut patch.cells {
            let old = l.get(p);
            let current = l.paths.get(&p).copied();
            let link = patch.links.entry(p).or_insert(current);
            l.set(p, *id);
            if let Some(mask) = *link {
                l.paths.insert(p, mask);
            }
            *link = current;
            *id = old;
        }
        if redo { &mut self.undo } else { &mut self.redo }.push(patch);
        self.dirty = true;
    }
    fn store_pattern(&mut self) {
        if self.pattern.is_empty() {
            self.map.patterns.remove("Clipboard");
        } else {
            self.map
                .patterns
                .insert("Clipboard".into(), self.pattern.clone());
        }
    }
    fn write(&mut self, p: Cell, id: Option<Id>) {
        let l = &mut self.map.layers[self.layer];
        let old = l.get(p);
        if old != id || l.paths.contains_key(&p) {
            self.pending
                .links
                .entry(p)
                .or_insert_with(|| l.paths.get(&p).copied());
            self.pending.cells.entry(p).or_insert(old);
            l.set(p, id);
        }
    }
    fn cycle_variant(&mut self) {
        match self.tool {
            8 => {
                let mut entries = self
                    .map
                    .patterns
                    .iter()
                    .cycle()
                    .take(self.map.patterns.len() + 1);
                entries.find(|(_, v)| **v == self.pattern);
                if let Some((name, pattern)) = entries
                    .next()
                    .or_else(|| self.map.patterns.first_key_value())
                {
                    self.pattern = pattern.clone();
                    self.status = name.clone();
                }
            }
            6 => self.terrain = (self.terrain + 1) % self.map.set.terrains.len().max(1),
            _ => {}
        }
    }
    fn move_cursor(&mut self, p: Cell) {
        self.keyboard_cursor = true;
        self.view.select = false;
        self.nodes.selected = None;
        self.origin = p;
        let size = Vec2::from_array(self.map.set.size.map(|v| v as f32));
        let center = Vec2::from_array(self.map.set.grid.center(p)) * size;
        self.view.center = self.map.layers[self.layer]
            .node
            .transform
            .affine()
            .transform_point2(center);
    }
    fn apply_cursor(&mut self) {
        if self.view.select {
            return;
        }
        self.move_cursor(self.origin);
        if matches!(self.tool, 1 | 2 | 7) && self.anchor.is_none() {
            self.anchor = Some(self.origin);
            self.status = format!("Start {:?}. Move and apply again", self.origin);
            return;
        }
        let start = self.anchor.take().unwrap_or(self.origin);
        self.start = Some(start);
        self.last = start;
        self.status.clear();
        self.stroke(self.origin, true);
    }
    fn brush(&self, p: Cell) -> Id {
        if !self.random || !matches!(self.tool, 0..=3) {
            return self.id;
        }
        let weight = |tile: &Tile| f64::from(tile.probability.unwrap_or(1.));
        let total = self.map.set.tiles.values().map(weight).sum::<f64>();
        let mut hash =
            (p[0] as u32).wrapping_mul(0x9e3779b9) ^ (p[1] as u32).rotate_left(16) ^ self.seed;
        hash = (hash ^ (hash >> 16)).wrapping_mul(0x7feb352d);
        hash = (hash ^ (hash >> 15)).wrapping_mul(0x846ca68b);
        let mut choice = f64::from(hash ^ (hash >> 16)) / 4294967296. * total;
        for (&id, tile) in &self.map.set.tiles {
            choice -= weight(tile);
            if choice < 0. {
                return id;
            }
        }
        self.id
    }
    fn link(&mut self, a: Cell, b: Cell) {
        let grid = &self.map.set.grid;
        let Some(terrain) = self.map.set.terrains.values().nth(self.terrain) else {
            return;
        };
        let bits = terrain.mode.bits(grid);
        for (p, q) in [(a, b), (b, a)] {
            let mask = self.route.entry(p).or_insert_with(|| {
                let l = &self.map.layers[self.layer];
                if l.get(p).is_some_and(|id| {
                    id == terrain.fallback || terrain.variants.values().any(|&v| v == id)
                }) {
                    l.paths.get(&p).copied().unwrap_or(0)
                } else {
                    0
                }
            });
            for (i, &d) in grid
                .neighbors()
                .iter()
                .chain(&[[1, 1], [-1, 1], [-1, -1], [1, -1]])
                .take(8)
                .enumerate()
            {
                if offset(p, d) == Some(q) {
                    *mask |= (1 << i) & bits;
                }
            }
        }
    }
    fn stroke(&mut self, p: Cell, end: bool) {
        let Some(start) = self.start else { return };
        if self.map.layers[self.layer].hidden || (matches!(self.tool, 2 | 7) && !bounded(start, p))
        {
            self.status = if self.map.layers[self.layer].hidden {
                "Hidden layer"
            } else {
                "Selection exceeds 65k cells"
            }
            .into();
            self.start = None;
            return;
        }
        if self.random
            && matches!(self.tool, 0..=3)
            && !self
                .map
                .set
                .tiles
                .values()
                .any(|t| t.probability.unwrap_or(1.) > 0.)
        {
            self.status = "Set at least one positive weight".into();
            self.start = None;
            return;
        }
        let set = &self.map.set;
        match self.tool {
            0 | 5 | 6 => {
                let brush = match self.tool {
                    5 => None,
                    6 => set.terrains.values().nth(self.terrain).map(|t| t.fallback),
                    _ => Some(self.id),
                };
                if self.tool != 6 || brush.is_some() {
                    let connected = self.tool == 6
                        && !matches!(set.grid, Grid::Hex)
                        && set
                            .terrains
                            .values()
                            .nth(self.terrain)
                            .is_some_and(|t| t.mode == MatchMode::Sides);
                    let mut prev = self.last;
                    for q in line(self.last, p, &set.grid) {
                        if connected && prev[0] != q[0] && prev[1] != q[1] {
                            let bridge = [q[0], prev[1]];
                            if self.path_mode {
                                self.link(prev, bridge);
                            }
                            self.write(bridge, brush);
                            prev = bridge;
                        }
                        if self.tool == 6 && self.path_mode {
                            self.link(prev, q);
                        }
                        prev = q;
                        self.write(
                            q,
                            if self.tool == 0 {
                                Some(self.brush(q))
                            } else {
                                brush
                            },
                        );
                    }
                } else {
                    self.status = "No terrain set".into()
                }
            }
            1 if end => {
                for q in line(start, p, &set.grid) {
                    self.write(q, Some(self.brush(q)));
                }
            }
            2 | 7 if end => {
                let [a, b] = [start[0].min(p[0]), start[1].min(p[1])];
                let [u, v] = [start[0].max(p[0]), start[1].max(p[1])];
                if self.tool == 7 {
                    self.pending.clipboard = Some(
                        self.map
                            .patterns
                            .get("Clipboard")
                            .cloned()
                            .unwrap_or_default(),
                    );
                    self.pending.clipboard_paths = std::mem::take(&mut self.map.clipboard_paths);
                    self.pattern.clear()
                }
                for x in a..=u {
                    for y in b..=v {
                        if self.tool == 2 {
                            self.write([x, y], Some(self.brush([x, y])))
                        } else if let Some(id) = self.map.layers[self.layer].get([x, y]) {
                            let d = [x - a, y - b];
                            if let Some(&mask) = self.map.layers[self.layer].paths.get(&[x, y]) {
                                self.map.clipboard_paths.insert(d, mask);
                            }
                            self.pattern.push((d, id))
                        }
                    }
                }
                if self.tool == 7 {
                    self.tool = 8;
                    self.store_pattern();
                }
            }
            3 if end => {
                let l = &self.map.layers[self.layer];
                let target = l.get(p);
                let mut seen = BTreeSet::new();
                let mut bounds = [p, p];
                if target.is_none() {
                    l.visit([i32::MIN; 2], [i32::MAX; 2], |q, _| {
                        for i in 0..2 {
                            bounds[0][i] = bounds[0][i].min(q[i]);
                            bounds[1][i] = bounds[1][i].max(q[i]);
                        }
                    });
                }
                let mut stack = vec![p];
                while let Some(q) = stack.pop() {
                    if target.is_none()
                        && l.get(q).is_none()
                        && (0..2).any(|i| q[i] <= bounds[0][i] || q[i] >= bounds[1][i])
                    {
                        self.status = "Enclose empty space before filling".into();
                        seen.clear();
                        break;
                    }
                    if l.get(q) != target || !seen.insert(q) {
                        continue;
                    }
                    if seen.len() > 65536 {
                        self.status = "Fill exceeds 65k cells".into();
                        seen.clear();
                        break;
                    }
                    for &d in set.grid.neighbors() {
                        if let Some(r) = offset(q, d) {
                            stack.push(r)
                        }
                    }
                }
                for q in seen {
                    self.write(q, Some(self.brush(q)))
                }
            }
            4 if end => {
                if let Some(id) = self.map.layers[self.layer].get(p) {
                    self.id = id;
                    self.anchor = None;
                    self.tool = 0;
                }
            }
            8 if end => {
                let clipboard = self.map.patterns.get("Clipboard") == Some(&self.pattern);
                for (d, id) in self.pattern.clone() {
                    if let Some(q) = offset(p, d) {
                        self.write(q, Some(id));
                        if clipboard && let Some(&mask) = self.map.clipboard_paths.get(&d) {
                            self.route.insert(q, mask);
                        }
                    }
                }
            }
            _ => {}
        }
        self.last = p;
        if end {
            self.start = None;
            if self.random {
                self.seed = self.seed.wrapping_add(1);
            }
            let path = (self.path_mode && self.tool == 6) || self.tool == 8;
            if path {
                let layer = &mut self.map.layers[self.layer];
                for (q, mask) in std::mem::take(&mut self.route) {
                    self.pending.cells.entry(q).or_insert_with(|| layer.get(q));
                    self.pending
                        .links
                        .entry(q)
                        .or_insert_with(|| layer.paths.get(&q).copied());
                    layer.paths.insert(q, mask);
                }
            }
            let mut patch = std::mem::take(&mut self.pending);
            if patch.cells.is_empty() && patch.clipboard.is_none() {
                return;
            }
            patch.layer = self.layer;
            if !self.map.set.terrains.is_empty() && !patch.cells.is_empty() {
                let manual = if matches!(self.tool, 5 | 6) {
                    Vec::new()
                } else {
                    patch
                        .cells
                        .keys()
                        .map(|&p| (p, self.map.layers[self.layer].get(p)))
                        .collect()
                };
                self.map.layers[self.layer].retile(
                    &self.map.set,
                    patch.cells.keys().copied().collect::<Vec<_>>(),
                    |q, id| {
                        patch.cells.entry(q).or_insert(id);
                    },
                );
                for (p, id) in manual {
                    if !self.map.layers[self.layer].paths.contains_key(&p) {
                        self.map.layers[self.layer].set(p, id);
                    }
                }
            }
            self.map_changed = true;
            self.undo.push(patch);
            self.redo.clear();
            self.dirty = true;
        }
    }
}
const WHITE: [f32; 4] = [0.83, 0.88, 0.94, 1.];
const BLUE: [f32; 4] = [0.28, 0.86, 1., 1.];
impl EditorPanel<PanelCx<'_>> for Tiles {
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        if self.edit.open { 302. } else { 176. }
    }
    fn inspects_resource(&self) -> bool {
        self.view.active
    }
    fn owns_viewport(&self) -> bool {
        self.view.active
    }
    fn unsaved(&self) -> bool {
        self.dirty
    }
    fn save_resource(
        &mut self,
        _: &mut dyn SceneAdapter,
        _: &mut amper_edit::History,
    ) -> std::io::Result<()> {
        self.save()
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        if let Some(shared) = self.shared.take() {
            self.nodes = std::mem::take(&mut *shared.borrow_mut());
            if std::mem::take(&mut self.nodes.rebuilt) {
                self.physics = Default::default();
                self.draft = Default::default();
                for removed in self.nodes.removed.drain(..) {
                    for stack in [&mut self.undo, &mut self.redo] {
                        stack.retain_mut(|patch| {
                            if let Some(i) = &mut patch.node {
                                if *i == removed {
                                    return false;
                                }
                                if *i > removed {
                                    *i -= 1;
                                }
                                if let Some((index, _)) = &mut patch.physics {
                                    *index = *i;
                                }
                            }
                            true
                        });
                    }
                }
                self.nodes.last_tree = None;
                self.view.cancel_drag();
            }
            // The panel owns the live nodes during show, including keyboard saves.
            self.panel(cx, b);
            let selected = self.nodes.selected.map(|i| self.nodes.items[i].id.clone());
            if cx.editor.selection().ne(selected.iter()) {
                cx.editor.select_many(selected.clone());
            }
            self.nodes.last_tree = selected;
            *shared.borrow_mut() = std::mem::take(&mut self.nodes);
            self.shared = Some(shared);
        } else {
            self.panel(cx, b);
            if self.view.active && cx.editor.selection().next().is_some() {
                cx.editor.select_many([]);
            }
        }
    }
}
impl Tiles {
    fn panel(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        if cx.pressed
            || self
                .draft
                .target
                .is_some_and(|(node, layer, _)| node != self.nodes.selected || layer != self.layer)
        {
            self.draft = Draft::default();
        }

        // Pointer gestures and simulation own their original target until completion.
        // Route releases and Escape before any tool, tree or palette action.
        if self.view.dragging() || self.physics.drag.is_some() || self.physics.running() {
            let running = self.physics.running();
            let ms = self.clock.elapsed().as_millis() as u64;
            if running {
                let stop = cx
                    .keys
                    .iter()
                    .any(|k| k.pressed && k.physical == PhysicalKey::Code(Escape));
                if stop {
                    self.physics.reset();
                    return;
                }
                cx.frame.labels.push((
                    Vec2::new(b.x + 16., b.y + 12.),
                    "Simulating    Esc to reset".into(),
                    BLUE,
                ));
                if let Some(inspector) = cx.resource_bounds {
                    self.layers(cx, inspector);
                }
            } else {
                cx.frame.labels.push((
                    Vec2::new(b.x + 16., b.y + 12.),
                    "Release to apply    Esc to cancel".into(),
                    BLUE,
                ));
            }
            self.canvas(cx, cx.editor.panel_viewport, ms);
            return;
        }
        let tree = cx.editor.selection().next().cloned();
        if tree != self.nodes.last_tree && !self.view.dragging() && self.start.is_none() {
            if let Some(i) = self
                .nodes
                .items
                .iter()
                .position(|n| Some(&n.id) == tree.as_ref())
            {
                self.nodes.selected = Some(i);
                self.view.select = true;
                self.view.active = true;
            }
            self.draft = Draft::default();
            self.nodes.last_tree = tree;
        }
        let o = Vec2::new(b.x, b.y);
        let mouse = cx
            .cursor
            .map(|m| m - o)
            .filter(|m| m.x >= 0. && m.x < b.width && m.y >= 0. && m.y < b.height);
        let w = b.width;
        let h = b.height;
        if w < 240. || h < 120. {
            return;
        }
        if cx.pressed {
            *cx.focused = true;
        }
        let ms = self.clock.elapsed().as_millis() as u64;
        let f = &mut cx.frame;
        for y in (5..h as i32).step_by(10) {
            let p = o + Vec2::new(0., y as f32);
            f.lines
                .push((p, p + Vec2::X * w, 11., [0.034, 0.047, 0.068, 1.]));
        }
        if self.source.is_empty() {
            f.labels.push((
                o + Vec2::splat(12.),
                "Scene2D    Select a node    Z Undo    Y Redo    S Save".into(),
                BLUE,
            ));
            f.labels
                .push((o + Vec2::new(12., 44.), self.view.snap_label(), WHITE));
            f.labels.push((
                o + Vec2::new(12., 76.),
                "Polygon    I  Insert point     U  Remove point     H  Clear guides".into(),
                WHITE,
            ));
            f.labels
                .push((o + Vec2::new(12., 108.), self.status.clone(), BLUE));
            let editing = self.draft.target.is_some();
            for k in cx
                .keys
                .iter()
                .filter(|k| !editing && k.pressed && !k.repeat)
            {
                match k.physical {
                    PhysicalKey::Code(KeyZ) => self.history(false),
                    PhysicalKey::Code(KeyY) => self.history(true),
                    PhysicalKey::Code(KeyS) => {
                        self.status = self
                            .save()
                            .map_or_else(|e| e.to_string(), |_| "Saved".into())
                    }
                    _ => {}
                }
            }
            if let Some(inspector) = cx.resource_bounds {
                self.layers(cx, inspector);
            }
            self.canvas(cx, cx.editor.panel_viewport, ms);
            return;
        }
        let cols = (w as usize / 68).max(1);
        let top = 32. * 16_usize.div_ceil(cols) as f32 + 8.;
        for (i, name) in TOOLS
            .into_iter()
            .chain([
                "Undo",
                "Redo",
                "Save",
                "Layer",
                "Select",
                if !self.nodes.items.is_empty() {
                    "Center"
                } else if self.view.active {
                    "3D"
                } else {
                    "2D"
                },
                if self.edit.open { "TileMap" } else { "TileSet" },
            ])
            .enumerate()
        {
            let p = Vec2::new((i % cols) as f32 * 68. + 5., (i / cols) as f32 * 32. + 5.);
            let over = mouse
                .is_some_and(|m| (m - p).min_element() >= 0. && (m - p).x < 64. && (m - p).y < 27.);
            let invoked = cx
                .editor
                .dock_control(
                    "tilemap",
                    format!("Tilemap {name}"),
                    if (self.view.select && i == 13) || (!self.view.select && i == self.tool) {
                        "Selected".into()
                    } else {
                        String::new()
                    },
                    true,
                )
                .is_some();
            if (invoked || (over && cx.pressed)) && self.start.is_none() {
                self.anchor = None;
                self.status.clear();
                match i {
                    9 => self.history(false),
                    10 => self.history(true),
                    11 => {
                        self.status = self
                            .save()
                            .map_or_else(|e| e.to_string(), |_| "Saved".into())
                    }
                    12 => {
                        self.nodes.selected = None;
                        self.view.active = true;
                        self.layer = (self.layer + 1) % self.map.layers.len();
                    }
                    13 => {
                        self.view.active = true;
                        self.view.select = !self.view.select;
                    }
                    15 => {
                        self.edit.open = !self.edit.open;
                        self.edit.entry = None;
                    }
                    14 if !self.nodes.items.is_empty() => {
                        self.view.center = self
                            .nodes
                            .selected
                            .map_or(self.map.layers[self.layer].node.transform.position, |i| {
                                self.nodes.world(i).translation
                            });
                    }
                    14 => self.view.active = !self.view.active,
                    8 if self.tool == 8 && !self.view.select && self.view.active => {
                        let mut entries = self
                            .map
                            .patterns
                            .iter()
                            .cycle()
                            .take(self.map.patterns.len() + 1);
                        entries.find(|(_, v)| **v == self.pattern);
                        if let Some((name, pattern)) = entries
                            .next()
                            .or_else(|| self.map.patterns.first_key_value())
                        {
                            self.pattern = pattern.clone();
                            self.status = name.clone();
                        }
                    }
                    6 if self.tool == 6 && !self.view.select && self.view.active => {
                        self.terrain = (self.terrain + 1) % self.map.set.terrains.len().max(1)
                    }
                    6 | 8 if self.tool == i && !self.view.select => self.cycle_variant(),
                    _ => {
                        self.nodes.selected = None;
                        self.tool = i;
                        self.view.active = true;
                        self.view.select = false;
                    }
                }
            }
            let active = if self.view.select {
                i == 13
            } else {
                self.tool == i
            };
            let a = o + p + Vec2::Y * 13.;
            f.lines.push((
                a + Vec2::X * 13.,
                a + Vec2::X * 50.,
                26.,
                if active {
                    [0.055, 0.25, 0.41, 1.]
                } else if over {
                    [0.14, 0.19, 0.25, 1.]
                } else {
                    [0.068, 0.09, 0.12, 1.]
                },
            ));
            f.labels.push((
                o + p + Vec2::new(6., 4.),
                name.into(),
                if active { BLUE } else { WHITE },
            ));
        }
        if self.edit.entry.is_none() && self.draft.target.is_none() {
            if self.start.is_none() {
                if self.anchor.is_some()
                    && cx
                        .editor
                        .dock_control(
                            "tilemap",
                            "Cancel tile selection".into(),
                            String::new(),
                            true,
                        )
                        .is_some()
                {
                    self.anchor = None;
                    self.status.clear();
                }
                for &id in self.map.set.tiles.keys() {
                    if cx
                        .editor
                        .dock_control(
                            "tilemap",
                            format!("Select tile {id}"),
                            if self.id == id {
                                "Selected".into()
                            } else {
                                String::new()
                            },
                            true,
                        )
                        .is_some()
                    {
                        self.id = id;
                        self.view.select = false;
                        self.nodes.selected = None;
                        self.anchor = None;
                        self.tool = 0;
                    }
                }
                for (label, delta) in [
                    ("Left", [-1, 0]),
                    ("Right", [1, 0]),
                    ("Up", [0, -1]),
                    ("Down", [0, 1]),
                ] {
                    if cx
                        .editor
                        .dock_control(
                            "tilemap",
                            format!("Tile cursor {label}"),
                            String::new(),
                            true,
                        )
                        .is_some()
                        && let Some(p) = offset(self.origin, delta)
                    {
                        self.move_cursor(p);
                    }
                }
                if cx
                    .editor
                    .dock_control(
                        "tilemap",
                        format!(
                            "Apply {} at {}, {}",
                            TOOLS[self.tool], self.origin[0], self.origin[1]
                        ),
                        format!("Tile {}", self.id),
                        true,
                    )
                    .is_some()
                {
                    self.apply_cursor();
                }
            }
            for key in cx
                .keys
                .iter()
                .filter(|k| k.pressed && !k.repeat && self.start.is_none())
                .map(|k| k.physical)
                .collect::<Vec<_>>()
            {
                match key {
                    PhysicalKey::Code(KeyT) => {
                        self.anchor = None;
                        self.status.clear();
                        self.view.select = false;
                        self.nodes.selected = None;
                        self.tool = (self.tool + 1) % TOOLS.len();
                    }
                    PhysicalKey::Code(KeyV) => self.cycle_variant(),
                    PhysicalKey::Code(Escape) if self.anchor.is_some() => {
                        self.anchor = None;
                        self.status.clear();
                    }
                    PhysicalKey::Code(KeyP) => {
                        if let Some(id) = self
                            .map
                            .set
                            .tiles
                            .keys()
                            .copied()
                            .find(|id| *id > self.id)
                            .or_else(|| self.map.set.tiles.keys().next().copied())
                        {
                            self.id = id;
                        }
                    }
                    PhysicalKey::Code(Enter | NumpadEnter) => {
                        self.apply_cursor();
                    }
                    PhysicalKey::Code(KeyZ) => self.history(false),
                    PhysicalKey::Code(KeyY) => self.history(true),
                    PhysicalKey::Code(KeyS) => {
                        self.status = self
                            .save()
                            .err()
                            .map_or_else(|| "Saved".into(), |e| e.to_string())
                    }
                    PhysicalKey::Code(Escape) => *cx.focused = false,
                    PhysicalKey::Code(KeyR) if !self.dirty && !self.source.is_empty() => {
                        match load(self.path.clone()) {
                            Ok(mut fresh) => {
                                fresh.scene_atlas = self.scene_atlas.take();
                                fresh.nodes = std::mem::take(&mut self.nodes);
                                for stack in [&mut self.undo, &mut self.redo] {
                                    stack.retain(|p| p.node.is_some());
                                    for patch in stack {
                                        patch.layer = 0;
                                    }
                                }
                                fresh.undo = std::mem::take(&mut self.undo);
                                fresh.redo = std::mem::take(&mut self.redo);
                                fresh.view.guides = std::mem::take(&mut self.view.guides);
                                fresh.view.select = self.view.select;
                                *self = fresh;
                            }
                            Err(e) => self.status = e.to_string(),
                        }
                    }
                    PhysicalKey::Code(code) => {
                        let delta = match code {
                            ArrowUp => [0, -1],
                            ArrowDown => [0, 1],
                            ArrowLeft => [-1, 0],
                            ArrowRight => [1, 0],
                            _ => continue,
                        };
                        if let Some(p) = offset(self.origin, delta) {
                            self.move_cursor(p);
                        }
                    }
                    _ => {}
                }
            }
        }
        let bottom = h - 30.;
        if self.edit.open {
            self.properties(cx, b, top, mouse);
        } else {
            for (i, text) in [
                if self.random {
                    "Random on"
                } else {
                    "Random off"
                },
                if self.path_mode {
                    "Terrain: Path"
                } else {
                    "Terrain: Connect"
                },
                if self.view.grid_hidden {
                    "Show grid"
                } else {
                    "Hide grid"
                },
            ]
            .into_iter()
            .enumerate()
            {
                let x = 180. + i as f32 * 150.;
                if x + 140. > w {
                    break;
                }
                f.labels.push((o + Vec2::new(x, top), text.into(), WHITE));
                if cx.pressed
                    && mouse.is_some_and(|m| {
                        m.x >= x && m.x < x + 140. && m.y >= top && m.y < top + 22.
                    })
                {
                    match i {
                        0 => self.random = !self.random,
                        1 => self.path_mode = !self.path_mode,
                        _ => self.view.grid_hidden = !self.view.grid_hidden,
                    }
                }
            }
            f.labels.push((
                o + Vec2::new(10., top),
                "TileMap   /   Palette".into(),
                BLUE,
            ));
            let rows = ((bottom - top - 24.) / 30.) as usize;
            let columns = (w as usize / 34).max(1);
            let count = rows * columns;
            let mut first = self
                .map
                .set
                .tiles
                .keys()
                .position(|i| *i == self.id)
                .unwrap_or(0)
                / count.max(1)
                * count;
            if mouse.is_some_and(|m| m.y > top) && cx.wheel != 0. {
                first = if cx.wheel > 0. {
                    first.saturating_sub(count)
                } else {
                    first + count
                };
                if let Some(&id) = self.map.set.tiles.keys().nth(first) {
                    self.id = id
                } else {
                    first = first.saturating_sub(count)
                }
            }
            for (i, &id) in self
                .map
                .set
                .tiles
                .keys()
                .skip(first)
                .take(count)
                .enumerate()
            {
                let p = Vec2::new(
                    8. + 34. * (i % columns) as f32,
                    top + 25. + 30. * (i / columns) as f32,
                );
                if self.start.is_none()
                    && cx.pressed
                    && mouse.is_some_and(|m| {
                        (m - p).min_element() >= 0. && (m - p).x < 32. && (m - p).y < 28.
                    })
                {
                    self.anchor = None;
                    self.id = id;
                    self.nodes.selected = None;
                    self.view.active = true;
                    self.view.select = false;
                    self.tool = 0;
                }
                let a = o + p + Vec2::Y * 13.;
                if id == self.id {
                    f.lines
                        .push((a + Vec2::X * 13., a + Vec2::X * 17., 29., BLUE));
                }

                self.preview(id, ms, a + Vec2::X * 15., 25., |a, b, t, c| {
                    f.lines.push((a, b, t, c))
                });
            }
        }
        if self.view.active {
            if let Some(inspector) = cx.resource_bounds {
                self.layers(cx, inspector);
            }
            self.canvas(cx, cx.editor.panel_viewport, ms);
        }
        let f = &mut cx.frame;
        let terrain = self
            .map
            .set
            .terrains
            .keys()
            .nth(self.terrain)
            .map_or("", String::as_str);
        f.labels.push((
            o + Vec2::new(8., bottom + 4.),
            format!(
                "TileMap {}   {}   {}  #{}   {:?}    {}    {}",
                if self.dirty { "*" } else { "" },
                self.map.layers[self.layer].name,
                if self.view.select {
                    "Select"
                } else {
                    TOOLS[self.tool]
                },
                self.id,
                self.view.cell.unwrap_or(self.last),
                terrain,
                self.status
            ),
            WHITE,
        ));
    }
}

pub(super) struct Atlas {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bytes: Vec<u8>,
}
impl Atlas {
    pub(super) fn read(path: PathBuf) -> Result<Self, Error> {
        let mut decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path)?));
        decoder.set_transformations(
            png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
        );
        let mut reader = decoder.read_info()?;
        let mut bytes = vec![
            0;
            reader
                .output_buffer_size()
                .filter(|&n| n <= 256 << 20)
                .ok_or("Oversize atlas")?
        ];
        let info = reader.next_frame(&mut bytes)?;
        if info.color_type != png::ColorType::Rgba {
            return Err("Expected color PNG".into());
        }
        Ok(Self {
            width: info.width,
            height: info.height,
            bytes,
        })
    }
}
impl Tiles {
    fn preview(
        &self,
        id: Id,
        ms: u64,
        center: Vec2,
        size: f32,
        mut draw: impl FnMut(Vec2, Vec2, f32, [f32; 4]),
    ) {
        let Some(tile) = self.map.set.tiles.get(&id) else {
            return;
        };
        let Some(image) = self.atlases.get(&tile.atlas) else {
            return;
        };
        let [x, y, w, h] = tile.region_at(ms);
        if w == 0
            || h == 0
            || w > image.width.saturating_sub(x)
            || h > image.height.saturating_sub(y)
        {
            return;
        }
        let n = (size as u32).min(16);
        let step = size / n as f32;
        let corner = center - Vec2::splat(size * 0.5);
        for row in 0..n {
            let pixel = |col: u32| {
                let index = ((y + row * h / n) * image.width + x + col * w / n) as usize * 4;
                &image.bytes[index..index + 4]
            };
            let mut start = 0;
            for end in 1..=n {
                let c = pixel(start);
                if end < n && pixel(end) == c {
                    continue;
                }
                if c[3] > 0 {
                    let p = corner + Vec2::Y * (row as f32 + 0.5) * step;
                    let linear = |i: usize| f32::from(c[i]) / 255.;
                    draw(
                        p + Vec2::X * start as f32 * step,
                        p + Vec2::X * end as f32 * step,
                        step,
                        [linear(0), linear(1), linear(2), f32::from(c[3]) / 255.],
                    );
                }
                start = end;
            }
        }
    }
}

#[test]
fn tilemap_gestures() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("tilemap.json");
    let mut map = TileMap::default();
    map.layers.push(Layer::default());
    map.layers.push(Layer::default());
    map.set.size = [1; 2];
    map.set.atlases.insert(0, "test.png".into());
    let mut encoder = png::Encoder::new(
        std::fs::File::create(tmp.path().join("test.png")).unwrap(),
        1,
        1,
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[255; 4])
        .unwrap();
    for id in 0..3 {
        map.set.tiles.insert(
            id,
            Tile {
                region: [0, 0, 1, 1],
                ..Default::default()
            },
        );
    }
    map.set.terrains.insert(
        "Path".into(),
        TerrainSet {
            transitions: vec![],
            mode: MatchMode::Connect,
            fallback: 1,
            variants: BTreeMap::from([(1, 2)]),
        },
    );
    std::fs::write(&path, serde_json::to_vec(&map).unwrap()).unwrap();
    let mut keyboard = load(path.clone()).unwrap();
    for tool in [1, 2, 7] {
        keyboard.tool = tool;
        keyboard.origin = [-1, 0];
        keyboard.apply_cursor();
        assert_eq!(keyboard.anchor, Some([-1, 0]));
        keyboard.origin = [1, 0];
        keyboard.apply_cursor();
        assert!(keyboard.anchor.is_none());
        assert_eq!(keyboard.map.layers[0].get([0, 0]), Some(0));
    }
    assert_eq!(keyboard.pattern.len(), 3);
    let mut t = load(path.clone()).unwrap();
    t.change(|tile, _| {
        tile.collision.push(vec![[0., 0.], [1., 0.], [0., 1.]]);
        tile.probability = Some(0.7);
        tile.data.insert("cost".into(), serde_json::json!(4));
        tile.animation.push(amper_2d::tilemap::Frame {
            region: tile.region,
            ms: 120,
        });
    });
    t.history(false);
    assert!(t.map.set.tiles[&0].collision.is_empty());
    t.history(true);
    t.save().unwrap();
    let saved = load(path.clone()).unwrap();
    assert_eq!(saved.map.set.tiles[&0].probability, Some(0.7));
    assert_eq!(saved.map.set.tiles[&0].animation[0].ms, 120);
    assert_eq!(saved.map.set.tiles[&0].data["cost"], 4);
    t.id = 2;
    t.peer(2);
    assert_eq!(t.map.set.terrains["Path"].variants.get(&3), Some(&2));
    t.history(false);
    t.id = 0;
    let gesture = |t: &mut Tiles, tool, a, b| {
        t.tool = tool;
        t.start = Some(a);
        t.last = a;
        t.stroke(b, true);
    };
    t.map.layers[0].hidden = true;
    gesture(&mut t, 0, [0, 0], [0, 0]);
    assert_eq!(t.map.layers[0].get([0, 0]), None);
    t.map.layers[0].hidden = false;
    gesture(&mut t, 2, [0, 0], [10000, 10000]);
    assert_eq!(t.map.layers[0].get([0, 0]), None);
    t.random = true;
    for (&id, tile) in &mut t.map.set.tiles {
        tile.probability = Some(if id == 2 { 1. } else { 0. });
    }
    gesture(&mut t, 0, [0, 0], [8, 0]);
    assert_eq!(t.map.layers[0].get([3, 0]), Some(2));
    t.history(false);
    t.random = false;
    t.path_mode = true;
    gesture(&mut t, 6, [0, 0], [1, 0]);
    gesture(&mut t, 6, [0, 1], [1, 1]);
    assert_eq!(t.map.layers[0].get([0, 0]), Some(2));
    assert_eq!(t.map.layers[0].get([0, 1]), Some(2));
    t.save().unwrap();
    let mut roads = load(path.clone()).unwrap();
    gesture(&mut roads, 7, [0, 0], [1, 1]);
    gesture(&mut roads, 8, [10, 0], [10, 0]);
    gesture(&mut roads, 5, [11, 0], [11, 0]);
    assert_eq!(roads.map.layers[0].get([10, 1]), Some(2));
    assert_eq!(roads.map.layers[0].paths.get(&[10, 1]), Some(&1));
    gesture(&mut roads, 5, [1, 0], [1, 0]);
    assert_eq!(roads.map.layers[0].get([0, 0]), Some(1));
    assert_eq!(roads.map.layers[0].get([0, 1]), Some(2));
    roads.history(false);
    assert_eq!(roads.map.layers[0].paths.get(&[1, 0]), Some(&4));
    assert_eq!(roads.map.layers[0].get([0, 0]), Some(2));
    roads.history(true);
    assert!(!roads.map.layers[0].paths.contains_key(&[1, 0]));
    assert_eq!(roads.map.layers[0].get([0, 1]), Some(2));
    t.history(false);
    t.history(false);
    t.path_mode = false;
    gesture(&mut t, 2, [-2, -2], [2, 2]);
    gesture(&mut t, 5, [0, 0], [0, 0]);
    gesture(&mut t, 3, [0, 0], [0, 0]);
    assert_eq!(t.map.layers[0].get([0, 0]), Some(0));
    gesture(&mut t, 6, [0, 0], [2, 0]);
    assert_eq!(t.map.layers[0].get([0, 0]), Some(2));
    gesture(&mut t, 4, [0, 0], [0, 0]);
    assert_eq!(t.id, 2);
    gesture(&mut t, 7, [0, 0], [2, 0]);
    t.pattern = vec![([0, 0], 0)];
    t.history(false);
    assert!(t.map.patterns.is_empty());
    t.history(true);
    assert_eq!(t.pattern.len(), 3);
    t.layer = 1;
    gesture(&mut t, 8, [-33, 0], [-33, 0]);
    assert_eq!(t.map.layers[1].get([-33, 0]), Some(2));
    t.history(false);
    assert_eq!(t.map.layers[1].get([-33, 0]), None);
    t.history(true);
    t.save().unwrap();
    let mut copy = load(path).unwrap();
    assert_eq!(copy.pattern.len(), 3);
    copy.layer = 1;
    gesture(&mut copy, 1, [0, 0], [5, 5]);
    assert!(copy.map.layers[1].get([3, 3]).is_some());
    gesture(&mut copy, 0, [0, 0], [10, 0]);
    assert!(copy.map.layers[1].get([4, 0]).is_some());
}
#[derive(Default)]
struct Draft {
    target: Option<(Option<usize>, usize, usize)>,
    text: String,
    replace: bool,
}

impl Tiles {
    fn transform_panel(&mut self, cx: &mut PanelCx<'_>, b: Bounds, mut y: f32) -> f32 {
        use amper_client::ui::accessibility::FieldKind;
        let node = self.nodes.selected;
        let owner = node.map_or_else(
            || format!("layer/{}", self.layer),
            |i| self.nodes.items[i].id.clone(),
        );
        let old = self.selected_transform();
        let mut t = old;
        let row = |y| Bounds { y: b.y + y, ..b };
        cx.inspector_section(row(y), "Transform");
        y += 29.;
        let rigid = node.is_some_and(|i| self.nodes.items[i].fixture.is_some());
        let values = [
            old.position.x,
            old.position.y,
            old.rotation.to_degrees(),
            old.scale.x,
            old.scale.y,
        ];
        for (index, name) in [
            "Position X",
            "Position Y",
            "Rotation °",
            "Scale X",
            "Scale Y",
        ]
        .iter()
        .enumerate()
        .take(if rigid { 3 } else { 5 })
        {
            if y + 25. > b.height {
                break;
            }
            let target = Some((node, self.layer, index));
            let active = self.draft.target == target;
            let display = if active {
                format!("{}|", self.draft.text)
            } else {
                format!("{:.3}", values[index])
            };
            let action =
                cx.inspector_field(row(y), &owner, name, &display, FieldKind::Edit, active);
            y += 29.;
            let mut input = None;
            if let Some(action) = action {
                if let Some(text) = action {
                    input = Some(text)
                } else {
                    self.draft = Draft {
                        target,
                        text: values[index].to_string(),
                        replace: true,
                    };
                    *cx.focused = true;
                }
            } else if active {
                for k in cx.keys.iter().filter(|k| k.pressed) {
                    match k.physical {
                        PhysicalKey::Code(Enter | NumpadEnter) => {
                            input = Some(self.draft.text.clone());
                            break;
                        }
                        PhysicalKey::Code(Escape) => {
                            self.draft = Draft::default();
                            break;
                        }
                        PhysicalKey::Code(Backspace) => {
                            self.draft.text.pop();
                            self.draft.replace = false;
                        }
                        _ => {
                            if let Some(text) = &k.text
                                && text
                                    .chars()
                                    .all(|c| c.is_ascii_digit() || ".-+".contains(c))
                            {
                                if self.draft.replace {
                                    self.draft.text.clear();
                                    self.draft.replace = false;
                                }
                                if self.draft.text.len() < 16 {
                                    self.draft.text.push_str(text);
                                }
                            }
                        }
                    }
                }
            }
            if let Some(input) = input {
                let Ok(n) = input.parse::<f32>() else {
                    self.status = "Enter a number".into();
                    continue;
                };
                if !n.is_finite() || (index >= 3 && n.abs() < 0.0001) {
                    self.status = "Use a finite value and a nonzero scale".into();
                    continue;
                }
                match index {
                    0 => t.position.x = n,
                    1 => t.position.y = n,
                    2 => t.rotation = n.to_radians(),
                    3 => t.scale.x = n,
                    _ => t.scale.y = n,
                }
                self.draft = Draft::default();
                self.status.clear();
            }
        }
        self.set_transform(t);
        y + 5.
    }

    fn set_transform(&mut self, t: amper_2d::Transform2D) {
        let old = self.selected_transform();
        let node = self.nodes.selected;
        if t != old {
            if let Some(i) = node {
                self.nodes.items[i].node.transform = t;
            } else {
                self.map.layers[self.layer].node.transform = t;
                self.map_changed = true;
            }
            self.undo.push(Patch {
                node,
                layer: self.layer,
                transform: Some(old),
                ..Default::default()
            });
            self.redo.clear();
            self.dirty = true;
        }
    }
}

#[test]
fn numeric_layer_transform_round_trips_through_history() {
    let mut map = TileMap::default();
    map.layers.push(Layer::default());
    map.set.size = [16; 2];
    let mut tiles = make(PathBuf::new(), String::new(), map).unwrap();
    let old = tiles.selected_transform();
    let mut updated = old;
    updated.position.x = -32.;
    tiles.set_transform(updated);
    tiles.set_transform(updated);
    assert!(tiles.map_changed && tiles.dirty);
    assert_eq!(tiles.undo.len(), 1);
    tiles.history(false);
    assert_eq!(tiles.selected_transform(), old);
    tiles.history(true);
    assert_eq!(tiles.selected_transform(), updated);
}

#[test]
fn keyboard_uses_projected_layer_centres() {
    let mut map = TileMap::default();
    map.layers.push(Layer::default());
    map.layers[0].node.transform.position = Vec2::new(10., 12.);
    map.set.size = [32, 16];
    let mut tiles = make(PathBuf::new(), String::new(), map).unwrap();
    for grid in [Grid::Square, Grid::Isometric, Grid::Hex] {
        let cell = [-4, 3];
        let expected =
            Vec2::from_array(grid.center(cell)) * Vec2::new(32., 16.) + Vec2::new(10., 12.);
        tiles.map.set.grid = grid;
        tiles.move_cursor(cell);
        assert_eq!(tiles.view.center, expected);
        assert_eq!(tiles.origin, cell);
    }
}

impl Tiles {
    // Render and hit-test against the same source. Tile IDs belong only to the map.
    fn texture(&self, source: Result<usize, usize>, atlas: Id) -> Option<&Atlas> {
        match source {
            Ok(_layer) => self.atlases.get(&atlas),
            Err(_node) => self.scene_atlas.as_ref(),
        }
    }
}

#[test]
fn sprite_and_tile_textures_are_independent() {
    let mut map = TileMap::default();
    map.layers.push(Layer::default());
    map.set.size = [16; 2];
    let mut tiles = make(PathBuf::new(), String::new(), map).unwrap();
    let texture = |alpha| Atlas {
        width: 1,
        height: 1,
        bytes: vec![0, 0, 0, alpha],
    };
    tiles.atlases.insert(0, texture(0));
    assert!(tiles.texture(Err(0), 0).is_none());
    tiles.scene_atlas = Some(texture(255));
    assert_eq!(tiles.texture(Ok(0), 0).unwrap().bytes[3], 0);
    assert_eq!(tiles.texture(Err(0), 0).unwrap().bytes[3], 255);
    tiles.atlases.clear();
    tiles.atlases.insert(7, texture(64));
    assert_eq!(tiles.texture(Err(0), 0).unwrap().bytes[3], 255);
    assert_eq!(tiles.texture(Ok(0), 7).unwrap().bytes[3], 64);
}
