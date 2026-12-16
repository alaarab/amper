use std::collections::BTreeMap;

use amper_assets::{Mesh, Vertex};
use glam::Vec3;

/// Angle-weighted face normals welded by position, including UV and material seams.
pub(crate) fn smooth_normals(mesh: &Mesh) -> Vec<Vec<[i16; 2]>> {
    fn position_key(vertex: &Vertex) -> [u32; 3] {
        vertex
            .position
            .map(|v| if v == 0.0 { 0 } else { v.to_bits() })
    }

    let mut welded = BTreeMap::<_, Vec3>::new();
    for primitive in &mesh.primitives {
        let mut indices = primitive.indices.iter();
        while let (Some(i), Some(j), Some(k)) = (indices.next(), indices.next(), indices.next()) {
            let vertices = [i, j, k].map(|index| &primitive.vertices[index as usize]);
            let [a, b, c] = vertices.map(|vertex| Vec3::from_array(vertex.position));
            let Some(normal) = (b - a).cross(c - a).try_normalize() else {
                continue;
            };
            let points = [a, b, c];
            for i in 0..3 {
                let left = points[(i + 1) % 3] - points[i];
                let right = points[(i + 2) % 3] - points[i];
                let angle = left.cross(right).length().atan2(left.dot(right));
                *welded.entry(position_key(vertices[i])).or_default() += normal * angle;
            }
        }
    }
    mesh.primitives
        .iter()
        .map(|primitive| {
            primitive
                .vertices
                .iter()
                .map(|vertex| {
                    let Some(normal) = welded
                        .get(&position_key(vertex))
                        .and_then(|n| n.try_normalize())
                    else {
                        return vertex.normal;
                    };
                    let oct = normal / normal.abs().element_sum();
                    let xy = if oct.z < 0.0 {
                        (1.0 - oct.yx().abs()) * oct.xy().signum()
                    } else {
                        oct.xy()
                    };
                    xy.to_array().map(|v| (v * i16::MAX as f32).round() as i16)
                })
                .collect()
        })
        .collect()
}

use glam::Vec3Swizzles;
