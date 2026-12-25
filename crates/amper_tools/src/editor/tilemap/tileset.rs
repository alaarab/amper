//! Tile definitions share the map's undo timeline.
use super::*;
#[derive(Default)]
pub(super) struct Edit {
    pub open: bool,
    pub entry: Option<String>,
    polygon: Vec<[f32; 2]>,
    peers: bool,
    frame: bool,
    draft: Option<(usize, Id, u8)>,
    zoom: f32,
    pan: Vec2,
    last: Option<Vec2>,
    create: bool,
}
pub(super) struct Change {
    id: Id,
    tile: Tile,
    terrains: BTreeMap<String, TerrainSet>,
}
impl Change {
    /// Exchange a tile and terrain definitions with their history entry for undo or redo,
    /// clearing the draft.
    ///
    /// # Panics
    ///
    /// Panics if the edited tile no longer exists.
    pub fn swap(&mut self, t: &mut Tiles) {
        t.id = self.id;
        std::mem::swap(&mut self.tile, t.map.set.tiles.get_mut(&self.id).unwrap());
        std::mem::swap(&mut self.terrains, &mut t.map.set.terrains);
        t.edit.draft = None;
        t.edit.frame = false;
        t.terrain = t.terrain.min(t.map.set.terrains.len().saturating_sub(1));
    }
}
impl Tiles {
    pub(super) fn change(
        &mut self,
        apply: impl FnOnce(&mut Tile, &mut BTreeMap<String, TerrainSet>),
    ) {
        let set = &mut self.map.set;
        let tile = set.tiles.get_mut(&self.id).unwrap();
        let mut change = Change {
            id: self.id,
            tile: tile.clone(),
            terrains: set.terrains.clone(),
        };
        apply(tile, &mut set.terrains);
        if let Err(e) = self.map.validate_set() {
            change.swap(self);
            self.status = e;
            return;
        }
        self.status.clear();
        self.undo.push(Patch {
            definition: Some(change),
            layer: self.layer,
            ..Default::default()
        });
        self.redo.clear();
        self.map_changed = true;
        self.dirty = true;
    }
    fn input_data(&mut self, keys: &[KeyStroke]) {
        for k in keys.iter().filter(|k| k.pressed) {
            let Some(text) = &mut self.edit.entry else {
                break;
            };
            match k.physical {
                PhysicalKey::Code(Escape) => self.edit.entry = None,
                PhysicalKey::Code(Backspace) => {
                    text.pop();
                }
                PhysicalKey::Code(Enter | NumpadEnter) => match serde_json::from_str(text) {
                    Ok(data) => {
                        self.edit.entry = None;
                        self.change(|tile, _| tile.data = data);
                    }
                    Err(e) => self.status = e.to_string(),
                },
                _ => {
                    if let Some(t) = &k.text {
                        text.extend(t.chars().filter(|c| !c.is_control()));
                    }
                }
            }
        }
    }
    pub(super) fn peer(&mut self, bit: u8) {
        let id = self.id;
        let index = self.terrain;
        if let Some(t) = self.map.set.terrains.values().nth(index) {
            let old = t
                .variants
                .iter()
                .find(|(_, v)| **v == id)
                .map(|(&mask, _)| mask);
            let bits = t.mode.bits(&self.map.set.grid);
            let current = self
                .edit
                .draft
                .filter(|d| d.0 == index && d.1 == id)
                .map_or(old.unwrap_or(0), |d| d.2);
            let next = (current ^ bit) & bits;
            if t.variants.contains_key(&next) {
                self.edit.draft = Some((index, id, next));
                self.status = format!("Mask {next} in use. Keep editing");
                return;
            }
            self.edit.draft = None;
            self.change(|_, terrains| {
                let terrain = terrains.values_mut().nth(index).unwrap();
                if let Some(key) = old {
                    terrain.variants.remove(&key);
                }
                terrain.variants.insert(next, id);
            });
        } else {
            self.status = "Create a terrain first".into();
        }
    }
    pub(super) fn properties(
        &mut self,
        cx: &mut PanelCx<'_>,
        b: Bounds,
        top: f32,
        mouse: Option<Vec2>,
    ) {
        if b.width < 620. || b.height - top < 200. {
            cx.frame.labels.push((
                Vec2::new(b.x + 8., b.y + top),
                "Enlarge the editor to edit tiles".into(),
                WHITE,
            ));
            return;
        }
        self.input_data(cx.keys);
        let base = Vec2::new(b.x + 8., b.y + top);
        let click = mouse.filter(|_| cx.pressed).map(|m| m - Vec2::new(8., top));
        let width = b.width - 16.;
        let atlas_width = width - 438.;
        let atlas_id = self.map.set.tiles[&self.id].atlas;
        let image = &self.atlases[&atlas_id];
        let limit = Vec2::new(atlas_width, 124.);
        let dims = Vec2::new(image.width as f32, image.height as f32);
        let fit = (limit / dims).min_element().min(4.);
        let origin = base + Vec2::Y * 32.;
        let cursor = mouse
            .map(|m| m + Vec2::new(b.x, b.y) - origin)
            .filter(|q| q.min_element() >= 0. && q.x < limit.x && q.y < limit.y);
        let edit = &mut self.edit;
        edit.zoom = edit.zoom.max(fit);
        if let Some(q) = cursor {
            if cx.editor.canvas_pan {
                if let Some(old) = edit.last.replace(q) {
                    edit.pan -= (q - old) / edit.zoom;
                }
            } else if cx.wheel != 0. {
                let next = (edit.zoom * 1.3f32.powf(cx.wheel.signum())).clamp(fit, 32.);
                edit.pan += q * (1. / edit.zoom - 1. / next);
                edit.zoom = next;
            }
        }
        if !cx.editor.canvas_pan {
            edit.last = None;
        }
        let scale = edit.zoom;
        edit.pan = edit
            .pan
            .clamp(Vec2::ZERO, (dims - limit / scale).max(Vec2::ZERO));
        let f = &mut cx.frame;
        f.labels.push((base, format!("Atlas {atlas_id}   >"), BLUE));
        f.labels.push((
            base + Vec2::X * 100.,
            if edit.create { "Pick cell" } else { "+ Tile" }.into(),
            if edit.create { BLUE } else { WHITE },
        ));
        let mut selected = None;
        if click.is_some_and(|p| p.x >= 100. && p.x < atlas_width && (0. ..25.).contains(&p.y)) {
            edit.create = !edit.create;
        }
        if click.is_some_and(|m| m.x < 100. && (0. ..25.).contains(&m.y)) {
            selected = self
                .map
                .set
                .tiles
                .iter()
                .filter(|(_, t)| t.atlas != atlas_id)
                .min_by_key(|(_, t)| (t.atlas <= atlas_id, t.atlas))
                .map(|(&id, _)| id);
            edit.pan = Vec2::ZERO;
            edit.zoom = 0.;
        }
        let [w, h] = limit
            .min(dims * scale)
            .max(Vec2::ONE)
            .min(Vec2::splat(2046.))
            .as_uvec2()
            .to_array();
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let pixel = (edit.pan + (Vec2::new(x as f32, y as f32) + 0.5) / scale).as_uvec2();
                let idx = ((pixel.y.min(image.height - 1) * image.width
                    + pixel.x.min(image.width - 1))
                    * 4) as usize;
                rgba.extend_from_slice(&image.bytes[idx..idx + 4]);
            }
        }
        cx.editor.atlas_image = Some(([w, h], rgba));
        f.images.push((
            Rect::new(origin, Vec2::new(w as f32, h as f32)),
            "editor/atlas".into(),
        ));
        let point = cursor.filter(|_| cx.pressed).map(|q| edit.pan + q / scale);
        for (&id, tile) in self
            .map
            .set
            .tiles
            .iter()
            .filter(|(_, t)| t.atlas == atlas_id)
        {
            let [x, y, rw, rh] = tile.region.map(|n| n as f32);
            let a = Vec2::new(x, y);
            let b = a + Vec2::new(rw, rh);
            if point.is_some_and(|q| q.cmpge(a).all() && q.cmplt(b).all()) {
                selected = Some(id);
            }
            if self.id == id {
                let p = ((a - edit.pan) * scale).max(Vec2::ZERO);
                let s = ((b - edit.pan) * scale).min(limit) - p;
                if s.min_element() > 0. {
                    for d in [Vec2::ZERO, s] {
                        for axis in [Vec2::X, Vec2::Y] {
                            f.lines.push((
                                origin + p + d,
                                origin + p + d + (s - d * 2.) * axis,
                                2.,
                                BLUE,
                            ));
                        }
                    }
                }
            }
        }
        if edit.create
            && let Some(q) = point
            && selected.is_none()
        {
            let [tw, th] = self.map.set.size;
            let x = q.x as u32 / tw * tw;
            let y = q.y as u32 / th * th;
            if x.saturating_add(tw) <= image.width
                && y.saturating_add(th) <= image.height
                && let Some(id) = self
                    .map
                    .set
                    .tiles
                    .keys()
                    .next_back()
                    .and_then(|n| n.checked_add(1))
            {
                self.map.set.tiles.insert(
                    id,
                    Tile {
                        atlas: atlas_id,
                        region: [x, y, tw, th],
                        ..Default::default()
                    },
                );
                self.undo.push(Patch {
                    layer: self.layer,
                    created: Some((id, self.id, None)),
                    ..Default::default()
                });
                self.redo.clear();
                self.dirty = true;
                self.map_changed = true;
                selected = Some(id);
                edit.create = false;
            }
        }
        if let Some(id) = selected {
            if self.edit.frame {
                let region = self.map.set.tiles[&id].region;
                if self.map.set.tiles[&id].atlas == atlas_id {
                    self.change(|tile, _| {
                        tile.animation
                            .push(amper_2d::tilemap::Frame { region, ms: 120 })
                    });
                    self.edit.frame = false;
                }
            } else {
                self.id = id;
                self.edit.polygon.clear();
                self.edit.entry = None;
            }
        }
        let center = base + Vec2::new(atlas_width + 80., 96.);
        self.preview(self.id, 0, center, 128., |a, b, t, c| {
            f.lines.push((a, b, t, c))
        });
        f.labels.push((
            center - Vec2::new(64., 96.),
            if self.edit.peers {
                "Terrain bits  >"
            } else {
                "Collision  >"
            }
            .into(),
            BLUE,
        ));
        let q = click.map(|p| p + base - center);
        if q.is_some_and(|p| p.x.abs() < 70. && (-96. ..-68.).contains(&p.y)) {
            self.edit.peers = !self.edit.peers;
        }
        let size = Vec2::from_array(self.map.set.size.map(|n| n as f32));
        if self.edit.peers {
            let t = self.map.set.terrains.values().nth(self.terrain);
            let mask = t
                .and_then(|t| t.variants.iter().find(|(_, v)| **v == self.id))
                .map_or(0, |(&k, _)| k);
            let mask = self
                .edit
                .draft
                .filter(|d| d.0 == self.terrain && d.1 == self.id)
                .map_or(mask, |d| d.2);
            let grid = &self.map.set.grid;
            let bits = t.map_or(0, |t| t.mode.bits(grid));
            let mut toggle = None;
            for (i, &d) in grid
                .neighbors()
                .iter()
                .chain(&[[1, 1], [-1, 1], [-1, -1], [1, -1]])
                .take(8)
                .enumerate()
            {
                let bit = 1 << i;
                if bits & bit == 0 {
                    continue;
                }
                let pt = Vec2::from_array(grid.center(d)) * 48.;
                if q.is_some_and(|p| (p - pt).abs().max_element() < 16.) {
                    toggle = Some(bit);
                }
                f.lines.push((
                    center + pt - Vec2::X * 3.,
                    center + pt + Vec2::X * 3.,
                    26.,
                    if mask & bit != 0 {
                        BLUE
                    } else {
                        [0.12, 0.15, 0.22, 1.]
                    },
                ));
            }
            if let Some(bit) = toggle {
                self.peer(bit);
            }
        } else {
            if let Some(p) = q.filter(|p| p.abs().max_element() <= 64.) {
                self.edit.polygon.push((p * size / 128.).round().to_array());
            }
            for shape in self.map.set.tiles[&self.id]
                .collision
                .iter()
                .chain([&self.edit.polygon])
            {
                let pos = |p| center + Vec2::from_array(p) / size * 128.;
                for (&a, &b) in shape.iter().zip(shape.iter().cycle().skip(1)) {
                    f.lines.push((pos(a), pos(b), 2., BLUE));
                    f.lines.push((pos(a), pos(a) + Vec2::X, 6., WHITE));
                }
            }
        }
        let tile = &self.map.set.tiles[&self.id];
        let t = self.map.set.terrains.iter().nth(self.terrain);
        let data = self
            .edit
            .entry
            .clone()
            .unwrap_or_else(|| serde_json::to_string(&tile.data).unwrap());
        let controls = [
            if self.edit.peers {
                t.map_or("New terrain".into(), |(name, _)| format!("{name} >"))
            } else {
                "Finish shape".into()
            },
            if self.edit.peers {
                t.map_or("Mode".into(), |(_, t)| format!("{:?} >", t.mode))
            } else {
                "Remove".into()
            },
            format!("Weight {:.2} −", tile.probability.unwrap_or(1.)),
            "Weight +".into(),
            if self.edit.frame {
                "Pick region".into()
            } else {
                format!("Frames {} +", tile.animation.len())
            },
            "Remove last".into(),
            format!("{} ms −", tile.animation.last().map_or(0, |f| f.ms)),
            "Time +".into(),
        ];
        let start = base + Vec2::X * (atlas_width + 164.);
        let mut action = None;
        for (i, label) in controls.into_iter().enumerate() {
            let p = start + Vec2::new((i % 2) as f32 * 134., (i / 2) as f32 * 32.);
            f.lines.push((
                p + Vec2::splat(13.),
                p + Vec2::new(113., 13.),
                26.,
                [0.075, 0.11, 0.16, 1.],
            ));
            f.labels.push((
                p + Vec2::new(6., 3.),
                label.chars().take(15).collect(),
                WHITE,
            ));
            if click.is_some_and(|m| {
                let d = m + base - p;
                d.min_element() >= 0. && d.x < 126. && d.y < 28.
            }) {
                action = Some(i);
            }
        }
        let field = start + Vec2::Y * 132.;
        f.labels.push((
            field,
            format!(
                "Data   {}",
                data.chars()
                    .rev()
                    .take(24)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            ),
            if self.edit.entry.is_some() {
                BLUE
            } else {
                WHITE
            },
        ));
        if click.is_some_and(|p| p.x > atlas_width + 164. && (132. ..160.).contains(&p.y)) {
            self.edit.entry = Some(data);
        }
        let index = self.terrain;
        match action {
            Some(0) if self.edit.peers => {
                if self.map.set.terrains.is_empty() {
                    let fallback = self.id;
                    self.change(|_, ts| {
                        ts.insert(
                            "Terrain".into(),
                            TerrainSet {
                                fallback,
                                ..Default::default()
                            },
                        );
                    });
                } else {
                    self.terrain = (index + 1) % self.map.set.terrains.len();
                }
            }
            Some(1) if self.edit.peers => {
                self.edit.draft = None;
                self.change(|_, ts| {
                    if let Some(t) = ts.values_mut().nth(index) {
                        t.mode = match t.mode {
                            MatchMode::Sides => MatchMode::Corners,
                            MatchMode::Corners => MatchMode::Connect,
                            MatchMode::Connect => MatchMode::Sides,
                        };
                    }
                })
            }
            Some(0) => {
                let shape = self.edit.polygon.clone();
                self.change(|t, _| t.collision.push(shape));
                if self.status.is_empty() {
                    self.edit.polygon.clear();
                }
            }
            Some(1) => {
                if self.edit.polygon.pop().is_none() {
                    self.change(|t, _| {
                        t.collision.pop();
                        let left = t.collision.len();
                        t.one_way_polygons.retain(|i| *i < left);
                    });
                }
            }
            Some(i @ (2 | 3)) => self.change(|t, _| {
                t.probability =
                    Some((t.probability.unwrap_or(1.) + if i == 2 { -0.1 } else { 0.1 }).max(0.))
            }),
            Some(4) => self.edit.frame = !self.edit.frame,
            Some(5) => self.change(|t, _| {
                t.animation.pop();
            }),
            Some(i @ (6 | 7)) => self.change(|t, _| {
                if let Some(frame) = t.animation.last_mut() {
                    frame.ms = if i == 6 {
                        frame.ms.saturating_sub(10).max(10)
                    } else {
                        frame.ms.saturating_add(10)
                    };
                }
            }),
            _ => {}
        }
    }
}
