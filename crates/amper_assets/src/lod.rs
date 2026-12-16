//! Index-only levels share all vertex streams with the source primitive.
use crate::{Mesh, Primitive};
use meshoptimizer::{SIMPLIFY_ERROR_ABSOLUTE, SIMPLIFY_LOCK_BORDER, simplify_with_attributes};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
/// A simplified triangle list that shares vertex data with its source primitive.
pub struct MeshLod {
    /// Absolute simplification error in primitive-local units.
    pub error: f32,
    /// Indices into the original vertex buffer, grouped in threes.
    pub indices: Vec<u32>,
}

/// Keyed by mesh and primitive ordinal, finest generated level first.
pub type MeshLods = BTreeMap<(usize, usize), Vec<MeshLod>>;

pub(crate) fn generate(meshes: &[Mesh]) -> MeshLods {
    let mut result = MeshLods::new();
    for (i, mesh) in meshes.iter().enumerate() {
        for (j, p) in mesh.primitives.iter().enumerate() {
            let levels = simplify(p, mesh.skinned);
            if !levels.is_empty() {
                result.insert((i, j), levels);
            }
        }
    }
    result
}

// Align weight channels by joint ID. Never interpolate a palette index.
// Lock palette seams and steep changes. Within a smooth patch, include
// all four weight gradients in the simplifier's attribute error.
type Signature = [(u8, u8); 4];
fn signature(v: &crate::Vertex) -> Signature {
    let mut pairs = std::array::from_fn(|k| {
        if v.weights[k] == 0 {
            (0, 0)
        } else {
            (v.joints[k], v.weights[k])
        }
    });
    pairs.sort_unstable();
    pairs
}

fn skin_locks(signatures: &[Signature], indices: &[u32]) -> Vec<u8> {
    let seam = |a: usize, b: usize| {
        signatures[a]
            .iter()
            .zip(signatures[b])
            .any(|(&(j, x), (k, y))| j != k || x.abs_diff(y) > 32)
    };
    let mut locks = vec![0; signatures.len()];
    for tri in indices.as_chunks::<3>().0 {
        let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        if seam(a, b) || seam(b, c) || seam(c, a) {
            locks[a] = 1;
            locks[b] = 1;
            locks[c] = 1;
        }
    }
    locks
}

fn simplify(p: &Primitive, skinned: bool) -> Vec<MeshLod> {
    let mut levels = Vec::new();
    if p.indices.len() < 3 * 64 {
        return levels;
    }
    let indices: Vec<_> = p.indices.iter().collect();
    let skin = skinned.then(|| p.vertices.iter().map(signature).collect::<Vec<_>>());
    let locks = skin.as_ref().map(|s| skin_locks(s, &indices));
    let positions: Vec<_> = p.vertices.iter().flat_map(|v| v.position).collect();
    let channels = 5 + 2 * usize::from(p.uv1.is_some()) + 4 * usize::from(!p.colors.is_empty());
    let mut weights = [0.1; 15];
    weights[channels..].fill(1.);
    let channels = channels + 4 * usize::from(skinned);
    let mut attrs = Vec::with_capacity(channels * p.vertices.len());
    for (i, v) in p.vertices.iter().enumerate() {
        attrs.extend(crate::model::oct_decode(v.normal).to_array());
        attrs.extend(v.uv.map(|x| x as f32 / 65535.));
        if let Some(uv) = &p.uv1 {
            attrs.extend(uv[i]);
        }
        if let Some(colors) = p.colors.first() {
            attrs.extend(colors[i].map(|c| f32::from(c) / 255.));
        }
        if let Some(s) = &skin {
            attrs.extend(s[i].map(|(_, w)| f32::from(w) / 255.));
        }
    }

    let extent = (p.bounds.max - p.bounds.min).max_element();
    if !extent.is_finite() || extent <= 0. {
        return levels;
    }
    let mut output = vec![0; indices.len()];
    let mut previous = indices.len();
    // Always measure against the source, avoiding accumulated error.
    for step in 1..=4 {
        let target = ((indices.len() / 3) >> step) * 3;
        if target < 3 * 12 {
            break;
        }
        let mut error = 0.;
        let Ok(n) = simplify_with_attributes(
            &mut output,
            &indices,
            indices.len(),
            &positions,
            p.vertices.len(),
            12,
            &attrs,
            channels * 4,
            &weights[..channels],
            channels,
            locks.as_deref(),
            target,
            extent * 0.1,
            SIMPLIFY_LOCK_BORDER | SIMPLIFY_ERROR_ABSOLUTE,
            Some(&mut error),
        ) else {
            break;
        };
        if n == 0 || n > previous * 3 / 4 || !error.is_finite() {
            break;
        }
        // Leave room for all levels in one extra base index buffer.
        if n > target + 6 {
            break;
        }
        let floor = extent * (1 << step) as f32 * 0.0001;
        let error = error
            .max(floor)
            .max(levels.last().map_or(0., |l: &MeshLod| l.error));
        levels.push(MeshLod {
            error,
            indices: output[..n].to_vec(),
        });
        previous = n;
    }
    levels
}

#[cfg(test)]
mod skin_tests {
    use super::*;
    use crate::{Bounds, Indices, Vertex};
    use amper_client_core::glam::{Vec2, Vec3};

    #[test]
    fn reduces_rigid_regions_and_keeps_weight_and_palette_edges() {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for y in 0..33u32 {
            for x in 0..33 {
                let a = y * 33 + x;
                vertices.push(Vertex::new(
                    Vec3::new(x as f32, y as f32, 0.),
                    Vec3::Z,
                    Vec2::ZERO,
                    [u8::from(x >= 16), 2, 0, 0],
                    if x == 16 {
                        [127, 128, 0, 0]
                    } else {
                        [255, 0, 0, 0]
                    },
                ));
                if x < 32 && y < 32 {
                    indices.extend([a, a + 1, a + 33, a + 1, a + 34, a + 33])
                }
            }
        }
        let mut p = Primitive {
            vertices,
            indices: Indices::U32(indices),
            material: None,
            bounds: Bounds {
                min: Vec3::ZERO,
                max: Vec3::splat(32.),
            },
            uv_scale: [1.; 2],
            uv_offset: [0.; 2],
            uv1: None,
            colors: vec![],
        };
        let levels = simplify(&p, true);
        assert!(!levels.is_empty());
        for level in levels {
            for y in 0..33 {
                for x in 15..=17 {
                    assert!(level.indices.contains(&(y * 33 + x)))
                }
            }
        }
        for (i, v) in p.vertices.iter_mut().enumerate() {
            let a = 40 + (i % 33) as u8 * 5;
            v.joints = [2, 4, 0, 0];
            v.weights = [a, 255 - a, 0, 0];
        }
        assert!(!simplify(&p, true).is_empty());
    }
}
