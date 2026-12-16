//! Small CPU depth buffer for the composition monitor. The regular shaded
//! viewport remains the reference for materials and character deformation.
use super::*;
pub(super) struct Film {
    width: usize,
    height: usize,
    depth: Vec<f32>,
    colors: Vec<u8>,
    work: usize,
}
impl Film {
    pub fn new(size: Vec2, budget: usize) -> Self {
        let step = if budget >= 4096 {
            1.5
        } else if budget >= 1536 {
            2.
        } else {
            3.
        };
        let width = (size.x / step).ceil() as usize;
        let height = (size.y / step).ceil() as usize;
        Self {
            width,
            height,
            depth: vec![1.; width * height],
            colors: vec![0; width * height],
            work: width * height * 80,
        }
    }
    pub fn triangle(&mut self, points: [glam::Vec4; 3]) {
        if self.work == 0 || points.iter().any(|p| p.w <= 0. || !p.is_finite()) {
            return;
        }
        let [a, b, c] = points.map(|p| p.truncate() / p.w);
        let [v0, v1, v2] = points.map(|p| Vec3::new(p.x, p.y, p.w));
        let normal = (v1 - v0).cross(v2 - v0).normalize_or_zero();
        let light = (normal.dot(Vec3::new(0.001, 0.002, 0.0007).normalize())).abs();
        let tone = 1 + (light * 6.) as u8;
        let extent = Vec2::new(self.width as f32, self.height as f32);
        let [p, q, r] =
            [a, b, c].map(|v| (v.truncate() * Vec2::new(1., -1.) + Vec2::ONE) * extent * 0.5);
        let lo = p.min(q).min(r).floor().max(Vec2::ZERO).as_uvec2();
        let hi = p.max(q).max(r).ceil().min(extent).as_uvec2();
        let u = q - p;
        let v = r - p;
        let det = u.perp_dot(v);
        if det.abs() < 0.0001 {
            return;
        }
        for y in lo.y..hi.y {
            for x in lo.x..hi.x {
                if self.work == 0 {
                    return;
                }
                self.work -= 1;
                let delta = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - p;
                let s = delta.perp_dot(v) / det;
                let t = u.perp_dot(delta) / det;
                if s < 0. || t < 0. || s + t > 1. {
                    continue;
                }
                let depth = a.z + s * (b.z - a.z) + t * (c.z - a.z);
                let i = y as usize * self.width + x as usize;
                if depth >= 0. && depth < self.depth[i] {
                    self.depth[i] = depth;
                    self.colors[i] = tone;
                }
            }
        }
    }
    pub fn draw(&self, editor: &mut Editor, origin: Vec2, size: Vec2) {
        let dx = size.x / self.width as f32;
        let dy = size.y / self.height as f32;
        for (y, row) in self.colors.chunks_exact(self.width).enumerate() {
            let mut start = 0;
            for end in 1..=self.width {
                if end < self.width && row[end] == row[start] {
                    continue;
                }
                if row[start] != 0 {
                    let light = f32::from(row[start]) / 8.;
                    let at = origin + Vec2::Y * ((y as f32 + 0.5) * dy);
                    editor.viewport_lines.push((
                        at + Vec2::X * (start as f32 * dx),
                        at + Vec2::X * (end as f32 * dx),
                        dy + 0.4,
                        [
                            0.16 + light * 0.62,
                            0.26 + light * 0.62,
                            0.35 + light * 0.62,
                            1.,
                        ],
                    ));
                }
                start = end;
            }
        }
    }
}
#[test]
fn sequence_monitor_nearer_surface_wins() {
    let mut film = Film::new(Vec2::splat(100.), 4096);
    let tri = |z| {
        [
            glam::vec4(-1., -1., z, 1.),
            glam::vec4(1., -1., z, 1.),
            glam::vec4(0., 1., z, 1.),
        ]
    };
    film.triangle(tri(0.2));
    film.triangle(tri(0.8));
    assert_eq!(film.depth[film.depth.len() / 2], 0.2);
}
