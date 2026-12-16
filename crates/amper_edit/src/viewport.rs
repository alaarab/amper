//! Distances are measured along the original ray even under nonuniform scale.
#![allow(
    clippy::disallowed_methods,
    reason = "viewport math runs outside deterministic simulation"
)]
use super::Transform;
use glam::{Quat, Vec3};

use std::sync::Arc;
type Coverage = dyn Fn(usize, Vec3, bool, f32) -> bool + Send + Sync;
#[derive(Clone)]
/// Shared triangle geometry for viewport picking and surface placement.
pub struct PickMesh {
    opacity: f32,
    coverage: Option<Arc<Coverage>>,
    min: Vec3,
    max: Vec3,
    triangles: Arc<[[Vec3; 3]]>,
}
impl PickMesh {
    /// Cached local extrema, positive and negative infinity respectively for an empty mesh.
    pub fn local_bounds(&self) -> (Vec3, Vec3) {
        (self.min, self.max)
    }
    /// Caches bounds for local triangles with full opacity and no coverage filter.
    pub fn new(triangles: Vec<[Vec3; 3]>) -> Self {
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = -min;
        for &p in triangles.iter().flatten() {
            min = min.min(p);
            max = max.max(p)
        }
        Self {
            opacity: 1.,
            coverage: None,
            min,
            max,
            triangles: triangles.into(),
        }
    }
    /// Derive a pick view without copying the geometry or material coverage.
    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }
    /// Filter by triangle index, barycentric weights, facing and instance opacity.
    pub fn with_coverage(
        mut self,
        test: impl Fn(usize, Vec3, bool, f32) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.coverage = Some(Arc::new(test));
        self
    }
    /// Local vertices in the triangle order used by coverage callbacks.
    pub fn triangles(&self) -> &[[Vec3; 3]] {
        &self.triangles
    }
    /// Local minimum and maximum corners, absent for empty geometry.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        (!self.triangles.is_empty()).then_some((self.min, self.max))
    }
    /// Nearest accepted ray parameter, or `None` on a miss. Normalize direction for world
    /// distances.
    pub fn hit(&self, t: Transform, origin: Vec3, direction: Vec3) -> Option<f32> {
        self.intersection(t, origin, direction).map(|hit| hit.0)
    }

    /// Snap the two coordinates in the dominant plane, then solve the third
    /// on the hit triangle. At an edge keep the original contact.
    pub fn surface(&self, t: Transform, o: Vec3, d: Vec3, step: f32) -> Option<(f32, Vec3)> {
        let (distance, triangle) = self.intersection(t, o, d)?;
        let p = o + d * distance;
        if step <= 0. {
            return Some((distance, p));
        }
        let [a, b, c] = triangle.map(|v| t.affine().transform_point3(v));
        let normal = (b - a).cross(c - a);
        let i = normal.abs().max_position();
        let mut q = (p / step).round() * step;
        q[i] += normal.dot(a - q) / normal[i];
        let inside = [(a, b), (b, c), (c, a)]
            .iter()
            .all(|&(x, y)| (y - x).cross(q - x).dot(normal) >= 0.);
        Some((distance, if inside { q } else { p }))
    }
    pub(crate) fn intersection(
        &self,
        t: Transform,
        origin: Vec3,
        direction: Vec3,
    ) -> Option<(f32, [Vec3; 3])> {
        if t.scale.abs().min_element() == 0. {
            return None;
        }
        let inv = t.affine().inverse();
        let o = inv.transform_point3(origin);
        let d = inv.transform_vector3(direction);
        let (mut near, mut far) = (0f32, f32::INFINITY);
        for i in 0..3 {
            if d[i] == 0. {
                if o[i] < self.min[i] || o[i] > self.max[i] {
                    return None;
                }
                continue;
            }
            let a = (self.min[i] - o[i]) / d[i];
            let b = (self.max[i] - o[i]) / d[i];
            near = near.max(a.min(b));
            far = far.min(a.max(b));
            if near > far {
                return None;
            }
        }
        self.triangles
            .iter()
            .enumerate()
            .filter_map(|(index, &[a, b, c])| {
                let ab = b - a;
                let ac = c - a;
                let p = d.cross(ac);
                let det = ab.dot(p);
                if det == 0. {
                    return None;
                }
                let v = o - a;
                let u = v.dot(p) / det;
                let q = v.cross(ab);
                let w = d.dot(q) / det;
                let distance = ac.dot(q) / det;
                (u >= 0.
                    && w >= 0.
                    && u + w <= 1.
                    && distance >= 0.
                    && self.coverage.as_ref().is_none_or(|test| {
                        test(
                            index,
                            Vec3::new(1. - u - w, u, w),
                            det * t.scale.element_product() > 0.,
                            self.opacity,
                        )
                    }))
                .then_some((distance, [a, b, c]))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
    }
}
/// Finds the identifier of the nearest mesh hit by a world ray, or `None` on a miss.
pub fn pick<'a, I>(
    o: Vec3,
    d: Vec3,
    items: impl IntoIterator<Item = (I, Transform, &'a PickMesh)>,
) -> Option<I> {
    items
        .into_iter()
        .filter_map(|(id, t, m)| Some((id, m.hit(t, o, d)?)))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|p| p.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
/// Operation performed along a gizmo axis.
pub enum Tool {
    #[default]
    /// Translate along the chosen axis in world units.
    Move,
    /// Turn about the chosen axis in radians.
    Rotate,
    /// Add to scale magnitudes along the chosen axis, preserving signs and a minimum of 0.01.
    Scale,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
/// Coordinate basis used to orient a transform gizmo.
pub enum Space {
    #[default]
    /// Keep axes aligned to the scene.
    World,
    /// Rotate the axes with the entity.
    Local,
}
/// Rounds a delta to the nearest multiple of a positive step, leaving it unchanged otherwise.
pub fn snap(delta: f32, step: f32) -> f32 {
    if step > 0. {
        (delta / step).round() * step
    } else {
        delta
    }
}
impl Space {
    /// Expresses a basis vector in world coordinates using the chosen orientation.
    pub fn axis(self, t: Transform, axis: Vec3) -> Vec3 {
        match self {
            Self::World => axis,
            Self::Local => t.rotation * axis,
        }
    }
    /// From the press pose, with a unit basis axis. Rotation uses radians.
    /// Project world stretch onto the local basis since TRS cannot encode shear.
    pub fn drag(
        self,
        mut t: Transform,
        tool: Tool,
        axis: Vec3,
        delta: f32,
        step: f32,
    ) -> Transform {
        let direction = self.axis(t, axis);
        let amount = snap(delta, step);
        if amount == 0. {
            return t;
        }
        match tool {
            Tool::Move => t.translation += direction * amount,
            Tool::Rotate => {
                t.rotation = (Quat::from_axis_angle(direction, amount) * t.rotation).normalize()
            }
            Tool::Scale => {
                let local = match self {
                    Self::Local => axis,
                    Self::World => t.rotation.inverse() * direction,
                };
                for i in 0..3 {
                    if local[i].abs() > 1e-6 {
                        let original = t.scale[i];
                        let magnitude = (original.abs() + local[i] * local[i] * amount).max(0.01);
                        t.scale[i] = magnitude.copysign(original);
                    }
                }
            }
        }
        t
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scale_preserves_mirrors_and_zero_delta_is_exact() {
        let t = Transform {
            rotation: Quat::from_rotation_y(0.73),
            scale: Vec3::new(-1., 0.001, 1.),
            ..Default::default()
        };
        for tool in [Tool::Scale, Tool::Rotate, Tool::Move] {
            assert_eq!(Space::Local.drag(t, tool, Vec3::X, 0.01, 0.25), t);
        }
        assert_eq!(
            Space::Local.drag(t, Tool::Scale, Vec3::X, 1., 0.).scale,
            Vec3::new(-2., 0.001, 1.)
        );
    }
    #[test]
    fn overlapping() {
        let m = PickMesh::new(vec![[Vec3::ZERO, Vec3::X, Vec3::Y]]);
        let front = Transform {
            translation: Vec3::Z,
            scale: Vec3::new(1., 1., 0.1),
            ..Default::default()
        };
        let back = Transform {
            scale: Vec3::splat(2.),
            ..Default::default()
        };
        for (x, id) in [(0.2, 1), (0.75, 2), (3., 0)] {
            assert_eq!(
                pick(
                    Vec3::new(x, x, 3.),
                    -Vec3::Z,
                    [(2, back, &m), (1, front, &m)]
                )
                .unwrap_or(0),
                id
            );
        }
    }
    #[test]
    fn snapped_spaces() {
        assert_eq!(snap(-0.75, 0.5), -1.);
        assert_eq!(snap(0.27, 0.), 0.27);
        let t = Transform {
            rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
            ..Default::default()
        };
        for (space, dir, scale) in [
            (Space::World, Vec3::X, Vec3::Y),
            (Space::Local, Vec3::Y, Vec3::X),
        ] {
            let drag = |tool| space.drag(t, tool, Vec3::X, 0.9, 0.5);
            assert!(drag(Tool::Move).translation.abs_diff_eq(dir, 1e-5));
            assert!(drag(Tool::Scale).scale.abs_diff_eq(Vec3::ONE + scale, 1e-5));
            assert!(
                drag(Tool::Rotate)
                    .rotation
                    .abs_diff_eq(Quat::from_axis_angle(dir, 1.) * t.rotation, 1e-5)
            );
        }
    }
}

/// Project the same fixed-size handle endpoints for rendering and picking.
pub fn gizmo_handles(
    pose: Transform,
    space: Space,
    vp: glam::Mat4,
    size: glam::Vec2,
) -> impl Iterator<Item = GizmoHandle> {
    let project = move |p: Vec3| {
        let h = vp * p.extend(1.);
        (h.w > 0. && h.z >= 0. && h.z <= h.w).then(|| {
            (h.truncate().truncate() / h.w * glam::Vec2::new(1., -1.) + glam::Vec2::ONE)
                * size
                * 0.5
        })
    };
    let start = project(pose.translation);
    [Vec3::X, Vec3::Y, Vec3::Z]
        .into_iter()
        .enumerate()
        .filter_map(move |(index, axis)| {
            let origin = start?;
            let b = project(pose.translation + space.axis(pose, axis) * 0.1)?;
            let direction = (b - origin).try_normalize()?;
            Some(GizmoHandle {
                origin,
                direction,
                end: origin + direction * 95.,
                axis,
                index,
                pose,
            })
        })
}

#[derive(Clone, Copy)]
/// Projected axis segment used to draw a gizmo and start a drag.
pub struct GizmoHandle {
    /// Projected pivot in viewport pixels.
    pub origin: glam::Vec2,
    /// Unit screen vector from pivot toward handle tip.
    pub direction: glam::Vec2,
    /// Tip 95 viewport pixels along the projected axis.
    pub end: glam::Vec2,
    /// Basis axis before the local or world orientation is applied.
    pub axis: Vec3,
    /// Zero-based axis number in x, y, z order.
    pub index: usize,
    /// World pose used to project the handle.
    pub pose: Transform,
}

#[test]
fn gizmo_clips_to_depth_range() {
    let visible = |z, vp| {
        gizmo_handles(
            Transform {
                translation: Vec3::Z * z,
                ..Default::default()
            },
            Space::World,
            vp,
            glam::Vec2::splat(100.),
        )
        .count()
    };
    assert_eq!(visible(0.5, glam::Mat4::IDENTITY), 2);
    for z in [-0.1, 1.1] {
        assert_eq!(visible(z, glam::Mat4::IDENTITY), 0);
    }
    assert_eq!(visible(0.5, -glam::Mat4::IDENTITY), 0);
}

/// Screen basis at a pivot. The columns include world units per pixel, so a
/// drag tracks the cursor at any zoom and with an off-centre projection.
#[derive(Clone, Copy)]
pub struct DragPlane {
    /// World displacement for one pixel right at pivot depth.
    pub right: Vec3,
    /// World displacement for one pixel upward at pivot depth.
    pub up: Vec3,
    /// Unit normal to the screen plane pointing back toward the viewer.
    pub back: Vec3,
    /// Projected pivot in viewport pixels.
    pub origin: glam::Vec2,
    vp: glam::Mat4,
    size: glam::Vec2,
    pivot: Vec3,
}
impl DragPlane {
    /// Constructs a drag basis at the pivot depth for the viewport size in pixels. Fails to
    /// produce a basis for clipped depth or degenerate axes.
    pub fn new(pivot: Vec3, vp: glam::Mat4, size: glam::Vec2) -> Option<Self> {
        use glam::Vec2;
        let h = vp * pivot.extend(1.);
        if h.w <= 0. || h.z < 0. || h.z > h.w {
            return None;
        }
        let ndc = h.truncate() / h.w;
        let inv = vp.inverse();
        let pixel = |axis: Vec3| {
            let v = inv * axis.extend(0.);
            (v.truncate() - pivot * v.w) * h.w
        };
        let right = pixel(Vec3::X * (2. / size.x));
        let up = pixel(Vec3::Y * (2. / size.y));
        let back = right.cross(up).try_normalize()?;
        Some(Self {
            right,
            up,
            back,
            origin: (ndc.truncate() * Vec2::new(1., -1.) + Vec2::ONE) * size * 0.5,
            vp,
            size,
            pivot,
        })
    }
    /// Resolves a world vector along normalized screen axes with positive y downward, retaining
    /// world units.
    pub fn screen(self, v: Vec3) -> glam::Vec2 {
        glam::Vec2::new(v.dot(self.right.normalize()), -v.dot(self.up.normalize()))
    }
    /// Keep both intersections on the same side of the horizon. A caller
    /// holds the last good value while the pointer is beyond it.
    pub fn drag(self, start: glam::Vec2, p: glam::Vec2, normal: Vec3) -> Option<Vec3> {
        let (a, da) = self.intersect(start, normal)?;
        let (b, db) = self.intersect(p, normal)?;
        (da * db > 0. && db.abs() > da.abs() * 0.15).then_some(b - a)
    }
    /// World displacement from the pivot to the ray's plane intersection. Returns `None` if the ray
    /// direction is unavailable or its absolute dot product with the supplied normal is at most 0.025.
    pub fn offset(self, p: glam::Vec2, normal: Vec3) -> Option<Vec3> {
        self.intersect(p, normal).map(|v| v.0)
    }
    fn intersect(self, p: glam::Vec2, normal: Vec3) -> Option<(Vec3, f32)> {
        let delta = p - self.origin;
        let v = self.right * delta.x - self.up * delta.y;
        // Perspective rays converge on the eye. Orthographic rays are parallel.
        let dir = if self.vp.w_axis.w == 1. && self.vp.row(3).truncate() == Vec3::ZERO {
            -self.back
        } else {
            let ndc = (p / self.size * 2. - glam::Vec2::ONE) * glam::Vec2::new(1., -1.);
            let near = self.vp.inverse().project_point3(ndc.extend(0.));
            (self.pivot + v - near).try_normalize()?
        };
        let denom = dir.dot(normal);
        (denom.abs() > 0.025).then(|| (v - dir * (v.dot(normal) / denom), denom))
    }
}
#[test]
fn plane_drag_reprojects_to_pointer() {
    use glam::Vec2;
    for projection in [
        glam::camera::rh::proj::directx::perspective(0.8, 1., 0.02, 500.),
        glam::camera::rh::proj::directx::orthographic(-4., 4., -4., 4., 0.02, 500.),
    ] {
        let vp = projection
            * glam::camera::rh::view::look_at_mat4(Vec3::new(3., 5., 8.), Vec3::ZERO, Vec3::Y);
        let size = Vec2::splat(800.);
        let pivot = Vec3::X;
        let plane = DragPlane::new(pivot, vp, size).unwrap();
        for n in [Vec3::X, Vec3::Y, Vec3::Z, plane.back] {
            let p = plane.origin + Vec2::new(32., -17.);
            let offset = plane.offset(p, n).unwrap();
            assert!(offset.dot(n).abs() < 1e-5);
            assert!(
                DragPlane::new(pivot + offset, vp, size)
                    .unwrap()
                    .origin
                    .distance(p)
                    < 0.01
            );
        }
    }
}
