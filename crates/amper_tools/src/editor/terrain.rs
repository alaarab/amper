//! Scene terrain authoring. Keep original PNGs immutable.
use super::*;
use amper_assets::terrain::StrokeUndo;
use amper_assets::terrain::{Manifest, Stroke, Terrain, Tool};
use std::path::PathBuf;

pub(super) struct TerrainPanel {
    path: PathBuf,
    source: String,
    dirty: bool,
    manifest: Manifest,
    field: Terrain,
    groups: amper_client::editor::ResourceGroups,
    numeric: amper_client::editor::PanelNumber,
    brush: Stroke,
    layer: usize,
    uploaded: bool,
    first: usize,
    redo: Vec<Stroke>,
    undo: Vec<StrokeUndo>,
    pending: StrokeUndo,
    drag: Option<Tool>,
    captured: bool,
    overview: bool,
    compact_tiles: bool,
    elapsed: f32,
    hover: Option<Vec2>,
    region: [std::ops::Range<usize>; 2],
    span: usize,
    corner: [usize; 2],
    focus: Option<Vec3>,
    status: String,
}
impl Drop for TerrainPanel {
    fn drop(&mut self) {
        if !self.dirty {
            return;
        }
        self.finish();
        if let Err(e) = self.recovery() {
            eprintln!("Failed to preserve terrain draft: {e}");
        }
    }
}
impl TerrainPanel {
    fn recovery(&self) -> Result<(), Error> {
        let tmp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        serde_json::to_writer(tmp.as_file(), &(&self.source, &self.manifest))?;
        tmp.persist(self.path.with_extension("amper-terrain-draft"))
            .map_err(|e| e.error)?;
        Ok(())
    }

    pub(super) fn open(path: PathBuf) -> Result<Self, Error> {
        let source = std::fs::read_to_string(&path)?;
        let mut manifest: Manifest = serde_json::from_str(&source)?;
        let mut recovered = false;
        let draft = path.with_extension("amper-terrain-draft");
        if let Ok(bytes) = std::fs::read(draft)
            && let Ok((base, changes)) = serde_json::from_slice::<(String, Manifest)>(&bytes)
            && base == source
        {
            manifest = changes;
            recovered = true;
        }
        let field = Self::load(&path, &manifest)?;
        Ok(Self {
            path,
            source,
            dirty: recovered,
            manifest,
            field,
            groups: Default::default(),
            numeric: Default::default(),
            brush: Stroke {
                tool: Tool::Raise,
                radius: 6.,
                strength: 0.5,
                falloff: 0.75,
                points: vec![],
            },
            layer: 0,
            uploaded: false,
            first: 0,
            redo: vec![],
            undo: vec![],
            pending: StrokeUndo::default(),
            drag: None,
            captured: false,
            overview: false,
            compact_tiles: false,
            elapsed: 0.,
            hover: None,
            region: [0..0, 0..0],
            span: 0,
            corner: [0; 2],
            focus: None,
            status: if recovered { "Recovered" } else { "Ready" }.into(),
        })
    }
    fn load(path: &Path, m: &Manifest) -> Result<Terrain, Error> {
        m.load(|name| Ok(std::fs::read(path.parent().unwrap().join(name))?))
    }
    fn action(&mut self, id: usize) -> Result<(), Error> {
        let b = &mut self.brush;
        match id {
            0..=6 => {
                b.tool = [
                    Tool::Raise,
                    Tool::Lower,
                    Tool::Smooth,
                    Tool::Flatten(0.),
                    Tool::Paint(self.layer),
                    Tool::Cut,
                    Tool::Fill,
                ][id]
            }
            7 | 8 => b.radius = (b.radius + if id == 7 { -1. } else { 1. }).clamp(1., 256.),
            9 | 10 => {
                b.strength = (b.strength + if id == 9 { -0.05 } else { 0.05 }).clamp(0.05, 1.)
            }
            11 | 12 => b.falloff = (b.falloff + if id == 11 { -0.05 } else { 0.05 }).clamp(0., 1.),
            13 => {
                self.layer = (self.layer + 1) % self.manifest.layers.len();
                b.tool = Tool::Paint(self.layer);
            }
            18 => self.compact_tiles = true,
            17 => self.overview = !self.overview,
            14 => {
                if let Some(old) = self.manifest.strokes.pop() {
                    if !self
                        .undo
                        .pop()
                        .is_some_and(|delta| delta.restore(&mut self.field))
                    {
                        match Self::load(&self.path, &self.manifest) {
                            Ok(field) => self.field = field,
                            Err(e) => {
                                self.manifest.strokes.push(old);
                                return Err(e);
                            }
                        }
                    }
                    self.redo.push(old);
                    self.dirty = true;
                    self.status = "Edited".into();
                }
            }
            15 => {
                if let Some(old) = self.redo.pop() {
                    for &p in &old.points {
                        self.field.dab_with_undo(&old, p, Some(&mut self.pending))?;
                    }
                    self.remember();
                    self.manifest.strokes.push(old);
                    self.dirty = true;
                    self.status = "Edited".into();
                }
            }
            16 => {
                if std::fs::read_to_string(&self.path)? != self.source {
                    return Err("File changed".into());
                }
                let json = self.manifest.json()?;
                let tmp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
                std::fs::write(tmp.path(), &json)?;
                tmp.persist(&self.path).map_err(|e| e.error)?;
                self.source = json;
                self.dirty = false;
                let draft = self.path.with_extension("amper-terrain-draft");
                if draft.exists() {
                    std::fs::remove_file(draft)?;
                }
                self.status = "Saved".into();
            }
            _ => {}
        }
        Ok(())
    }
    fn paint(&mut self, p: [usize; 2]) -> Result<(), Error> {
        let b = &mut self.brush;
        if self.drag.is_none() && b.points.last() == Some(&p) {
            return Ok(());
        }
        if b.points.is_empty() && matches!(b.tool, Tool::Flatten(_)) {
            b.tool = Tool::Flatten(self.field.sample(p[0], p[1]));
        }
        let start = b.points.last().copied().unwrap_or(p);
        let n = start[0].abs_diff(p[0]).max(start[1].abs_diff(p[1])).max(1);
        let n = n.div_ceil((b.radius as usize / 4).max(1));
        for i in 1..=n {
            let point = std::array::from_fn(|k| (start[k] * (n - i) + p[k] * i + n / 2) / n);
            self.field
                .dab_with_undo(b, point, Some(&mut self.pending))?;
            b.points.push(point);
        }

        self.dirty = true;
        self.status = "Edited".into();
        Ok(())
    }
    fn remember(&mut self) {
        if self.undo.len() == 8 {
            self.undo.remove(0);
        }
        self.undo.push(std::mem::take(&mut self.pending));
    }
    fn finish(&mut self) {
        if !self.brush.points.is_empty() {
            self.remember();
            self.manifest.strokes.push(self.brush.clone());
            self.brush.points.clear();
            self.redo.clear();
        }
    }
}
impl EditorPanel<PanelCx<'_>> for TerrainPanel {
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        240.
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        let origin = Vec2::new(b.x, b.y);
        // DevOverlay paints panel rectangles over lines. Keep the terrain and
        // its backdrop in the same ordered line pass.
        for row in 0..24 {
            let y = (row as f32 + 0.5) * b.height / 24.;
            cx.frame.lines.push((
                origin + Vec2::new(6., y),
                origin + Vec2::new(b.width - 6., y),
                b.height / 24. + 1.,
                [0.063, 0.078, 0.105, 1.],
            ));
        }
        let mut shortcut = None;
        if self.drag.is_none() {
            for key in cx.keys.iter().filter(|k| k.pressed && !k.repeat) {
                match key.physical {
                    PhysicalKey::Code(KeyZ) => shortcut = Some(14),
                    PhysicalKey::Code(KeyY) => shortcut = Some(15),
                    PhysicalKey::Code(KeyS) => shortcut = Some(16),
                    PhysicalKey::Code(Escape) => *cx.focused = false,
                    _ => {}
                }
            }
        }
        if let Some(id) = shortcut
            && let Err(e) = self.action(id)
        {
            self.status = e.to_string();
        }
        let compact = b.width < 704.;
        let narrow = b.width < 530.;
        if narrow && self.compact_tiles && b.width >= 300. {
            let mouse = cx.cursor.map(|m| m - origin);
            cx.frame.labels.push((
                origin + Vec2::new(12., 8.),
                "LAYERS     Scroll for more".into(),
                [0.24, 0.86, 1., 1.],
            ));
            self.palette(
                cx,
                origin - Vec2::X * 528.,
                mouse.map(|m| m + Vec2::X * 528.),
                b.width + 528.,
            );
            cx.frame.labels.push((
                origin + Vec2::new(12., 172.),
                "Back to brush".into(),
                [0.8, 0.91, 1., 1.],
            ));
            if cx.pressed {
                self.compact_tiles = false;
            }
            return;
        }
        let map_only = narrow && self.overview;
        let origin = if narrow && !map_only {
            origin - Vec2::X * 230.
        } else {
            origin
        };
        let mouse = cx.cursor.map(|p| p - origin);
        let white = [0.83, 0.89, 0.96, 1.];
        let cyan = [0.24, 0.86, 1., 1.];
        if b.width < 300. || b.height < 238. {
            self.end_drag();
            cx.frame.labels.push((
                Vec2::new(b.x, b.y) + Vec2::splat(12.),
                "Terrain • Enlarge window".into(),
                white,
            ));
            return;
        }
        let [w, d] = self.field.dimensions();
        if self.span == 0 {
            self.span = w.max(d);
        }
        let map_mouse = mouse.filter(|_| !compact || self.overview);
        if let Some(local) = map_mouse
            .map(|m| (m - Vec2::splat(12.)) / 216.)
            .filter(|m| m.min_element() >= 0. && m.max_element() < 1.)
            && cx.wheel != 0.
        {
            let span = if cx.wheel > 0. {
                (self.span / 2).max(16)
            } else {
                (self.span * 2).min(w.max(d))
            };
            for (k, n) in [w, d].into_iter().enumerate() {
                self.corner[k] = ((self.corner[k] as f32
                    + local[k] * (self.span as f32 - span as f32))
                    .round() as usize)
                    .min(n.saturating_sub(span));
            }
            self.span = span;
        }
        let [left, top] = self.corner;
        let scale = 216. / self.span as f32;
        let offset = Vec2::splat(12.);
        let pos = map_mouse.map(|m| (m - offset) / scale).filter(|m| {
            m.x >= 0.
                && m.y >= 0.
                && m.x < (w - left).min(self.span) as f32
                && m.y < (d - top).min(self.span) as f32
        });
        if cx.pressed {
            self.end_drag();
        }
        if let Some(m) = pos
            && (cx.pressed || cx.held)
        {
            let x = left + m.x as usize;
            let z = top + m.y as usize;
            let s = self.field.spacing();
            self.focus = Some(Vec3::new(
                x as f32 * s,
                self.field.sample(x, z),
                z as f32 * s,
            ));
        }
        if cx.pressed {
            *cx.focused = true;
        }
        let mut clicked = None;
        if map_only {
            cx.frame
                .labels
                .push((origin + Vec2::new(238., 12.), "Brush".into(), cyan));
            if cx.pressed && mouse.is_some_and(|m| m.x >= 230.) {
                self.overview = false;
            }
        } else {
            let mut button = |id, x, y, width, name: String, selected| {
                let p = Vec2::new(x, y);
                let over = mouse.is_some_and(|m| {
                    (m - p).min_element() >= 0. && m.x < x + width && m.y < y + 26.
                });
                cx.frame.lines.push((
                    origin + p + Vec2::new(12., 13.),
                    origin + p + Vec2::new(width - 11.9, 13.),
                    25.,
                    if selected {
                        [0.05, 0.34, 0.44, 1.]
                    } else if over {
                        [0.2, 0.28, 0.38, 1.]
                    } else {
                        [0.1, 0.15, 0.21, 1.]
                    },
                ));
                cx.frame
                    .labels
                    .push((origin + p + Vec2::new(6., 3.), name, white));
                if over && (cx.pressed || (cx.wheel != 0. && (7..=12).contains(&id))) {
                    clicked = Some(if cx.wheel != 0. && !cx.pressed {
                        7 + (id - 7) / 2 * 2 + usize::from(cx.wheel > 0.)
                    } else {
                        id
                    });
                }
            };
            let active = match self.brush.tool {
                Tool::Raise => 0,
                Tool::Lower => 1,
                Tool::Smooth => 2,
                Tool::Flatten(_) => 3,
                Tool::Paint(_) => 4,
                Tool::Cut => 5,
                Tool::Fill => 6,
            };
            for (i, label) in [
                "Raise", "Lower", "Smooth", "Flatten", "Paint", "Cut", "Fill",
            ]
            .iter()
            .enumerate()
            {
                button(
                    i,
                    242. + 70. * (i % 4) as f32,
                    36. + 30. * (i / 4) as f32,
                    66.,
                    label.to_string(),
                    active == i,
                );
            }
            if narrow {
                button(18, 452., 66., 66., "Tiles".into(), false);
            } else if compact {
                button(
                    17,
                    452.,
                    66.,
                    66.,
                    if self.overview { "Tiles" } else { "Map" }.into(),
                    false,
                );
            }
            for i in 0..6 {
                button(
                    7 + i,
                    242. + 92. * (i / 2) as f32 + 61. * (i % 2) as f32,
                    121.,
                    24.,
                    if i % 2 == 0 { "-" } else { "+" }.into(),
                    false,
                );
            }
            if narrow {
                button(17, 452., 157., 66., "Map".into(), false);
            }
            button(
                13,
                242.,
                157.,
                if narrow { 204. } else { 276. },
                format!(
                    "Layer {}   {}",
                    self.layer + 1,
                    Path::new(&self.manifest.layers[self.layer])
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .chars()
                        .take(if narrow { 13 } else { 20 })
                        .collect::<String>()
                ),
                false,
            );
            for (i, label) in ["Undo", "Redo", "Save"].iter().enumerate() {
                button(
                    14 + i,
                    242. + 94. * i as f32,
                    201.,
                    88.,
                    label.to_string(),
                    i == 2,
                );
            }
            if let Some(id) = clicked
                && let Err(e) = self.action(id)
            {
                self.status = e.to_string();
            }
            let mut label = |x, y, s| cx.frame.labels.push((origin + Vec2::new(x, y), s, cyan));
            label(
                242.,
                9.,
                format!(
                    "TERRAIN    {w} × {d}    {}",
                    self.status.chars().take(14).collect::<String>()
                ),
            );
            for (i, (name, value)) in [
                ("Radius", self.brush.radius),
                ("Strength", self.brush.strength * 100.),
                ("Falloff", self.brush.falloff * 100.),
            ]
            .iter()
            .enumerate()
            {
                let x = 242. + 92. * i as f32;
                label(x, 97., name.to_string());
                label(
                    x + 29.,
                    124.,
                    format!("{value:.0}{}", if i == 0 { "" } else { "%" }),
                );
            }
            if !compact {
                label(
                    540.,
                    9.,
                    format!(
                        "LAYERS    {} / {}",
                        self.layer + 1,
                        self.manifest.layers.len()
                    ),
                );
                label(540., 161., "Shift Invert   Ctrl Smooth".into());
                label(540., 190., "[ ] Size   F8 Assets".into());
                self.palette(cx, origin, mouse, b.width);
            }
            if narrow {
                return;
            }
            if compact && !self.overview {
                self.palette(
                    cx,
                    origin - Vec2::X * 528.,
                    mouse.map(|m| m + Vec2::X * 528.),
                    730.,
                );
                return;
            }
        }
        let step = self.span.div_ceil(72);
        for z in (top..d.min(top + self.span)).step_by(step) {
            for x in (left..w.min(left + self.span)).step_by(step) {
                let point =
                    origin + offset + Vec2::new((x - left) as f32, (z - top) as f32) * scale;
                let size = step as f32 * scale;
                let h = self.field.sample(x, z);
                let [lo, hi] = self.manifest.elevation;
                let light = (0.4
                    + 0.5 * (h - lo) / (hi - lo).max(1.)
                    + 0.15
                        * (h - self
                            .field
                            .sample(x.saturating_sub(step), z.saturating_sub(step))))
                .clamp(0.15, 1.);
                let map = &self.field.splats()[self.layer / 4].mips[0];
                let idx = (z * map.height as usize / d * map.width as usize
                    + x * map.width as usize / w)
                    * 4
                    + self.layer % 4;
                let a = map.bytes[idx] as f32 / 255.;
                let color = if self.field.hole(x, z) {
                    [0.05, 0.06, 0.09, 1.]
                } else {
                    [
                        light * (0.42 + 0.5 * a),
                        light * 0.78,
                        light * (0.72 - 0.32 * a),
                        1.,
                    ]
                };
                let p = point + Vec2::Y * size * 0.5;
                cx.frame
                    .lines
                    .push((p, p + Vec2::X * size, size + 0.3, color));
            }
        }
        let [rx, rz] = &self.region;
        if !rx.is_empty() && (rx.len() < w - 1 || rz.len() < d - 1) {
            let pixel = |x, z| {
                origin
                    + offset
                    + ((Vec2::new(x as f32, z as f32) - Vec2::new(left as f32, top as f32)) * scale)
                        .clamp(Vec2::ZERO, Vec2::splat(216.))
            };
            let a = pixel(rx.start, rz.start);
            let c = pixel(rx.end, rz.end);
            let b = Vec2::new(c.x, a.y);
            let d = Vec2::new(a.x, c.y);
            for (u, v) in [(a, b), (b, c), (c, d), (d, a)] {
                if u != v {
                    cx.frame.lines.push((u, v, 1.5, cyan));
                }
            }
        }
        if let Some(m) = pos.or_else(|| self.hover.map(|p| p - Vec2::new(left as f32, top as f32)))
        {
            let point = |i: f32| {
                origin
                    + offset
                    + m * scale
                    + Vec2::from_angle(i * std::f32::consts::TAU / 32.)
                        * (self.brush.radius * scale).min(216.)
            };
            for i in 0..32 {
                let inside = |p: Vec2| {
                    (p - origin - offset).min_element() >= 0.
                        && (p - origin - offset).max_element() <= 216.
                };
                if !inside(point(i as f32)) || !inside(point(i as f32 + 1.)) {
                    continue;
                }
                cx.frame
                    .lines
                    .push((point(i as f32), point(i as f32 + 1.), 1.5, white));
            }
        }
    }
}

#[test]
fn terrain_drag_undo_redo_and_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("terrain.json");
    for (name, gray) in [("h", true), ("s", false)] {
        let mut png = png::Encoder::new(
            std::fs::File::create(dir.path().join(name)).unwrap(),
            33,
            33,
        );
        png.set_color(if gray {
            png::ColorType::Grayscale
        } else {
            png::ColorType::Rgba
        });
        png.write_header()
            .unwrap()
            .write_image_data(&vec![0; 33 * 33 * if gray { 1 } else { 4 }])
            .unwrap();
    }
    std::fs::write(&path,r#"{"heightmap":"h","spacing":1,"elevation":[0,1],"layers":["s"],"splats":["s"],"tile_metres":2}"#).unwrap();
    let mut p = TerrainPanel::open(path.clone()).unwrap();
    p.paint([0, 0]).unwrap();
    p.paint([32, 32]).unwrap();
    p.finish();
    let height = p.field.sample(16, 16);
    assert!(height > 0.);
    p.action(14).unwrap();
    assert_eq!(p.field.sample(16, 16), 0.);
    p.action(15).unwrap();
    drop(p);
    let mut p = TerrainPanel::open(path.clone()).unwrap();
    assert_eq!(p.status, "Recovered");
    assert!(p.dirty);
    assert_eq!(p.field.sample(16, 16), height);
    p.action(16).unwrap();
    assert!(!path.with_extension("amper-terrain-draft").exists());
    assert_eq!(
        TerrainPanel::open(path.clone())
            .unwrap()
            .field
            .sample(16, 16),
        height
    );
    std::fs::write(path, "changed").unwrap();
    assert!(p.action(16).is_err());
}

mod draw;
mod palette;
mod viewport;

#[derive(Clone)]
pub(super) struct Shared(std::rc::Rc<std::cell::RefCell<State>>);
struct State {
    path: PathBuf,
    panel: Option<TerrainPanel>,
    setup: bool,
    visible: bool,
    editing: bool,
    metres: u32,
    samples: u32,
    error: String,
    transform: glam::Affine3A,
}
fn node(scene: &dyn SceneAdapter) -> Option<String> {
    scene.ids().into_iter().find(|id| {
        scene
            .read(id)
            .is_some_and(|e| e.components.contains_key("Terrain"))
    })
}
impl Shared {
    pub(super) fn unsaved(&self) -> bool {
        self.0.borrow().panel.as_ref().is_some_and(|p| p.dirty)
    }
    pub(super) fn finish_close(&self, save: bool) -> Result<(), Error> {
        if let Some(p) = &mut self.0.borrow_mut().panel
            && p.dirty
        {
            if save {
                p.finish();
                p.action(16)?;
            } else {
                let draft = p.path.with_extension("amper-terrain-draft");
                if draft.exists() {
                    std::fs::remove_file(draft)?;
                }
                p.dirty = false;
            }
        }
        Ok(())
    }
    pub(super) fn new(path: PathBuf) -> Self {
        Self(std::rc::Rc::new(std::cell::RefCell::new(State {
            path,
            panel: None,
            setup: false,
            visible: false,
            editing: false,
            metres: 32,
            samples: 65,
            error: String::new(),
            transform: glam::Affine3A::IDENTITY,
        })))
    }
    pub(super) fn attach(
        &self,
        editor: &mut Editor,
        scene: &mut dyn SceneAdapter,
    ) -> Result<(), Error> {
        let mut state = self.0.borrow_mut();
        if state.panel.is_none() {
            state.panel = Some(TerrainPanel::open(state.path.clone())?);
        }
        let id = if let Some(id) = node(scene) {
            id
        } else {
            let id = (1..=10000)
                .map(|i| {
                    if i == 1 {
                        "Terrain".into()
                    } else {
                        format!("Terrain{i}")
                    }
                })
                .find(|id| scene.read(id).is_none())
                .ok_or("No available terrain name")?;
            let mut entity = amper_edit::Entity::default();
            entity.components.entry("Terrain".into()).or_default();
            editor.history.set(scene, &id, Some(entity))?;
            id
        };
        editor.select_many([id]);
        state.setup = false;
        state.error.clear();
        Ok(())
    }
    pub(super) fn sync(&self, editor: &mut Editor, scene: &mut dyn SceneAdapter) {
        let id = node(scene);
        let mut state = self.0.borrow_mut();
        if std::mem::take(&mut editor.add_terrain) {
            if let Some(id) = &id {
                editor.select_many([id.clone()]);
                state.setup = state.panel.is_none();
            } else {
                state.setup = true;
            }
        }
        if id.is_some() && state.panel.is_none() && state.error.is_empty() {
            match TerrainPanel::open(state.path.clone()) {
                Ok(p) => state.panel = Some(p),
                Err(e) => {
                    state.error = e.to_string();
                    state.setup = true;
                }
            }
        }
        state.visible = id.as_ref().is_some_and(|i| editor.visible(i));
        if let Some(entity) = id.as_ref().and_then(|i| scene.world_entity(i)) {
            state.transform = entity.transform.affine();
        }
        state.editing = state.visible
            && state.panel.is_some()
            && editor.selection().count() == 1
            && id
                .as_ref()
                .is_some_and(|i| editor.selected(i) && !editor.locked.contains(i));
        editor.terrain_edit = state.editing;
        if !state.editing
            && let Some(p) = state.panel.as_mut()
        {
            p.end_drag();
            p.captured = false;
            p.compact_tiles = false;
            p.overview = false;
            p.finish();
            p.hover = None;
        }
    }
    pub(super) fn frame(&self) -> (Vec3, f32) {
        let state = self.0.borrow();
        let t = &state.panel.as_ref().unwrap().field;
        let [w, d] = t.dimensions();
        let x = w / 2;
        let z = d / 2;
        (
            state.transform.transform_point3(Vec3::new(
                x as f32 * t.spacing(),
                t.sample(x, z),
                z as f32 * t.spacing(),
            )),
            t.spacing() * w.max(d).min(64) as f32 * 0.82,
        )
    }
    pub(super) fn take_focus(&self) -> Option<Vec3> {
        let mut state = self.0.borrow_mut();
        let p = state.panel.as_mut()?.focus.take()?;
        Some(state.transform.transform_point3(p))
    }
    pub(super) fn resize(&self, up: bool) {
        if let Some(p) = self.0.borrow_mut().panel.as_mut() {
            p.end_drag();
            p.finish();
            let _ = p.action(if up { 8 } else { 7 });
        }
    }
}
impl EditorPanel<PanelCx<'_>> for Shared {
    fn inspects_resource(&self) -> bool {
        self.0.borrow().editing
    }
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        let s = self.0.borrow();
        if s.editing {
            240.
        } else if s.setup {
            116.
        } else {
            0.
        }
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, bounds: Bounds) {
        let mut state = self.0.borrow_mut();
        if state.editing {
            let p = state.panel.as_mut().unwrap();
            if let Some((i, v)) = p.numeric.update(cx) {
                match i {
                    0 => p.brush.radius = v.clamp(1., 256.) as f32,
                    1 => p.brush.strength = v.clamp(0.05, 1.) as f32,
                    _ => p.brush.falloff = v.clamp(0., 1.) as f32,
                }
            }
            if let Some(r) = cx.resource_bounds {
                let base = Vec2::new(r.x, r.y);
                p.groups.filter(cx, base, 44.);
                let point = cx.cursor.map(|v| v - base);
                let click = point.filter(|_| cx.pressed);
                cx.frame
                    .panels
                    .push(Rect::new(base, Vec2::new(r.width, r.height)));
                let mut text = |x, y, t: String| {
                    cx.frame
                        .labels
                        .push((base + Vec2::new(x, y), t, [0.76, 0.91, 1., 1.]))
                };
                text(18., 16., "Terrain".into());
                text(18., 72., p.groups.title(0, click, 72., "Brush"));
                for (i, (name, v)) in [
                    ("Radius", p.brush.radius),
                    ("Strength", p.brush.strength),
                    ("Falloff", p.brush.falloff),
                ]
                .into_iter()
                .enumerate()
                {
                    if p.groups.closed[0] || (!p.groups.matches(name) && !p.groups.matches("Brush"))
                    {
                        continue;
                    }
                    let y = 112. + i as f32 * 38.;
                    text(24., y, name.into());
                    text(166., y, "−".into());
                    text(
                        193.,
                        y,
                        p.numeric.display(i).unwrap_or_else(|| format!("{v:.3}")),
                    );
                    if cx.pressed
                        && point.is_some_and(|q| {
                            (y - 5. ..y + 24.).contains(&q.y) && (190. ..270.).contains(&q.x)
                        })
                    {
                        p.numeric.start(i);
                        *cx.focused = true;
                    }
                    text(285., y, "+".into());
                    if cx.pressed
                        && let Some(q) = point
                        && (y - 5. ..y + 24.).contains(&q.y)
                        && ((152. ..190.).contains(&q.x) || (270. ..314.).contains(&q.x))
                    {
                        let _ = p.action(7 + 2 * i + usize::from(q.x > 250.));
                    }
                }
                let y = if p.groups.closed[0] { 112. } else { 248. };
                text(18., y, p.groups.title(1, click, y, "Paint layer"));
                if !p.groups.closed[1]
                    && (p.groups.matches("Paint layer")
                        || p.groups.matches(&p.manifest.layers[p.layer]))
                {
                    text(
                        24.,
                        y + 38.,
                        format!(
                            "{} / {}    ‹ Prev    Next ›",
                            p.layer + 1,
                            p.manifest.layers.len()
                        ),
                    );
                    text(
                        24.,
                        y + 74.,
                        Path::new(&p.manifest.layers[p.layer])
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .chars()
                            .take(29)
                            .collect(),
                    );
                    text(24., 378., "Click a value to type".into());
                    if cx.pressed
                        && let Some(q) = point
                        && (y + 32. ..y + 65.).contains(&q.y)
                        && (96. ..275.).contains(&q.x)
                    {
                        if q.x < 185. {
                            let n = p.manifest.layers.len();
                            p.layer = (p.layer + 2 * n - 2) % n;
                        }
                        let _ = p.action(13);
                    }
                }
            }
            return p.show(cx, bounds);
        }
        if !state.setup {
            return;
        }
        let origin = Vec2::new(bounds.x + 12., bounds.y + 8.);
        cx.frame.panels.push(Rect::new(
            Vec2::new(bounds.x, bounds.y),
            Vec2::new(bounds.width, bounds.height),
        ));
        let existing = state.path.exists();
        let white = [0.85, 0.93, 1., 1.];
        cx.frame.labels.push((
            origin,
            if existing {
                "Attach terrain.json".into()
            } else {
                "Create terrain".into()
            },
            white,
        ));
        let mut go = false;
        for (i, text) in [
            format!("Size   {} m", state.metres),
            format!("Grid   {} × {}", state.samples, state.samples),
            if existing { "Attach" } else { "Create" }.into(),
            "Cancel".into(),
        ]
        .into_iter()
        .enumerate()
        {
            if existing && i < 2 {
                continue;
            }
            let cols = if bounds.width < 600. || existing {
                2
            } else {
                4
            };
            let step = ((bounds.width - 24.) / cols as f32).clamp(44., 148.);
            let index = if existing { i - 2 } else { i };
            let p = origin
                + Vec2::new(
                    (index % cols) as f32 * step,
                    30. + (index / cols) as f32 * 36.,
                );
            let hover = cx.cursor.is_some_and(|m| {
                (m - p).min_element() >= 0. && m.x < p.x + step - 8. && m.y < p.y + 32.
            });
            cx.frame.lines.push((
                p + Vec2::splat(16.),
                p + Vec2::new(step - 24., 16.),
                32.,
                if hover || i == 2 {
                    [0.04, 0.37, 0.46, 1.]
                } else {
                    [0.1, 0.15, 0.21, 1.]
                },
            ));
            cx.frame.labels.push((p + Vec2::new(8., 6.), text, white));
            if hover && cx.pressed {
                match i {
                    0 => {
                        state.metres = if state.metres >= 256 {
                            16
                        } else {
                            state.metres * 2
                        }
                    }
                    1 => {
                        state.samples = if state.samples >= 513 {
                            33
                        } else {
                            state.samples * 2 - 1
                        }
                    }
                    2 => go = true,
                    _ => state.setup = false,
                }
            }
        }
        cx.frame
            .labels
            .push((origin + Vec2::Y * 76., state.error.clone(), white));
        if go {
            let result = if existing { Ok(()) } else { state.create() };
            drop(state);
            if let Err(e) = result.and_then(|_| self.attach(cx.editor, cx.scene)) {
                self.0.borrow_mut().error = e.to_string();
            }
        }
    }
}
impl State {
    fn create(&self) -> Result<(), Error> {
        let root = self.path.parent().unwrap();
        let dir = tempfile::Builder::new()
            .prefix("terrain-")
            .tempdir_in(root)?;
        let png = |name: &str, n: u32, kind, data: Vec<u8>| -> Result<String, Error> {
            let path = dir.path().join(name);
            let mut enc = png::Encoder::new(std::fs::File::create(&path)?, n, n);
            enc.set_color(kind);
            enc.write_header()?.write_image_data(&data)?;
            Ok(path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/"))
        };
        let n = self.samples;
        let mut layers = vec![];
        for (name, pixels) in starter_tiles() {
            layers.push(png(name, 32, png::ColorType::Rgba, pixels)?);
        }
        let m = Manifest {
            heightmap: png(
                "height.png",
                n,
                png::ColorType::Grayscale,
                vec![0; (n * n) as usize],
            )?,
            spacing: self.metres as f32 / (n - 1) as f32,
            elevation: [0., 16.],
            splats: vec![png(
                "weights.png",
                n,
                png::ColorType::Rgba,
                [255, 0, 0, 0].repeat((n * n) as usize),
            )?],
            layers,
            tile_metres: 3.,
            periods: vec![],
            strokes: vec![],
            detail: vec![],
        };
        let file = tempfile::NamedTempFile::new_in(root)?;
        std::fs::write(file.path(), m.json()?)?;
        file.persist_noclobber(&self.path).map_err(|e| e.error)?;
        let _ = dir.keep();
        Ok(())
    }
}
fn starter_tiles() -> impl Iterator<Item = (&'static str, Vec<u8>)> {
    [
        ("Moss.png", [86u8, 135, 69]),
        ("Sand.png", [211, 176, 113]),
        ("Slate.png", [106, 117, 137]),
    ]
    .into_iter()
    .map(|(name, color)| {
        let pixels = (0..1024u32)
            .flat_map(|i| {
                let v = (i.wrapping_mul(2654435761).rotate_left(11) % 34) as u8;
                [color[0] + v, color[1] + v, color[2] + v, 128]
            })
            .collect();
        (name, pixels)
    })
}
