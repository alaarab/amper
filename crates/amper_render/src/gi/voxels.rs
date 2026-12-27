//! Conservative triangle / cell overlap. Keep each instance's occupied cells so
//! removing one layer restores any surface underneath it.
use amper_assets::{Assets, Model};
use glam::{Affine3A, IVec3, Mat4, Vec3};
use std::collections::BTreeMap;
const SIDE: usize = 32;
pub(super) const SIZE: u64 = (SIDE * SIDE * SIDE * 8) as u64;
type Cells = BTreeMap<usize, [u32; 2]>;
// Four voxels across per column. Only occupied cells contribute, so a
// streamed model outside this grid cannot change its sky visibility.
fn column(index: usize) -> u64 {
    1 << ((index % SIDE) / 4 + 8 * (index / (SIDE * SIDE) / 4))
}

type Face = ([Vec3; 3], Vec3);
#[derive(Default)]
struct TerrainChunk {
    faces: Vec<Face>,
    cells: Cells,
}
#[derive(Default)]
pub(super) struct Field {
    visibility: Vec<[f32; 4]>,
    terrain: Vec<Face>,
    ground: BTreeMap<(i32, i32), TerrainChunk>,
    origin: Vec3,
    scale: f32,
    layers: Vec<((usize, u64, Affine3A), Cells)>,
    values: Vec<[u32; 2]>,
    previous: Vec<[u32; 2]>,
}
fn overlap(t: [Vec3; 3], center: Vec3) -> bool {
    let [a, b, c] = t.map(|p| p - center);
    let separated = |axis: Vec3| {
        let r = axis.abs().element_sum() * 0.50001;
        let d = Vec3::new(a.dot(axis), b.dot(axis), c.dot(axis));
        d.min_element() > r || d.max_element() < -r
    };
    !separated((b - a).cross(c - a))
        && [b - a, c - b, a - c].into_iter().all(|edge| {
            Vec3::AXES
                .into_iter()
                .all(|axis| !separated(edge.cross(axis)))
        })
}
/// New coordinates of the region shared by two consecutive grid positions.
#[derive(Default, Clone, Copy)]
struct Retained {
    lo: IVec3,
    hi: IVec3,
}
impl Retained {
    fn contains(self, p: IVec3) -> bool {
        p.cmpge(self.lo).all() && p.cmplt(self.hi).all()
    }
}
fn scroll(cells: &mut Cells, shift: IVec3) -> Retained {
    let side = IVec3::splat(SIDE as i32);
    let kept = Retained {
        lo: shift.max(IVec3::ZERO),
        hi: (side + shift).min(side),
    };
    *cells = std::mem::take(cells)
        .into_iter()
        .filter_map(|(i, value)| {
            let p = IVec3::new((i & 31) as i32, ((i >> 5) & 31) as i32, (i >> 10) as i32) + shift;
            kept.contains(p)
                .then_some(((p.x + 32 * p.y + 1024 * p.z) as usize, value))
        })
        .collect();
    kept
}
fn raster(out: &mut Cells, t: [Vec3; 3], color: [u32; 2], kept: Retained) {
    let [a, b, c] = t;
    // Store the original triangle normal in the unused high bytes.
    // Reserve the high bit for occupancy, even on black surfaces.
    let n = (b - a).cross(c - a).normalize_or_zero();
    if n == Vec3::ZERO {
        return;
    }
    let oct = crate::primitives::vertex(Vec3::ZERO, n).normal;
    let u = ((i32::from(oct[0]) + 32767) >> 9) as u32;
    let v = ((i32::from(oct[1]) + 32767) >> 8) as u32;
    let color = [
        (color[0] & 0xffffff) | ((128 + u) << 24),
        (color[1] & 0xffffff) | (v << 24),
    ];
    let lo = a.min(b).min(c).floor().max(Vec3::ZERO).as_ivec3();
    let hi = a.max(b).max(c).floor().min(Vec3::splat(31.)).as_ivec3();
    if kept.contains(lo) && kept.contains(hi) {
        return;
    }
    for z in lo.z..=hi.z {
        for y in lo.y..=hi.y {
            for x in lo.x..=hi.x {
                if !kept.contains(IVec3::new(x, y, z))
                    && overlap(t, Vec3::new(x as f32, y as f32, z as f32) + 0.5)
                {
                    out.insert((x + 32 * y + 1024 * z) as usize, color);
                }
            }
        }
    }
}
fn pack(rgb: Vec3) -> u32 {
    let [r, g, b] = (rgb.clamp(Vec3::ZERO, Vec3::ONE) * 255.)
        .round()
        .as_uvec3()
        .to_array();
    r | (g << 8) | (b << 16)
}
pub(crate) fn texel(texture: &amper_assets::Texture, uv: glam::Vec2) -> glam::Vec4 {
    use amper_assets::TextureFormat;
    let Some(m) = texture.mips.first() else {
        return glam::Vec4::ONE;
    };
    if !matches!(
        texture.format,
        TextureFormat::Rgba8 | TextureFormat::Rgba8Srgb
    ) || m.width == 0
        || m.height == 0
    {
        return glam::Vec4::ONE;
    }
    let wrap = uv - uv.floor();
    let x = ((wrap.x * m.width as f32) as u32).min(m.width - 1);
    let y = ((wrap.y * m.height as f32) as u32).min(m.height - 1);
    let i = (y as usize * m.width as usize + x as usize) * 4;
    let Some(bytes) = m.bytes.get(i..i + 4) else {
        return glam::Vec4::ONE;
    };
    let color = glam::Vec4::from_array(std::array::from_fn(|c| f32::from(bytes[c]) / 255.));
    if texture.format == TextureFormat::Rgba8Srgb {
        color.truncate().powf(2.2).extend(color.w)
    } else {
        color
    }
}
fn model_cells(
    cells: &mut Cells,
    model: &Model,
    root: Affine3A,
    origin: Vec3,
    scale: f32,
    kept: Retained,
) {
    let lod = model.meshes.iter().map(|m| m.lod).min();
    for mesh in model
        .meshes
        .iter()
        .filter(|m| !m.skinned && Some(m.lod) == lod)
    {
        let transform = Mat4::from(root) * mesh.transform;
        for p in &mesh.primitives {
            // Cheaply reject an entire primitive before decoding its
            // attributes if it cannot touch a newly exposed strip.
            let local_center = (p.bounds.min + p.bounds.max) * 0.5;
            let half = (p.bounds.max - p.bounds.min) * 0.5;
            let center = (transform.transform_point3(local_center) - origin) / scale;
            let extent = (transform.x_axis.truncate().abs() * half.x
                + transform.y_axis.truncate().abs() * half.y
                + transform.z_axis.truncate().abs() * half.z)
                / scale;
            let lo = center - extent;
            let hi = center + extent;
            if hi.min_element() < 0.
                || lo.max_element() >= SIDE as f32
                || (kept.contains(lo.floor().as_ivec3()) && kept.contains(hi.floor().as_ivec3()))
            {
                continue;
            }
            let material = p.material.and_then(|i| model.materials.get(i as usize));
            let mut indices = p.indices.iter();
            for _ in 0..p.indices.len() / 3 {
                let corners: [_; 3] =
                    std::array::from_fn(|_| p.vertices.get(indices.next().unwrap() as usize));
                // A mesh built in code can name a vertex it does not have.
                let [Some(a), Some(b), Some(c)] = corners else {
                    continue;
                };
                let vertices = [a, b, c];
                let tri = vertices
                    .map(|v| (transform.transform_point3(Vec3::from(v.position)) - origin) / scale);
                let mut color = [0xffffffff, 0];
                if let Some(m) = material {
                    let uv = vertices
                        .map(|v| glam::Vec2::new(f32::from(v.uv[0]), f32::from(v.uv[1])))
                        .into_iter()
                        .sum::<glam::Vec2>()
                        * (glam::Vec2::from(p.uv_scale) / (3. * 65535.))
                        + glam::Vec2::from(p.uv_offset);
                    let sample = |r: Option<amper_assets::TextureRef>| {
                        r.filter(|r| r.uv_set == 0)
                            .and_then(|r| model.textures.get(r.texture as usize))
                            .map_or(glam::Vec4::ONE, |t| texel(t, uv))
                    };
                    let base = glam::Vec4::from(m.base_color) * sample(m.base_color_texture);
                    if matches!(m.alpha,amper_assets::AlphaMode::Mask(cut) if base.w<cut)
                        || (m.alpha == amper_assets::AlphaMode::Blend && base.w < 0.5)
                    {
                        continue;
                    }
                    let glow = Vec3::from(m.emissive)
                        * m.emissive_strength
                        * sample(m.emissive_texture).truncate();
                    color = [pack(base.truncate()) | 0xff000000, pack(glow / 16.)];
                }
                raster(cells, tri, color, kept);
            }
        }
    }
}
impl Field {
    // Group by world position so adding a strip at the start of a row
    // does not invalidate the remainder. Compare exact geometry and albedo.
    fn update_ground(&mut self, shift: Option<IVec3>, stationary: bool) -> usize {
        let mut previous = std::mem::take(&mut self.ground);
        let width = self.scale * 8.;
        for &(tri, rgb) in &self.terrain {
            let p = (tri[0] / width).floor().as_ivec3();
            self.ground
                .entry((p.z, p.x))
                .or_default()
                .faces
                .push((tri, rgb));
        }
        let mut rebuilt = 0;
        for (key, tile) in &mut self.ground {
            let mut kept = Retained::default();
            if let Some(old) = previous.remove(key).filter(|old| old.faces == tile.faces)
                && (stationary || shift.is_some())
            {
                tile.cells = old.cells;
                if let Some(delta) = shift {
                    kept = scroll(&mut tile.cells, delta);
                } else {
                    continue;
                }
            } else {
                rebuilt += 1;
            }
            for (tri, rgb) in &tile.faces {
                raster(
                    &mut tile.cells,
                    tri.map(|p| (p - self.origin) / self.scale),
                    [pack(*rgb) | 0xff000000, 0],
                    kept,
                );
            }
        }
        rebuilt
    }

    pub(super) fn update(
        &mut self,
        scene: &crate::Scene,
        assets: &Assets,
        eye: Vec3,
        volume: super::Volume,
    ) -> bool {
        let scale = volume.spacing * 0.5;
        let radius = (volume.half_extent - Vec3::splat(4. * volume.spacing)).max(Vec3::ZERO);
        let anchor = eye.clamp(volume.center - radius, volume.center + radius);
        let origin = ((anchor / (scale * 4.)).round() * 4. - 16.) * scale;
        let moved = origin != self.origin || scale != self.scale;
        let delta = ((self.origin - origin) / scale).round();
        let sliding = moved && scale == self.scale && delta.abs().max_element() < SIDE as f32;
        self.origin = origin;
        self.scale = scale;
        let mut count = 0;
        let mut changed = moved;
        let loaded = scene
            .instances
            .iter()
            .filter(|s| s.rig.is_none() && s.billboard.is_none())
            .filter_map(|s| {
                let rev = assets.revision(s.model)?;
                Some((s.model.0 as usize, rev, s.root, assets.model(s.model)?))
            });
        let generated = scene.gi_meshes.iter().map(|s| {
            (
                std::sync::Arc::as_ptr(&s.model) as usize,
                s.revision,
                s.transform,
                s.model.as_ref(),
            )
        });
        for (id, rev, root, model) in loaded.chain(generated) {
            let key = (id, rev, root);
            let same = self.layers.get(count).is_some_and(|(k, _)| *k == key);
            if moved || !same {
                let mut cells = Cells::new();
                let kept = if same && sliding {
                    cells = std::mem::take(&mut self.layers[count].1);
                    scroll(&mut cells, delta.as_ivec3())
                } else {
                    Retained::default()
                };
                model_cells(&mut cells, model, root, origin, scale, kept);
                let layer = (key, cells);
                if count == self.layers.len() {
                    self.layers.push(layer);
                } else {
                    self.layers[count] = layer;
                }
                changed = true;
            }
            count += 1;
        }
        if moved || self.terrain != scene.gi_terrain {
            self.terrain.clone_from(&scene.gi_terrain);
            self.update_ground(sliding.then(|| delta.as_ivec3()), !moved);
            changed = true;
        }
        if !changed && count == self.layers.len() {
            return false;
        }
        self.layers.truncate(count);
        std::mem::swap(&mut self.values, &mut self.previous);
        self.values.clear();
        self.visibility.clear();
        self.visibility.resize(88, [0.; 4]);
        if !self.ground.is_empty() || self.layers.iter().any(|(_, cells)| !cells.is_empty()) {
            self.values.resize(SIDE.pow(3), [0; 2]);
            let mut open = 0u64;
            for (&i, &value) in self.ground.values().flat_map(|tile| &tile.cells) {
                open |= column(i);
                self.values[i] = value;
            }
            for (_, cells) in &self.layers {
                for (&i, &value) in cells {
                    open &= !column(i);
                    self.values[i] = value;
                }
            }
            // Each 4096-bit mask ends with an unused float. Together with
            // the padding row these store 64 exact bits in three floats.
            self.visibility[43][3] = (open & 0xffffff) as f32;
            self.visibility[44][3] = ((open >> 24) & 0xffffff) as f32;
            self.visibility[87][3] = (open >> 48) as f32;
        }
        // One bit per 2x2x2 block. Use 24 bits per float so JSON and
        // WebGL uniforms both preserve the exact integer value.
        if !self.values.is_empty() {
            self.visibility[0] = origin.extend(scale * 2.).to_array();
            for (index, value) in self.values.iter().enumerate() {
                if value[0] == 0 {
                    continue;
                }
                let block = (index >> 1 & 15) | (index >> 2 & 240) | (index >> 3 & 3840);
                let xyz = [index & 31, (index >> 5) & 31, index >> 10];
                if xyz.iter().all(|v| (8..24).contains(v)) {
                    let [x, y, z] = xyz.map(|c| c - 8);
                    let fine = x + 16 * y + 256 * z;
                    let component = &mut self.visibility[45 + fine / 96][(fine / 24) % 4];
                    *component = ((*component as u32) | (1 << (fine % 24))) as f32;
                }
                let word = block / 24;
                let mask = &mut self.visibility[1 + word / 4][word % 4];
                *mask = ((*mask as u32) | (1 << (block % 24))) as f32;
            }
        }
        true
    }
    pub(super) fn visibility(&self) -> &[[f32; 4]] {
        if self.visibility.is_empty() {
            &[[0.; 4]; 88]
        } else {
            &self.visibility
        }
    }
    pub(super) fn params(&self) -> [f32; 4] {
        self.origin
            .extend(if self.values.is_empty() {
                0.
            } else {
                self.scale
            })
            .to_array()
    }
    pub(super) fn upload(&self, q: &wgpu::Queue, buffer: &wgpu::Buffer) {
        if self.values.is_empty() {
            return;
        }
        // One queue write. Keep identical prefix/suffix cells resident.
        let range = if self.previous.len() == self.values.len() {
            let mut changes = self.values.iter().zip(&self.previous);
            let Some(first) = changes.position(|(a, b)| a != b) else {
                return;
            };
            let last = changes
                .rposition(|(a, b)| a != b)
                .map_or(first, |i| first + 1 + i);
            first..last + 1
        } else {
            0..self.values.len()
        };
        q.write_buffer(
            buffer,
            range.start as u64 * 8,
            bytemuck::cast_slice(&self.values[range]),
        );
    }
}
#[test]
fn sloped_triangle_leaves_empty_corners() {
    let mut cells = Cells::new();
    raster(
        &mut cells,
        [Vec3::ZERO, Vec3::X * 8., Vec3::new(0., 8., 8.)],
        [1, 2],
        Retained::default(),
    );
    assert_eq!(
        cells[&(1 + 32 * 3 + 1024 * 3)].map(|word| word & 0xffffff),
        [1, 2]
    );
    assert!(!cells.contains_key(&(7 + 32 * 7 + 1024 * 7)));
    assert!(!cells.contains_key(&(1 + 32 * 7 + 1024)));
}

#[test]
fn scroll_matches_a_clean_rebuild() {
    let model = crate::primitives::plane();
    let root = Affine3A::from_scale(Vec3::splat(48.));
    let mut origin = Vec3::splat(-16.);
    let mut current = Cells::new();
    model_cells(&mut current, &model, root, origin, 1., Retained::default());
    for shift in [
        IVec3::new(-4, 0, 4),
        IVec3::new(4, 4, 0),
        IVec3::new(0, -4, -8),
    ] {
        origin -= shift.as_vec3();
        let kept = scroll(&mut current, shift);
        assert!(!current.is_empty());
        model_cells(&mut current, &model, root, origin, 1., kept);
        let mut reference = Cells::new();
        model_cells(
            &mut reference,
            &model,
            root,
            origin,
            1.,
            Retained::default(),
        );
        assert_eq!(current, reference);
    }
}

#[test]
fn terrain_submission_keeps_overlapping_chunks() {
    let face = |x: f32| {
        let a = Vec3::new(x, 1., 1.);
        ([a, a + Vec3::Z, a + Vec3::X], Vec3::ONE)
    };
    let mut field = Field {
        scale: 1.,
        terrain: vec![face(1.), face(9.)],
        ..Default::default()
    };
    assert_eq!(field.update_ground(None, false), 2);
    field.terrain = vec![face(9.), face(17.)];
    field.origin.x += 4.;
    assert_eq!(field.update_ground(Some(IVec3::NEG_X * 4), false), 1);
    let snapshot = |f: &Field| {
        f.ground
            .values()
            .map(|t| t.cells.clone())
            .collect::<Vec<_>>()
    };
    let shifted = snapshot(&field);
    assert_eq!(field.update_ground(None, false), 2);
    assert_eq!(shifted, snapshot(&field));
    field.terrain[0].1 = Vec3::X;
    assert_eq!(field.update_ground(None, true), 1);
}

#[cfg(test)]
type Voxels = Vec<[u32; 2]>;

/// Draws one frame, which uploads the picture of a model and leaves its meshes for the next.
/// Returns the voxels of the model before and after it, and whether pixels are gone.
#[cfg(test)]
fn half_uploaded(
    preset: crate::Preset,
    volume: bool,
) -> Result<([Voxels; 2], bool), amper_client_core::Error> {
    use crate::renderer::{Renderer, shared_texture_tests as views};
    use amper_assets::{
        AlphaMode, BlockEncoder, Material, Mip, RustBlockEncoder, Texture, TextureFormat,
        TextureRef, TextureSupport, TextureUsage, Wrap, write_zpak,
    };

    let block = |color: [u8; 4]| {
        let mip = Mip {
            width: 4,
            height: 4,
            bytes: color.repeat(16),
        };
        RustBlockEncoder.encode_level(TextureFormat::Bc7Srgb, &mip)
    };
    // Green on the left, holes on the right.
    let row = [
        block([20, 200, 40, 255])?.repeat(256),
        block([255, 255, 255, 0])?.repeat(256),
    ];
    let mut model = crate::primitives::cuboid();
    model.textures = vec![Texture {
        name: "leaf".into(),
        usage: TextureUsage::Color,
        format: TextureFormat::Bc7Srgb,
        mips: vec![Mip {
            width: 2048,
            height: 2048,
            bytes: row.concat().repeat(512),
        }],
    }];
    model.materials = vec![Material {
        alpha: AlphaMode::Mask(0.5),
        base_color_texture: Some(TextureRef {
            texture: 0,
            uv_set: 0,
            wrap: [Wrap::Repeat; 2],
            min_filter: None,
            mag_filter: None,
        }),
        ..Material::default()
    }];
    let primitive = &mut model.meshes[0].primitives[0];
    primitive.material = Some(0);
    for (index, vertex) in primitive.vertices.iter_mut().enumerate() {
        // Every other face shows the holes.
        vertex.uv = [if index / 4 % 2 == 0 { 16_000 } else { 49_000 }, 32_000];
    }
    let mut assets = Assets::default();
    // Such a device gets 4 MiB of pixels that lighting can read.
    assets.set_texture_support(TextureSupport {
        bc: false,
        astc: false,
        max_edge: 8192,
    });
    let pack = write_zpak(&model, 2048, &RustBlockEncoder)?;
    let source = amper_client_core::DataPath::from_bytes("leaf.zpak", pack, 0);
    let id = assets.request_path(source, None, false)?;
    // wall-clock: hang guard
    let started = std::time::Instant::now();
    while !assets.model_complete(id) {
        assets.poll(|_| {});
        assert_eq!(assets.error(id), None);
        assert!(started.elapsed().as_secs() < 60, "the model does not load");
        std::thread::yield_now();
    }

    let mut scene = crate::Scene::default();
    let root = Affine3A::from_scale(Vec3::splat(4.));
    scene.mesh(id, root, &crate::Look::default());
    scene.gi_volume = volume.then(Default::default);
    let voxels = |assets: &Assets| {
        let mut field = Field::default();
        field.update(&scene, assets, Vec3::ZERO, super::Volume::default());
        field.values
    };
    let before = voxels(&assets);
    let (device, queue) = views::device()?;
    let gpu = crate::GpuCx::new(&device, &queue);
    let setup = crate::RenderSetup {
        preset,
        ..Default::default()
    };
    let output = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = Renderer::new(&gpu, output, preset, &setup)?;
    renderer.set_draw_upload_budget(Some(4 << 20));
    views::draw_test_view_of(&gpu, &mut renderer, &scene, &assets)?;
    assert_eq!(renderer.take_uploads().count(), 0, "the meshes are left");
    for (id, revision, texture) in renderer.take_texture_uploads() {
        assets.release_texture(id, revision, texture);
    }
    let after = voxels(&assets);
    let released = assets.pixels_released(id);
    views::draw_test_view_of(&gpu, &mut renderer, &scene, &assets)?;
    assert_eq!(renderer.take_uploads().count(), 1);
    Ok(([before, after], released))
}

#[test]
fn a_triangle_past_the_vertices_is_left_out() {
    let mut model = crate::primitives::cuboid();
    let cells = |model: &Model| {
        let (mut cells, root) = (Cells::new(), Affine3A::from_scale(Vec3::splat(8.)));
        model_cells(
            &mut cells,
            model,
            root,
            Vec3::splat(-16.),
            1.,
            Retained::default(),
        );
        cells
    };
    let whole = cells(&model);
    let amper_assets::Indices::U16(indices) = &mut model.meshes[0].primitives[0].indices else {
        unreachable!()
    };
    indices.extend([0, 1, u16::MAX]);
    assert!(!whole.is_empty());
    assert_eq!(cells(&model), whole);
}

#[test]
fn a_half_uploaded_model_keeps_its_colours_and_holes_while_lighting_is_on()
-> Result<(), amper_client_core::Error> {
    let ([before, after], released) = half_uploaded(crate::Preset::High, true)?;
    assert!(!released && before == after);
    // The faces with holes let light through, the others are green.
    let solid = after.iter().filter(|value| value[0] != 0);
    assert!(solid.clone().count() > 0);
    for [color, _] in solid {
        let [red, green, ..] = color.to_le_bytes();
        assert!(green > 2 * red, "{color:x}");
    }
    Ok(())
}

#[test]
fn the_first_texture_goes_early_without_lighting() -> Result<(), amper_client_core::Error> {
    use crate::Preset;
    // The mobile preset has no real-time lighting, whatever the scene asks for.
    for (preset, volume) in [(Preset::High, false), (Preset::Mobile, true)] {
        let (_, released) = half_uploaded(preset, volume)?;
        assert!(released, "{preset:?}");
    }
    Ok(())
}
