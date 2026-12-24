//! Edit world XY transforms while preserving depth.
mod artwork;
use super::*;
use artwork::Artwork;
use window::{ACCENT, MUTED};

#[derive(Default)]
pub(super) struct Plane {
    center: Vec2,
    zoom: Option<f32>,
    free: bool,
    rotation_step: usize,
    grid_index: usize,
    first: usize,
    axis: Option<Vec2>,
    drag: Option<(Vec2, Vec2)>,
    origins: std::collections::BTreeMap<String, (amper_edit::Transform, Vec2)>,
    handle: Option<(bool, Vec2)>,
    pan: Option<Vec2>,
    cycle: Option<String>,
    release_axis: bool,
    layout: LabelLayout,
    art: Artwork,
}

#[derive(Default)]
struct LabelLayout {
    size: Vec2,
    inputs: Vec<(Vec2, String)>,
    positions: Vec<(usize, Vec2)>,
}

impl LabelLayout {
    fn update(&mut self, size: Vec2, labels: Vec<(Vec2, String)>) {
        if self.size == size && self.inputs == labels {
            return;
        }
        self.size = size;
        self.inputs = labels;
        self.positions.clear();
        let mut order: Vec<_> = (0..self.inputs.len()).collect();
        order.sort_by(|&a, &b| self.inputs[a].0.y.total_cmp(&self.inputs[b].0.y));
        let mut occupied = std::collections::BTreeSet::new();
        for i in order {
            let v = self.inputs[i].0;
            let x = (v.x - 188.).clamp(8., size.x - 180.);
            let cell = (x / 180.) as i32;
            for offset in 0..6 {
                let row = (v.y / 26.) as i32 + offset;
                let y = row as f32 * 26.;
                if y > size.y - 90. || (cell - 1..=cell + 1).any(|i| occupied.contains(&(i, row))) {
                    continue;
                }
                occupied.insert((cell, row));
                self.positions.push((i, Vec2::new(x, y)));
                break;
            }
        }
    }
}

impl Plane {
    fn capture(&mut self, d: &Desktop) {
        for id in d.editor.selection() {
            if let Some(e) = d.scene.inspect(id)
                && let Ok(world) = self.art.position(d, id)
            {
                self.origins.insert(id.clone(), (e.transform, world));
            }
        }
    }
    pub(super) fn end_gesture(&mut self, editor: &mut Editor) {
        self.pan = None;
        self.drag = None;
        self.handle = None;
        self.origins.clear();
        self.cycle = None;
        self.release_axis = false;
        editor.history.end_drag();
    }

    pub(super) fn leave(&mut self) {
        *self = Self {
            center: self.center,
            zoom: self.zoom,
            free: self.free,
            rotation_step: self.rotation_step,
            grid_index: self.grid_index,
            first: self.first,
            ..Default::default()
        };
    }

    pub(super) fn place(&self, d: &mut Desktop, mut xy: Vec2) -> Result<(), Error> {
        let id = d.editor.selected.clone().ok_or("Select an entity first")?;
        let pos = self.art.position(d, &id)?;
        if !self.free {
            let step = [0.25, 0.5, 1., 0.1][self.grid_index];
            xy = (xy / step).round() * step;
        }
        let mask = self.axis.unwrap_or(Vec2::ONE);
        self.transform(d, (xy - pos) * mask, 0., 1.)
    }

    /// Adds to the stored translation of every selected entity, whatever its parents do to it.
    fn step(&self, d: &mut Desktop, step: Vec2) -> Result<(), Error> {
        let mut changes = std::collections::BTreeMap::new();
        for id in d.editor.selection() {
            if d.editor.locked.contains(id) {
                return Err("Selection includes a locked entity".into());
            }
            let mut entity = d.scene.read(id).ok_or("Unknown entity")?;
            if entity.local && inherits_selection(d, id) {
                continue;
            }
            entity.transform.translation += step.extend(0.);
            changes.insert(id.clone(), Some(entity));
        }
        d.editor.history.batch(d.scene.as_mut(), changes, false)?;
        Ok(())
    }

    fn transform(
        &self,
        d: &mut Desktop,
        delta: Vec2,
        angle: f32,
        factor: f32,
    ) -> Result<(), Error> {
        let active = d
            .editor
            .selected
            .as_deref()
            .ok_or("Select an entity first")?;
        let pivot = match self.origins.get(active) {
            Some((_, world)) => *world,
            None => self.art.position(d, active)?,
        };
        let mut changes = std::collections::BTreeMap::new();
        for id in d.editor.selection() {
            if d.editor.locked.contains(id) {
                return Err("Selection includes a locked entity".into());
            }
            let mut entity = d.scene.read(id).ok_or("Unknown entity")?;
            let t = &mut entity.transform;
            // A World row breaks the chain even if a higher ancestor is selected.
            if entity.local && inherits_selection(d, id) {
                continue;
            }
            let world = if let Some(&(original, world)) = self.origins.get(id) {
                *t = original;
                if angle == 0. && factor == 1. {
                    if delta != Vec2::ZERO {
                        t.translation = self
                            .art
                            .local_position(id, world + delta)?
                            .extend(original.translation.z);
                    }
                    changes.insert(id.clone(), Some(entity));
                    continue;
                }
                world
            } else {
                self.art.position(d, id)?
            };
            let offset = world - pivot;
            let target = pivot + delta + Vec2::from_angle(angle).rotate(offset) * factor;
            t.translation = self.art.local_position(id, target)?.extend(t.translation.z);
            t.rotation = glam::Quat::from_rotation_z(angle) * t.rotation;
            t.scale *= Vec3::new(factor, factor, 1.);
            changes.insert(id.clone(), Some(entity));
        }
        d.editor.history.batch(
            d.scene.as_mut(),
            changes,
            self.drag.is_some() || self.handle.is_some(),
        )?;
        Ok(())
    }
}

fn inherits_selection(d: &Desktop, id: &str) -> bool {
    for (i, _) in id.rmatch_indices('/') {
        let ancestor = &id[..i];
        if let Some(row) = d.scene.inspect(ancestor) {
            if d.editor.selected(ancestor) {
                return true;
            }
            if !row.local {
                break;
            }
        }
    }
    false
}

fn clipped(a: Vec2, b: Vec2, min: Vec2, max: Vec2) -> Option<(Vec2, Vec2)> {
    let d = b - a;
    let (mut enter, mut leave) = (0_f32, 1_f32);
    for i in 0..2 {
        if d[i] == 0. {
            if a[i] < min[i] || a[i] > max[i] {
                return None;
            }
            continue;
        }
        let start = (min[i] - a[i]) / d[i];
        let end = (max[i] - a[i]) / d[i];
        enter = enter.max(start.min(end));
        leave = leave.min(start.max(end));
    }
    (enter <= leave).then_some((a + d * enter, a + d * leave))
}

#[test]
fn crossing_edges_survive_offscreen_origins() {
    let lo = Vec2::ZERO;
    let hi = Vec2::splat(100.);
    assert_eq!(
        clipped(Vec2::new(-50., 10.), Vec2::new(150., 10.), lo, hi),
        Some((Vec2::new(0., 10.), Vec2::new(100., 10.)))
    );
    assert!(clipped(Vec2::new(-1., 0.), Vec2::new(-1., 110.), lo, hi).is_none());
}

impl Workspace {
    pub(super) fn draw_plane(&mut self, d: &mut Desktop, cx: &mut PresentCx<'_>) {
        let px = Vec2::new(cx.size[0] as f32, cx.size[1] as f32);
        let scale = cx
            .display_scale()
            .min(px.x / 680.)
            .min(px.y / 360.)
            .max(0.1);
        let size = px / scale;
        let held = Editor::modal_held(cx, d.pointer);
        let panning = Editor::modal_held(cx, d.orbit);
        let (cursor, pressed, wheel) = Editor::modal_input(cx, d.pointer);
        let mut frame = DevOverlay::default();
        let mut ui = Canvas {
            origin: Vec2::ZERO,
            frame: &mut frame,
            cursor: cursor.map(|c| c / scale),
            pressed,
        };
        let p = &mut self.plane;
        let sidebar = if size.x >= 880. { 200. } else { 0. };
        let over_tree = sidebar > 0. && ui.cursor.is_some_and(|c| c.x < sidebar);
        let previous_zoom = *p.zoom.get_or_insert(56.);
        let zoom = (previous_zoom
            * if over_tree || wheel == 0. {
                1.
            } else {
                1.2_f32.powf(wheel.signum())
            })
        .round()
        .clamp(16., 192.);
        if zoom != previous_zoom
            && let Some(cursor) = ui.cursor
        {
            p.center +=
                (cursor - size * 0.5) * Vec2::new(1., -1.) * (1. / previous_zoom - 1. / zoom);
        }
        p.zoom = Some(zoom);
        let units = Vec2::new(zoom, -zoom);
        if !over_tree
            && panning
            && let Some(cursor) = ui.cursor
        {
            if let Some(previous) = p.pan.replace(cursor) {
                p.center -= (cursor - previous) / units;
            }
        } else {
            p.pan = None;
        }
        // The threshold starts a gesture. Once active, include the release sample
        // and compute every translation from the original selection.
        if let (Some((start, old)), Some(cursor)) = (p.drag, ui.cursor)
            && (!p.origins.is_empty() || cursor.distance(start) > 2.)
        {
            p.cycle = None;
            p.release_axis = false;
            if p.origins.is_empty() {
                p.capture(d);
            }
            let mut xy = old + (cursor - start) / units;
            if !p.free && cursor != start {
                let step = [0.25, 0.5, 1., 0.1][p.grid_index];
                xy = (xy / step).round() * step;
            }
            let delta = (xy - old) * p.axis.unwrap_or(Vec2::ONE);
            self.message = p
                .transform(d, delta, 0., 1.)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
        }
        if let Some((rotate, start)) = p.handle
            && let Some(cursor) = ui.cursor
        {
            let step = [0., 5., 15., 45., 90.][p.rotation_step];
            let mut dx = cursor.x - start.x;
            if rotate && step > 0. {
                dx = (dx / step).round() * step;
            }
            {
                let (angle, factor) = if rotate {
                    (dx.to_radians(), 1.)
                } else {
                    (0., (dx / 100.).exp())
                };
                self.message = p
                    .transform(d, Vec2::ZERO, angle, factor)
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_default();
            }
        }
        if !held {
            if p.handle.take().is_some() {
                p.origins.clear();
                d.editor.history.end_drag();
            }
            if p.drag.take().is_some() {
                p.origins.clear();
                d.editor.history.end_drag();
                if let Some(id) = p.cycle.take() {
                    d.editor.select_many([id]);
                }
                if std::mem::take(&mut p.release_axis) {
                    p.axis = None;
                }
            }
        }
        let middle = size * 0.5;
        let origin = middle - p.center * Vec2::new(zoom, -zoom);
        let screen = |v: Vec2| origin + v * Vec2::new(zoom, -zoom);
        ui.fill(0., 0., size.x, size.y, BG);
        let grid = [0.10, 0.14, 0.19, 1.];
        for (axis, extent, start) in [(Vec2::X, size.x, origin.x), (Vec2::Y, size.y, origin.y)] {
            for i in 0..=(extent / zoom).ceil() as usize {
                let a = axis * (start.rem_euclid(zoom) + i as f32 * zoom);
                ui.frame
                    .lines
                    .push((a, a + (Vec2::ONE - axis) * size, 1., grid));
            }
        }
        let inside =
            |v: Vec2| v.y > 75. && v.y < size.y - 66. && v.x > sidebar + 10. && v.x < size.x - 12.;
        let mut click = ui.cursor.filter(|v| pressed && inside(*v));
        let mut selected = None;

        let mut labels = Vec::new();
        let mut ids = d.scene.ids();
        let ranks = amper_edit::tree::order::positions_for(d.scene.as_ref(), &ids);
        ids.sort_by(|a, b| amper_edit::tree::order::compare(a, b, &ranks));
        let min = Vec2::new(sidebar + 10., 75.);
        let max = size - Vec2::new(12., 66.);
        let mut hits = p
            .art
            .draw(d, &ids, &mut ui, Rect::new(min, max - min), origin, zoom);
        if sidebar > 0. {
            let rows = ((size.y - 354.) / 30.) as usize;
            if over_tree && wheel != 0. {
                p.first = p.first.saturating_add_signed(-wheel.signum() as isize);
            }
            p.first = p.first.min(ids.len().saturating_sub(rows));
            ui.fill(0., 52., sidebar, size.y - 120., BG);
            ui.text(14., 62., 175., "SCENE", MUTED);
            for (i, id) in ids.iter().skip(p.first).take(rows).enumerate() {
                let pad = (id.matches('/').count().min(6) * 12) as f32;
                if ui.button(
                    8. + pad,
                    92. + 30. * i as f32,
                    144. - pad,
                    id.rsplit('/').next().unwrap_or(id),
                    d.editor.selection().any(|item| item == id),
                ) {
                    d.editor.select_many([id.clone()]);
                    p.axis = None;
                }
                let included = d.editor.selection().any(|item| item == id);
                if ui.button(
                    156.,
                    92. + 30. * i as f32,
                    36.,
                    if included { "-" } else { "+" },
                    false,
                ) {
                    let mut ids: Vec<_> = d
                        .editor
                        .selection()
                        .filter(|item| *item != id)
                        .cloned()
                        .collect();
                    if !included {
                        ids.push(id.clone());
                    }
                    d.editor.select_many(ids);
                    p.axis = None;
                }
            }
            if let Some(id) = d.editor.selected.clone()
                && let Some(t) = d.scene.inspect(&id).map(|e| e.transform)
            {
                let step = [0.25, 0.5, 1., 0.1][p.grid_index];
                ui.text(
                    12.,
                    size.y - 251.,
                    176.,
                    &format!("TRANSFORM  ({})", d.editor.selection().count()),
                    MUTED,
                );
                for (i, (label, value)) in [
                    ("X", t.translation.x),
                    ("Y", t.translation.y),
                    (
                        "Deg",
                        t.rotation.to_euler(glam::EulerRot::ZYX).0.to_degrees(),
                    ),
                    ("Sx", t.scale.x),
                ]
                .into_iter()
                .enumerate()
                {
                    let y = size.y - 219. + i as f32 * 34.;
                    ui.text(12., y + 4., 103., &format!("{label} {value:.2}"), ACCENT);
                    for (x, sign, label) in [(119., -1_f32, "-"), (157., 1., "+")] {
                        if ui.button(x, y, 34., label, false) {
                            let result = match i {
                                // The row shows the stored value, so step that value.
                                0 => p.step(d, Vec2::X * sign * step),
                                1 => p.step(d, Vec2::Y * sign * step),
                                2 => p.transform(d, Vec2::ZERO, (sign * 5.).to_radians(), 1.),
                                _ => p.transform(d, Vec2::ZERO, 0., 1.1_f32.powf(sign)),
                            };
                            self.message = result.err().map(|e| e.to_string()).unwrap_or_default();
                        }
                    }
                }
            }
        }
        let foreground = ui.frame.lines.len();
        for id in ids {
            if p.art.hidden.contains(&id) {
                continue;
            }
            let Some(e) = d.scene.world_entity(&id) else {
                continue;
            };
            let xy = p.art.origins[&id];
            let v = screen(xy);
            let active = d.editor.selected.as_ref() == Some(&id);
            let color = if active { ACCENT } else { MUTED };
            let mut in_shape = false;
            if let Some(c) = e.components.get("Collider") {
                use amper_physics::scene::{Collider, PhysicsComponent, Shape};
                if let Ok(c) = Collider::read(c) {
                    let rot =
                        e.transform.rotation * glam::Quat::from_scaled_axis(c.rotation.into());
                    let center = (e.transform.rotation * Vec3::from(c.offset)).truncate();
                    let project = |delta| screen(xy + delta);
                    let mut outline = Vec::new();
                    match c.shape {
                        Shape::Box([x, y, z]) => {
                            for h in [-z, z] {
                                for (x, y) in [(-x, -y), (x, -y), (x, y), (-x, y)] {
                                    outline.push(project(
                                        center + (rot * Vec3::new(x, y, h)).truncate(),
                                    ));
                                }
                            }
                            outline.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
                            outline.dedup();
                            if outline.len() > 2 {
                                let mut hull: Vec<Vec2> = Vec::new();
                                for points in [
                                    &outline[..],
                                    &outline.iter().rev().copied().collect::<Vec<_>>()[..],
                                ] {
                                    let start = hull.len();
                                    for &point in points {
                                        while hull.len() >= start + 2 {
                                            let n = hull.len();
                                            if (hull[n - 1] - hull[n - 2])
                                                .perp_dot(point - hull[n - 1])
                                                > 0.
                                            {
                                                break;
                                            }
                                            hull.pop();
                                        }
                                        hull.push(point);
                                    }
                                    hull.pop();
                                }
                                outline = hull;
                            }
                        }
                        Shape::Sphere(r) => {
                            for i in 0..24 {
                                outline.push(project(
                                    center
                                        + Vec2::from_angle(i as f32 * std::f32::consts::TAU / 24.)
                                            * r,
                                ));
                            }
                        }
                        _ => {}
                    }
                    for (&a, &b) in outline.iter().zip(outline.iter().cycle().skip(1)) {
                        if let Some((a, b)) = clipped(
                            a,
                            b,
                            Vec2::new(sidebar + 10., 75.),
                            size - Vec2::new(12., 66.),
                        ) {
                            ui.frame.lines.push((a, b, 1.5, color));
                        }
                        if let Some(c) = click
                            && (a.y > c.y) != (b.y > c.y)
                            && c.x < (b.x - a.x) * (c.y - a.y) / (b.y - a.y) + a.x
                        {
                            in_shape = !in_shape;
                        }
                    }
                }
            }
            if let Some(&(lo, hi)) = p.art.bounds.get(&id) {
                // Preserve exposed collider hits behind painted pixels without
                // introducing a duplicate entry in the overlap cycle.
                if in_shape && !hits.iter().any(|(hit, _)| hit == &id) {
                    hits.push((id.clone(), xy));
                }
                if d.editor.selection().any(|item| item == &id)
                    && lo.cmplt(max).all()
                    && hi.cmpgt(min).all()
                {
                    let edges = [lo, Vec2::new(hi.x, lo.y), hi, Vec2::new(lo.x, hi.y)];
                    for i in 0..4 {
                        if let Some((a, b)) = clipped(edges[i], edges[(i + 1) % 4], min, max) {
                            ui.frame.lines.push((a, b, 2., ACCENT));
                        }
                    }
                    if active {
                        selected = Some(((lo + hi) * 0.5, xy, (hi - lo) * 0.5));
                    }
                }
                continue;
            }
            if !inside(v) {
                if in_shape {
                    hits.push((id, xy));
                }
                continue;
            }
            ui.fill(v.x - 6., v.y - 6., 12., 12., color);
            if active {
                selected = Some((v, xy, Vec2::ZERO));
            } else {
                labels.push((v, id.clone()));
            }
            if in_shape || click.is_some_and(|c| c.distance(v) < 12.) {
                hits.push((id, xy));
            }
        }
        // Reserve one row per nearby label, with a short leader to its origin.
        p.layout.update(size, labels);
        for &(i, pos) in &p.layout.positions {
            let (v, id) = &p.layout.inputs[i];
            if pos.x < sidebar
                || p.art.bounds.values().any(|&(lo, hi)| {
                    pos.cmplt(hi).all() && (pos + Vec2::new(144., 22.)).cmpgt(lo).all()
                })
            {
                continue;
            }
            ui.frame
                .lines
                .push((*v, pos + Vec2::new(144., 10.), 1., MUTED));
            ui.text(pos.x, pos.y, 140., id, MUTED);
        }
        if let Some((v, xy, half)) = selected {
            let fits = |tip: Vec2| tip.cmpge(min + 16.).all() && tip.cmple(max - 16.).all();
            for (axis, dir, label) in [(Vec2::X, Vec2::X, "X"), (Vec2::Y, -Vec2::Y, "Y")] {
                let edge = v + dir * half;
                let mut tip = edge + dir * 56.;
                if half == Vec2::ZERO {
                    tip = tip.clamp(min + 16., max - 16.);
                }
                if let Some((a, b)) = clipped(edge, tip, min, max) {
                    ui.frame.lines.push((a, b, 2., ACCENT));
                }
                if !fits(tip) {
                    continue;
                }
                if ui.button(tip.x - 15., tip.y - 14., 32., label, p.axis == Some(axis)) {
                    p.release_axis = p.axis == Some(axis);
                    p.axis = Some(axis);
                    if let Some(c) = ui.cursor {
                        p.drag = Some((c, xy));
                    }
                    click = None;
                }
            }
            for (rotate, offset, label) in [
                (true, Vec2::new(-56., 0.), "R"),
                (false, Vec2::new(0., 56.), "S"),
            ] {
                let edge = v + offset.normalize() * half;
                let tip = edge + offset;
                if let Some((a, b)) = clipped(edge, tip, min, max) {
                    ui.frame.lines.push((a, b, 1., MUTED));
                }
                if !fits(tip) {
                    continue;
                }
                if ui.button(
                    tip.x - 15.,
                    tip.y - 14.,
                    32.,
                    label,
                    p.handle.is_some_and(|h| h.0 == rotate),
                ) {
                    p.capture(d);
                    p.handle = ui.cursor.map(|c| (rotate, c));
                    click = None;
                }
            }
            ui.text(
                16.,
                size.y - 62.,
                size.x - 32.,
                &format!(
                    "{}    X {:.2}    Y {:.2}",
                    d.editor.selected.as_deref().unwrap_or_default(),
                    xy.x,
                    xy.y
                ),
                ACCENT,
            );
        }
        if let Some(c) = click {
            if !hits.is_empty() {
                let active = hits
                    .iter()
                    .position(|(id, _)| Some(id) == d.editor.selected.as_ref());
                p.cycle = active
                    .filter(|_| hits.len() > 1)
                    .map(|n| hits[(n + 1) % hits.len()].0.clone());
                let (id, xy) = hits.swap_remove(active.unwrap_or(0));
                if d.editor.selected.as_ref() != Some(&id) {
                    d.editor.select_many([id]);
                }
                p.axis = None;
                p.drag = Some((c, xy));
            } else {
                self.message = match p.place(d, (c - origin) / Vec2::new(zoom, -zoom)) {
                    Ok(()) => String::new(),
                    Err(e) => e.to_string(),
                };
            }
        }
        ui.fill(0., 0., size.x, 52., BG);
        ui.text(14., 16., 90., "2D   /   XY", ACCENT);
        if size.x > 800. && ui.button(548., 12., 112., "Grid step", false) {
            p.grid_index = (p.grid_index + 1) % 4;
        }
        if ui.button(
            110.,
            12.,
            108.,
            ["Snap 0.25", "Snap 0.5", "Snap 1", "Snap 0.1"][p.grid_index],
            !p.free,
        ) {
            p.free = !p.free;
        }
        if ui.button(226., 12., 80., "Frame", false)
            && let Some(id) = d.editor.selected.as_deref()
            && let Ok(pos) = p.art.position(d, id)
        {
            p.center = p
                .art
                .bounds
                .get(id)
                .map_or(pos, |(a, b)| ((*a + *b) * 0.5 - origin) / units);
        }
        for (i, label) in ["Undo", "Redo", "Save"].iter().enumerate() {
            if ui.button(314. + i as f32 * 75., 12., 71., label, false) {
                let result = if i == 2 {
                    save_active(d)
                } else {
                    d.editor
                        .step_history(d.scene.as_mut(), i == 1)
                        .map_err(Into::into)
                };
                self.message = result.err().map(|e| e.to_string()).unwrap_or_default();
            }
        }
        if size.x > 920.
            && ui.button(
                666.,
                12.,
                124.,
                [
                    "Rotate free",
                    "Rotate 5°",
                    "Rotate 15°",
                    "Rotate 45°",
                    "Rotate 90°",
                ][p.rotation_step],
                p.rotation_step != 0,
            )
        {
            p.rotation_step = (p.rotation_step + 1) % 5;
        }
        if ui.button(size.x - 116., 12., 100., "3D   Esc", false) {
            d.editor.history.end_drag();
            p.leave();
            self.page = None;
        }
        let hint = if !p.art.warning.is_empty() {
            &p.art.warning
        } else if self.message.is_empty() {
            "Drag X/Y to move · Drag R/S sideways to rotate/scale · MMB pan · Wheel zoom"
        } else {
            &self.message
        };
        ui.text(16., size.y - 32., size.x - 32., hint, MUTED);
        p.art
            .foreground(&frame, foreground, Rect::new(min, max - min));
        self.overlay = Some((frame, scale, Rect::new(Vec2::ZERO, size)));
    }
}

#[test]
fn captured_pointer_drags_active_point_and_pans() -> Result<(), Error> {
    use amper_client::headless::{Headless, HeadlessConfig, ScriptAction, ScriptFrame};
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json");
    let project = EditorProject::load(&manifest)?;
    let scene = JsonScene::new(
        project.scene(Path::new("studio.json"))?,
        [
            ("a".into(), Default::default()),
            ("b".into(), Default::default()),
        ]
        .into(),
    );
    let mut host = Headless::new(
        HeadlessConfig {
            size: [1024, 768],
            ..Default::default()
        },
        |cx| {
            let mut d = Desktop::new(cx, project, Box::new(scene), vec![])?;
            d.attach_workspace(manifest, "xy")?;
            d.editor.select_many(["a".into()]);
            Ok(d)
        },
    )?;
    let pick = host.game().pointer;
    let pan = host.game().orbit;
    for (frame, action, x, y, held) in [
        (1, pick, 512., 384., true),
        (2, pick, 568., 384., true),
        (3, pick, 568., 384., false),
        (4, pick, 624., 384., true),
        (5, pick, 624., 384., false),
        (6, pick, 624., 384., true),
        (7, pick, 680., 328., true),
        (8, pick, 680., 328., false),
        (9, pan, 512., 384., true),
        (10, pan, 568., 384., true),
        (11, pan, 568., 384., false),
        (13, pick, 174., 105., true),
        (14, pick, 174., 105., false),
        (15, pick, 174., 105., true),
        (16, pick, 174., 105., false),
        (17, pick, 174., 135., true),
        (18, pick, 174., 135., false),
        (19, pick, 174., 630., true),
        (20, pick, 174., 630., false),
    ] {
        host.input().set_cursor_pixels(frame, Vec2::new(x, y));
        host.input().set_frame(
            frame,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action,
                    held,
                    axis: Vec2::ZERO,
                }],
                ..Default::default()
            },
        );
    }
    host.step(12);
    let d = host.game();
    assert_eq!(
        d.scene.read("a").unwrap().transform.translation,
        Vec3::X * 2.
    );
    assert_eq!(d.scene.read("b").unwrap().transform.translation, Vec3::ZERO);
    assert_eq!(d.workspace.as_ref().unwrap().plane.center, -Vec2::X);
    host.step(9);
    let d = host.game();
    assert_eq!(d.editor.selection().count(), 2);
    let rotated = d.scene.read("a").unwrap().transform;
    assert!((rotated.translation.y - 2. * 5_f32.to_radians().sin()).abs() < 0.001);
    assert_eq!(d.scene.read("b").unwrap().transform.translation, Vec3::ZERO);
    Ok(())
}

#[test]
fn xy_paints_and_picks_inherited_sprite_children() -> Result<(), Error> {
    use amper_client::headless::{Headless, HeadlessConfig, ScriptAction, ScriptFrame};
    let dir = tempfile::tempdir()?;
    let manifest = dir.path().join("project.json");
    fs::write(&manifest, r#"{"scene_roots":["."]}"#)?;
    let project = EditorProject::load(&manifest)?;
    let path = dir.path().join("studio.json");
    let mut encoder = png::Encoder::new(fs::File::create(path.with_extension("png"))?, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.write_header()?.write_image_data(&[255; 4])?;
    let mut child = amper_edit::Entity::default();
    let mut sprite = amper_2d::Sprite2D::new(Vec2::ZERO, Vec2::ONE);
    sprite.pivot = Vec2::ZERO;
    sprite.tint = [1., 0., 0., 1.];
    let mut animated = sprite;
    animated.tint = [0., 1., 1., 1.];
    child.opaque = serde_json::to_vec(&json!({"sprite":sprite,"children":[
        {"transform":{"position":[-2.,0.]},"sprite":sprite,"children":[
           {"name":"art/wall","transform":{"position":[0.,2.]},"animation":{"sprite":animated,"frames":1,"columns":1,"fps":1.0,"looping":true}}
        ]},
        {"name":"art/wall","transform":{"position":[2.,0.]},"sprite":sprite}
    ]}))?;
    let mut wall = amper_edit::Entity::default();
    wall.transform.translation.y = 2.;
    let field = |value| amper_edit::Field {
        kind: "canvas".to_string().into(),
        range: None,
        doc: None,
        value,
    };
    wall.components.insert(
        "CanvasItem".into(),
        [
            ("size".into(), field(amper_edit::Value::Vec2([1., 1.]))),
            ("pivot".into(), field(amper_edit::Value::Vec2([0., 0.]))),
        ]
        .into(),
    );
    let scene = JsonScene::new(
        path,
        [("art".into(), child), ("art/wall".into(), wall)].into(),
    );
    let capture = std::env::var_os("AMPER_NESTED_CAPTURE");
    let mut host = Headless::new(
        HeadlessConfig {
            gpu: if capture.is_some() {
                amper_client::headless::Gpu::Lavapipe
            } else {
                Default::default()
            },
            size: [1024, 768],
            ..Default::default()
        },
        |cx| {
            let mut d = Desktop::new(cx, project, Box::new(scene), vec![])?;
            d.attach_workspace(manifest, "xy")?;
            Ok(d)
        },
    )?;
    host.step(3);
    let art = &host.game().workspace.as_ref().unwrap().plane.art;
    let pixel =
        |x: usize, y: usize| &art.pixels[((y - 75) * art.size[0] as usize + x - 210) * 4..][..4];
    assert_eq!(pixel(428, 410), [255, 0, 0, 255]);
    assert_eq!(pixel(428, 522), [0, 255, 255, 255]);
    assert_eq!(pixel(652, 410), [255, 0, 0, 255]);
    assert_eq!(pixel(540, 298), [255; 4]);
    if let Some(path) = capture {
        host.try_screenshot()?.save_png(Path::new(&path))?;
    }
    let action = host.game().pointer;
    for (frame, x, y, expected) in [
        (4, 428., 410., "art"),
        (7, 428., 522., "art"),
        (10, 652., 410., "art"),
        (13, 540., 298., "art/wall"),
    ] {
        host.game().editor.select_many([if expected == "art" {
            "art/wall".into()
        } else {
            "art".into()
        }]);
        for (n, held) in [(frame, true), (frame + 1, false)] {
            host.input().set_cursor_pixels(n, Vec2::new(x, y));
            host.input().set_frame(
                n,
                ScriptFrame {
                    actions: vec![ScriptAction {
                        action,
                        held,
                        axis: Vec2::ZERO,
                    }],
                    ..Default::default()
                },
            );
        }
        host.step(3);
        assert_eq!(host.game().editor.selected.as_deref(), Some(expected));
    }
    Ok(())
}

#[test]
fn xy_paints_and_picks_inherited_sprite() -> Result<(), Error> {
    use amper_client::headless::{Headless, HeadlessConfig, ScriptAction, ScriptFrame};
    let dir = tempfile::tempdir()?;
    let manifest = dir.path().join("project.json");
    fs::write(&manifest, r#"{"scene_roots":["."]}"#)?;
    let project = EditorProject::load(&manifest)?;
    let path = dir.path().join("studio.json");
    let mut encoder = png::Encoder::new(fs::File::create(path.with_extension("png"))?, 3, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()?
        .write_image_data(&[0, 0, 255, 255, 255, 0, 0, 255, 0, 255, 0, 255])?;
    let mut wall = png::Encoder::new(fs::File::create(dir.path().join("wall.png"))?, 2, 1);
    wall.set_color(png::ColorType::Rgba);
    wall.write_header()?
        .write_image_data(&[0, 96, 255, 255, 255, 128, 0, 255])?;
    let mut parent = amper_edit::Entity::default();
    parent.transform.translation.x = 1.;
    parent.transform.scale.x = 2.;
    let mut child = amper_edit::Entity {
        local: true,
        ..Default::default()
    };
    child.transform.translation.x = 1.;
    let mut sprite = amper_2d::Sprite2D::new(Vec2::X, Vec2::new(2., 1.)).flipped(true, false);
    sprite.pivot = Vec2::ZERO;
    sprite.tint = [1., 0.5, 1., 1.];
    child.opaque = serde_json::to_vec(&json!({"sprite":sprite,"z_index":4}))?;
    let mut back = amper_edit::Entity::default();
    back.transform.translation.x = 3.;
    let field = |value| amper_edit::Field {
        kind: "sprite".to_string().into(),
        range: None,
        doc: None,
        value,
    };
    use amper_edit::Value as V;
    parent.components.insert(
        "CanvasItem".into(),
        [("modulate".into(), field(V::Color([0.5, 1., 1., 1.])))].into(),
    );
    let mut panel = amper_edit::Entity::default();
    panel.transform.translation.x = -2.;
    panel.components.insert(
        "CanvasItem".into(),
        [
            ("size".into(), field(V::Vec2([2., 1.]))),
            ("color".into(), field(V::Color([0.25, 0.5, 0.75, 1.]))),
        ]
        .into(),
    );
    // Explicit CanvasItem ordering must win over the sprite's own layer.
    back.components.insert(
        "CanvasItem".into(),
        [("z_index".into(), field(V::Number(0.)))].into(),
    );
    back.components.insert(
        "Sprite2D".into(),
        [
            ("texture".into(), field(V::Text("wall.png".into()))),
            ("z_index".into(), field(V::Number(5.))),
            ("region_size".into(), field(V::Vec2([2., 1.]))),
            ("flip_h".into(), field(V::Bool(true))),
            ("size".into(), field(V::Vec2([4., 2.]))),
            ("pivot".into(), field(V::Vec2([0., 0.]))),
        ]
        .into(),
    );
    let scene = JsonScene::new(
        path,
        [
            ("group".into(), parent),
            ("group/art".into(), child),
            ("group/wall".into(), back),
            ("panel".into(), panel),
        ]
        .into(),
    );
    let capture = std::env::var_os("AMPER_XY_CAPTURE");
    let mut host = Headless::new(
        HeadlessConfig {
            gpu: if capture.is_some() {
                amper_client::headless::Gpu::Lavapipe
            } else {
                Default::default()
            },
            size: [1024, 768],
            ..Default::default()
        },
        |cx| {
            let mut d = Desktop::new(cx, project, Box::new(scene), vec![])?;
            d.attach_workspace(manifest, "xy")?;
            Ok(d)
        },
    )?;
    let action = host.game().pointer;
    host.input().set_cursor_pixels(2, Vec2::new(750., 410.));
    host.input().set_frame(
        2,
        ScriptFrame {
            actions: vec![ScriptAction {
                action,
                held: true,
                axis: Vec2::ZERO,
            }],
            ..Default::default()
        },
    );
    host.step(4);
    let art = &host.game().workspace.as_ref().unwrap().plane.art;
    assert_eq!(art.origins["group/wall"].x, 3.);
    assert_eq!(
        art.bounds["group/art"],
        (Vec2::new(680., 384.), Vec2::new(904., 440.))
    );
    assert_eq!(art.rasterizations, 1);
    let pixel =
        |x: usize, y: usize| &art.pixels[((y - 75) * art.size[0] as usize + x - 210) * 4..][..4];
    assert_eq!(pixel(750, 410), [0, 128, 0, 255]);
    assert_eq!(pixel(840, 410), [128, 0, 0, 255]);
    assert_eq!(pixel(400, 394), [64, 128, 191, 255]);
    assert_eq!(pixel(840, 470), [0, 96, 255, 255]);
    if let Some(path) = &capture {
        let image = host.try_screenshot()?;
        image.save_png(Path::new(path))?;
        let sample = |x: usize, y: usize| &image.rgba[(1024 * y + x) * 4..][..3];
        assert!(sample(750, 410)[1] > 90 && sample(750, 410)[2] < 10);
        assert!(sample(840, 410)[0] > 90);
        assert!(sample(840, 470)[2] > 240);
    }
    assert_eq!(host.game().editor.selected.as_deref(), Some("group/art"));
    host.input().set_cursor_pixels(5, Vec2::new(918., 410.));
    host.step(3);
    assert_eq!(
        host.game()
            .scene
            .inspect("group/art")
            .unwrap()
            .transform
            .translation
            .x,
        2.5
    );
    if let Some(path) = capture {
        host.try_screenshot()?
            .save_png(Path::new(&path).with_file_name("xy-clipped.png"))?;
    }
    // The sprite now extends to x=1072. Its top handle must stay at x=960
    // even though the viewport clips its right edge at x=1012.
    for (frame, held, cursor) in [
        (8, false, Vec2::new(918., 410.)),
        (9, true, Vec2::new(960., 328.)),
    ] {
        host.input().set_cursor_pixels(frame, cursor);
        host.input().set_frame(
            frame,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action,
                    held,
                    axis: Vec2::ZERO,
                }],
                ..Default::default()
            },
        );
    }
    host.step(3);
    assert_eq!(
        host.game().workspace.as_ref().unwrap().plane.axis,
        Some(Vec2::Y)
    );
    // The panel ends at x=456, but its collider extends to x=512.
    use amper_physics::scene::{Collider, PhysicsComponent, Shape};
    let mut panel = host.game().scene.read("panel").unwrap();
    panel.components.insert(
        "Collider".into(),
        Collider::new(Shape::Box([2., 1., 0.5])).fields(),
    );
    host.game().scene.apply("panel", panel)?;
    for (frame, held) in [(11, false), (12, true)] {
        host.input().set_cursor_pixels(frame, Vec2::new(480., 384.));
        host.input().set_frame(
            frame,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action,
                    held,
                    axis: Vec2::ZERO,
                }],
                ..Default::default()
            },
        );
    }
    host.step(3);
    assert_eq!(host.game().editor.selected.as_deref(), Some("panel"));
    Ok(())
}

#[cfg(test)]
fn drag_host() -> Result<amper_client::headless::Headless<Desktop>, Error> {
    use amper_client::headless::{Headless, HeadlessConfig};
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json");
    let project = EditorProject::load(&manifest)?;
    let scene = JsonScene::new(
        project.scene(Path::new("studio.json"))?,
        [
            ("a".into(), Default::default()),
            ("b".into(), Default::default()),
        ]
        .into(),
    );
    Headless::new(
        HeadlessConfig {
            size: [1024, 768],
            ..Default::default()
        },
        |cx| {
            let mut d = Desktop::new(cx, project, Box::new(scene), vec![])?;
            d.attach_workspace(manifest, "xy")?;
            d.editor.select_many(["a".into()]);
            Ok(d)
        },
    )
}

#[test]
fn fx4_undo_held_drag() -> Result<(), Error> {
    use amper_client::headless::{Headless, ScriptAction, ScriptFrame};
    let mut host = drag_host()?;
    let pick = host.game().pointer;

    for (frame, action, x, y, held) in [
        (1, pick, 512., 384., true),
        (2, pick, 568., 384., true),
        (3, pick, 568., 384., true),
        (4, pick, 568., 384., false),
    ] {
        host.input().set_cursor_pixels(frame, Vec2::new(x, y));
        host.input().set_frame(
            frame,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action,
                    held,
                    axis: Vec2::ZERO,
                }],
                ..Default::default()
            },
        );
    }
    host.step(3);
    let position =
        |host: &mut Headless<Desktop>| host.game().scene.read("a").unwrap().transform.translation;
    assert_eq!(position(&mut host), Vec3::X);
    host.key(&KeyStroke::text(ControlLeft, "", true));
    host.key(&KeyStroke::text(KeyZ, "", true));
    assert_eq!(position(&mut host), Vec3::ZERO);
    host.step(2);
    assert_eq!(position(&mut host), Vec3::ZERO);
    host.key(&KeyStroke::text(KeyY, "", true));
    assert_eq!(position(&mut host), Vec3::X);
    Ok(())
}

#[test]
fn critic_return_drag() -> Result<(), Error> {
    use amper_client::headless::{ScriptAction, ScriptFrame};
    let mut host = drag_host()?;
    let pick = host.game().pointer;

    for (frame, action, x, y, held) in [
        (1, pick, 512., 384., true),
        (2, pick, 568., 384., true),
        (3, pick, 512., 384., true),
        (4, pick, 512., 384., false),
        (5, pick, 512., 384., true),
        (6, pick, 568., 384., true),
        (7, pick, 512., 384., false),
    ] {
        host.input().set_cursor_pixels(frame, Vec2::new(x, y));
        host.input().set_frame(
            frame,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action,
                    held,
                    axis: Vec2::ZERO,
                }],
                ..Default::default()
            },
        );
    }
    for (frames, expected) in [(3, Vec3::X), (2, Vec3::ZERO), (2, Vec3::X), (1, Vec3::ZERO)] {
        host.step(frames);
        assert_eq!(
            host.game().scene.read("a").unwrap().transform.translation,
            expected
        );
    }
    Ok(())
}

#[test]
fn scaled_parent_child_return_drag() -> Result<(), Error> {
    use amper_client::headless::{Headless, HeadlessConfig, ScriptAction, ScriptFrame};
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json");
    let project = EditorProject::load(&manifest)?;
    let mut parent = amper_edit::Entity::default();
    parent.transform.translation.x = 0.8;
    parent.transform.scale.x = 2.;
    let mut child = amper_edit::Entity {
        local: true,
        ..Default::default()
    };
    child.transform.translation = Vec3::new(0.1, 0., 3.);
    child.transform.rotation = glam::Quat::from_rotation_z(0.4);
    child.transform.scale.y = 1.5;
    let original = child.transform;
    let scene = JsonScene::new(
        project.scene(Path::new("studio.json"))?,
        [("group".into(), parent), ("group/art".into(), child)].into(),
    );
    let mut host = Headless::new(
        HeadlessConfig {
            size: [1024, 768],
            ..Default::default()
        },
        |cx| {
            let mut d = Desktop::new(cx, project, Box::new(scene), vec![])?;
            d.attach_workspace(manifest, "xy")?;
            d.editor.select_many(["group/art".into()]);
            Ok(d)
        },
    )?;
    let pick = host.game().pointer;

    for (frame, x, held) in [(1, 568., true), (2, 624., true), (3, 568., false)] {
        host.input().set_cursor_pixels(frame, Vec2::new(x, 384.));
        host.input().set_frame(
            frame,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action: pick,
                    held,
                    axis: Vec2::ZERO,
                }],
                ..Default::default()
            },
        );
    }
    host.step(3);
    let moved = host.game().scene.read("group/art").unwrap().transform;
    assert_eq!(moved.translation.x, 0.6);
    host.step(1);
    assert_eq!(
        host.game().scene.read("group/art").unwrap().transform,
        original
    );
    Ok(())
}

#[test]
fn position_buttons_step_the_shown_local_value() -> Result<(), Error> {
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_3};
    press_position_buttons(glam::Quat::from_rotation_z(FRAC_PI_2))?;
    // The flat view cannot show this turn.
    press_position_buttons(glam::Quat::from_rotation_y(FRAC_PI_3))
}

#[cfg(test)]
fn press_position_buttons(parent_rotation: glam::Quat) -> Result<(), Error> {
    use amper_client::headless::{Headless, HeadlessConfig, ScriptAction, ScriptFrame};
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json");
    let project = EditorProject::load(&manifest)?;
    let mut parent = amper_edit::Entity::default();
    parent.transform.rotation = parent_rotation;
    parent.transform.scale = Vec3::new(2., 3., 1.);
    let mut child = amper_edit::Entity {
        local: true,
        ..Default::default()
    };
    child.transform.translation = Vec3::new(1., 0., 3.);
    let scene = JsonScene::new(
        project.scene(Path::new("studio.json"))?,
        [("group".into(), parent), ("group/art".into(), child)].into(),
    );
    let mut host = Headless::new(
        HeadlessConfig {
            size: [1024, 768],
            ..Default::default()
        },
        |cx| {
            let mut d = Desktop::new(cx, project, Box::new(scene), vec![])?;
            d.attach_workspace(manifest, "xy")?;
            d.editor.select_many(["group/art".into()]);
            Ok(d)
        },
    )?;
    let pick = host.game().pointer;

    // The X and Y plus buttons in the sidebar.
    for (frame, y, held) in [
        (2, 562., true),
        (3, 562., false),
        (4, 596., true),
        (5, 596., false),
    ] {
        host.input().set_cursor_pixels(frame, Vec2::new(174., y));
        host.input().set_frame(
            frame,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action: pick,
                    held,
                    axis: Vec2::ZERO,
                }],
                ..Default::default()
            },
        );
    }
    for expected in [Vec3::new(1.25, 0., 3.), Vec3::new(1.25, 0.25, 3.)] {
        host.step(if expected.y == 0. { 4 } else { 2 });
        let moved = host.game().scene.read("group/art").unwrap().transform;
        assert!(
            moved.translation.abs_diff_eq(expected, 1e-5),
            "{moved:?} vs {expected:?}"
        );
    }
    Ok(())
}
#[test]
fn desktop_adds_and_reopens_sprite() -> Result<(), Error> {
    use amper_client::headless::{Headless, HeadlessConfig};
    let dir = tempfile::tempdir()?;
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json");
    let project = EditorProject::load(&manifest)?;
    let path = dir.path().join("sprite.json");
    JsonScene::new(path.clone(), [("a".into(), Default::default())].into()).save()?;
    let scene = JsonScene::load_checked(&path)?;
    let mut host = Headless::new(
        HeadlessConfig {
            size: [1024, 768],
            ..Default::default()
        },
        |cx| {
            let mut d = Desktop::new(cx, project, Box::new(scene), vec![])?;
            d.attach_workspace(manifest, "xy")?;
            d.editor.select_many(["a".into()]);
            Ok(d)
        },
    )?;
    let d = host.game();
    d.editor.add_component(d.scene.as_mut(), "Sprite2D")?;
    d.editor.set_asset(
        d.scene.as_mut(),
        "Sprite2D",
        "texture",
        "finishes/brick.png".into(),
    )?;
    d.scene.save()?;
    d.scene = Box::new(JsonScene::load_checked(&path)?);
    host.step(2);
    let art = &host.game().workspace.as_ref().unwrap().plane.art;
    assert!(art.bounds.contains_key("a"));
    assert!(
        art.pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] > 0)
    );
    Ok(())
}
#[test]
fn rotation_returns_on_release() -> Result<(), Error> {
    handle_return(Vec2::new(456., 384.))
}
#[test]
fn scale_returns_on_release() -> Result<(), Error> {
    handle_return(Vec2::new(512., 440.))
}
#[cfg(test)]
fn handle_return(start: Vec2) -> Result<(), Error> {
    use amper_client::headless::{Headless, HeadlessConfig, ScriptAction, ScriptFrame};
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json");
    let project = EditorProject::load(&manifest)?;
    let scene = JsonScene::new(
        project.scene(Path::new("studio.json"))?,
        [
            ("a".into(), Default::default()),
            ("b".into(), Default::default()),
        ]
        .into(),
    );
    let mut host = Headless::new(
        HeadlessConfig {
            size: [1024, 768],
            ..Default::default()
        },
        |cx| {
            let mut d = Desktop::new(cx, project, Box::new(scene), vec![])?;
            d.attach_workspace(manifest, "xy")?;
            d.editor.select_many(["a".into()]);
            Ok(d)
        },
    )?;
    let pick = host.game().pointer;

    let original = host.game().scene.read("a").unwrap().transform;
    for (frame, dx, held) in [(1, 0., true), (2, 45., true), (3, 0., false)] {
        host.input().set_cursor_pixels(frame, start + dx * Vec2::X);
        host.input().set_frame(
            frame,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action: pick,
                    held,
                    axis: Vec2::ZERO,
                }],
                ..Default::default()
            },
        );
    }
    host.step(3);
    assert_ne!(host.game().scene.read("a").unwrap().transform, original);
    host.step(1);
    assert_eq!(host.game().scene.read("a").unwrap().transform, original);
    for (frame, dx, held) in [(4, 0., true), (5, 45., true), (6, 20., false)] {
        host.input().set_cursor_pixels(frame, start + dx * Vec2::X);
        host.input().set_frame(
            frame,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action: pick,
                    held,
                    axis: Vec2::ZERO,
                }],
                ..Default::default()
            },
        );
    }
    host.step(3);
    let d = host.game();
    let end = d.scene.read("a").unwrap().transform;
    if start.x < 512. {
        assert!(
            end.rotation
                .abs_diff_eq(glam::Quat::from_rotation_z(20f32.to_radians()), 1e-6)
        );
    } else {
        assert!((end.scale.x - 0.2f32.exp()).abs() < 1e-6);
    }
    d.editor.history.undo(d.scene.as_mut())?;
    assert_eq!(d.scene.read("a").unwrap().transform, original);
    Ok(())
}
