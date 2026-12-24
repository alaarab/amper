//! Forward box projection. Screen tiles per camera, including previews.
use crate::{Preset, Scene};
use glam::{Mat4, Quat, Vec3, Vec4};

/// A world-space stamp aimed along local -Z.
/// Colors are linear. Omit a channel to leave the receiver's value intact.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Decal {
    /// Centre of the projection box in world space.
    pub center: Vec3,
    /// Orientation taking the local negative Z projection direction into world space.
    pub rotation: Quat,
    /// Half the box dimensions along its local axes in world units.
    pub half_size: Vec3,
    /// One-based array layers. Zero leaves that map unbound.
    pub albedo_map: u16,
    /// One-based projector normal layer, or zero for none.
    pub normal_map: u16,
    /// One-based occlusion, roughness and metallic texture layer, or zero for none.
    pub orm_map: u16,
    /// One-based emission texture layer, or zero for none.
    pub emission_map: u16,
    /// RGBA multiplier applied to the stamp, white by default.
    pub modulate: Vec4,
    /// Blend weight for the diffuse channel, with 1 applying the full stamp.
    pub albedo_mix: f32,
    /// Multiplier for projected emission.
    pub emission_energy: f32,
    /// Distance from the camera to the receiving surface in world units where fading starts.
    pub distance_begin: f32,
    /// Length of the distance fade in world units. Nonpositive values disable it.
    pub distance_length: f32,
    /// Fade at the upper projection boundary, zero for a hard edge.
    pub upper_fade: f32,
    /// Fade at the lower projection boundary, zero for a hard edge.
    pub lower_fade: f32,
    /// Optional linear diffuse colour projected onto receivers.
    pub albedo: Option<Vec3>,
    /// Normal in projector space, with +Z pointing out.
    pub normal: Option<Vec3>,
    /// Optional surface roughness from 0 (smooth) to 1 (rough).
    pub roughness: Option<f32>,
    /// Optional linear colour added as emitted light.
    pub emissive: Option<Vec3>,
    /// Overall coverage from 0 (invisible) to 1 (full).
    pub opacity: f32,
    /// Cosines at zero and full coverage.
    pub fade: [f32; 2],
    /// Receiver bits that must overlap the mesh’s decal mask.
    pub mask: u8,
    /// Higher values paint over lower ones, with later submissions winning ties.
    pub order: i32,
}

impl Default for Decal {
    fn default() -> Self {
        Self {
            center: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            half_size: Vec3::splat(0.5),
            albedo_map: 0,
            normal_map: 0,
            orm_map: 0,
            emission_map: 0,
            modulate: Vec4::ONE,
            albedo_mix: 1.,
            emission_energy: 1.,
            distance_begin: 0.,
            distance_length: 0.,
            upper_fade: 0.,
            lower_fade: 0.,
            albedo: None,
            normal: None,
            roughness: None,
            emissive: None,
            opacity: 1.0,
            fade: [0.1, 0.5],
            mask: 255,
            order: 0,
        }
    }
}

impl Decal {
    /// Place a unit stamp with an editor entity's world transform.
    /// Absolute scale gives the full dimensions of the projection box.
    #[must_use]
    pub fn placed(mut self, translation: Vec3, rotation: Quat, scale: Vec3) -> Self {
        self.center = translation;
        self.rotation = rotation;
        self.half_size = scale.abs() * 0.5;
        self
    }
}

impl Scene {
    /// Override a static mesh by its index in StaticWorldDesc after selecting the world.
    pub fn set_world_decal_mask(&mut self, index: usize, mask: u8) {
        self.world_decal_masks.insert(index, mask);
    }
    /// Submit once per frame. Higher orders and later submissions paint on top.
    pub fn decal(&mut self, decal: Decal) {
        self.decals.push(decal);
    }

    /// Applies to subsequent dynamic submissions, including attachments, until changed or cleared.
    pub fn set_decal_receive_mask(&mut self, mask: u8) {
        self.decal_mask = mask;
    }
}

use amper_assets::{Texture, TextureUsage};
use amper_client_core::Error;
use wgpu as w;

impl crate::RenderSetup {
    /// Register equally sized PNG or KTX2 layers before creating the renderer.
    pub fn decal_layer(
        &mut self,
        name: &str,
        usage: TextureUsage,
        bytes: &[u8],
    ) -> Result<u16, Error> {
        let mut image = Texture::from_bytes(name.into(), usage, bytes)?.to_rgba8_full()?;
        let m = &image.mips[0];
        if self.decal_layers.len() >= 256
            || self
                .decal_layers
                .first()
                .is_some_and(|t| (t.mips[0].width, t.mips[0].height) != (m.width, m.height))
        {
            return Err("decal array requires equal dimensions and at most 256 layers".into());
        }
        image.generate_mips();
        // Decode before hardware interpolation. A single linear array also works on
        // WebGL2, which cannot reinterpret individual layers through sRGB views.
        if usage == TextureUsage::Color {
            let lut: [u8; 256] = std::array::from_fn(|i| {
                let c = i as f32 / 255.;
                let linear = if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                };
                (linear * 255.).round() as u8
            });
            for mip in &mut image.mips {
                for pixel in mip.bytes.as_chunks_mut::<4>().0 {
                    for channel in &mut pixel[..3] {
                        *channel = lut[*channel as usize];
                    }
                }
            }
            image.format = amper_assets::TextureFormat::Rgba8;
        }
        self.decal_layers.push(image);
        Ok(self.decal_layers.len() as u16)
    }
    /// Texture payload including mips and the WebGL2 array padding layer.
    pub fn decal_atlas_bytes(&self) -> usize {
        let bytes = self
            .decal_layers
            .iter()
            .flat_map(|t| &t.mips)
            .map(|m| m.bytes.len())
            .sum::<usize>()
            .max(4);
        if cfg!(all(target_arch = "wasm32", feature = "webgl2")) && self.decal_layers.len() < 2 {
            bytes * 2
        } else {
            bytes
        }
    }
    pub(crate) fn decal_view(&self, gpu: &crate::GpuCx<'_>) -> Result<w::TextureView, Error> {
        let first = self.decal_layers.first();
        let size = first.map_or((1, 1), |t| (t.mips[0].width, t.mips[0].height));
        let max = gpu.device.limits().max_texture_dimension_2d;
        if size.0.max(size.1) > max {
            return Err(format!(
                "decal layers are {}x{}, device limit is {max}",
                size.0, size.1
            )
            .into());
        }
        // GLES selects TEXTURE_2D for a single layer. The shader always
        // samples a sampler2DArray, including for a single authored mark.
        let minimum = if gpu.device.adapter_info().backend == w::Backend::Gl {
            2
        } else {
            1
        };
        let layers = self.decal_layers.len().max(minimum) as u32;
        if layers > gpu.device.limits().max_texture_array_layers {
            return Err("decal atlas exceeds the device array layer limit".into());
        }
        let atlas = gpu.device.create_texture(&w::TextureDescriptor {
            label: Some("decal atlas"),
            size: w::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: layers,
            },
            dimension: w::TextureDimension::D2,
            format: w::TextureFormat::Rgba8Unorm,
            mip_level_count: first.map_or(1, |t| t.mips.len() as u32),
            sample_count: 1,
            usage: w::TextureUsages::TEXTURE_BINDING | w::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for (layer, image) in self.decal_layers.iter().enumerate() {
            for (level, mip) in image.mips.iter().enumerate() {
                gpu.queue.write_texture(
                    w::TexelCopyTextureInfo {
                        mip_level: level as u32,
                        origin: w::Origin3d {
                            x: 0,
                            y: 0,
                            z: layer as u32,
                        },
                        ..atlas.as_image_copy()
                    },
                    &mip.bytes,
                    w::TexelCopyBufferLayout {
                        bytes_per_row: Some(mip.width * 4),
                        ..Default::default()
                    },
                    w::Extent3d {
                        width: mip.width,
                        height: mip.height,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        Ok(atlas.create_view(&w::TextureViewDescriptor {
            dimension: Some(w::TextureViewDimension::D2Array),
            ..Default::default()
        }))
    }
}

impl Preset {
    /// Maximum decals retained for one view, capped at eight on WebGL2.
    pub const fn decal_budget(self) -> usize {
        if cfg!(all(target_arch = "wasm32", feature = "webgl2")) {
            return 8;
        }
        match self {
            Self::Mobile => 64,
            Self::Medium => 256,
            Self::High => 1024,
        }
    }
}

// Each row is ten RGBA32F texels. Tile rows precede projector rows.
const TILES: usize = 16 * 9;
pub(crate) struct Grid {
    pub view: w::TextureView,
    pub usages: Vec<TextureUsage>,
    /// The decal table and graph parameters the texture holds. What has not changed since the
    /// last frame is not written again.
    data: Vec<[f32; 40]>,
    values: Vec<[f32; 4]>,
    /// The table before `data`, kept for its allocation.
    previous: Vec<[f32; 40]>,
    selected: Vec<usize>,
}
impl Grid {
    /// Allocates the tiled decal lookup texture for the given layer usages.
    pub fn new(device: &w::Device, usages: Vec<TextureUsage>) -> Self {
        Self {
            view: Self::texture(device, 10, (TILES + Preset::High.decal_budget()) as u32),
            usages,
            data: Vec::new(),
            values: Vec::new(),
            previous: Vec::new(),
            selected: Vec::new(),
        }
    }

    fn texture(device: &w::Device, width: u32, height: u32) -> w::TextureView {
        device
            .create_texture(&w::TextureDescriptor {
                label: Some("decal grid and graph parameters"),
                size: w::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                dimension: w::TextureDimension::D2,
                format: w::TextureFormat::Rgba32Float,
                mip_level_count: 1,
                sample_count: 1,
                usage: w::TextureUsages::TEXTURE_BINDING | w::TextureUsages::COPY_DST,
                view_formats: &[],
            })
            .create_view(&Default::default())
    }

    // Columns 0..10 stay reserved for decals. Share the RGBA32F binding so
    // graphs keep all four map slots on WebGL2. Grow before uploading decals.
    /// Uploads graph parameter vectors beside the decal columns and reports whether the
    /// texture grew.
    /// # Errors
    /// Fails when the combined texture would exceed the device size limit.
    pub fn upload_parameters(
        &mut self,
        gpu: &crate::GpuCx<'_>,
        values: &[[f32; 4]],
    ) -> Result<bool, Error> {
        let count = values.len() as u32;
        if count == 0 {
            return Ok(false);
        }
        let size = self.view.texture().size();
        let mut width = size.width - 10;
        let resize = count > width * size.height;
        if resize {
            let limit = gpu.device.limits().max_texture_dimension_2d;
            width = count
                .div_ceil(size.height)
                .next_power_of_two()
                .min(limit - 10);
            let height = size.height.max(count.div_ceil(width));
            if height > limit {
                return Err("Graph parameters exceed the device texture size".into());
            }
            self.view = Self::texture(gpu.device, width + 10, height);
            self.data.clear();
        } else if self.values == values {
            return Ok(false);
        }
        self.values.clear();
        self.values.extend_from_slice(values);
        let rows = count / width;
        for (y, w, h) in [(0, width, rows), (rows, count % width, 1)] {
            if w == 0 || h == 0 {
                continue;
            }
            let mut dst = self.view.texture().as_image_copy();
            dst.origin = w::Origin3d { x: 10, y, z: 0 };
            gpu.queue.write_texture(
                dst,
                bytemuck::cast_slice(&values[(y * width) as usize..]),
                w::TexelCopyBufferLayout {
                    bytes_per_row: Some(w * 16),
                    ..Default::default()
                },
                w::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
        }
        Ok(resize)
    }

    /// Projects selected stamps into screen tiles and writes their lookup data for this view.
    /// Reports whether the texture had to change.
    pub fn upload(
        &mut self,
        queue: &w::Queue,
        decals: &[Decal],
        clip: Mat4,
        preset: Preset,
        eye: Vec3,
    ) -> bool {
        if decals.is_empty() {
            return false;
        }
        std::mem::swap(&mut self.data, &mut self.previous);
        pack(
            &mut self.data,
            &mut self.selected,
            decals,
            clip,
            preset,
            eye,
            &self.usages,
        );
        if self.data == self.previous {
            return false;
        }
        queue.write_texture(
            self.view.texture().as_image_copy(),
            bytemuck::cast_slice(self.data.as_flattened()),
            w::TexelCopyBufferLayout {
                bytes_per_row: Some(160),
                ..Default::default()
            },
            w::Extent3d {
                width: 10,
                height: self.data.len() as u32,
                depth_or_array_layers: 1,
            },
        );
        true
    }
}
fn pack(
    data: &mut Vec<[f32; 40]>,
    selected: &mut Vec<usize>,
    decals: &[Decal],
    clip: Mat4,
    preset: Preset,
    eye: Vec3,
    usages: &[TextureUsage],
) {
    data.clear();
    data.resize(TILES, [0.; 40]);
    let [x, y, z, w] = clip.transpose().to_cols_array_2d().map(Vec4::from);
    selected.clear();
    selected.extend((0..decals.len()).filter(|&i| {
        let d = &decals[i];
        let valid =
            |layer: u16, kind| layer == 0 || usages.get(usize::from(layer - 1)) == Some(&kind);
        valid(d.albedo_map, TextureUsage::Color)
            && valid(d.emission_map, TextureUsage::Color)
            && valid(d.normal_map, TextureUsage::Normal)
            && valid(d.orm_map, TextureUsage::Data)
            && ((d.albedo_mix > 0. && (d.albedo.is_some() || d.albedo_map != 0))
                || (d.emission_energy > 0. && (d.emissive.is_some() || d.emission_map != 0))
                || (!cfg!(all(target_arch = "wasm32", feature = "webgl2"))
                    && (d.normal_map != 0
                        || d.orm_map != 0
                        || d.normal.is_some()
                        || d.roughness.is_some())))
            && d.albedo.is_none_or(Vec3::is_finite)
            && d.normal.is_none_or(Vec3::is_finite)
            && d.emissive.is_none_or(Vec3::is_finite)
            && d.roughness.is_none_or(f32::is_finite)
            && d.mask != 0
            && d.opacity > 0.
            && d.opacity.is_finite()
            && d.modulate.is_finite()
            && d.modulate.w > 0.
            && d.distance_begin.is_finite()
            && d.distance_length.is_finite()
            && d.upper_fade.is_finite()
            && d.lower_fade.is_finite()
            && d.albedo_mix.is_finite()
            && d.emission_energy.is_finite()
            && d.fade.iter().all(|v| v.is_finite())
            && d.rotation.is_normalized()
            && d.half_size.is_finite()
            && d.half_size.min_element() > 0.
            && d.center.is_finite()
            && d.fade[0] <= d.fade[1]
            && (d.distance_length <= 0. || {
                let outside = (d.rotation.conjugate() * (eye - d.center)).abs() - d.half_size;
                outside.max(Vec3::ZERO).length() < d.distance_begin + d.distance_length
            })
            && [w + x, w - x, w + y, w - y, z, w - z].iter().all(|p| {
                p.dot(d.center.extend(1.))
                    >= -(d.rotation.conjugate() * p.truncate())
                        .abs()
                        .dot(d.half_size)
            })
    }));
    let key = |&i: &usize| std::cmp::Reverse((decals[i].order, i));
    if selected.len() > preset.decal_budget() {
        selected.select_nth_unstable_by_key(preset.decal_budget(), key);
        selected.truncate(preset.decal_budget());
    }
    selected.sort_unstable_by_key(key);
    // Insert strongest first, then visit in reverse in the shader.
    for &i in selected.iter() {
        let d = &decals[i];
        let mut lo = glam::Vec2::ONE;
        let mut hi = glam::Vec2::ZERO;
        for i in 0..8 {
            let corner = Vec3::from_array(std::array::from_fn(|k| {
                if i & (1 << k) == 0 { -1. } else { 1. }
            }));
            let c = clip * (d.center + d.rotation * (corner * d.half_size)).extend(1.);
            if c.w <= 0. {
                lo = glam::Vec2::ZERO;
                hi = glam::Vec2::ONE;
                break;
            }
            let uv = c.truncate().truncate() / c.w * glam::vec2(0.5, -0.5) + glam::Vec2::splat(0.5);
            lo = lo.min(uv);
            hi = hi.max(uv);
        }
        let row = data.len() as f32;
        for y in (lo.y * 9.) as usize..=(hi.y * 9.).min(8.) as usize {
            for x in (lo.x * 16.) as usize..=(hi.x * 16.).min(15.) as usize {
                let tile = &mut data[y * 16 + x];
                if tile[0] < 39. {
                    tile[0] += 1.;
                    tile[tile[0] as usize] = row;
                }
            }
        }
        let axes = Vec3::AXES.map(|a| {
            let r = d.rotation * a / a.dot(d.half_size);
            r.extend(-r.dot(d.center))
        });
        let channel = |v: Option<Vec3>, map: u16| {
            v.unwrap_or(Vec3::ONE)
                .extend(f32::from(v.is_some() || map != 0))
        };
        let fields = [
            axes[0],
            axes[1],
            axes[2],
            channel(d.albedo, d.albedo_map),
            channel(d.emissive, d.emission_map),
            d.normal
                .unwrap_or(Vec3::Z)
                .extend(d.roughness.map_or(-1., |r| r.clamp(0., 1.))),
            Vec4::new(
                (d.opacity * d.modulate.w).clamp(0., 1.),
                d.fade[0],
                d.fade[1],
                d.mask.into(),
            ),
            Vec4::new(
                d.albedo_map.into(),
                d.normal_map.into(),
                d.orm_map.into(),
                d.emission_map.into(),
            ),
            Vec4::new(
                d.distance_begin,
                d.distance_length,
                d.upper_fade,
                d.lower_fade,
            ),
            d.modulate.truncate().extend(d.albedo_mix.clamp(0., 1.)),
        ];
        let mut record = [0.; 40];
        record.copy_from_slice(bytemuck::cast_slice(&fields));
        for v in &mut record[16..19] {
            *v *= d.emission_energy.max(0.);
        }
        data.push(record);
    }
}

#[test]
fn tile_priority_and_culling() {
    let mut stamps = vec![
        Decal {
            albedo: Some(Vec3::ONE),
            ..Default::default()
        };
        1024
    ];
    stamps[0].order = 10;
    stamps[0].opacity = 0.25;
    stamps.push(Decal {
        center: Vec3::X * 3.,
        albedo: Some(Vec3::ONE),
        order: 11,
        ..Default::default()
    });
    let mut data = Vec::new();
    pack(
        &mut data,
        &mut Vec::new(),
        &stamps,
        Mat4::IDENTITY,
        Preset::High,
        Vec3::ZERO,
        &[],
    );
    assert_eq!(data.len(), TILES + 1024);
    assert_eq!(data[0][0], 0.);
    assert_eq!(data[72][0], 39.);
    assert_eq!(data[TILES][24], 0.25);
}

#[test]
fn decal_mip_budget() {
    let mut setup = crate::RenderSetup::default();
    let layer = setup
        .decal_layer(
            "sign",
            TextureUsage::Color,
            include_bytes!("../../../examples/assets/decals/sign.png"),
        )
        .unwrap();
    assert_eq!(layer, 1);
    assert_eq!(setup.decal_atlas_bytes(), 349524);
}

#[test]
fn invisible_decals_do_not_displace_visible_ones() {
    let mut data = Vec::new();
    let mut stamps = vec![Decal {
        albedo: Some(Vec3::ONE),
        ..Default::default()
    }];
    for _ in 0..1024 {
        stamps.push(Decal {
            albedo: Some(Vec3::ONE),
            modulate: Vec4::ZERO,
            ..Default::default()
        });
        stamps.push(Decal {
            albedo: Some(Vec3::ONE),
            distance_begin: 1.,
            distance_length: 1.,
            ..Default::default()
        });
    }
    pack(
        &mut data,
        &mut vec![],
        &stamps,
        Mat4::IDENTITY,
        Preset::High,
        Vec3::Z * 4.,
        &[],
    );
    assert_eq!(data.len(), TILES + 1);
}

#[test]
fn reject_stale_decal_maps() {
    let mut data = Vec::new();
    for stamp in [
        Decal {
            albedo_map: 2,
            ..Default::default()
        },
        Decal {
            emission_map: 2,
            ..Default::default()
        },
        Decal {
            normal_map: 1,
            ..Default::default()
        },
        Decal {
            orm_map: 1,
            ..Default::default()
        },
    ] {
        pack(
            &mut data,
            &mut vec![],
            &[stamp],
            Mat4::IDENTITY,
            Preset::High,
            Vec3::ZERO,
            &[TextureUsage::Color],
        );
        assert_eq!(data.len(), TILES);
    }
}

#[test]
fn decal_png_and_ktx_share_array() -> Result<(), Error> {
    let png = include_bytes!("../../../examples/assets/decals/orm.png");
    let image = Texture::from_png("orm".into(), TextureUsage::Data, png)?;
    let encode = |size| amper_assets::encode_texture(&image, size, &amper_assets::RustBlockEncoder);
    let mut setup = crate::RenderSetup::default();
    assert_eq!(setup.decal_layer("raw", TextureUsage::Data, png)?, 1);
    assert_eq!(
        setup.decal_layer("compressed", TextureUsage::Data, &encode(256)?)?,
        2
    );
    assert!(
        setup
            .decal_layer("small", TextureUsage::Data, &encode(128)?)
            .is_err()
    );
    assert_eq!(setup.decal_atlas_bytes(), 699048);
    Ok(())
}
