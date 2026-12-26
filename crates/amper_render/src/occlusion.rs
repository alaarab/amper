//! Conservative software depth for forward WebGPU depth (0 near, 1 far).
use crate::Preset;
use amper_assets::occlusion::{Face, Occluders};
use glam::{Mat4, Vec2, Vec3, Vec4};

/// Reduced software depth image for conservative visibility tests.
#[derive(Default)]
pub struct DepthBuffer {
    width: usize,
    height: usize,
    clip: Mat4,
    extent: Vec4,
    far_extent: f32,
    depth: Vec<f32>,
}

impl DepthBuffer {
    // The incoming world sphere already includes the full shear bound.
    pub(crate) fn hides_instance(&self, center: Vec3, radius: f32, slack: f32) -> bool {
        slack >= 0. && self.hidden(center, radius + slack)
    }
    /// Rebuilds depth from world-space occluders using the preset resolution. An empty mesh
    /// clears the image.
    pub fn rasterize(&mut self, mesh: &Occluders, clip: Mat4, preset: Preset) {
        self.clip = clip;
        self.depth.clear();
        self.width = 0;
        self.height = 0;
        if mesh.faces().is_empty() {
            return;
        }
        self.far_extent = (clip.row(3) - clip.row(2)).truncate().abs().element_sum();
        self.extent = clip.x_axis.abs() + clip.y_axis.abs() + clip.z_axis.abs();
        self.width = match preset {
            Preset::High => 160,
            Preset::Medium => 112,
            Preset::Mobile => 80,
        };
        self.height = self.width * 9 / 16;
        self.depth.resize(self.width * self.height, 1.);
        for face in mesh.faces() {
            self.draw(face);
        }
    }

    fn project(&self, p: Vec3) -> Option<Vec3> {
        let q = self.clip * p.extend(1.);
        if !q.is_finite() || q.w <= 1e-4 || q.z <= 0. || q.z >= q.w {
            return None;
        }
        let n = q.truncate() / q.w;
        if n.x.abs() > 16. || n.y.abs() > 16. {
            return None;
        }
        Some(Vec3::new(
            (1. + n.x) * 0.5 * self.width as f32,
            (1. - n.y) * 0.5 * self.height as f32,
            n.z,
        ))
    }

    fn draw(&mut self, face: &Face) {
        let mut points = [Vec2::ZERO; 4];
        let n = face.vertices().len();
        let mut lo = Vec2::splat(f32::INFINITY);
        let mut hi = Vec2::ZERO;
        let mut far = 0f32;
        for (i, &v) in face.vertices().iter().enumerate() {
            let Some(p) = self.project(v) else { return };
            points[i] = p.truncate();
            lo = lo.min(points[i]);
            hi = hi.max(points[i]);
            far = far.max(p.z);
        }
        let area = (points[1] - points[0]).perp_dot(points[2] - points[0]);
        if area.abs() < 0.01 || (!face.double_sided && area > 0.) {
            return;
        }
        // For each edge choose the least covered corner of the cell.
        // Vec4 evaluates four edges together (SSE, NEON or wasm simd128).
        let mut dx = Vec4::ZERO;
        let mut dy = Vec4::ZERO;
        let mut c = Vec4::ONE;
        for i in 0..n {
            let a = points[i];
            let e = (points[(i + 1) % n] - a) * area.signum();
            dx[i] = -e.y;
            dy[i] = e.x;
            c[i] = -a.x * dx[i] - a.y * dy[i] + dx[i].min(0.) + dy[i].min(0.)
                - 0.01 * (e.x.abs() + e.y.abs() + 1.);
        }
        // A convex face covers one interval on each row. Solve the four
        // half-plane inequalities once, then update contiguous depth samples.
        let positive = dx.cmpgt(Vec4::ZERO);
        let negative = dx.cmplt(Vec4::ZERO);
        let parallel = dx.cmpeq(Vec4::ZERO);
        let divisor = Vec4::select(parallel, Vec4::ONE, dx);
        let left = Vec4::splat(lo.x.max(0.));
        let right = Vec4::splat(hi.x.min(self.width as f32));
        for y in lo.y as usize..self.height.min(hi.y as usize) {
            let row = c + dy * y as f32;
            if (parallel & row.cmple(Vec4::ZERO)).any() {
                continue;
            }
            let boundary = -row / divisor;
            let start = Vec4::select(positive, boundary, left)
                .max(left)
                .max_element()
                .ceil() as usize;
            let end = Vec4::select(negative, boundary, right)
                .min(right)
                .min_element()
                .ceil() as usize;
            if start >= end {
                continue;
            }
            let offset = y * self.width;
            for d in &mut self.depth[offset + start..offset + end] {
                *d = d.min(far);
            }
        }
    }

    /// Test the enclosing cube. Fail open for clipping, invalid bounds and equal depth.
    pub fn hidden(&self, center: Vec3, radius: f32) -> bool {
        if self.depth.is_empty() || !radius.is_finite() || radius < 0. {
            return false;
        }
        // Bound the cube in homogeneous space. Independent W extrema may
        // enlarge the projected rectangle, but never cut into it.
        let q = self.clip * center.extend(1.);
        let r = self.extent * radius;
        let a = q - r;
        let b = q + r;
        // In perspective Z and W grow together. Bound W-Z directly, then
        // use Z/W = 1 - (W-Z)/W to conservatively bound the nearest depth.
        let far = q.w - q.z;
        let spread = self.far_extent * radius;
        if !a.is_finite() || !b.is_finite() || a.w <= 1e-4 || a.z <= 0. || far <= spread {
            return false;
        }
        let min = (a / a.w).min(a / b.w);
        let max = (b / a.w).max(b / b.w);
        let mut lo = Vec3::new(
            (1. + min.x) * 0.5 * self.width as f32,
            (1. - max.y) * 0.5 * self.height as f32,
            1. - (far + spread) / a.w,
        );
        let mut hi = Vec3::new(
            (1. + max.x) * 0.5 * self.width as f32,
            (1. - min.y) * 0.5 * self.height as f32,
            max.z,
        );
        lo -= Vec3::new(0.01, 0.01, 0.0001);
        hi += Vec3::new(0.01, 0.01, 0.);
        if lo.x < 0. || lo.y < 0. || hi.x >= self.width as f32 || hi.y >= self.height as f32 {
            return false;
        }
        (lo.y as usize..=hi.y as usize).all(|y| {
            let start = y * self.width;
            let row = &self.depth[start + lo.x as usize..=start + hi.x as usize];
            let (groups, tail) = row.as_chunks::<4>();
            groups
                .iter()
                .all(|v| Vec4::from_array(*v).cmplt(Vec4::splat(lo.z)).all())
                && tail.iter().all(|&d| d < lo.z)
        })
    }

    /// Top-down grayscale debug image. Black cells have no proven coverage.
    pub fn debug_view(&self) -> (usize, usize, Vec<u8>) {
        (
            self.width,
            self.height,
            self.depth
                .iter()
                .map(|&d| {
                    if d == 1. {
                        0
                    } else {
                        (32. + 223. * (1. - d)) as u8
                    }
                })
                .collect(),
        )
    }
}

impl crate::StaticWorldDesc {
    /// Bake once per world revision. Resolve only permanent, fully drawn stock models.
    /// Return None for custom shaders, destructible walls or changing look overrides.
    pub fn bake_occluders<'a>(
        &self,
        mut resolve: impl FnMut(usize, crate::ModelId) -> Option<&'a amper_assets::Model>,
    ) -> Occluders {
        let mut mesh = Occluders::default();
        for (index, &(id, placement, ref look)) in self.meshes.iter().enumerate() {
            if look.opacity == 1.
                && look.dissolve == 0.
                && let Some(model) = resolve(index, id)
            {
                mesh.bake(model, placement.into());
            }
        }
        mesh
    }
}

/// Validated editor walls and the per-node policies saved with them.
pub struct SceneBake {
    sources: amper_assets::occlusion::BakeSources,
    walls: Occluders,
}

impl SceneBake {
    /// Supply the resolved document from amper_edit::occlusion_inputs, including prefab values.
    pub fn load<'a>(
        scene: &[u8],
        bake: &[u8],
        model: impl FnMut(&str) -> Option<&'a amper_assets::Model>,
    ) -> Result<Self, serde_json::Error> {
        let (sources, walls) = amper_assets::occlusion::BakeSources::load(scene, bake, model)?;
        Ok(Self { sources, walls })
    }

    /// Appends the baked occluding walls to this frame’s scene.
    pub fn apply(&self, scene: &mut crate::Scene) {
        scene.occluders.append(&self.walls)
    }

    /// Looks up a source’s occlusion rule, preferring proxy-only over ignore and defaulting to
    /// ordinary culling.
    pub fn mode(&self, id: &str) -> crate::OcclusionMode {
        if self.sources.only.contains(id) {
            crate::OcclusionMode::OccluderOnly
        } else if self.sources.ignore.contains(id) {
            crate::OcclusionMode::Ignore
        } else {
            crate::OcclusionMode::Default
        }
    }

    /// Submits a rigid mesh and applies the baked occlusion rule for its source ID.
    /// # Panics
    /// Panics in debug builds when the scene reaches [`crate::MAX_SCENE_INSTANCES`]. Release builds
    /// drop the excess instance.
    pub fn mesh(
        &self,
        scene: &mut crate::Scene,
        id: &str,
        model: crate::ModelId,
        xf: glam::Affine3A,
        look: &crate::Look,
    ) {
        scene.mesh(model, xf, look);
        scene.set_last_occlusion(self.mode(id))
    }
}

#[test]
fn baked_walls_keep_their_visible_side_when_mirrored() {
    let floor = crate::primitives::plane();
    for scale in [Vec3::ONE, Vec3::new(-1., 1., 1.), Vec3::new(1., 1., -2.)] {
        let mut walls = Occluders::default();
        walls.bake(&floor, Mat4::from_scale(scale));
        assert_eq!(walls.faces().len(), 2, "{scale}");
        for face in walls.faces() {
            let [a, b, c] = face.vertices() else {
                panic!("a triangle");
            };
            assert!((b - a).cross(c - a).y > 0., "{scale}");
        }
    }
}
