//! Per-corner data stays separate from welded positions at hard edges and UV seams.
use super::*;
use glam::{Affine3A, Vec2};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Corner {
    pub normal: Vec3,
    pub uv: Vec2,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MaterialRef {
    /// Path relative to the scene, including any embedded textures.
    pub file: String,
    pub index: u32,
    pub color: [f32; 4],
}
pub(crate) struct Source {
    pub material: u32,
    points: [Vec3; 3],
    corners: Option<[Corner; 3]>,
}
impl Source {
    pub fn new(
        points: [Vec3; 3],
        material: u32,
        corners: Option<[Corner; 3]>,
        xf: Affine3A,
    ) -> Self {
        Self {
            points: points.map(|p| xf.transform_point3(p)),
            material,
            corners: corners.map(|c| {
                c.map(|v| Corner {
                    normal: xf.transform_vector3(v.normal),
                    uv: v.uv,
                })
            }),
        }
    }
    /// Interpolate from the original triangle after all BSP splits and stitching.
    pub fn sample(&self, tri: [Vec3; 3]) -> [Corner; 3] {
        let [a, b, c] = self.points;
        let normal = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize_or_zero();
        let n = (b - a).cross(c - a);
        let denom = n.length_squared();
        let sign = if n.dot(normal) < 0. { -1. } else { 1. };
        let axis = normal.abs().max_position();
        tri.map(|p| {
            if let Some([i, j, k]) = self.corners
                && denom > 0.
            {
                let u = (p - a).cross(c - a).dot(n) / denom;
                let v = (b - a).cross(p - a).dot(n) / denom;
                let w = 1. - u - v;
                return Corner {
                    normal: (i.normal * w + j.normal * u + k.normal * v)
                        .try_normalize()
                        .map_or(normal, |r| r * sign),
                    uv: i.uv * w + j.uv * u + k.uv * v,
                };
            }
            Corner {
                normal,
                uv: Vec2::new(p[(axis + 1) % 3], p[(axis + 2) % 3]),
            }
        })
    }
}
