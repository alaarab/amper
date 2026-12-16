use super::*;

// Traverse cells front to back. Both half planes share the mesh's b-c diagonal.
// Keep the underlying surface pickable for Fill.
#[cfg(test)]
fn hit(t: &Terrain, o: Vec3, dir: Vec3) -> Option<Vec2> {
    hit_region(t, o, dir, &t.dimensions().map(|n| 0..n - 1), true)
}
fn hit_region(
    t: &Terrain,
    o: Vec3,
    dir: Vec3,
    region: &[std::ops::Range<usize>; 2],
    fill: bool,
) -> Option<Vec2> {
    let [w, d] = t.dimensions();
    let scale = Vec3::new(t.spacing(), 1., t.spacing());
    let o = o / scale;
    let v = dir.normalize() / scale;
    if !v.is_finite() {
        return None;
    }
    let mut near = 0f32;
    let mut far = f32::INFINITY;
    for (a, b, r) in [(o.x, v.x, &region[0]), (o.z, v.z, &region[1])] {
        let edge = r.end as f32;
        let low = r.start as f32;
        if b == 0. {
            if a < low || a > edge {
                return None;
            }
            continue;
        }
        let p = (low - a) / b;
        let q = (edge - a) / b;
        near = near.max(p.min(q));
        far = far.min(p.max(q));
    }
    if far < near {
        return None;
    }
    let start = o + v * near;
    let mut x = (start.x as usize).clamp(region[0].start, region[0].end - 1);
    let mut z = (start.z as usize).clamp(region[1].start, region[1].end - 1);
    for _ in 0..w + d {
        let next = |i: usize, a: f32, b: f32| {
            if b == 0. {
                f32::INFINITY
            } else {
                ((i + usize::from(b > 0.)) as f32 - a) / b
            }
        };
        let tx = next(x, o.x, v.x);
        let tz = next(z, o.z, v.z);
        let end = tx.min(tz).min(far);
        let a = t.sample(x, z);
        let b = t.sample(x + 1, z);
        let c = t.sample(x, z + 1);
        let e = t.sample(x + 1, z + 1);
        let mut best = f32::INFINITY;
        for (top, h, dx, dz) in [(false, a, b - a, c - a), (true, b + c - e, e - c, e - b)] {
            let time = (h + dx * (o.x - x as f32) + dz * (o.z - z as f32) - o.y)
                / (v.y - dx * v.x - dz * v.z);
            if time.is_finite() && time >= near - 0.0001 && time <= end + 0.0001 {
                let p = o + v * time;
                let sum = p.x - x as f32 + p.z - z as f32;
                if (top && sum >= 0.9999) || (!top && sum <= 1.0001) {
                    best = best.min(time);
                }
            }
        }
        if best.is_finite() && (fill || !t.hole(x, z)) {
            let p = o + v * best;
            return Some(Vec2::new(p.x, p.z));
        }
        if end >= far {
            break;
        }
        if tx <= tz {
            x = x.checked_add_signed(if v.x > 0. { 1 } else { -1 })?;
        }
        if tz <= tx {
            z = z.checked_add_signed(if v.z > 0. { 1 } else { -1 })?;
        }
        if x >= w - 1 || z >= d - 1 {
            break;
        }
        near = end;
    }
    None
}
fn modified(tool: Tool, shift: bool, ctrl: bool) -> Tool {
    if ctrl {
        return Tool::Smooth;
    }
    if !shift {
        return tool;
    }
    match tool {
        Tool::Raise => Tool::Lower,
        Tool::Lower => Tool::Raise,
        Tool::Cut => Tool::Fill,
        Tool::Fill => Tool::Cut,
        Tool::Paint(_) => Tool::Paint(0),
        other => other,
    }
}
impl TerrainPanel {
    pub(super) fn end_drag(&mut self) {
        if let Some(tool) = self.drag.take() {
            self.finish();
            self.brush.tool = tool;
        }
    }
}
impl Shared {
    pub(in crate::editor) fn scatter_hit(
        &self,
        origin: Vec3,
        direction: Vec3,
    ) -> Option<amper_edit::scatter::Hit> {
        let state = self.0.borrow();
        if !state.visible {
            return None;
        }
        let p = state.panel.as_ref()?;
        let xf = state.transform;
        let inv = xf.inverse();
        let t = &p.field;
        let q = hit_region(
            t,
            inv.transform_point3(origin),
            inv.transform_vector3(direction),
            &p.region,
            false,
        )? * t.spacing();
        let mut hit = amper_edit::scatter::Hit::terrain(q.x, q.y, t.spacing() * 0.25, |x, z| {
            t.height_at(x, z)
        })?;
        hit.position = xf.transform_point3(hit.position);
        hit.normal = (inv.matrix3.transpose() * hit.normal).try_normalize()?;
        Some(hit)
    }
    pub(in crate::editor) fn viewport(
        &self,
        cx: &mut PresentCx<'_>,
        editor: &mut Editor,
        vp: glam::Mat4,
    ) {
        let mut state = self.0.borrow_mut();
        if !state.editing {
            return;
        }
        let xf = state.transform;
        let inv = xf.inverse();
        let p = state.panel.as_mut().unwrap();
        let (shift, ctrl) = editor.brush_modifiers();
        let base = p.drag.unwrap_or(p.brush.tool);
        let tool = modified(base, shift, ctrl);
        p.hover = editor.brush_ray.and_then(|(o, v)| {
            hit_region(
                &p.field,
                inv.transform_point3(o),
                inv.transform_vector3(v),
                &p.region,
                matches!(tool, Tool::Cut | Tool::Fill),
            )
        });
        if editor.brush_press {
            p.captured = p.hover.is_some();
        }
        if !editor.brush_held && !editor.brush_press {
            p.captured = false;
        }
        let Some(pos) = p.hover else {
            p.end_drag();
            return;
        };
        if (p.captured && p.drag.is_none())
            || (p.drag.is_some()
                && tool != p.brush.tool
                && !matches!((tool, p.brush.tool), (Tool::Flatten(_), Tool::Flatten(_))))
        {
            p.end_drag();
            p.drag = Some(base);
            p.brush.tool = tool;
            if p.elapsed == 0. || editor.brush_press {
                p.elapsed = 0.05;
            }
        }
        if p.drag.is_some() {
            if !editor.brush_press {
                p.elapsed += cx.time.real_dt.min(0.25);
            }
            let [w, d] = p.field.dimensions();
            let point = [
                (pos.x.round() as usize).min(w - 1),
                (pos.y.round() as usize).min(d - 1),
            ];
            let ticks = (p.elapsed / 0.05).floor() as usize;
            p.elapsed -= ticks as f32 * 0.05;
            let flush = usize::from(!editor.brush_held && p.brush.points.last() != Some(&point));
            for _ in 0..ticks.max(flush) {
                if let Err(e) = p.paint(point) {
                    p.status = e.to_string();
                    p.end_drag();
                    p.captured = false;
                    break;
                }
                p.focus = None;
            }
            if !editor.brush_held {
                p.end_drag();
            }
        }
        let Some(bounds) = editor.brush_bounds else {
            return;
        };
        let Some(frame) = editor.brush_overlay() else {
            return;
        };
        let size = Vec2::new(cx.size[0] as f32, cx.size[1] as f32);
        let project = |q: Vec2| {
            if q.x < p.region[0].start as f32
                || q.x > p.region[0].end as f32
                || q.y < p.region[1].start as f32
                || q.y > p.region[1].end as f32
            {
                return None;
            }
            let q = q * p.field.spacing();
            let y = p.field.height_at(q.x, q.y)?;
            let clip = vp * xf.transform_point3(Vec3::new(q.x, y, q.y)).extend(1.);
            if clip.w <= 0. {
                return None;
            }
            let px =
                (clip.truncate().truncate() / clip.w * Vec2::new(1., -1.) + Vec2::ONE) * size * 0.5;
            (px.x >= bounds.x
                && px.y >= bounds.y
                && px.x < bounds.x + bounds.width
                && px.y < bounds.y + bounds.height)
                .then_some(px)
        };
        for (r, color) in [
            (p.brush.radius, [1., 0.79, 0.23, 1.]),
            (p.brush.radius * (1. - p.brush.falloff), [0.4, 0.95, 1., 1.]),
        ] {
            let mut segments = Vec::with_capacity(128);
            let mut last = None;
            for i in 0..=128 {
                let next =
                    project(pos + Vec2::from_angle(i as f32 * std::f32::consts::TAU / 128.) * r);
                if let (Some(a), Some(b)) = (last, next)
                    && r > 0.
                {
                    frame.lines.push((a, b, 4., [0.02, 0.04, 0.06, 0.8]));
                    segments.push((a, b, 2.5, color));
                }
                last = next;
            }
            frame.lines.extend(segments);
        }
    }
}

#[test]
fn terrain_creation_raycast_and_modifiers() {
    let root = tempfile::tempdir().unwrap();
    let shared = Shared::new(root.path().join("terrain.json"));
    let state = shared.0.borrow();
    state.create().unwrap();
    assert!(state.create().is_err());
    let mut p = TerrainPanel::open(state.path.clone()).unwrap();
    assert_eq!(p.field.dimensions(), [65, 65]);
    assert_eq!(p.field.layers().len(), 3);
    let o = Vec3::new(-2., 10., 5.);
    assert_eq!(
        hit(&p.field, o, Vec3::new(1., -1., 0.)),
        Some(Vec2::new(16., 10.))
    );
    assert_eq!(hit(&p.field, o, -Vec3::Y), None);
    p.drag = Some(Tool::Raise);
    for _ in 0..4 {
        p.paint([16, 10]).unwrap();
    }
    p.end_drag();
    assert_eq!(p.field.sample(16, 10), 2.);
    for x in [8.1, 8.4] {
        let y = p.field.height_at(x, 5.2).unwrap();
        let target = Vec3::new(x, y, 5.2);
        let v = Vec3::new(0.1, -1., 0.2);
        assert!(
            hit(&p.field, target - v * 4., v)
                .unwrap()
                .distance(Vec2::new(x, 5.2) * 2.)
                < 0.001
        );
    }
    p.action(14).unwrap();
    assert_eq!(p.field.sample(16, 10), 0.);
    assert_eq!(modified(Tool::Raise, true, false), Tool::Lower);
    assert_eq!(modified(Tool::Cut, true, false), Tool::Fill);
    assert_eq!(modified(Tool::Raise, true, true), Tool::Smooth);
}
