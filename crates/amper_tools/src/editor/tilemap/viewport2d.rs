//! World-space camera and direct manipulation of layer nodes.
use super::*;
use amper_2d::{Affine2, Transform2D};
pub(super) struct View {
    pub active: bool,
    pub select: bool,
    pub grid_hidden: bool,
    pub center: Vec2,
    pub zoom: f32,
    pub cell: Option<Cell>,
    snap: usize,
    guide_offset: Vec2,
    grid_space: Affine2,
    topology: Grid,
    angle: usize,
    pub(super) guides: Vec<(usize, f32)>,
    paused: Option<u64>,
    pub(super) hide_shapes: bool,
    guide_drag: Option<(usize, Option<usize>, f32)>,
    restore: Option<usize>,
    pan: Option<Vec2>,
    drag: Option<(usize, Vec2, Transform2D)>,
}
impl View {
    pub(super) fn snap_label(&self) -> String {
        format!(
            "G  Snap {}      J  Rotation {}      Drag rulers for guides",
            ["off", "pixel", "cell centers"][self.snap],
            ["free", "5°", "15°", "45°", "90°"][self.angle]
        )
    }
    /// Release any guide or layer drag without changing the pan state.
    pub fn cancel_drag(&mut self) {
        self.guide_drag = None;
        self.drag = None;
    }
    /// Whether a guide or layer currently owns a drag.
    pub fn dragging(&self) -> bool {
        self.drag.is_some() || self.guide_drag.is_some()
    }
    /// Center an active viewport on the first layer at unit zoom with snapping disabled.
    ///
    /// # Panics
    ///
    /// Panics if the map has no layers.
    pub fn new(map: &TileMap) -> Self {
        Self {
            active: true,
            select: false,
            grid_hidden: false,
            center: map.layers[0].node.transform.position,
            zoom: 1.,
            cell: None,
            snap: 0,
            guide_offset: Vec2::ZERO,
            grid_space: Affine2::IDENTITY,
            topology: map.set.grid.clone(),
            angle: 0,
            guides: vec![],
            paused: None,
            hide_shapes: false,
            guide_drag: None,
            restore: None,
            pan: None,
            drag: None,
        }
    }
    pub(super) fn snapped(&self, mut p: Vec2, size: [u32; 2]) -> Vec2 {
        let step = match self.snap {
            1 => Vec2::ONE,
            2 => Vec2::from_array(size.map(|n| n.max(1) as f32)),
            _ => return p,
        };
        let raw = p;
        if self.snap == 1 {
            p = p.round();
        } else if self.grid_space.matrix2.determinant() != 0. {
            let q = self.grid_space.inverse().transform_point2(p) / step;
            let cell = self.topology.pick(q.to_array());
            p = self
                .grid_space
                .transform_point2(Vec2::from_array(self.topology.center(cell)) * step);
        }
        let mut nearest = [6.; 2];
        for &(axis, value) in &self.guides {
            let value = value + self.guide_offset[axis];
            let distance = (raw[axis] - value).abs() * self.zoom;
            if distance < nearest[axis] {
                nearest[axis] = distance;
                p[axis] = value;
            }
        }
        p
    }
    fn camera(&mut self, center: Vec2, mouse: Option<Vec2>, wheel: f32, pan: bool) -> Affine2 {
        if let Some(m) = mouse {
            if pan {
                if let Some(prev) = self.pan.replace(m) {
                    self.center -= (m - prev) / self.zoom;
                }
            } else if wheel != 0. {
                let zoom = if wheel > 0. {
                    if self.zoom >= 1. {
                        self.zoom.floor() + 1.
                    } else {
                        self.zoom * 2.
                    }
                } else if self.zoom <= 1. {
                    self.zoom * 0.5
                } else {
                    self.zoom.ceil() - 1.
                };
                let zoom = zoom.clamp(0.0625, 32.);
                self.center += (m - center) * (1. / self.zoom - 1. / zoom);
                self.zoom = zoom;
            }
        }
        if !pan {
            self.pan = None;
        }
        Affine2::from_scale_angle_translation(
            Vec2::splat(self.zoom),
            0.,
            (center - self.center * self.zoom).round(),
        )
    }
}
const HANDLES: [Vec2; 3] = [Vec2::ZERO, Vec2::new(0., -48.), Vec2::new(48., 0.)];
impl Tiles {
    fn record_guides(&mut self, old: Vec<(usize, f32)>) {
        if old == self.view.guides || self.nodes.items.is_empty() {
            return;
        }
        self.nodes.guides = Some(self.view.guides.clone());
        self.undo.push(Patch {
            guides: Some(old),
            layer: self.layer,
            node: self.nodes.selected,
            ..Default::default()
        });
        self.redo.clear();
        self.dirty = true;
    }
    fn transform_handles(&self) -> &[Vec2] {
        if self
            .nodes
            .selected
            .is_some_and(|i| self.nodes.items[i].fixture.is_some())
        {
            &HANDLES[..2]
        } else {
            &HANDLES
        }
    }
    pub(super) fn selected_transform(&self) -> Transform2D {
        self.nodes
            .selected
            .map_or(self.map.layers[self.layer].node.transform, |i| {
                self.nodes.items[i].node.transform
            })
    }
    fn parent_matrix(&self) -> Affine2 {
        self.nodes
            .selected
            .map_or(Affine2::IDENTITY, |i| self.nodes.parent(i))
    }
    fn manipulate(&mut self, cx: &mut PanelCx<'_>, camera: Affine2, mouse: Option<Vec2>) {
        let pivot =
            (camera * self.parent_matrix()).transform_point2(self.selected_transform().position);
        if cx.pressed
            && let Some(m) = mouse
            && let Some(index) = self
                .transform_handles()
                .iter()
                .position(|d| (pivot + *d).distance(m) < 10.)
        {
            self.view.drag = Some((index, m, self.selected_transform()));
        }
        if let Some((i, from, old)) = self.view.drag {
            let parent = self.parent_matrix();
            if parent.matrix2.determinant() == 0. {
                self.view.drag = None;
                return;
            }
            let t = if let Some(n) = self.nodes.selected {
                &mut self.nodes.items[n].node.transform
            } else {
                &mut self.map.layers[self.layer].node.transform
            };
            if cx
                .keys
                .iter()
                .any(|k| k.pressed && k.physical == PhysicalKey::Code(Escape))
            {
                *t = old;
                self.view.drag = None;
                return;
            }
            if let Some(m) = mouse {
                if m.distance(from) < 2. {
                    *t = old;
                } else {
                    match i {
                        0 => {
                            let target =
                                parent.transform_point2(old.position) + (m - from) / self.view.zoom;
                            t.position = parent
                                .inverse()
                                .transform_point2(self.view.snapped(target, self.map.set.size));
                        }
                        1 => {
                            t.rotation = old.rotation
                                + parent
                                    .inverse()
                                    .transform_vector2(from - pivot)
                                    .angle_to(parent.inverse().transform_vector2(m - pivot));
                            let step = [0f32, 5., 15., 45., 90.][self.view.angle].to_radians();
                            if step > 0. {
                                t.rotation = (t.rotation / step).round() * step;
                            }
                        }
                        _ => {
                            t.scale = old.scale
                                * (m.distance(pivot) / from.distance(pivot)).clamp(0.1, 10.)
                        }
                    }
                }
            }
            if !cx.held {
                self.view.drag = None;
                if *t != old {
                    self.undo.push(Patch {
                        layer: self.layer,
                        node: self.nodes.selected,
                        transform: Some(old),
                        ..Default::default()
                    });
                    self.redo.clear();
                    self.map_changed |= self.nodes.selected.is_none();
                    self.dirty = true;
                }
            }
        }
    }
    pub(super) fn canvas(&mut self, cx: &mut PanelCx<'_>, area: Bounds, ms: u64) {
        let o = Vec2::new(area.x, area.y);
        let (w, bottom) = (area.width, area.height);
        let (left, top) = (42., 24.);
        if w < 100. || bottom < 60. {
            return;
        }
        let mouse = cx
            .cursor
            .map(|m| m - o)
            .filter(|m| m.x >= left && m.x < w && m.y >= top && m.y < bottom);
        let size = Vec2::from_array(self.map.set.size.map(|n| n as f32));
        let center = Vec2::new(w + left, bottom + top) * 0.5;
        let camera = self
            .view
            .camera(center, mouse, cx.wheel, cx.editor.canvas_pan);
        let min = Vec2::new(left, top);
        let layer = &self.map.layers[self.layer];
        let layer_camera = Affine2::from_translation(min)
            * layer.view(
                Affine2::from_translation(-min) * camera,
                Vec2::new(w, bottom) - min,
            );
        let active_camera = if self.nodes.selected.is_some() {
            camera
        } else {
            layer_camera
        };
        self.view.guide_offset = (camera.translation - active_camera.translation) / self.view.zoom;
        self.view.grid_space = if self.nodes.selected.is_some() {
            camera.inverse() * layer_camera * layer.node.transform.affine()
        } else {
            // Moving the grid itself uses a stable world lattice.
            Affine2::IDENTITY
        };
        if self.view.drag.is_none()
            && self.physics.drag.is_none()
            && self.start.is_none()
            && self.draft.target.is_none()
        {
            if mouse.is_some() && self.view.guide_drag.is_none() {
                for key in cx.keys.iter().filter(|k| k.pressed && !k.repeat) {
                    match key.physical {
                        PhysicalKey::Code(KeyH) => {
                            let old = std::mem::take(&mut self.view.guides);
                            self.record_guides(old);
                        }
                        PhysicalKey::Code(KeyC) => self.view.hide_shapes ^= true,
                        PhysicalKey::Code(KeyK) => {
                            self.view.paused = if self.view.paused.is_some() {
                                None
                            } else {
                                Some(ms)
                            }
                        }
                        PhysicalKey::Code(KeyL) => self.view.paused = Some(0),
                        PhysicalKey::Code(KeyG) => self.view.snap = (self.view.snap + 1) % 3,
                        PhysicalKey::Code(KeyJ) => self.view.angle = (self.view.angle + 1) % 5,
                        _ => {}
                    }
                }
            }
            if let Some(m) = cx.cursor.map(|m| m - o) {
                if cx.pressed
                    && self.view.guide_drag.is_none()
                    && m.min_element() >= 0.
                    && m.x < w
                    && m.y < bottom
                    && !cx.editor.canvas_pan
                {
                    let axis = if m.x < left && m.y >= top {
                        Some(0)
                    } else if m.y < top && m.x >= left {
                        Some(1)
                    } else {
                        None
                    };
                    if let Some(axis) = axis {
                        // Grab an existing guide at its ruler tick, leaving the canvas to tools.
                        let other = 1 - axis;
                        let existing = self.view.guides.iter().position(|&(a, v)| {
                            a == other
                                && (v * self.view.zoom + camera.translation[a] - m[a]).abs() < 5.
                        });
                        self.view.guide_drag =
                            Some((if existing.is_some() { other } else { axis }, existing, 0.));
                    }
                }
                if cx
                    .keys
                    .iter()
                    .any(|k| k.pressed && k.physical == PhysicalKey::Code(Escape))
                {
                    self.view.guide_drag = None;
                }
                if let Some((axis, index, _)) = self.view.guide_drag {
                    let value = camera.inverse().transform_point2(m)[axis].round();
                    self.view.guide_drag = Some((axis, index, value));
                    if !cx.held {
                        let old = self.view.guides.clone();
                        if let Some(i) = index {
                            self.view.guides.remove(i);
                        }
                        if mouse.is_some() {
                            self.view.guides.push((axis, value));
                        }
                        self.record_guides(old);
                    }
                }
            }
        }
        let mouse = mouse.filter(|_| self.view.guide_drag.is_none() && !cx.editor.canvas_pan);
        if !cx.held {
            self.view.guide_drag = None;
        }
        self.physics.advance(ms);
        let ms = self.view.paused.unwrap_or(ms);
        if self.view.select
            && !self.physics.running()
            && (self.view.hide_shapes || !self.shape_input(cx, camera, mouse))
        {
            self.manipulate(cx, active_camera, mouse);
        }
        let local = self.map.layers[self.layer].node.transform.affine();
        let hover = mouse.filter(|_| !self.view.select && !cx.editor.canvas_pan);
        let inv = (layer_camera * local).inverse();
        let pick_grid = self.map.set.grid.clone();
        let pick = |m: Vec2| pick_grid.pick((inv.transform_point2(m) / size).to_array());
        if cx.pressed || cx.editor.canvas_erase_pressed || mouse != self.pointer {
            self.keyboard_cursor = false;
        }
        self.pointer = mouse;
        if !self.keyboard_cursor
            && let Some(p) = hover.map(pick)
        {
            self.origin = p;
        }
        let cell = if self.keyboard_cursor && !self.view.select {
            Some(self.origin)
        } else {
            hover.map(pick)
        };
        if let Some(p) = cell
            && (cx.pressed || cx.editor.canvas_erase_pressed)
            && self.start.is_none()
        {
            if cx.editor.canvas_erase_pressed {
                self.view.restore = Some(self.tool);
                self.tool = 5;
            }
            self.anchor = None;
            self.origin = p;
            self.start = Some(p);
            self.last = p;
        }
        if self.start.is_some()
            && cx
                .keys
                .iter()
                .any(|k| k.pressed && k.physical == PhysicalKey::Code(Escape))
        {
            for (q, id) in std::mem::take(&mut self.pending.cells) {
                self.map.layers[self.layer].set(q, id);
                if let Some(Some(mask)) = self.pending.links.remove(&q) {
                    self.map.layers[self.layer].paths.insert(q, mask);
                }
            }
            self.start = None;
            self.route.clear();
        }
        if self.start.is_some() {
            let end = if self.view.restore.is_some() {
                !cx.editor.canvas_erase
            } else {
                cx.released || !cx.held
            };
            self.stroke(cell.unwrap_or(self.last), end);
        }
        if self.start.is_none()
            && let Some(tool) = self.view.restore.take()
        {
            self.tool = tool;
        }
        self.view.cell = cell;
        let f = &mut cx.frame;
        let grid = &self.map.set.grid;
        let mut preview = BTreeSet::new();
        if let Some(p) = cell.or_else(|| (!self.view.select && *cx.focused).then_some(self.origin))
        {
            match (self.tool, self.start.or(self.anchor)) {
                (1, Some(a)) => preview.extend(line(a, p, grid)),
                (2 | 7, Some(a)) if bounded(a, p) => {
                    for x in a[0].min(p[0])..=a[0].max(p[0]) {
                        for y in a[1].min(p[1])..=a[1].max(p[1]) {
                            if self.tool == 2
                                || [a[0], p[0]].contains(&x)
                                || [a[1], p[1]].contains(&y)
                            {
                                preview.insert([x, y]);
                            }
                        }
                    }
                }
                (8, _) => preview.extend(self.pattern.iter().filter_map(|&(d, _)| offset(p, d))),
                _ => {
                    preview.insert(p);
                }
            }
        }
        let span = Vec2::new(w, bottom) - min;
        if span.min_element() <= 0. {
            return;
        }
        // Split the upload into atlas-sized sections without resampling.
        let step = 1.;
        let [width, height] = (span / step)
            .floor()
            .as_uvec2()
            .to_array()
            .map(|n| n as usize);
        if width == 0 || height == 0 {
            return;
        }
        let mut pixels = vec![[0.065, 0.084, 0.115, 1.]; width * height];
        let mut quads = Vec::new();
        let mut layers = Vec::new();
        self.map.render_layers(
            Affine2::from_translation(-min) * camera,
            span,
            ms,
            &mut quads,
            |i, range| layers.resize(range.end, i),
        );
        let mut batch = amper_2d::Canvas::new(span);
        for q in &quads {
            q.submit(&mut batch, Vec2::ZERO);
        }
        let mut draw = Vec::with_capacity(quads.len() + self.nodes.items.len());
        let mut sources = vec![];
        let mut roots = amper_2d::Scene2D::default();
        let mut children = vec![Vec::new(); self.nodes.items.len() + 1];
        for (i, item) in self.nodes.items.iter().enumerate() {
            children[item.parent.map_or(0, |p| p + 1)].push(i);
        }
        fn assemble(
            tiles: &Tiles,
            children: &[Vec<usize>],
            i: usize,
            sources: &mut Vec<usize>,
            ms: u64,
            view: Affine2,
        ) -> amper_2d::Node2D {
            let item = &tiles.nodes.items[i];
            let mut node = item.node.clone();
            if let Some(sprite) = node
                .animation
                .map(|a| a.at(ms as f32 / 1000.))
                .or(node.sprite)
                && sprite.region[1].x != 0.
                && sprite.region[1].y != 0.
            {
                sources.push(i);
            }
            if tiles.physics.running() {
                let parent = item
                    .parent
                    .map_or(Affine2::IDENTITY, |p| tiles.display_matrix(p));
                let (scale, rotation, position) =
                    (parent.inverse() * tiles.display_matrix(i)).to_scale_angle_translation();
                node.transform = Transform2D {
                    scale,
                    rotation,
                    position,
                    skew: 0.,
                };
            }
            if item.parent.is_none() {
                node.transform.position = view.transform_point2(node.transform.position);
                node.transform.scale *= tiles.view.zoom;
            }
            node.children = children[i + 1]
                .iter()
                .map(|&j| assemble(tiles, children, j, sources, ms, view))
                .collect();
            node
        }
        let view = Affine2::from_translation(-min) * camera;
        for &i in &children[0] {
            roots
                .nodes
                .push(assemble(self, &children, i, &mut sources, ms, view));
        }
        batch
            .layer(amper_2d::CanvasLayer {
                fixed: true,
                ..Default::default()
            })
            .scene(&roots, ms as f32 / 1000.);
        batch.prepare();
        for ((points, [origin, extent], tint), (submission, z)) in
            batch.sprite_quads().zip(batch.sprite_order())
        {
            if submission < quads.len() {
                draw.push((quads[submission], Ok(layers[submission]), tint));
                continue;
            }
            let i = sources[submission - quads.len()];
            let start = origin.min(origin + extent).as_uvec2();
            let wh = extent.abs().as_uvec2();
            if wh.min_element() == 0
                || !self.scene_atlas.as_ref().is_some_and(|a| {
                    start.x.saturating_add(wh.x) <= a.width
                        && start.y.saturating_add(wh.y) <= a.height
                })
            {
                continue;
            }
            let [a, b, c, d] = points;
            let model = Affine2::from_cols(
                (b - a) * extent.x.signum(),
                (c - a) * extent.y.signum(),
                (a + d) * 0.5,
            );
            if model.matrix2.determinant() != 0. {
                draw.push((
                    TileQuad {
                        transform: model,
                        z,
                        y_sort: false,
                        atlas: 0,
                        region: [start.x, start.y, wh.x, wh.y],
                    },
                    Err(i),
                    tint,
                ));
            }
        }
        quads.clear();
        let stamp: BTreeMap<_, _> = if self.tool == 8 {
            self.pattern
                .iter()
                .filter_map(|&(d, id)| Some((offset(cell?, d)?, id)))
                .collect()
        } else {
            BTreeMap::new()
        };
        if !matches!(self.tool, 4 | 5 | 7) {
            for &p in &preview {
                let id = match self.tool {
                    6 => self
                        .map
                        .set
                        .terrains
                        .values()
                        .nth(self.terrain)
                        .map(|t| t.fallback),
                    8 => stamp.get(&p).copied(),
                    _ => Some(self.brush(p)),
                };
                if let Some(tile) = id.and_then(|id| self.map.set.tiles.get(&id)) {
                    let center = Vec2::from_array(grid.center(p)) * size
                        + Vec2::from_array(tile.visual_offset.map(|n| n as f32));
                    let visual = Vec2::from_array(
                        tile.visual_size
                            .unwrap_or(self.map.set.size)
                            .map(|n| n as f32),
                    );
                    quads.push(TileQuad {
                        transform: amper_2d::Affine2::from_translation(-min)
                            * layer_camera
                            * local
                            * amper_2d::Affine2::from_scale_angle_translation(visual, 0., center),
                        atlas: tile.atlas,
                        region: tile.region_at(ms),
                        z: 0,
                        y_sort: false,
                    });
                }
            }
        }
        if self.view.select
            && self.physics.drag.is_none()
            && !self.physics.running()
            && cx.pressed
            && !self.view.dragging()
            && let Some(m) = mouse
        {
            let hit = draw
                .iter()
                .rev()
                .find(|(q, source, tint)| {
                    let uv = q.transform.inverse().transform_point2(m - min) + 0.5;
                    if tint[3] <= 0. || uv.min_element() < 0. || uv.max_element() >= 1. {
                        return false;
                    }
                    let [x, y, w, h] = q.region;
                    let u = x + ((uv.x * w as f32) as u32).min(w - 1);
                    let v = y + ((uv.y * h as f32) as u32).min(h - 1);
                    let Some(a) = self.texture(*source, q.atlas) else {
                        return false;
                    };
                    a.bytes[((v * a.width + u) * 4 + 3) as usize] > 0
                })
                .map(|(_, id, _)| *id)
                .or_else(|| self.pick_outline(camera, m).map(Err))
                .or_else(|| {
                    self.nodes
                        .items
                        .iter()
                        .enumerate()
                        .find(|(i, n)| {
                            n.node.animation.is_none()
                                && n.node.sprite.is_none()
                                && (camera * self.nodes.world(*i)).translation.distance(m) < 8.
                        })
                        .map(|(i, _)| Err(i))
                });
            match hit {
                Some(Ok(layer)) => {
                    self.nodes.selected = None;
                    self.layer = layer;
                    cx.editor.select_many([]);
                }
                Some(Err(i)) => {
                    self.nodes.selected = Some(i);
                    if cx.held {
                        self.view.drag = Some((0, m, self.selected_transform()));
                    }
                    cx.editor.select_many([self.nodes.items[i].id.clone()]);
                }
                _ => {}
            }
        }
        for (q, source, tint) in draw
            .into_iter()
            .chain(quads.into_iter().map(|q| (q, Ok(0), [1.; 4])))
        {
            let Some(atlas) = self.texture(source, q.atlas) else {
                continue;
            };
            let [u, v, tw, th] = q.region;
            let axes = q.transform.matrix2;
            let extent = (axes.x_axis.abs() + axes.y_axis.abs()) * 0.5;
            let center = q.transform.translation;
            let a = ((center - extent) / step).max(Vec2::ZERO).as_uvec2();
            let b = ((center + extent) / step).ceil().as_uvec2();
            let inv = q.transform.inverse();
            for row in a.y as usize..height.min(b.y as usize) {
                for col in a.x as usize..width.min(b.x as usize) {
                    let p = (Vec2::new(col as f32, row as f32) + 0.5) * step;
                    let uv = inv.transform_point2(p) + 0.5;
                    if uv.min_element() < 0. || uv.max_element() >= 1. {
                        continue;
                    }
                    let x = u + ((uv.x * tw as f32) as u32).min(tw - 1);
                    let y = v + ((uv.y * th as f32) as u32).min(th - 1);
                    let index = ((y * atlas.width + x) * 4) as usize;
                    let src = &atlas.bytes[index..index + 4];
                    let alpha = f32::from(src[3]) / 255. * tint[3];
                    let dst = &mut pixels[row * width + col];
                    for k in 0..3 {
                        let c = f32::from(src[k]) / 255. * tint[k];
                        dst[k] += (c - dst[k]) * alpha;
                    }
                }
            }
        }
        if !self.view.grid_hidden || !preview.is_empty() {
            let mut above = vec![None; width];
            for (row, colors) in pixels.chunks_mut(width).enumerate() {
                let mut prev = None;
                for (col, color) in colors.iter_mut().enumerate() {
                    let q = pick(min + (Vec2::new(col as f32, row as f32) + 0.5) * step);
                    let border = prev != Some(q) || above[col] != Some(q);
                    if preview.contains(&q) {
                        for i in 0..3 {
                            color[i] = if border {
                                BLUE[i]
                            } else {
                                0.65 * color[i] + 0.35 * BLUE[i]
                            }
                        }
                    } else if border && !self.view.grid_hidden {
                        for c in &mut color[..3] {
                            *c *= 0.7;
                        }
                    }
                    if self.view.snap == 2 && self.view.select {
                        let position = min + Vec2::new(col as f32, row as f32);
                        let space = active_camera * self.view.grid_space;
                        let cell = if self.nodes.selected.is_some() {
                            q
                        } else {
                            grid.pick(
                                (space.inverse().transform_point2(position) / size).to_array(),
                            )
                        };
                        let target =
                            space.transform_point2(Vec2::from_array(grid.center(cell)) * size);
                        if position.distance_squared(target) <= 2. {
                            *color = [0.38, 0.62, 0.75, 1.];
                        }
                    }
                    above[col] = Some(q);
                    prev = Some(q);
                }
            }
        }
        {
            let mut mark = |p: Vec2, radius: i32, color: [f32; 4]| {
                let center = ((p - min) / step).round().as_ivec2();
                for y in -radius..=radius {
                    for x in -radius..=radius {
                        let (u, v) = (
                            center.x.saturating_add(x) as usize,
                            center.y.saturating_add(y) as usize,
                        );
                        if u < width && v < height && x * x + y * y <= radius * radius {
                            pixels[v * width + u] = color;
                        }
                    }
                }
            };
            self.draw_shapes(
                |a, b, stroke, color| {
                    let count = ((b - a) / step).length().ceil().max(1.) as usize;
                    let radius = (stroke * 0.5 / step).round().max(1.) as i32;
                    for k in 0..=count {
                        mark(a.lerp(b, k as f32 / count as f32), radius, color);
                    }
                },
                camera,
                min,
                min + span,
            );
            if self.view.select && !self.physics.running() {
                for i in 0..self.nodes.items.len() {
                    let p = (camera * self.nodes.world(i)).translation;
                    mark(p, 4, [0.02, 0.05, 0.09, 1.]);
                    mark(p, 2, WHITE);
                }
                let pivot = (active_camera * self.parent_matrix())
                    .transform_point2(self.selected_transform().position);
                for (i, d) in self.transform_handles().iter().enumerate().rev() {
                    let color = [BLUE, [0.4, 1., 0.45, 1.], [1., 0.42, 0.26, 1.]][i];
                    for k in 0..48 {
                        mark(pivot + *d * (k as f32 / 48.), 1, color);
                    }
                    mark(pivot + *d, 8, [0.02, 0.05, 0.09, 1.]);
                    mark(pivot + *d, 6, color);
                }
            }
        }
        for (axis, value) in self
            .view
            .guides
            .iter()
            .copied()
            .chain(self.view.guide_drag.map(|(a, _, v)| (a, v)))
        {
            let tick = value * self.view.zoom + camera.translation[axis];
            if tick >= min[axis] && tick < min[axis] + span[axis] {
                let start = if axis == 0 {
                    Vec2::new(tick, 0.)
                } else {
                    Vec2::new(0., tick)
                };
                let end = if axis == 0 {
                    Vec2::new(tick, top)
                } else {
                    Vec2::new(left, tick)
                };
                f.lines
                    .push((o + start, o + end, 2., [0.25, 0.88, 0.92, 1.]));
            }
            let at = ((value * self.view.zoom + camera.translation[axis] - min[axis]) / step)
                .round() as i32;
            let dims = [width, height];
            if (0..dims[axis] as i32).contains(&at) {
                for j in 0..dims[1 - axis] {
                    let i = if axis == 0 {
                        j * width + at as usize
                    } else {
                        at as usize * width + j
                    };
                    pixels[i] = [0.25, 0.88, 0.92, 1.];
                }
            }
        }
        cx.editor.canvas_sections.clear();
        for y in (0..height).step_by(2046) {
            for x in (0..width).step_by(2046) {
                let w = (width - x).min(2046);
                let h = (height - y).min(2046);
                let bytes = (y..y + h)
                    .flat_map(|row| &pixels[row * width + x..row * width + x + w])
                    .flat_map(|p| p.map(|c| (c * 255.).round() as u8))
                    .collect();
                let data = ([w as u32, h as u32], bytes);
                let key = if x == 0 && y == 0 {
                    cx.editor.canvas_image = Some(data);
                    "editor/canvas".to_owned()
                } else {
                    let key = format!("editor/canvas/{}", cx.editor.canvas_sections.len());
                    cx.editor.canvas_sections.push(data);
                    key
                };
                f.images.push((
                    Rect::new(
                        o + min + Vec2::new(x as f32, y as f32) * step,
                        Vec2::new(w as f32, h as f32) * step,
                    ),
                    key,
                ));
            }
        }
        let pitch = 2f32.powf((72. / self.view.zoom).log2().ceil());
        for axis in 0..2 {
            let d = if axis == 0 { Vec2::X } else { Vec2::Y };
            let first = ((min[axis] - camera.translation[axis]) / self.view.zoom / pitch).ceil();
            for i in 0..=(span[axis] / 72.) as usize {
                let value = (first + i as f32) * pitch;
                let x = value * self.view.zoom + camera.translation[axis];
                if x > min[axis] + span[axis] - 32. {
                    break;
                }
                let tick = o + d * x;
                f.labels
                    .push((tick + Vec2::splat(2.), format!("{value:.0}"), WHITE));
                let a = tick
                    + if axis == 0 {
                        Vec2::Y * top
                    } else {
                        Vec2::X * left
                    };
                f.lines.push((a, a - (Vec2::ONE - d) * 5., 1., BLUE));
            }
        }
        f.labels.push((
            o + Vec2::splat(3.),
            format!("{}%", (100. * self.view.zoom).round()),
            BLUE,
        ));
    }
}

impl Tiles {
    pub(super) fn layers(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        let o = Vec2::new(b.x, b.y);
        cx.frame
            .panels
            .push(Rect::new(o, Vec2::new(b.width, b.height)));
        let start = o + Vec2::splat(16.);
        if self.nodes.selected.is_some() && (self.source.is_empty() || self.physics.running()) {
            cx.frame
                .labels
                .push((start, "Scene   /   Node2D".into(), BLUE));
            self.physics_panel(cx, b, 16.);
            return;
        }
        let label = |y: f32| start + Vec2::Y * y;
        cx.frame
            .labels
            .push((start, "TileMap   /   Layers".into(), BLUE));
        let mut y = 36.;
        for (i, l) in self.map.layers.iter().enumerate() {
            if y > b.height - 320. {
                break;
            }
            let p = label(y);
            if cx.pressed
                && self.start.is_none()
                && cx
                    .cursor
                    .is_some_and(|m| m.x >= b.x && m.y >= p.y && m.y < p.y + 28.)
            {
                self.nodes.selected = None;
                self.layer = i;
            }
            cx.frame.labels.push((
                p,
                format!(
                    "{}    {}{}",
                    i + 1,
                    l.name,
                    if l.hidden { " (hidden)" } else { "" }
                )
                .chars()
                .take(28)
                .collect(),
                if i == self.layer { BLUE } else { WHITE },
            ));
            y += 30.;
        }
        if self.nodes.selected.is_some() {
            self.physics_panel(cx, b, y);
            return;
        }
        self.transform_panel(cx, b, y + 22.);
    }
}

#[test]
fn zoom_keeps_pointer_and_pan_in_world_space() {
    let mut map = TileMap::default();
    map.set.size = [16; 2];
    map.layers.push(Layer::default());
    let mut v = View::new(&map);
    let center = Vec2::new(320., 180.);
    let p = Vec2::new(171., 85.);
    let a = v.camera(center, None, 0., false);
    let world = a.inverse().transform_point2(p);
    let b = v.camera(center, Some(p), 1., false);
    assert!(b.transform_point2(world).distance(p) < 0.001);
    v.camera(center, Some(p), 0., true);
    let q = p + Vec2::new(-25., 49.);
    let c = v.camera(center, Some(q), 0., true);
    assert!(c.transform_point2(world).distance(q) < 0.001);
}

#[test]
fn snap_grid_pixels_and_guides() {
    let mut map = TileMap::default();
    map.layers.push(Layer::default());
    let mut view = View::new(&map);
    let p = Vec2::new(-9.2, 19.7);
    view.snap = 1;
    assert_eq!(view.snapped(p, [16, 32]), Vec2::new(-9., 20.));
    view.snap = 2;
    assert_eq!(view.snapped(p, [16, 32]), Vec2::new(-16., 32.));
    view.guides.push((0, -10.));
    assert_eq!(view.snapped(p, [16, 32]), Vec2::new(-10., 32.));
}

#[test]
fn snap_in_projected_layer_space_and_choose_nearest_guide() {
    let mut map = TileMap::default();
    map.layers.push(Layer::default());
    map.set.grid = Grid::Isometric;
    let mut view = View::new(&map);
    view.grid_space =
        Affine2::from_scale_angle_translation(Vec2::new(2., 1.), 0.5, Vec2::new(37., -11.));
    view.snap = 2;
    let center = view.grid_space.transform_point2(Vec2::new(8., 16.));
    assert!(view.snapped(center + Vec2::ONE, [16, 32]).distance(center) < 0.001);
    view.guide_offset = Vec2::new(-20., 10.);
    view.guides = vec![(0, 30.), (0, 33.)];
    assert_eq!(view.snapped(Vec2::new(10.5, 2.), [16, 32]).x, 10.);
}
