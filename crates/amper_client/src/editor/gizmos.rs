//! All hit tests use the same projected geometry as the overlay.
#![allow(clippy::disallowed_methods, reason = "interactive editor math")]
use super::*;
use std::f32::consts::TAU;
const XYZ: [Vec3; 3] = [Vec3::X, Vec3::Y, Vec3::Z];
const RADIUS: f32 = 72.;
#[derive(Clone, Copy, PartialEq)]
enum Handle {
    Axis(usize),
    Plane(usize),
    Center,
    Ring(usize),
    Ball,
}
#[derive(Clone, Copy)]
pub(super) struct Grab {
    handle: Handle,
    plane: DragPlane,
    pub vector: Vec3,
    tangent: Vec3,
    angle: f32,
    previous: Vec3,
    amount: f32,
}
/// Clip each stroke against the dock-free rectangle, including its round caps.
pub(super) fn clip(frame: &mut DevOverlay, b: Bounds) {
    let corner = Vec2::new(b.x, b.y);
    let size = Vec2::new(b.width, b.height);
    frame.lines.retain_mut(|(a, z, width, _)| {
        let inset = Vec2::splat(*width * 0.5);
        let lo = corner + inset;
        let hi = corner + size - inset;
        if lo.cmpgt(hi).any() {
            return false;
        }
        let v = *z - *a;
        let (mut first, mut last) = (0f32, 1f32);
        for i in 0..2 {
            if v[i] == 0. {
                if a[i] < lo[i] || a[i] > hi[i] {
                    return false;
                }
            } else {
                let near = (lo[i] - a[i]) / v[i];
                let far = (hi[i] - a[i]) / v[i];
                first = first.max(near.min(far));
                last = last.min(near.max(far));
            }
        }
        *z = *a + last * v;
        *a += first * v;
        first <= last
    });
}
fn line_distance(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let d = b - a;
    p.distance(a + d * ((p - a).dot(d) / d.length_squared().max(0.001)).clamp(0., 1.))
}
fn circle(frame: &mut DevOverlay, c: Vec2, r: f32, w: f32, color: [f32; 4]) {
    let mut prev = c + Vec2::X * r;
    for i in 1..=32 {
        let next = c + Vec2::from_angle(i as f32 * TAU / 32.) * r;
        frame.lines.push((prev, next, w, color));
        prev = next;
    }
}
fn square(frame: &mut DevOverlay, c: Vec2, r: i32, color: [f32; 4]) {
    for j in -r..=r {
        let m = c + Vec2::Y * j as f32;
        frame
            .lines
            .push((m - Vec2::X * r as f32, m + Vec2::X * r as f32, 1.4, color));
    }
}
// Rings are fixed-size orthographic overlays, even in a perspective scene.
// Invert their screen projection without intersecting a world-space ray.
fn ring_direction(plane: DragPlane, normal: Vec3, p: Vec2) -> Option<Vec3> {
    let v = p - plane.origin;
    let screen = plane.right.normalize() * v.x - plane.up.normalize() * v.y;
    let cosine = normal.dot(plane.back);
    if cosine.abs() <= 0.12 {
        return None;
    }
    (screen - plane.back * (screen.dot(normal) / cosine)).try_normalize()
}
fn sphere(plane: DragPlane, p: Vec2) -> Vec3 {
    let v = (p - plane.origin) / RADIUS;
    (plane.right.normalize() * v.x - plane.up.normalize() * v.y
        + plane.back * (1. - v.length_squared()).max(0.).sqrt())
    .normalize()
}
impl Editor {
    pub(super) fn draw_handles(
        &self,
        frame: &mut DevOverlay,
        t: Transform,
        vp: Mat4,
        size: Vec2,
    ) -> Option<(Transform, Grab)> {
        let plane = DragPlane::new(t.translation, vp, size)?;
        let c = plane.origin;
        let p = self.sidebar.cursor.unwrap_or(Vec2::splat(-10000.));
        let axes = XYZ.map(|a| self.space.axis(t, a));
        let dirs = axes.map(|a| plane.screen(a));
        let mut hit = None;
        let mut best = 7.;
        let active = self.drag.as_ref().and(self.gizmos.grab).map(|g| g.handle);
        if self.tool == Tool::Rotate {
            let mut segments = Vec::with_capacity(384);
            for (i, n) in axes.into_iter().chain([plane.back]).enumerate() {
                let u = n.any_orthonormal_vector();
                let v = n.cross(u);
                let point = |k: usize| {
                    let a = Vec2::from_angle(k as f32 * TAU / 96.);
                    let d = u * a.x + v * a.y;
                    (
                        c + plane.screen(d) * if i == 3 { 90. } else { RADIUS },
                        d.dot(plane.back),
                    )
                };
                for k in 0..96 {
                    let (a, z) = point(k);
                    let (b, _) = point(k + 1);
                    if i != 3 && z < -0.001 {
                        continue;
                    }
                    let distance = line_distance(p, a, b);
                    if distance < best {
                        best = distance;
                        hit = Some(Handle::Ring(i));
                    }
                    segments.push((a, b, i));
                }
            }
            if hit.is_none() && p.distance(c) < RADIUS {
                hit = Some(Handle::Ball);
            }
            if active.or(hit) == Some(Handle::Ball) {
                for y in -35..=35 {
                    let y = y as f32 * 2.;
                    let dx = Vec2::X * (RADIUS * RADIUS - y * y).sqrt();
                    let m = c + Vec2::Y * y;
                    frame.lines.push((m - dx, m + dx, 2., [0.3, 0.7, 1., 0.17]));
                }
            }
            circle(
                frame,
                c,
                RADIUS,
                1.5,
                if active.or(hit) == Some(Handle::Ball) {
                    ACCENT
                } else {
                    [0.6, 0.7, 0.8, 0.55]
                },
            );
            for (a, b, i) in segments {
                let hot = active.or(hit) == Some(Handle::Ring(i));
                frame.lines.push((
                    a,
                    b,
                    if hot { 5. } else { 3. },
                    if hot {
                        [1., 0.84, 0.25, 1.]
                    } else {
                        AXES.get(i).copied().unwrap_or(INK)
                    },
                ));
            }
        } else {
            let mut ranges = [0..0, 0..0, 0..0];
            for (i, d) in dirs.into_iter().enumerate() {
                if d.length() < 0.12 {
                    continue;
                }
                let dir = d.normalize();
                let end = c + dir * 96.;
                let h = Handle::Axis(i);
                let distance = if self.tool == Tool::Scale && (p - end).abs().max_element() <= 8. {
                    0.
                } else {
                    line_distance(p, c + dir * 12., end)
                };
                if distance < best {
                    best = distance;
                    hit = Some(h);
                }
                let start = frame.lines.len();
                let color = AXES[i];
                frame.lines.push((c + dir * 8., end, 3., color));
                if self.tool == Tool::Move {
                    for k in 0..15 {
                        let a = end - dir * k as f32;
                        let w = dir.perp() * (k as f32 * 0.45 + 0.5);
                        frame.lines.push((a - w, a + w, 1.6, color));
                    }
                } else {
                    square(frame, end, 6, color);
                }
                ranges[i] = start..frame.lines.len();
            }
            if matches!(self.tool, Tool::Move | Tool::Scale) {
                for (i, n) in axes.into_iter().enumerate() {
                    let a = dirs[(i + 1) % 3];
                    let b = dirs[(i + 2) % 3];
                    if n.dot(plane.back).abs() < 0.13 {
                        continue;
                    }
                    let center = c + (a + b) * 36.;
                    let corners = [a + b, b - a, -a - b, a - b].map(|v| center + v * 11.);
                    let h = Handle::Plane(i);
                    let rel = p - center;
                    if rel.perp_dot(a).abs().max(rel.perp_dot(b).abs()) <= 12. * a.perp_dot(b).abs()
                    {
                        hit = Some(h);
                    }
                    let color = if active.or(hit) == Some(h) {
                        INK
                    } else {
                        AXES[i]
                    };
                    for j in 0..4 {
                        frame
                            .lines
                            .push((corners[j], corners[(j + 1) % 4], 2., color));
                    }
                    let mut fill = color;
                    fill[3] = 0.38;
                    for k in -10..=10 {
                        let m = center + a * k as f32;
                        frame.lines.push((m - b * 10., m + b * 10., 1.2, fill));
                    }
                }
            }
            if p.distance(c) < 11. || self.tool == Tool::Scale && (p - c).abs().max_element() <= 9.
            {
                hit = Some(Handle::Center);
            }
            if let Some(Handle::Axis(i)) = active.or(hit) {
                for line in &mut frame.lines[ranges[i].clone()] {
                    line.3 = INK;
                }
            }
            let color = if active.or(hit) == Some(Handle::Center) {
                ACCENT
            } else {
                INK
            };
            if self.tool == Tool::Move {
                circle(frame, c, 8., 3., color);
            } else {
                square(frame, c, 8, color);
            }
        }
        let handle = hit?;
        let vector = match handle {
            Handle::Axis(i) | Handle::Plane(i) => axes[i],
            Handle::Ring(i) => axes.get(i).copied().unwrap_or(plane.back),
            _ => plane.back,
        };
        Some((
            t,
            Grab {
                handle,
                plane,
                vector,
                tangent: if let Handle::Plane(i) = handle {
                    axes[(i + 1) % 3]
                } else {
                    Vec3::ZERO
                },
                angle: 0.,
                previous: Vec3::ZERO,
                amount: 0.,
            },
        ))
    }
}
impl Grab {
    pub(super) fn sample(
        &mut self,
        d: &Drag,
        tool: Tool,
        p: Vec2,
        step: f32,
    ) -> std::collections::BTreeMap<String, Option<Entity>> {
        let plane = self.plane;
        let n = self.vector;
        let delta = p - d.start;
        if delta == Vec2::ZERO && !matches!(self.handle, Handle::Ring(_)) {
            self.previous = Vec3::ZERO;
            self.amount = 0.;
            self.angle = 0.;
            return d.sample(Space::World, Tool::Move, 0., 0.);
        }
        let mut motion = Vec3::ZERO;
        let mut turn = Quat::IDENTITY;
        let mut factor = 1.;
        match self.handle {
            Handle::Axis(_) if tool == Tool::Scale => {
                factor = (1. + snap(delta.dot(plane.screen(n).normalize()) / 100., step)).max(0.01);
            }
            Handle::Plane(_) if tool == Tool::Scale => {
                let radial = (d.start - plane.origin).normalize_or_zero();
                factor = (1. + snap(delta.dot(radial) / 100., step)).max(0.01);
            }
            Handle::Center if tool == Tool::Scale => {
                factor = (1. + snap((delta.x - delta.y) / 100., step)).max(0.01)
            }
            Handle::Ball => {
                let q = Quat::from_rotation_arc(sphere(plane, d.start), sphere(plane, p));
                let (axis, angle) = q.to_axis_angle();
                turn = Quat::from_axis_angle(axis, snap(angle, step));
            }
            Handle::Ring(_) => {
                let vector = |q| ring_direction(plane, n, q);
                let raw = if n.dot(plane.back).abs() <= 0.12 {
                    delta.dot(plane.screen(n.cross(plane.back))) / RADIUS
                } else if p.distance(plane.origin) > 4.
                    && let (Some(a), Some(b)) = (vector(d.start), vector(p))
                {
                    n.dot(a.cross(b)).atan2(a.dot(b))
                } else {
                    self.angle
                };
                self.angle = raw + TAU * ((self.angle - raw) / TAU).round();
                turn = Quat::from_axis_angle(n, snap(self.angle, step));
            }
            _ => {
                let normal = if matches!(self.handle, Handle::Axis(_)) {
                    n.cross(plane.back).cross(n).normalize()
                } else {
                    n
                };
                let v = if let Some(delta) = plane.drag(d.start, p, normal) {
                    self.previous = delta;
                    delta
                } else {
                    self.previous
                };
                let along = |u: Vec3| u * snap(v.dot(u), step);
                motion = match self.handle {
                    Handle::Axis(_) => along(n),
                    Handle::Plane(_) => {
                        let a = self.tangent;
                        along(a) + along(n.cross(a))
                    }
                    _ => along(plane.right.normalize()) + along(plane.up.normalize()),
                };
            }
        }
        self.amount = match self.handle {
            Handle::Ring(_) => snap(self.angle, step).to_degrees(),
            Handle::Ball => turn.to_axis_angle().1.to_degrees(),
            _ if tool == Tool::Scale => (factor - 1.) * 100.,
            _ => motion.length(),
        };
        d.original
            .iter()
            .map(|(id, e)| {
                let mut entity = e.clone();
                let t = &mut entity.transform;
                let offset = t.translation - d.pose.translation;
                if turn != Quat::IDENTITY {
                    t.translation = d.pose.translation + turn * offset;
                    t.rotation = (turn * t.rotation).normalize();
                }
                if factor != 1. {
                    if matches!(self.handle, Handle::Axis(_) | Handle::Plane(_)) {
                        // Project the world stretch onto each local basis, dropping shear.
                        let local = t.rotation.inverse() * n;
                        let mut weights = local * local;
                        let mut projected = n * offset.dot(n);
                        if matches!(self.handle, Handle::Plane(_)) {
                            projected = offset - projected;
                            weights = Vec3::ONE - weights;
                        }
                        t.translation += projected * (factor - 1.);
                        t.scale *= Vec3::ONE + weights * (factor - 1.);
                    } else {
                        t.translation = d.pose.translation + offset * factor;
                        t.scale *= factor;
                    }
                }
                t.translation += motion;
                (id.clone(), Some(entity))
            })
            .collect()
    }
}

#[derive(Default)]
pub(super) struct Controls {
    pub grab: Option<Grab>,
    steps: [Option<f32>; 3],
    popup: bool,
    invalid: bool,
    field: Option<(usize, String)>,
    view: Option<Quat>,
    request: Option<Vec3>,
    compass: Option<(Vec2, Option<Vec3>)>,
    orbit: Vec2,
    retry_save: bool,
    settings: Option<(std::path::PathBuf, bool, [Option<f32>; 3])>,
    speed: Option<f32>,
}
impl Controls {
    fn value(&self, i: usize) -> f32 {
        self.steps[i].unwrap_or([0.25, 15., 0.25][i])
    }
    fn finish(&mut self) {
        let Some((i, text)) = self.field.take() else {
            return;
        };
        self.invalid = !text.is_empty();
        if text.chars().all(|c| c.is_ascii_digit() || c == '.')
            && let Ok(v) = text.parse::<f32>()
            && (0.0001..=10000.).contains(&v)
        {
            self.steps[i] = Some(v);
            self.invalid = false;
        }
    }
    /// Whether a snap value field is being edited.
    pub fn editing(&self) -> bool {
        self.field.is_some()
    }
    /// Offer a keystroke to the snapping popup and report whether it consumed the event.
    pub fn key(&mut self, key: &KeyStroke, action: Option<Action>) -> bool {
        if !self.popup {
            return false;
        }
        if action == Some(Action::Cancel) {
            self.field = None;
            self.popup = false;
            return true;
        }
        let Some((_, text)) = &mut self.field else {
            return false;
        };
        match action {
            Some(Action::Confirm) => self.finish(),
            Some(Action::Erase) => {
                text.pop();
            }
            Some(Action::Clear) => text.clear(),
            _ => {
                if let Some(s) = &key.text
                    && text.len() < 32
                {
                    text.extend(s.chars().filter(|c| !c.is_control()))
                }
            }
        }
        true
    }
}
impl Editor {
    /// Whether an interactive transform drag is in progress.
    pub fn transforming(&self) -> bool {
        self.drag.is_some()
    }
    /// Remember the snap settings path and load valid steps from 0.0001 through 10000. An
    /// unreadable existing file sets an editor warning.
    pub fn load_snap_settings(&mut self, path: std::path::PathBuf) {
        if let Ok(data) = std::fs::read_to_string(&path)
            && let Ok((free, steps)) = serde_json::from_str::<(bool, [Option<f32>; 3])>(&data)
            && steps
                .iter()
                .flatten()
                .all(|v| (0.0001..=10000.).contains(v))
        {
            self.free = free;
            self.gizmos.steps = steps;
        } else if path.exists() {
            self.status = "Cannot read snap settings. Change a step to save new settings.".into();
        }
        self.gizmos.settings = Some((path, self.free, self.gizmos.steps));
    }
    /// Consume accumulated compass drag displacement and reset it to zero.
    pub fn take_compass_orbit(&mut self) -> Vec2 {
        std::mem::take(&mut self.gizmos.orbit)
    }
    /// Return the requested camera back vector. Zero toggles projection.
    pub fn orientation_widget(&mut self, view: Quat, speed: Option<f32>) -> Option<Vec3> {
        self.gizmos.view = Some(view);
        self.gizmos.speed = speed;
        self.gizmos.request.take()
    }
    pub(super) fn drag_items(
        &mut self,
        p: Vec2,
    ) -> std::collections::BTreeMap<String, Option<Entity>> {
        let i = self.tool as usize;
        let step = if self.free ^ self.ctrl {
            0.
        } else if self.tool == Tool::Rotate {
            self.gizmos.value(i).to_radians()
        } else {
            self.gizmos.value(i)
        };
        let step = if self.shift {
            step / match self.tool {
                Tool::Move => 10.,
                Tool::Rotate => 3.,
                Tool::Scale => 2.,
            }
        } else {
            step
        };
        self.gizmos
            .grab
            .as_mut()
            .unwrap()
            .sample(self.drag.as_ref().unwrap(), self.tool, p, step)
    }
    pub(super) fn controls(
        &mut self,
        f: &mut DevOverlay,
        b: Bounds,
        cursor: Option<Vec2>,
        pressed: bool,
        held: bool,
    ) -> bool {
        if b.width < 180. || b.height < 100. {
            return false;
        }
        let p = cursor.unwrap_or(Vec2::splat(-1000.));
        let top = Vec2::new(b.x + 10., b.y + 10.);
        let mut consumed = false;
        let click = pressed && self.drag.is_none();
        if click {
            self.gizmos.finish();
        }
        let mut pos = top;
        let wide = b.width >= 504.;
        for (i, (label, width, on)) in [
            ("Move", 60., self.tool == Tool::Move),
            ("Rotate", 74., self.tool == Tool::Rotate),
            ("Scale", 64., self.tool == Tool::Scale),
            (
                if self.space == Space::Local {
                    "Local"
                } else {
                    "Global"
                },
                76.,
                self.space == Space::Local,
            ),
            (if self.free { "Free" } else { "Snap" }, 60., !self.free),
            ("...", 36., self.gizmos.popup),
        ]
        .into_iter()
        .enumerate()
        {
            if !wide && i < 3 {
                continue;
            }
            let hover =
                (p - pos).cmpge(Vec2::ZERO).all() && (p - pos).cmplt(Vec2::new(width, 30.)).all();
            f.panels.push(Rect::new(pos, Vec2::new(width - 2., 30.)));
            f.labels.push((
                pos + Vec2::new(8., 4.),
                label.into(),
                if on || hover { ACCENT } else { INK },
            ));
            if on || hover {
                f.lines.push((
                    pos + Vec2::new(4., 28.),
                    pos + Vec2::new(width - 6., 28.),
                    2.,
                    ACCENT,
                ));
            }
            if hover && click {
                consumed = true;
                match i {
                    0 => self.tool = Tool::Move,
                    1 => self.tool = Tool::Rotate,
                    2 => self.tool = Tool::Scale,
                    3 => self.space = if on { Space::World } else { Space::Local },
                    4 => self.free = !self.free,
                    _ => self.gizmos.popup ^= true,
                }
            }
            pos.x += width;
        }
        if self.gizmos.popup {
            let start = pos + Vec2::new(-170., 34.);
            for (i, name) in ["Move", "Degrees", "Scale ×"].into_iter().enumerate() {
                let q = start + Vec2::Y * 32. * i as f32;
                let size = Vec2::new(168., 32.);
                f.panels.push(Rect::new(q, size));
                let hover = (p - q).cmpge(Vec2::ZERO).all() && (p - q).cmplt(size).all();
                if click && hover {
                    self.gizmos.invalid = false;
                    self.gizmos.field = Some((i, String::new()));
                    consumed = true;
                }
                let text = self
                    .gizmos
                    .field
                    .as_ref()
                    .filter(|(j, _)| i == *j)
                    .map_or_else(
                        || self.gizmos.value(i).to_string(),
                        |(_, v)| {
                            format!(
                                "{}|",
                                v.chars()
                                    .rev()
                                    .take(6)
                                    .collect::<String>()
                                    .chars()
                                    .rev()
                                    .collect::<String>()
                            )
                        },
                    );
                f.labels.push((q + Vec2::new(8., 5.), name.into(), INK));
                f.labels.push((
                    q + Vec2::new(88., 5.),
                    text,
                    if hover { INK } else { ACCENT },
                ));
            }
            if self.gizmos.invalid {
                f.panels
                    .push(Rect::new(start + Vec2::Y * 96., Vec2::new(168., 32.)));
                f.labels
                    .push((start + Vec2::new(8., 101.), "Invalid step".into(), AXES[0]));
            }
            if click && !consumed {
                self.gizmos.popup = false;
            }
        }
        if let Some(grab) = self.drag.as_ref().and(self.gizmos.grab) {
            let v = grab.amount;
            let value = match self.tool {
                Tool::Scale => format!("Scale  {v:+.2}%"),
                Tool::Move => format!("Move  {v:.3} units"),
                Tool::Rotate => format!("Rotate  {v:.2} deg"),
            };
            let q = top + Vec2::Y * (b.height - 52.);
            f.panels.push(Rect::new(q, Vec2::new(208., 32.)));
            f.labels.push((q + Vec2::new(8., 6.), value, ACCENT));
        }
        if let Some(speed) = self.gizmos.speed {
            f.labels
                .push((top + Vec2::Y * 38., format!("Fly  {speed:.2} units/s"), INK));
        }
        if let Some(view) = self.gizmos.view
            && b.width >= 310.
        {
            let c = Vec2::new(b.x + b.width - 58., b.y + 62.);
            let mut dots = Vec::with_capacity(6);
            if click && !consumed && p.distance(c) <= 55. {
                self.gizmos.compass = Some((p, None));
                consumed = true;
            }
            for (i, axis) in XYZ.into_iter().enumerate() {
                for sign in [-1., 1.] {
                    let v = view.inverse() * (axis * sign);
                    let mut offset = Vec2::new(v.x, -v.y) * 42.;
                    // Keep both poles reachable when looking down their axis.
                    if offset.length() < 21. {
                        offset = offset
                            .try_normalize()
                            .unwrap_or(Vec2::new(1., -1.).normalize() * sign)
                            * 21.;
                    }
                    dots.push((v.z, c + offset, i, axis * sign, sign));
                }
            }
            dots.sort_by(|a, b| a.0.total_cmp(&b.0));
            // Separate foreshortened and coincident targets symmetrically.
            for _ in 0..4 {
                for i in 0..dots.len() {
                    for j in 0..i {
                        let v = dots[i].1 - dots[j].1;
                        if v.length() < 21. {
                            let d = v.try_normalize().unwrap_or(Vec2::Y) * (21. - v.length()) * 0.5;
                            dots[i].1 += d;
                            dots[j].1 -= d;
                        }
                    }
                }
            }
            let nearest = dots
                .iter()
                .min_by(|a, b| a.1.distance_squared(p).total_cmp(&b.1.distance_squared(p)))
                .map(|v| v.3);
            for &(_, q, i, _, sign) in &dots {
                let mut color = AXES[i];
                if sign < 0. {
                    color[3] = 0.5;
                }
                f.lines.push((c, q, 2., color));
            }
            for (_, q, i, axis, sign) in dots {
                let hover = nearest == Some(axis) && p.distance(q) < 11.;
                if click && hover && self.gizmos.compass.is_some() {
                    self.gizmos.compass = Some((p, Some(axis)));
                    consumed = true;
                }
                let color = if hover { INK } else { AXES[i] };
                if sign < 0. {
                    circle(f, q, 6., 3., color);
                } else {
                    f.panels
                        .push(Rect::new(q - Vec2::splat(10.), Vec2::splat(20.)));
                    f.labels
                        .push((q - Vec2::new(5., 11.), ["X", "Y", "Z"][i].into(), color));
                }
            }
            let hover = p.distance(c) < 10.;
            circle(f, c, 7., 4., if hover { ACCENT } else { INK });
            if click && hover && self.gizmos.compass.is_some() {
                self.gizmos.compass = Some((p, Some(Vec3::ZERO)));
                consumed = true;
            }
        }
        if let Some((prev, axis)) = self.gizmos.compass.take() {
            consumed = true;
            if cursor.is_some() {
                let delta = p - prev;
                if axis.is_none() || delta.length() > 3. {
                    self.gizmos.orbit += delta;
                    if held {
                        self.gizmos.compass = Some((p, None));
                    }
                } else if held {
                    self.gizmos.compass = Some((prev, axis));
                } else {
                    self.gizmos.request = axis;
                }
            } else if held {
                self.gizmos.compass = Some((prev, None));
            }
        }
        let steps = self.gizmos.steps;
        if let Some((path, free, last)) = &mut self.gizmos.settings
            && (*free, *last) != (self.free, steps)
            && (!self.gizmos.retry_save || pressed)
        {
            let data = serde_json::to_vec(&(self.free, steps)).unwrap();
            let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
            if let Err(err) = std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, &*path))
            {
                let _ = std::fs::remove_file(tmp);
                self.status = format!("Cannot save snap settings: {err}");
                self.gizmos.retry_save = true;
            } else {
                self.gizmos.retry_save = false;
                (*free, *last) = (self.free, steps);
            }
        }
        consumed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shallow_ring_follows_the_drawn_arc_off_center() {
        let vp = glam::camera::rh::proj::directx::perspective(0.8, 1., 0.02, 500.);
        let plane = DragPlane::new(Vec3::new(1., 0., -4.), vp, Vec2::splat(800.)).unwrap();
        let n = Vec3::new(1., 0., 0.15).normalize();
        for k in 0..32 {
            let a = Vec2::from_angle(k as f32 * TAU / 32.);
            let u = Vec3::Y * a.x + n.cross(Vec3::Y) * a.y;
            let p = plane.origin + plane.screen(u) * RADIUS;
            assert!(ring_direction(plane, n, p).unwrap().abs_diff_eq(u, 1e-4));
        }
    }

    fn gesture(tool: Tool, start: Vec2, end: Vec2, step: f32) -> (Handle, Transform) {
        rotated_gesture(tool, start, end, step, Quat::IDENTITY)
    }
    fn rotated_gesture(
        tool: Tool,
        start: Vec2,
        end: Vec2,
        step: f32,
        rotation: Quat,
    ) -> (Handle, Transform) {
        let mut editor = Editor {
            tool,
            ..Default::default()
        };
        editor.sidebar.cursor = Some(start);
        let pose = Transform {
            rotation,
            scale: Vec3::new(-1., 2., 1.),
            ..Default::default()
        };
        let (_, mut grab) = editor
            .draw_handles(
                &mut DevOverlay::default(),
                pose,
                Mat4::IDENTITY,
                Vec2::splat(400.),
            )
            .unwrap();
        let d = Drag {
            id: "item".into(),
            start,
            direction: Vec2::ZERO,
            axis: grab.vector,
            pose,
            original: [(
                "item".into(),
                Entity {
                    transform: pose,
                    ..Default::default()
                },
            )]
            .into(),
        };
        let value = grab.sample(&d, tool, end, step);
        (grab.handle, value["item"].as_ref().unwrap().transform)
    }

    #[test]
    fn planes_trackball_rings_and_mirrored_scale() {
        let c = Vec2::splat(200.);
        let a = c + Vec2::new(36., -36.);
        let (h, t) = gesture(Tool::Move, a, a + Vec2::new(52., 98.), 0.25);
        assert!(h == Handle::Plane(2));
        assert_eq!(t.translation, Vec3::new(0.25, -0.5, 0.));
        let (h, t) = gesture(Tool::Move, c, c + Vec2::splat(50.), 0.);
        assert!(h == Handle::Center);
        assert_eq!(t.translation, Vec3::new(0.25, -0.25, 0.));
        let (h, t) = gesture(Tool::Scale, c, c + Vec2::X * 47., 0.25);
        assert!(h == Handle::Center);
        assert_eq!(t.scale, Vec3::new(-1.5, 3., 1.5));
        let (h, plane) = gesture(Tool::Scale, a, a + Vec2::new(35., -35.), 0.25);
        assert!(h == Handle::Plane(2));
        assert_eq!(plane.scale, Vec3::new(-1.5, 3., 1.));
        let (_, rotated) = rotated_gesture(
            Tool::Scale,
            a,
            a + Vec2::new(35., -35.),
            0.25,
            Quat::from_rotation_y(std::f32::consts::FRAC_PI_4),
        );
        assert!(rotated.scale.abs_diff_eq(Vec3::new(-1.25, 3., 1.25), 1e-5));
        let (_, axis) = gesture(Tool::Scale, c - Vec2::Y * 96., c - Vec2::Y * 143., 0.25);
        assert_eq!(axis.scale, Vec3::new(-1., 3., 1.));
        let (h, t) = gesture(
            Tool::Rotate,
            c + Vec2::X * 90.,
            c - Vec2::Y * 90.,
            TAU / 12.,
        );
        assert!(h == Handle::Ring(3));
        assert!((t.rotation * Vec3::X).abs_diff_eq(Vec3::Y, 1e-5));
        let (h, t) = gesture(Tool::Rotate, c + Vec2::splat(20.), c + Vec2::splat(35.), 0.);
        assert!(h == Handle::Ball);
        assert!(t.rotation.is_normalized() && t.rotation != Quat::IDENTITY);
    }
    #[test]
    fn toolbar_and_signed_axis_clicks() {
        let mut editor = Editor::default();
        let b = Bounds {
            x: 0.,
            y: 0.,
            width: 800.,
            height: 500.,
        };
        editor.orientation_widget(Quat::IDENTITY, None);
        let press = |e: &mut Editor, p| {
            assert!(e.controls(&mut DevOverlay::default(), b, Some(p), true, false))
        };
        press(&mut editor, Vec2::new(225., 22.));
        assert_eq!(editor.space, Space::Local);
        press(&mut editor, Vec2::new(360., 22.));
        press(&mut editor, Vec2::new(330., 87.));
        assert!(editor.editing_text());
        editor.gizmos.key(
            &KeyStroke::text(winit::keyboard::KeyCode::Digit5, "5", true),
            None,
        );
        let pole = Vec2::new(700., 62.);
        let mut overlay = DevOverlay::default();
        assert!(editor.controls(&mut overlay, b, Some(pole), true, true));
        assert!(editor.orientation_widget(Quat::IDENTITY, None).is_none());
        let end = pole + Vec2::new(-20., 5.);
        assert!(editor.controls(&mut overlay, b, Some(end), false, false));
        assert_eq!(editor.take_compass_orbit(), end - pole);
        assert!(editor.orientation_widget(Quat::IDENTITY, None).is_none());
        press(&mut editor, Vec2::new(700., 62.));
        assert_eq!(editor.gizmos.value(1), 5.);
        assert_eq!(
            editor.orientation_widget(Quat::IDENTITY, None),
            Some(-Vec3::X)
        );
        press(&mut editor, Vec2::new(742., 62.));
        assert_eq!(
            editor.orientation_widget(Quat::IDENTITY, None),
            Some(Vec3::ZERO)
        );
    }
    #[test]
    fn snap_preferences_round_trip() {
        let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let path = scratch.join(format!("snap-test-{}.json", std::process::id()));
        let mut editor = Editor::default();
        editor.load_snap_settings(path.clone());
        editor.gizmos.steps = [Some(0.125), Some(30.), Some(0.5)];
        let bounds = Bounds {
            width: 800.,
            height: 500.,
            ..Default::default()
        };
        assert!(editor.controls(
            &mut DevOverlay::default(),
            bounds,
            Some(Vec2::new(310., 22.)),
            true,
            true
        ));
        let mut restored = Editor::default();
        restored.load_snap_settings(path.clone());
        std::fs::remove_file(path).unwrap();
        assert!(restored.free);
        assert_eq!(restored.gizmos.steps, editor.gizmos.steps);
    }
    #[test]
    fn step_input_rejects_invalid_values() {
        let mut g = Controls {
            popup: true,
            ..Default::default()
        };
        for text in ["0.125", "0", "1..2", "NaN", "inf", "", "-5", "1e2"] {
            g.field = Some((0, String::new()));
            g.key(
                &KeyStroke::text(winit::keyboard::KeyCode::Digit1, text, true),
                None,
            );
            g.finish();
            assert_eq!(g.value(0), 0.125);
            assert_eq!(g.value(1), 15.);
        }
    }
}
