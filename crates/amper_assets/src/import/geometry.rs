use amper_client_core::Error;
use amper_client_core::glam::{Vec2, Vec3, Vec4};
use gltf::mesh::{Mode, Semantic};

use super::Nodes;
use crate::{Bounds, Indices, Material, Mesh, Primitive, Skin, Vertex};

pub(super) fn meshes<'a>(
    nodes: &Nodes<'a>,
    skin: Option<&Skin>,
    materials: &[Material],
    data: impl Fn(usize) -> Option<&'a [u8]> + Clone,
) -> Result<(Vec<Mesh>, bool), Error> {
    let mut meshes = Vec::new();
    let mut authored = false;
    let mut remaining = crate::pack::MAX_DECODED_SIZE;
    for &index in &nodes.active {
        let node = &nodes.by_index[index];
        let Some(mesh) = node.mesh() else { continue };
        let name = mesh
            .name()
            .filter(|name| !name.is_empty())
            .or_else(|| node.name())
            .unwrap_or_default();
        let lod_name = mesh
            .name()
            .and_then(parse_lod)
            .or_else(|| node.name().and_then(parse_lod));
        authored |= lod_name.is_some();
        let skinned = node.skin().is_some();
        let joints = if skinned {
            skin.ok_or("skinned mesh without a skin")?.joints.len()
        } else {
            0
        };
        let primitives = mesh
            .primitives()
            .map(|primitive| {
                read_primitive(primitive, joints, materials, data.clone(), &mut remaining)
                    .map_err(|err| -> Error { format!("mesh node {index} ({name}): {err}").into() })
            })
            .collect::<Result<Vec<_>, _>>()?;
        meshes.push(Mesh {
            name: name.into(),
            lod: lod_name.unwrap_or_default(),
            transform: nodes.globals[index],
            skinned,
            primitives,
        });
    }
    Ok((meshes, authored))
}

fn parse_lod(name: &str) -> Option<u8> {
    name.rsplit_once("_LOD")?.1.parse().ok()
}

// An empty selection means the original order and all vertices. Otherwise
// number the referenced vertices in accessor order, independent of draw order.
fn compact_indices(indices: &mut [u32], count: usize) -> Result<Vec<usize>, Error> {
    let mut remap = vec![u32::MAX; count];
    let mut used = 0;
    for &index in indices.iter() {
        let slot = remap
            .get_mut(index as usize)
            .ok_or("invalid triangle indices")?;
        if *slot == u32::MAX {
            *slot = 0;
            used += 1;
        }
    }
    if used == count {
        return Ok(Vec::new());
    }
    let mut selection = Vec::with_capacity(used);
    for (index, slot) in remap.iter_mut().enumerate() {
        if *slot != u32::MAX {
            *slot = selection.len() as u32;
            selection.push(index);
        }
    }
    for index in indices {
        *index = remap[*index as usize];
    }
    Ok(selection)
}

fn select<T: Copy>(values: Vec<T>, selection: &[usize]) -> Vec<T> {
    if selection.is_empty() {
        values
    } else {
        selection.iter().map(|&i| values[i]).collect()
    }
}

fn charge(remaining: &mut usize, count: usize, stride: usize) -> Result<(), Error> {
    *remaining = count
        .checked_mul(stride)
        .and_then(|bytes| remaining.checked_sub(bytes))
        .ok_or("glTF geometry exceeds the decoded size limit")?;
    Ok(())
}

fn read_primitive<'a>(
    source: gltf::Primitive<'a>,
    joints: usize,
    materials: &[Material],
    data: impl Fn(usize) -> Option<&'a [u8]> + Clone,
    remaining: &mut usize,
) -> Result<Primitive, Error> {
    if source.mode() != Mode::Triangles || source.morph_targets().len() > 0 {
        return Err("expected triangles without morph targets".into());
    }
    if source
        .attributes()
        .any(|(semantic, _)| matches!(semantic, Semantic::Joints(1..) | Semantic::Weights(1..)))
    {
        return Err("more than four influences per vertex".into());
    }
    let reader = source.reader(|buffer| data(buffer.index()));
    let positions = reader.read_positions().ok_or("missing mesh positions")?;
    let original = positions.len();
    // Even compact indices need two bytes each. Check before widening the accessor.
    let index_count = source.indices().map_or(original, |a| a.count());
    charge(remaining, index_count, size_of::<u16>())?;
    let (indices, selection) = if let Some(indices) = reader.read_indices() {
        let mut indices: Vec<_> = indices.into_u32().collect();
        let selection = compact_indices(&mut indices, original)?;
        (indices, selection)
    } else {
        ((0..u32::try_from(original)?).collect(), Vec::new())
    };
    if indices.is_empty() || indices.len() != index_count || !indices.len().is_multiple_of(3) {
        return Err("invalid triangle indices".into());
    }
    let count = if selection.is_empty() {
        original
    } else {
        selection.len()
    };
    charge(remaining, count, size_of::<Vertex>())?;
    let short = count <= usize::from(u16::MAX) + 1;
    if !short {
        charge(remaining, index_count, size_of::<u32>() - size_of::<u16>())?;
    }

    let positions: Vec<_> = positions.map(Vec3::from_array).collect();
    if positions.len() != original || positions.iter().any(|p| !p.is_finite()) {
        return Err("empty or invalid mesh positions".into());
    }
    let positions = select(positions, &selection);
    let normals = if let Some(normals) = reader.read_normals() {
        let normals: Vec<_> = normals.map(Vec3::from_array).collect();
        if normals.len() != original {
            return Err("invalid mesh normals or texture coordinates".into());
        }
        select(normals, &selection)
    } else {
        generate_normals(&positions, &indices)
    };
    let uv0 = reader
        .read_tex_coords(0)
        .map(|uv| uv.into_f32().map(Vec2::from_array).collect::<Vec<_>>());
    let uv1 = reader
        .read_tex_coords(1)
        .map(|uv| uv.into_f32().collect::<Vec<_>>());
    if !valid_attribute(&normals, count, |n| {
        n.is_finite() && n.length_squared() > 0.0
    }) || uv0
        .as_ref()
        .is_some_and(|uv| !valid_attribute(uv, original, |uv| uv.is_finite()))
        || uv1.as_ref().is_some_and(|uv| {
            !valid_attribute(uv, original, |uv| Vec2::from_array(*uv).is_finite())
        })
    {
        return Err("invalid mesh normals or texture coordinates".into());
    }
    if uv1.is_some() {
        charge(remaining, count, size_of::<[f32; 2]>())?;
    }
    let uv1 = uv1.map(|uv| select(uv, &selection));
    let material = source.material().index().map(|index| index as u32);
    let mut tangent_uv = None;
    if let Some(m) = material.map(|index| &materials[index as usize]) {
        for texture in [
            m.base_color_texture,
            m.metallic_roughness_texture,
            m.normal_texture,
            m.occlusion_texture,
            m.emissive_texture,
        ]
        .into_iter()
        .flatten()
        {
            if !match texture.uv_set {
                0 => uv0.is_some(),
                1 => uv1.is_some(),
                _ => false,
            } {
                return Err(format!(
                    "material requires missing or unsupported UV set {}",
                    texture.uv_set
                )
                .into());
            }
        }
        tangent_uv = m.normal_texture.map(|texture| texture.uv_set);
    }
    let uv0 = uv0
        .map(|uv| select(uv, &selection))
        .unwrap_or_else(|| vec![Vec2::ZERO; count]);
    let tangents = if let Some(tangent) = reader.read_tangents() {
        let tangents: Vec<_> = tangent.map(Vec4::from_array).collect();
        if tangents.len() != original {
            return Err("invalid tangents".into());
        }
        select(tangents, &selection)
    } else if let Some(uv_set) = tangent_uv {
        let uv1 = uv1.as_ref().map(|uv| bytemuck::cast_slice(uv));
        let uv = if uv_set == 0 {
            &uv0
        } else {
            uv1.ok_or("missing normal map UV set")?
        };
        generate_tangents(&positions, &indices, &normals, uv)
    } else {
        normals
            .iter()
            .map(|n| n.normalize().any_orthonormal_vector().extend(1.0))
            .collect()
    };
    if !valid_attribute(&tangents, count, |t| {
        t.is_finite() && t.truncate().length_squared() > 0.0 && (t.w.abs() - 1.0).abs() <= 0.001
    }) {
        return Err("invalid tangents".into());
    }

    let mut colors = Vec::new();
    for set in source
        .attributes()
        .filter_map(|(semantic, _)| match semantic {
            Semantic::Colors(set) => Some(set),
            _ => None,
        })
    {
        charge(remaining, count, size_of::<[u8; 4]>())?;
        let values: Vec<_> = reader
            .read_colors(set)
            .ok_or("invalid color accessor")?
            .into_rgba_f32()
            .map(|rgba| rgba.map(unorm8))
            .collect();
        if values.len() != original || set as usize != colors.len() {
            return Err("invalid vertex color sets".into());
        }
        colors.push(select(values, &selection));
    }

    let skin = match (reader.read_joints(0), reader.read_weights(0), joints) {
        (Some(bones), Some(weights), 1..) => {
            let bones = bones.into_u16();
            let weights = weights.into_f32();
            if bones.len() != original || weights.len() != original {
                return Err("skin influence count does not match vertex count".into());
            }
            let skin = bones
                .zip(weights)
                .map(|(bones, weights)| influences(bones, weights, joints))
                .collect::<Result<Vec<_>, _>>()?;
            select(skin, &selection)
        }
        (None, None, 0) => vec![([0; 4], [0; 4]); count],
        _ => return Err("mesh has inconsistent skinning attributes".into()),
    };
    let (min, max) = positions.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(min, max), &p| (min.min(p), max.max(p)),
    );
    let (uv_offset, uv_max) = uv0.iter().fold((Vec2::ZERO, Vec2::ONE), |(min, max), &uv| {
        (min.min(uv), max.max(uv))
    });
    let uv_scale = uv_max - uv_offset;
    if !uv_scale.is_finite() {
        return Err("UV range overflows".into());
    }
    let vertices = positions
        .into_iter()
        .zip(normals)
        .zip(tangents)
        .zip(uv0)
        .zip(skin)
        .map(|((((position, normal), tangent), uv), (joints, weights))| {
            Vertex::with_tangent(
                position,
                normal,
                tangent,
                (uv - uv_offset) / uv_scale,
                joints,
                weights,
            )
        })
        .collect();
    let indices = if short {
        Indices::U16(indices.into_iter().map(|i| i as u16).collect())
    } else {
        Indices::U32(indices)
    };
    Ok(Primitive {
        material,
        bounds: Bounds { min, max },
        vertices,
        indices,
        uv_scale: uv_scale.to_array(),
        uv_offset: uv_offset.to_array(),
        uv1,
        colors,
    })
}

fn valid_attribute<T>(values: &[T], count: usize, valid: impl Fn(&T) -> bool) -> bool {
    values.len() == count && values.iter().all(valid)
}

fn generate_normals(positions: &[Vec3], indices: &[u32]) -> Vec<Vec3> {
    let mut normals = vec![Vec3::ZERO; positions.len()];
    for tri in indices.as_chunks::<3>().0 {
        let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        let n = (positions[b] - positions[a]).cross(positions[c] - positions[a]);
        for i in [a, b, c] {
            normals[i] += n;
        }
    }
    normals
        .iter_mut()
        .for_each(|n| *n = n.try_normalize().unwrap_or(Vec3::Y));
    normals
}

fn generate_tangents(
    positions: &[Vec3],
    indices: &[u32],
    normals: &[Vec3],
    uv: &[Vec2],
) -> Vec<Vec4> {
    let mut tangents = vec![(Vec3::ZERO, Vec3::ZERO); positions.len()];
    for tri in indices.as_chunks::<3>().0 {
        let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        let ab = positions[b] - positions[a];
        let ac = positions[c] - positions[a];
        let uv_ab = uv[b] - uv[a];
        let uv_ac = uv[c] - uv[a];
        let det = uv_ab.perp_dot(uv_ac);
        if det.abs() < 1e-12 {
            continue;
        }
        let t = (ab * uv_ac.y - ac * uv_ab.y) / det;
        let b_tangent = (ac * uv_ab.x - ab * uv_ac.x) / det;
        for i in [a, b, c] {
            tangents[i].0 += t;
            tangents[i].1 += b_tangent;
        }
    }
    tangents
        .into_iter()
        .zip(normals)
        .map(|((t, b), n)| {
            let n = n.normalize();
            let tangent = (t - n * n.dot(t))
                .try_normalize()
                .unwrap_or_else(|| n.any_orthonormal_vector());
            let sign = if n.cross(tangent).dot(b) < 0.0 {
                -1.0
            } else {
                1.0
            };
            tangent.extend(sign)
        })
        .collect()
}

fn influences(
    joints: [u16; 4],
    weights: [f32; 4],
    count: usize,
) -> Result<([u8; 4], [u8; 4]), Error> {
    let sum = weights.iter().sum::<f32>();
    if weights.iter().any(|&w| w < 0.0)
        || !sum.is_finite()
        || sum <= 0.0
        || joints.iter().any(|&joint| joint as usize >= count)
    {
        return Err("invalid joint index or weight".into());
    }
    let scaled = weights.map(|weight| weight / sum * 255.0);
    let mut quantised = scaled.map(|v| v as u8);
    let mut order = [0, 1, 2, 3];
    order.sort_by(|&a, &b| scaled[b].fract().total_cmp(&scaled[a].fract()));
    let total = quantised.iter().map(|&v| u16::from(v)).sum::<u16>();
    for &i in order.iter().take(255u16.saturating_sub(total) as usize) {
        quantised[i] += 1;
    }
    Ok((joints.map(|i| i as u8), quantised))
}

fn unorm8(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_primitives_share_the_decoded_byte_limit() {
        let gltf = gltf::Gltf::from_slice(br#"{
            "asset":{"version":"2.0"},
            "buffers":[{"uri":"mesh.bin","byteLength":36}],
            "bufferViews":[{"buffer":0,"byteLength":36}],
            "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[0,0,0]}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}]
        }"#).unwrap();
        let mesh = gltf.document.meshes().next().unwrap();
        let bytes = [0_u8; 36];
        let mut remaining = 2 * (3 * size_of::<Vertex>() + 3 * size_of::<u16>()) - 1;
        let mut read = || {
            read_primitive(
                mesh.primitives().next().unwrap(),
                0,
                &[],
                |_| Some(bytes.as_slice()),
                &mut remaining,
            )
        };
        read().unwrap();
        assert!(
            read()
                .unwrap_err()
                .to_string()
                .contains("decoded size limit")
        );
    }
}
