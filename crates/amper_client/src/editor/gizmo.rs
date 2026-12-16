use super::*;
use glam::Mat2;

#[derive(Clone, Copy)]
pub(super) enum Constraint {
    Plane {
        u: Vec3,
        v: Vec3,
        vp: Mat4,
        size: Vec2,
    },
    Uniform,
    Ring {
        center: Vec2,
        inverse: Mat2,
    },
}

impl Editor {
    pub(super) fn constrained_sample(
        &self,
        d: &Drag,
        p: Vec2,
    ) -> std::collections::BTreeMap<String, Option<Entity>> {
        let step = if self.free { 0. } else { 0.25 };
        let delta = p - d.start;
        let mut shift = Vec3::ZERO;
        let mut scale = 1.;
        match self.constraint {
            None => return d.snapped(self.space, self.tool, p, self.free),
            Some(Constraint::Plane { u, v, vp, size }) => {
                let normal = u.cross(v);
                let hit = |point| {
                    let (origin, dir) = ray(vp, size, point);
                    let dir = dir.try_normalize()?;
                    let dot = dir.dot(normal);
                    if dot.abs() < 0.035 {
                        return None;
                    }
                    let t = (d.pose.translation - origin).dot(normal) / dot;
                    (t >= 0. && t.is_finite()).then_some(origin + t * dir)
                };
                let (Some(start), Some(end)) = (hit(d.start), hit(p)) else {
                    return Default::default();
                };
                let motion = end - start;
                shift = u * snap(u.dot(motion), step) + v * snap(v.dot(motion), step);
            }
            Some(Constraint::Uniform) => {
                scale = (1. + snap((delta.x - delta.y) / 100., step)).max(0.01)
            }
            Some(Constraint::Ring { center, inverse }) => {
                let a = inverse * (d.start - center);
                let b = inverse * (p - center);
                let angle = a.perp_dot(b).atan2(a.dot(b));
                return d.sample(
                    self.space,
                    Tool::Rotate,
                    angle,
                    if self.free { 0. } else { 15f32.to_radians() },
                );
            }
        }
        d.original
            .iter()
            .map(|(id, e)| {
                let mut e = e.clone();
                e.transform.translation +=
                    shift + (e.transform.translation - d.pose.translation) * (scale - 1.);
                e.transform.scale *= scale;
                (id.clone(), Some(e))
            })
            .collect()
    }
}
#[test]
fn tab_ring_and_uniform_drag() {
    let mut editor = Editor::default();
    let d = Drag {
        id: "a".into(),
        original: Document::from([("a".into(), Entity::default())]),
        start: Vec2::X,
        direction: Vec2::Y,
        axis: Vec3::Z,
        pose: Transform::default(),
    };
    editor.constraint = Some(Constraint::Plane {
        u: Vec3::X,
        v: Vec3::Y,
        vp: Mat4::IDENTITY,
        size: Vec2::splat(2.),
    });
    let sample = |editor: &Editor, p| {
        editor.constrained_sample(&d, p)["a"]
            .as_ref()
            .unwrap()
            .transform
    };
    assert_eq!(
        sample(&editor, Vec2::new(2., 1.24)).translation,
        Vec3::new(1., -1.25, 0.)
    );
    editor.constraint = Some(Constraint::Ring {
        center: Vec2::ZERO,
        inverse: Mat2::IDENTITY,
    });
    assert!((sample(&editor, Vec2::Y).rotation * Vec3::X).abs_diff_eq(Vec3::Y, 0.001));
    editor.constraint = Some(Constraint::Uniform);
    assert_eq!(sample(&editor, Vec2::X * 101.).scale, Vec3::splat(2.));
}

#[test]
fn perspective_plane_tracks_pointer_at_depth() {
    let size = Vec2::splat(800.);
    let vp = glam::camera::rh::proj::directx::perspective(0.8, 1., 0.1, 100.)
        * glam::camera::rh::view::look_at_mat4(Vec3::new(4., 5., 7.), Vec3::ZERO, Vec3::Y);
    let screen =
        |p| (vp.project_point3(p).truncate() * Vec2::new(1., -1.) + Vec2::ONE) * size * 0.5;
    let a = Vec3::new(0.15, 0., 0.1);
    let b = Vec3::new(-1.4, 0., 3.);
    let editor = Editor {
        free: true,
        constraint: Some(Constraint::Plane {
            u: Vec3::X,
            v: Vec3::Z,
            vp,
            size,
        }),
        ..Default::default()
    };
    let d = Drag {
        id: "p".into(),
        original: Document::from([("p".into(), Entity::default())]),
        start: screen(a),
        direction: Vec2::ZERO,
        axis: Vec3::Y,
        pose: Transform::default(),
    };
    let t = editor.constrained_sample(&d, screen(b))["p"]
        .as_ref()
        .unwrap()
        .transform;
    assert!(t.translation.abs_diff_eq(b - a, 0.001));
}
