use amper_assets::{Mesh, Vertex};
use glam::{Vec3, Vec3Swizzles};

fn position_key(vertex: &Vertex) -> [u32; 3] {
    vertex
        .position
        .map(|v| if v == 0.0 { 0 } else { v.to_bits() })
}

/// Angle-weighted face normals welded by position, including UV and material seams.
pub(crate) fn smooth_normals(mesh: &Mesh) -> Vec<Vec<[i16; 2]>> {
    // Sorting once brings the vertices that share a position together. This runs on the frame
    // thread when a model uploads, where a map lookup for each triangle corner took most of it.
    let count = mesh.primitives.iter().map(|p| p.vertices.len()).sum();
    let mut order = Vec::with_capacity(count);
    let vertices = mesh.primitives.iter().flat_map(|p| &p.vertices);
    order.extend(
        vertices
            .enumerate()
            .map(|(at, v)| (position_key(v), at as u32)),
    );
    order.sort_unstable();
    // Each vertex's entry in `sums`, over the primitives in turn.
    let mut welded = vec![0u32; count];
    let mut sums = Vec::new();
    let mut previous = None;
    for (key, at) in order {
        if previous.replace(key) != Some(key) {
            sums.push(Vec3::ZERO);
        }
        welded[at as usize] = sums.len() as u32 - 1;
    }

    let mut rest = welded.as_slice();
    let slots: Vec<_> = mesh
        .primitives
        .iter()
        .map(|primitive| {
            let (own, others) = rest.split_at(primitive.vertices.len());
            rest = others;
            own
        })
        .collect();
    for (primitive, slots) in mesh.primitives.iter().zip(&slots) {
        let mut indices = primitive.indices.iter();
        while let (Some(i), Some(j), Some(k)) = (indices.next(), indices.next(), indices.next()) {
            let corners = [i, j, k].map(|index| index as usize);
            // A mesh built in code can name a vertex it does not have.
            if corners.iter().any(|&index| index >= slots.len()) {
                continue;
            }
            let points = corners.map(|index| Vec3::from_array(primitive.vertices[index].position));
            let [a, b, c] = points;
            let Some(normal) = (b - a).cross(c - a).try_normalize() else {
                continue;
            };
            for i in 0..3 {
                let left = points[(i + 1) % 3] - points[i];
                let right = points[(i + 2) % 3] - points[i];
                let angle = left.cross(right).length().atan2(left.dot(right));
                sums[slots[corners[i]] as usize] += normal * angle;
            }
        }
    }
    let encode = |(vertex, &slot): (&Vertex, &u32)| {
        let Some(normal) = sums[slot as usize].try_normalize() else {
            return vertex.normal;
        };
        let oct = normal / normal.abs().element_sum();
        let xy = if oct.z < 0.0 {
            (1.0 - oct.yx().abs()) * oct.xy().signum()
        } else {
            oct.xy()
        };
        xy.to_array().map(|v| (v * i16::MAX as f32).round() as i16)
    };
    mesh.primitives
        .iter()
        .zip(slots)
        .map(|(primitive, slots)| primitive.vertices.iter().zip(slots).map(encode).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// The same sums, taken through a map from position to normal.
    fn by_map(mesh: &Mesh) -> Vec<Vec<[i16; 2]>> {
        let mut welded = BTreeMap::<_, Vec3>::new();
        for primitive in &mesh.primitives {
            let indices: Vec<_> = primitive.indices.iter().collect();
            for corners in indices.as_chunks::<3>().0 {
                let vertices = corners.map(|index| &primitive.vertices[index as usize]);
                let points = vertices.map(|vertex| Vec3::from_array(vertex.position));
                let face = (points[1] - points[0]).cross(points[2] - points[0]);
                let Some(normal) = face.try_normalize() else {
                    continue;
                };
                for i in 0..3 {
                    let left = points[(i + 1) % 3] - points[i];
                    let right = points[(i + 2) % 3] - points[i];
                    let angle = left.cross(right).length().atan2(left.dot(right));
                    *welded.entry(position_key(vertices[i])).or_default() += normal * angle;
                }
            }
        }
        let encode = |vertex: &Vertex| {
            let normal = welded.get(&position_key(vertex));
            let Some(normal) = normal.and_then(|n| n.try_normalize()) else {
                return vertex.normal;
            };
            let oct = normal / normal.abs().element_sum();
            let xy = if oct.z < 0.0 {
                (1.0 - oct.yx().abs()) * oct.xy().signum()
            } else {
                oct.xy()
            };
            xy.to_array().map(|v| (v * i16::MAX as f32).round() as i16)
        };
        mesh.primitives
            .iter()
            .map(|primitive| primitive.vertices.iter().map(encode).collect())
            .collect()
    }

    #[test]
    fn a_triangle_past_the_vertices_is_left_out() {
        let mut mesh = crate::primitives::quad().meshes.remove(0);
        let whole = smooth_normals(&mesh);
        let amper_assets::Indices::U16(indices) = &mut mesh.primitives[0].indices else {
            unreachable!()
        };
        indices.extend([0, 1, 4]);
        assert_eq!(smooth_normals(&mesh), whole);
    }

    #[test]
    fn normals_weld_across_primitives_and_keep_unused_vertices() {
        let mut mesh = crate::primitives::sphere(24, 12).meshes.remove(0);
        let mut cube = crate::primitives::cuboid().meshes.remove(0);
        let mut primitive = cube.primitives.remove(0);
        // Another primitive that touches the first, with -0.0 where the first has 0.0.
        for (vertex, other) in primitive
            .vertices
            .iter_mut()
            .zip(&mesh.primitives[0].vertices)
        {
            vertex.position = other.position.map(|v| if v == 0.0 { -0.0 } else { v });
        }
        let mut unused = primitive.vertices[0];
        unused.position = [9.0; 3];
        unused.normal = [123, -45];
        primitive.vertices.push(unused);
        mesh.primitives.push(primitive);
        let smooth = smooth_normals(&mesh);
        assert_eq!(smooth, by_map(&mesh));
        assert_eq!(smooth[1].last(), Some(&[123, -45]));
    }
}
