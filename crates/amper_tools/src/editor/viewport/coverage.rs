//! Mirror stock face culling and base-map coverage without keeping RGB pixels alive.
use super::*;
use amper_assets::{AlphaMode, Model, Wrap};

struct Alpha {
    size: [u32; 2],
    bytes: Vec<u8>,
}
impl Alpha {
    fn sample(&self, uv: Vec2, wrap: [Wrap; 2], linear: bool) -> f32 {
        let coord = |i: usize, k: i64| {
            let size = i64::from(self.size[i]);
            let value = match wrap[i] {
                Wrap::Repeat => k.rem_euclid(size),
                Wrap::Mirror => {
                    let j = k.rem_euclid(size * 2);
                    j.min(2 * size - 1 - j)
                }
                Wrap::Clamp => k.clamp(0, size - 1),
            };
            value as usize
        };
        let sample =
            |x, y| self.bytes[coord(1, y) * self.size[0] as usize + coord(0, x)] as f32 / 255.;
        let p = uv * Vec2::new(self.size[0] as f32, self.size[1] as f32);
        if !linear {
            return sample(p.x.floor() as i64, p.y.floor() as i64);
        }
        let center = p - Vec2::splat(0.5);
        let base = center.floor();
        let frac = center - base;
        let x = base.x as i64;
        let y = base.y as i64;
        let row = |j| sample(x, j) * (1. - frac.x) + sample(x.saturating_add(1), j) * frac.x;
        row(y) * (1. - frac.y) + row(y.saturating_add(1)) * frac.y
    }
}
#[test]
fn linear_alpha_wraps_across_the_seam() {
    let alpha = Alpha {
        size: [2, 1],
        bytes: vec![0, 255],
    };
    assert_eq!(alpha.sample(Vec2::ZERO, [Wrap::Repeat; 2], true), 0.5);
    assert_eq!(alpha.sample(Vec2::ZERO, [Wrap::Clamp; 2], true), 0.);
    assert_eq!(alpha.sample(Vec2::ONE, [Wrap::Mirror; 2], true), 1.);
    assert_eq!(alpha.sample(Vec2::ZERO, [Wrap::Repeat; 2], false), 0.);
}
pub(super) fn visible_mesh(model: &Model) -> PickMesh {
    let mut surfaces = Vec::new();
    let mut maps = BTreeMap::new();
    let mut triangles = Vec::new();
    for m in model.meshes.iter().filter(|m| m.lod == 0) {
        for p in &m.primitives {
            let mat = p
                .material
                .and_then(|i| model.materials.get(i as usize))
                .cloned()
                .unwrap_or_default();
            let texture = mat
                .base_color_texture
                .filter(|_| mat.alpha != AlphaMode::Opaque);
            if let Some(t) = texture {
                maps.entry(t.texture).or_insert_with(|| {
                    let mip = model.textures.get(t.texture as usize)?.rgba8_mip(0).ok()?;
                    if mip.width == 0
                        || mip.height == 0
                        || mip.bytes.len() / 4 != mip.width as usize * mip.height as usize
                    {
                        return None;
                    }
                    Some(Alpha {
                        size: [mip.width, mip.height],
                        bytes: mip.bytes.as_chunks::<4>().0.iter().map(|p| p[3]).collect(),
                    })
                });
            }
            let mut indices = p.indices.iter();
            while let (Some(a), Some(b), Some(c)) = (indices.next(), indices.next(), indices.next())
            {
                let ids = [a as usize, b as usize, c as usize];
                triangles
                    .push(ids.map(|i| m.transform.transform_point3(p.vertices[i].position.into())));
                let uv = ids.map(|i| {
                    if texture.is_some_and(|t| t.uv_set == 1)
                        && let Some(uv) = &p.uv1
                    {
                        return Vec2::from(uv[i]);
                    }
                    Vec2::from(p.vertices[i].uv.map(f32::from)) / 65535. * Vec2::from(p.uv_scale)
                        + Vec2::from(p.uv_offset)
                });
                surfaces.push((mat.double_sided, mat.alpha, mat.base_color[3], texture, uv));
            }
        }
    }
    PickMesh::new(triangles).with_coverage(move |i, bary, front, opacity| {
        let (both, mode, mut alpha, texture, uv) = surfaces[i];
        if !front && !both {
            return false;
        }
        if let Some(t) = texture
            && let Some(Some(map)) = maps.get(&t.texture)
        {
            alpha *= map.sample(
                uv[0] * bary.x + uv[1] * bary.y + uv[2] * bary.z,
                t.wrap,
                t.mag_filter != Some(amper_assets::Filter::Nearest),
            );
        }
        match mode {
            AlphaMode::Opaque => true,
            AlphaMode::Blend => alpha * opacity > 0.,
            AlphaMode::Mask(cutoff) => alpha >= cutoff,
        }
    })
}

#[test]
fn backfaces_and_empty_alpha_do_not_block_picks() {
    use amper_edit::Transform;
    let mut model = primitives::cuboid();
    let origin = Vec3::new(0., 0.5, 0.);
    let hit = |m: &Model| {
        visible_mesh(m)
            .hit(Transform::default(), origin, Vec3::Z)
            .is_some()
    };
    model.materials = vec![amper_assets::Material::default()];
    model.meshes[0].primitives[0].material = Some(0);
    assert!(!hit(&model));
    model.materials[0].double_sided = true;
    assert!(hit(&model));
    model.materials[0].alpha = AlphaMode::Mask(0.6);
    model.materials[0].base_color[3] = 0.4;
    assert!(!hit(&model));
    model.materials[0].alpha = AlphaMode::Blend;
    model.materials[0].base_color[3] = 0.;
    assert!(!hit(&model));
}
