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
                read_primitive(primitive, joints, materials, data.clone())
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

fn read_primitive<'a>(
    source: gltf::Primitive<'a>,
    joints: usize,
    materials: &[Material],
    data: impl Fn(usize) -> Option<&'a [u8]> + Clone,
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
    let positions: Vec<_> = reader
        .read_positions()
        .ok_or("missing mesh positions")?
        .map(Vec3::from_array)
        .collect();
    let count = positions.len();
    if count == 0 || positions.iter().any(|p| !p.is_finite()) {
        return Err("empty or invalid mesh positions".into());
    }
    let indices: Vec<u32> = reader.read_indices().map_or_else(
        || u32::try_from(count).map(|n| (0..n).collect()),
        |i| Ok(i.into_u32().collect()),
    )?;
    if indices.is_empty()
        || !indices.len().is_multiple_of(3)
        || indices.iter().any(|&index| index as usize >= count)
    {
        return Err("invalid triangle indices".into());
    }
    let normals = reader
        .read_normals()
        .map(|n| n.map(Vec3::from_array).collect())
        .unwrap_or_else(|| generate_normals(&positions, &indices));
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
        .is_some_and(|uv| !valid_attribute(uv, count, |uv| uv.is_finite()))
        || uv1
            .as_ref()
            .is_some_and(|uv| !valid_attribute(uv, count, |uv| Vec2::from_array(*uv).is_finite()))
    {
        return Err("invalid mesh normals or texture coordinates".into());
    }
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
    let uv0 = uv0.unwrap_or_else(|| vec![Vec2::ZERO; count]);
    let tangents = if let Some(tangent) = reader.read_tangents() {
        tangent.map(Vec4::from_array).collect()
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
        let values: Vec<_> = reader
            .read_colors(set)
            .ok_or("invalid color accessor")?
            .into_rgba_f32()
            .map(|rgba| rgba.map(unorm8))
            .collect();
        if values.len() != count || set as usize != colors.len() {
            return Err("invalid vertex color sets".into());
        }
        colors.push(values);
    }

    let skin = match (reader.read_joints(0), reader.read_weights(0), joints) {
        (Some(bones), Some(weights), 1..) => {
            let bones = bones.into_u16();
            let weights = weights.into_f32();
            if bones.len() != count || weights.len() != count {
                return Err("skin influence count does not match vertex count".into());
            }
            bones
                .zip(weights)
                .map(|(bones, weights)| influences(bones, weights, joints))
                .collect::<Result<Vec<_>, _>>()?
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
    let indices = if indices.iter().all(|&i| u16::try_from(i).is_ok()) {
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
