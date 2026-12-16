//! Small CPU offscreen pass for asset previews without a surface or GPU readback.
use amper_assets::Model;
use glam::{Mat4, Vec2, Vec3};

/// Square preview width and height in pixels.
pub const SIDE: usize = 64;

/// Fit the highest-detail available LOD to a square orthographic view. Return transparent RGBA8.
pub fn render(model: &Model, pose: Mat4) -> Option<Vec<u8>> {
    let lod = model
        .meshes
        .iter()
        .filter(|m| m.primitives.iter().any(|p| p.indices.len() >= 3))
        .map(|m| m.lod)
        .min()?;
    let view = Mat4::from_rotation_x(0.42) * Mat4::from_rotation_y(-0.64) * pose;
    let parts = || {
        model.meshes.iter().filter(|m| m.lod == lod).flat_map(|m| {
            let matrix = view * m.transform;
            m.primitives.iter().map(move |p| (matrix, p))
        })
    };
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = -lo;
    for (matrix, p) in parts() {
        for v in &p.vertices {
            let point = matrix.transform_point3(v.position.into());
            lo = lo.min(point);
            hi = hi.max(point);
        }
    }
    let center = (hi + lo) * 0.5;
    let scale = (SIDE - 6) as f32 / (hi - lo).truncate().max_element().max(f32::EPSILON);
    let mut pixels = vec![0; SIDE * SIDE * 4];
    let mut depth = [f32::NEG_INFINITY; SIDE * SIDE];
    for (matrix, p) in parts() {
        let color = p
            .material
            .and_then(|id| model.materials.get(id as usize))
            .map_or([0.68, 0.78, 0.9, 1.], |m| m.base_color);
        let mut points = p.indices.iter().map(|i| {
            let v = matrix.transform_point3(p.vertices[i as usize].position.into()) - center;
            v * Vec3::new(scale, -scale, scale) + Vec3::new(SIDE as f32 / 2., SIDE as f32 / 2., 0.)
        });
        while let (Some(a), Some(b), Some(c)) = (points.next(), points.next(), points.next()) {
            let normal = (b - a).cross(c - a);
            if normal.z.abs() < 1e-6 {
                continue;
            }
            let light = 0.32 + 0.68 * normal.normalize().dot(Vec3::new(-0.36, -0.8, 0.48)).abs();
            let rgba = [0, 1, 2, 3].map(|i| {
                if i == 3 {
                    255
                } else {
                    (color[i].sqrt() * light * 255.) as u8
                }
            });
            let min = a.min(b).min(c).floor().as_uvec3();
            let max = a.max(b).max(c).ceil().as_uvec3();
            for y in min.y..max.y.min(SIDE as u32) {
                for x in min.x..max.x.min(SIDE as u32) {
                    let q = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - a.truncate();
                    let u = q.perp_dot((c - a).truncate()) / normal.z;
                    let v = (b - a).truncate().perp_dot(q) / normal.z;
                    let z = a.z + u * (b.z - a.z) + v * (c.z - a.z);
                    let i = y as usize * SIDE + x as usize;
                    if u >= 0. && v >= 0. && u + v <= 1. && z > depth[i] {
                        depth[i] = z;
                        pixels[i * 4..i * 4 + 4].copy_from_slice(&rgba);
                    }
                }
            }
        }
    }
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[3] != 0)
        .then_some(pixels)
}

#[test]
fn fits_offscreen_and_respects_pose() {
    let mut model = crate::primitives::cuboid();
    let pixels = render(&model, Mat4::IDENTITY).unwrap();
    model.meshes[0].lod = 3;
    assert_eq!(render(&model, Mat4::IDENTITY).unwrap(), pixels);
    assert_eq!(pixels[(SIDE * 32 + 32) * 4 + 3], 255);
    assert_eq!(pixels[3], 0);
    assert_ne!(
        pixels,
        render(&model, Mat4::from_scale(Vec3::new(1., 3., 1.))).unwrap()
    );
    model.meshes.clear();
    assert!(render(&model, Mat4::IDENTITY).is_none());
}
