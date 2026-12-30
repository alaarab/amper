//! Scene sky, evaluated in linear light. +Y is up, noon is overhead.
use crate::Preset;
use glam::Vec3;
use half::f16;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Source of the background and sky illumination, evaluated in linear RGB.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum Sky {
    /// Interpolate sky and ground colours and add a sun disc.
    Procedural {
        /// Colour directly overhead.
        zenith: Vec3,
        /// Colour where the sky meets the ground.
        horizon: Vec3,
        /// Colour below the horizon.
        ground: Vec3,
        /// Sun disc angular radius from 0.01 to 45 degrees.
        radius_degrees: f32,
    },
    /// Simulate atmospheric scattering using two density multipliers.
    Physical {
        /// Molecular scattering strength from 0 to 20.
        rayleigh: f32,
        /// Aerosol scattering strength from 0 to 20.
        mie: f32,
    },
    /// Sample an equirectangular environment image.
    Panorama {
        /// Asset path to a 2:1 Radiance HDR image up to 8192 by 4096 pixels.
        path: String,
    },
}
/// Optional scene sidecar. Without a clock, follow the submitted directional light.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkyAsset {
    /// Background model to resolve into a renderable source.
    pub sky: Sky,
    /// Optional hour on a 24-hour cycle, with noon overhead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hour: Option<u8>,
}
impl SkyAsset {
    /// When an hour is set, rotates the light toward the sun and attenuates its colour below
    /// the horizon.
    pub fn apply_hour(&self, light: &mut crate::DirectionalLight) {
        if let Some(hour) = self.hour {
            light.direction = sun(hour.into());
            light.color *= ((light.direction.y + 0.12) * 7.).clamp(0., 1.);
        }
    }
}
impl Default for Sky {
    fn default() -> Self {
        Self::Physical {
            rayleigh: 1.,
            mie: 1.,
        }
    }
}
impl Sky {
    /// Creates a blue procedural sky with a two-degree sun radius.
    pub fn gradient() -> Self {
        Self::Procedural {
            zenith: Vec3::new(0.05, 0.18, 0.55),
            horizon: Vec3::new(0.84, 0.9, 1.),
            ground: Vec3::new(0.12, 0.09, 0.08),
            radius_degrees: 2.,
        }
    }
    /// Resolve an asset path through the caller's asset root or pack.
    pub fn load(
        self,
        read: impl FnOnce(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Source, String> {
        let pixels = match &self {
            Self::Panorama { path } => {
                use image::ImageDecoder;
                let data = read(path)?;
                let decoder = image::codecs::hdr::HdrDecoder::new(std::io::Cursor::new(data))
                    .map_err(|e| e.to_string())?;
                let (w, h) = decoder.dimensions();
                if h == 0 || h > 4096 || w != 2 * h {
                    return Err("expected a 2:1 Radiance HDR up to 8192x4096".into());
                }
                let img = image::DynamicImage::from_decoder(decoder)
                    .map_err(|e| e.to_string())?
                    .into_rgb32f();
                if img.as_raw().iter().any(|v| !v.is_finite() || *v > 65504.) {
                    return Err("HDR exceeds RGBA16F range".into());
                }
                Some(Arc::new(img))
            }
            Self::Physical { rayleigh, mie }
                if [rayleigh, mie].iter().all(|v| (0.0..=20.).contains(*v)) =>
            {
                None
            }
            Self::Procedural {
                zenith,
                horizon,
                ground,
                radius_degrees,
            } if (0.01..=45.).contains(radius_degrees)
                && [zenith, horizon, ground].iter().all(|v| {
                    v.is_finite() && v.min_element() >= 0. && v.max_element() < 65000.
                }) =>
            {
                None
            }
            _ => return Err("invalid sky parameters".into()),
        };
        Ok(Source { sky: self, pixels })
    }
}
/// Validated sky model with shared decoded pixels for panorama backgrounds.
#[derive(Clone, Debug)]
pub struct Source {
    sky: Sky,
    pixels: Option<Arc<image::Rgb32FImage>>,
}
/// Unit vector toward the sun at a fractional hour on a repeating 24-hour cycle.
pub fn sun(hour: f32) -> Vec3 {
    let (x, y) = ((12. - hour) * std::f32::consts::PI / 12.).sin_cos();
    Vec3::new(x, y, 0.)
}
fn panorama(img: &image::Rgb32FImage, d: Vec3) -> Vec3 {
    let (w, h) = (img.width() as i32, img.height() as i32);
    let u = (0.5 + d.x.atan2(-d.z) / std::f32::consts::TAU) * w as f32 - 0.5;
    let v = d.y.clamp(-1., 1.).acos() / std::f32::consts::PI * h as f32 - 0.5;
    let x = u.floor() as i32;
    let y = v.floor() as i32;
    let p = |i: i32, j: i32| {
        Vec3::from(
            img.get_pixel(i.rem_euclid(w) as u32, j.clamp(0, h - 1) as u32)
                .0,
        )
    };
    let row = |j| p(x, j).lerp(p(x + 1, j), u - u.floor());
    row(y).lerp(row(y + 1), v - v.floor())
}

// Optical mass along a curved atmosphere, capped at grazing incidence.
fn mass(y: f32) -> f32 {
    (y.max(0.).powi(2) + 0.0016).sqrt().recip()
}
// Share of the light the air takes out along each elevation, for a sky of this density.
fn optical_table(beta: Vec3) -> impl Iterator<Item = Vec3> {
    (0..=256).map(move |i| Vec3::ONE - (-beta * mass(i as f32 / 256.)).exp())
}
struct Model {
    source: Source,
    sun: Vec3,
    light: Vec3,
    energy: Vec3,
    beta: Vec3,
    lut: Vec<Vec3>,
}
impl Model {
    fn new(source: Source, sun: Vec3, analytic: bool) -> Self {
        // Vertical optical depth (dimensionless). Earth Rayleigh extinction
        // ~[5.8, 13.1, 30.6] per 1000 km times 8 km. Aerosols have a
        // much shorter scale height (~1.2 km at 0.005/km).
        let beta = if let Sky::Physical { rayleigh, mie } = source.sky {
            Vec3::new(0.045, 0.105, 0.245) * rayleigh + Vec3::splat(0.006 * mie)
        } else {
            Vec3::ZERO
        };
        let light = (-beta * mass(sun.y)).exp() * ((sun.y + 0.14) * 7.).clamp(0., 1.);
        let lut = if analytic || beta == Vec3::ZERO {
            vec![]
        } else {
            optical_table(beta).collect()
        };
        Self {
            source,
            sun,
            light,
            energy: Vec3::ONE,
            beta,
            lut,
        }
    }
    fn illuminate(mut self, energy: Vec3) -> Self {
        self.energy = energy;
        self.light = match self.source.sky {
            Sky::Procedural { .. } => energy * ((self.sun.y + 0.14) * 7.).clamp(0.01, 1.),
            _ => self.light * energy,
        };
        self
    }
    fn sample(&self, d: Vec3) -> Vec3 {
        if let Some(img) = &self.source.pixels {
            return panorama(img, d);
        }
        let mu = d.dot(self.sun).clamp(-1., 1.);
        let y = d.y.max(0.);
        match self.source.sky {
            Sky::Procedural {
                zenith,
                horizon,
                ground,
                ..
            } => {
                self.light
                    * horizon.lerp(
                        if d.y < 0. { ground } else { zenith },
                        d.y.abs().min(1.).sqrt(),
                    )
            }
            Sky::Physical { rayleigh, mie } => {
                let scatter = if self.lut.is_empty() {
                    Vec3::ONE - (-self.beta * mass(y)).exp()
                } else {
                    let t = y.min(1.) * 256.;
                    let i = (t as usize).min(255);
                    self.lut[i].lerp(self.lut[i + 1], t - i as f32)
                };
                let r = Vec3::new(0.045, 0.105, 0.245) * rayleigh * 0.75 * (1. + mu * mu);
                let g = 0.76;
                let m = 0.006 * mie * (1. - g * g) / (1. + g * g - 2. * g * mu).powf(1.5);
                let night = Vec3::new(0.002, 0.004, 0.015);
                let air = night
                    + self.light * scatter * (r + Vec3::splat(m))
                        / self.beta.max(Vec3::splat(1e-6))
                        * 1.35;
                let ground = night * 0.4 + self.light * Vec3::new(0.075, 0.058, 0.047);
                air.lerp(ground, (-d.y * 6.).clamp(0., 1.))
            }
            Sky::Panorama { .. } => unreachable!(),
        }
    }
}
fn direction(face: usize, x: f32, y: f32) -> Vec3 {
    let v = match face {
        0 => [1., -y, -x],
        1 => [-1., -y, x],
        2 => [x, 1., y],
        3 => [x, -1., -y],
        4 => [x, -y, 1.],
        _ => [-x, -y, -1.],
    };
    Vec3::from(v).normalize()
}
fn resolution(p: Preset, gl: bool) -> usize {
    if gl {
        16
    } else {
        match p {
            Preset::High => 64,
            Preset::Medium => 32,
            Preset::Mobile => 16,
        }
    }
}
struct Bake {
    model: Model,
    size: usize,
    face: usize,
    rgba: Vec<u16>,
    sh: [Vec3; 9],
    weight: f32,
}
impl Bake {
    fn new(model: Model, size: usize) -> Self {
        Self {
            model,
            size,
            face: 0,
            rgba: vec![0; 8 * (4 * size * size - 1)],
            sh: [Vec3::ZERO; 9],
            weight: 0.,
        }
    }
    // GGX importance sampling with a deterministic Hammersley sequence.
    fn filtered(&self, n: Vec3, rough: f32) -> Vec3 {
        let (t, b) = n.any_orthonormal_pair();
        let mut sum = Vec3::ZERO;
        let mut weight = 0.;
        for i in 0..16u32 {
            let u = i.reverse_bits() as f32 / 4294967296.;
            let (s, c) = (i as f32 * std::f32::consts::TAU / 16.).sin_cos();
            let h = (n + (t * c + b * s) * rough * rough * (u / (1. - u)).sqrt()).normalize();
            let l = 2. * n.dot(h) * h - n;
            let w = n.dot(l).max(0.);
            sum += self.model.sample(l) * w;
            weight += w;
        }
        sum / weight
    }
    // Convolve the solar cap separately. A point sample can miss the disk
    // completely. Chord length retains precision even for a 0.01 degree sun.
    fn disk(&self, d: Vec3, rough: f32, size: usize) -> Vec3 {
        let (radius, power) = match self.model.source.sky {
            Sky::Panorama { .. } => return Vec3::ZERO,
            Sky::Physical { .. } => ((0.0007_f32).sqrt(), 10.),
            Sky::Procedural { radius_degrees, .. } => {
                (2. * (radius_degrees.to_radians() * 0.5).sin(), 8.)
            }
        };
        let sun = self.model.sun;
        let visible = (0.5 + 0.5 * sun.y / radius).clamp(0., 1.);
        let area = radius * radius;
        // A normalized spherical Gaussian covers at least one texel even
        // on cube edges. Broaden its footprint with the GGX slope.
        let width2 = area + (1.2 / size as f32).powi(2) + rough.powi(4);
        let integral = width2 * (1. - (-4. / width2).exp());
        let coverage = area / integral * (-d.distance_squared(sun) / width2).exp();
        self.model.light * (power * visible * coverage)
    }
    fn base(&self, d: Vec3, u: f32, v: f32) -> Vec3 {
        if self.model.source.pixels.is_none() {
            return self.model.sample(d) + self.disk(d, 0., self.size);
        }
        let n = self.size as f32;
        let samples = 4;
        let mut sum = Vec3::ZERO;
        for i in 0..samples {
            for j in 0..samples {
                let offset = |k| ((2. * k as f32 + 1.) / samples as f32 - 1.) / n;
                sum += self
                    .model
                    .sample(direction(self.face, u + offset(i), v + offset(j)));
            }
        }
        sum / (samples * samples) as f32
    }
    fn step(&mut self) {
        let mut offset = 0;
        for level in 0..=self.size.ilog2() {
            let size = self.size >> level;
            for j in 0..size {
                for i in 0..size {
                    let coord = |k| (2. * k as f32 + 1.) / size as f32 - 1.;
                    let (u, v) = (coord(i), coord(j));
                    let d = direction(self.face, u, v);
                    let col = if level == 0 {
                        let c = self.base(d, u, v);
                        let w = (1. + u * u + v * v).powf(-1.5);
                        self.weight += w;
                        let Vec3 { x, y, z } = d;
                        // Inverse basis norms times the Lambert kernel (1, 2/3, 1/4).
                        for (a, k) in self.sh.iter_mut().zip([
                            1.,
                            2. * y,
                            2. * z,
                            2. * x,
                            3.75 * x * y,
                            3.75 * y * z,
                            0.3125 * (3. * z * z - 1.),
                            3.75 * x * z,
                            0.9375 * (x * x - y * y),
                        ]) {
                            *a += c * (w * k)
                        }
                        c
                    } else {
                        let rough = level as f32 / self.size.ilog2() as f32;
                        self.filtered(d, rough) + self.disk(d, rough, size)
                    };
                    let start = 4 * (offset + (self.face * size + j) * size + i);
                    self.rgba[start..start + 4].copy_from_slice(
                        &col.extend(1.)
                            .to_array()
                            .map(|c| f16::from_f32(c.min(65504.)).to_bits()),
                    );
                }
            }
            offset += 6 * size * size;
        }
        self.face += 1;
        if self.face == 6 {
            for c in &mut self.sh {
                *c /= self.weight
            }
        }
    }
}

use crate::{
    GpuCx,
    geometry::{entry, uniform, view_entry},
    pipeline_stats::PipelineCtx,
};
use wgpu::*;

impl crate::Scene {
    /// Set before rendering each frame. Direction follows the primary light.
    pub fn set_sky(&mut self, source: &Source) {
        self.sky = Some(source.clone());
        self.sky_reflections_only = false;
    }

    /// Give surfaces something to mirror without changing the picture otherwise. The sky is not
    /// drawn and the frame keeps its own ambient light. Set before rendering each frame.
    /// Extra views opened with their own target treat it like [`Self::set_sky`].
    pub fn set_reflection_sky(&mut self, source: &Source) {
        self.set_sky(source);
        self.sky_reflections_only = true;
    }
}
pub(crate) fn cube(gpu: &GpuCx<'_>, preset: Preset) -> TextureView {
    let n = resolution(preset, gpu.device.adapter_info().backend == Backend::Gl) as u32;
    gpu.device
        .create_texture(&TextureDescriptor {
            label: Some("sky radiance"),
            size: Extent3d {
                width: n,
                height: n,
                depth_or_array_layers: 6,
            },
            mip_level_count: n.ilog2() + 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba16Float,
            usage: TextureUsages::TEXTURE_BINDING
                | TextureUsages::COPY_DST
                | TextureUsages::COPY_SRC,
            view_formats: &[],
        })
        .create_view(&TextureViewDescriptor {
            dimension: Some(TextureViewDimension::Cube),
            ..Default::default()
        })
}

/// Materials bind one sky cube. A view with its own sky copies that in before it draws.
pub(crate) fn copy_cube(encoder: &mut CommandEncoder, from: &TextureView, to: &TextureView) {
    let (from, to) = (from.texture(), to.texture());
    for mip_level in 0..from.mip_level_count() {
        let level = |texture| TexelCopyTextureInfo {
            mip_level,
            ..Texture::as_image_copy(texture)
        };
        let edge = from.width() >> mip_level;
        encoder.copy_texture_to_texture(
            level(from),
            level(to),
            Extent3d {
                width: edge,
                height: edge,
                depth_or_array_layers: 6,
            },
        );
    }
}
// Average linear radiance before decimation. Nearest point decimation can lose a
// one-pixel HDR emitter even when it supplies most of the illumination.
fn reduce(img: &image::Rgb32FImage, limit: u32) -> image::Rgb32FImage {
    let w = limit.min(img.width());
    let h = w / 2;
    image::Rgb32FImage::from_fn(w, h, |x, y| {
        let mut sum = Vec3::ZERO;
        let mut count = 0;
        for j in y * img.height() / h..(y + 1) * img.height() / h {
            for i in x * img.width() / w..(x + 1) * img.width() / w {
                sum += Vec3::from(img.get_pixel(i, j).0);
                count += 1;
            }
        }
        image::Rgb((sum / count as f32).to_array())
    })
}

/// A panorama as the views draw and bake it.
pub(crate) struct Panorama {
    map: TextureView,
    /// A smaller image the bake samples.
    lit: Arc<image::Rgb32FImage>,
}

impl Panorama {
    /// Prepares an image for a radiance cube with faces of `size` pixels.
    fn new(gpu: &GpuCx<'_>, img: &Arc<image::Rgb32FImage>, size: u32) -> Self {
        let fit = |limit: u32| {
            if img.width() > limit {
                Arc::new(reduce(img, limit))
            } else {
                img.clone()
            }
        };
        let drawn = fit((size * 64).min(crate::renderer::content_limit(gpu.device)));
        let colors = drawn.pixels().map(|p| Vec3::from(p.0));
        Self {
            map: map(gpu, drawn.dimensions(), colors),
            // From the source, not from `drawn`: averaging twice rounds differently.
            lit: fit(size * 4),
        }
    }
}

/// The panoramas in use by their image and cube size, for the views that show the same one.
/// They belong to those views: the last one to go frees the texture.
pub(crate) type Panoramas = Vec<(
    std::sync::Weak<image::Rgb32FImage>,
    u32,
    std::sync::Weak<Panorama>,
)>;

fn shared_panorama(
    gpu: &GpuCx<'_>,
    img: &Arc<image::Rgb32FImage>,
    size: u32,
    shared: &mut Panoramas,
) -> Arc<Panorama> {
    shared.retain(|(img, _, panorama)| img.strong_count() > 0 && panorama.strong_count() > 0);
    let known = shared
        .iter()
        .find(|(other, edge, _)| other.as_ptr() == Arc::as_ptr(img) && *edge == size)
        .and_then(|(_, _, panorama)| panorama.upgrade());
    known.unwrap_or_else(|| {
        #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
        let panorama = Arc::new(Panorama::new(gpu, img, size));
        shared.push((Arc::downgrade(img), size, Arc::downgrade(&panorama)));
        panorama
    })
}

fn texels(colors: impl Iterator<Item = Vec3>, count: usize) -> Vec<u16> {
    let mut rgba = Vec::with_capacity(4 * count);
    for color in colors {
        rgba.extend(
            color
                .extend(1.)
                .to_array()
                .map(|f| f16::from_f32(f.min(65504.)).to_bits()),
        );
    }
    rgba
}

fn map(
    gpu: &GpuCx<'_>,
    (width, height): (u32, u32),
    colors: impl Iterator<Item = Vec3>,
) -> TextureView {
    use wgpu::util::DeviceExt;
    let rgba = texels(colors, width as usize * height as usize);
    gpu.device
        .create_texture_with_data(
            gpu.queue,
            &TextureDescriptor {
                label: Some("Sky panorama or optical table"),
                size: Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba16Float,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                view_formats: &[],
            },
            util::TextureDataOrder::MipMajor,
            bytemuck::cast_slice(&rgba),
        )
        .create_view(&Default::default())
}

pub(crate) struct Pass {
    pipeline: RenderPipeline,
    group: Option<BindGroup>,
    layout: BindGroupLayout,
    sampler: Sampler,
    original: Option<Arc<image::Rgb32FImage>>,
    panorama: Option<Arc<Panorama>>,
    /// The optical table the background reads, and the density it holds.
    table: Option<(TextureView, Vec3)>,
    inv: Buffer,
    /// The view and parameters `inv` holds.
    sent: Option<[glam::Vec4; 10]>,
    /// The last submitted gradient or physical sky and its sun, even between bakes.
    previous: Option<(Sky, Vec3)>,
    current: Option<Model>,
    pending: Option<Bake>,
    pub sh: [Vec3; 9],
    pub lod: f32,
    pub target: bool,
}
impl Pass {
    /// Builds the sky pipeline and sampler for the supplied cube and depth format.
    pub fn new(
        gpu: &GpuCx<'_>,
        (preset, samples): (Preset, u32),
        depth: TextureFormat,
        cube: &TextureView,
    ) -> Self {
        let device = gpu.device;
        let frag = ShaderStages::FRAGMENT;
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("sky"),
            entries: &[
                uniform(0, frag),
                entry(
                    1,
                    frag,
                    BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(2, frag, BindingType::Sampler(SamplerBindingType::Filtering)),
            ],
        });
        let inv = device.create_buffer(&BufferDescriptor {
            label: Some("sky view"),
            size: 160,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&SamplerDescriptor {
            address_mode_u: AddressMode::Repeat,
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        // Works before the opaque parts, on cleared depth, and after them.
        let pipeline = crate::post::fullscreen_tested(
            PipelineCtx::with_cache(device, &gpu.collector, gpu.cache),
            "sky",
            concat!(
                include_str!("../shaders/fullscreen.wgsl"),
                include_str!("../shaders/sky.wgsl")
            ),
            ("behind", "background"),
            &layout,
            (samples, Some((depth, CompareFunction::LessEqual))),
            &[Some(preset.color_format().into())],
        );
        Self {
            pipeline,
            group: None,
            layout,
            sampler,
            original: None,
            panorama: None,
            table: None,
            inv,
            sent: None,
            previous: None,
            current: None,
            pending: None,
            sh: [Vec3::ZERO; 9],
            target: false,
            lod: cube.texture().mip_level_count() as f32 - 1.,
        }
    }
    fn bind_map(&mut self, gpu: &GpuCx<'_>, model: &Model, analytic: bool) {
        self.table = None;
        let map = if let Some(panorama) = &self.panorama {
            panorama.map.clone()
        } else if analytic || !matches!(model.source.sky, Sky::Physical { .. }) {
            map(gpu, (1, 1), std::iter::once(Vec3::ZERO))
        } else {
            let table = map(gpu, (257, 1), optical_table(model.beta));
            self.table = Some((table.clone(), model.beta));
            table
        };
        self.group = Some(gpu.device.create_bind_group(&BindGroupDescriptor {
            label: Some("sky"),
            layout: &self.layout,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: self.inv.as_entire_binding(),
                },
                view_entry(1, &map),
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::Sampler(&self.sampler),
                },
            ],
        }));
    }
    /// Refreshes sky lighting and uploads the current camera and sun parameters.
    pub fn update(
        &mut self,
        gpu: &GpuCx<'_>,
        cube: &TextureView,
        source: &Source,
        light: crate::DirectionalLight,
        inv: glam::Mat4,
        shared: &mut Panoramas,
    ) {
        let sun = light.direction.try_normalize().unwrap_or(Vec3::Y);
        let energy = light.color.clamp(Vec3::ZERO, Vec3::splat(1000.));
        self.refresh(gpu, cube, source, (sun, energy), shared);
        let live = Model::new(source.clone(), sun, true).illuminate(energy);
        if let Some((table, beta)) = &mut self.table
            && *beta != live.beta
        {
            gpu.queue.write_texture(
                table.texture().as_image_copy(),
                bytemuck::cast_slice(&texels(optical_table(live.beta), 257)),
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(8 * 257),
                    rows_per_image: None,
                },
                table.texture().size(),
            );
            *beta = live.beta;
        }
        let mut params = [glam::Vec4::ZERO; 6];
        match source.sky {
            Sky::Physical { rayleigh, mie } => {
                params[0] = sun.extend(0.99965);
                params[1] = live
                    .light
                    .extend(if cube.texture().width() == 16 { 3. } else { 2. });
                params[2] = (Vec3::new(0.045, 0.105, 0.245) * rayleigh).extend(0.);
                params[5] = live.beta.extend(mie * 0.006);
            }
            Sky::Procedural {
                zenith,
                horizon,
                ground,
                radius_degrees,
            } => {
                params[0] = sun.extend(radius_degrees.to_radians().cos());
                params[1] = live.light.extend(1.);
                params[2] = zenith.extend(0.);
                params[3] = horizon.extend(0.);
                params[4] = ground.extend(0.);
            }
            Sky::Panorama { .. } => {}
        }
        params[4].w = if self.target { 0. } else { 1. };
        let mut view = [glam::Vec4::ZERO; 10];
        view[..4].copy_from_slice(&[inv.x_axis, inv.y_axis, inv.z_axis, inv.w_axis]);
        view[4..].copy_from_slice(&params);
        if self.sent != Some(view) {
            gpu.queue
                .write_buffer(&self.inv, 0, bytemuck::cast_slice(&view));
            self.sent = Some(view);
        }
        self.previous = source
            .pixels
            .is_none()
            .then_some((live.source.sky, live.sun));
    }
    fn refresh(
        &mut self,
        gpu: &GpuCx<'_>,
        cube: &TextureView,
        source: &Source,
        (sun, energy): (Vec3, Vec3),
        shared: &mut Panoramas,
    ) {
        let queue = gpu.queue;
        let size = cube.texture().width() as usize;
        let changed = self.current.as_ref().is_none_or(|m| {
            std::mem::discriminant(&m.source.sky) != std::mem::discriminant(&source.sky)
                || match (&self.original, &source.pixels) {
                    (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                    (None, None) => false,
                    _ => true,
                }
        });
        // A cut to another hour or weather shows at once. A moving sun and a fade stay spread
        // over frames.
        // A reversal can be close to both bakes but far from the last frame.
        let baked = self.current.iter();
        let mut baked = baked.chain(self.pending.as_ref().map(|bake| &bake.model));
        let cut = source.pixels.is_none()
            && (baked.any(|m| sun_cut(m.sun, sun) || sky_cut(&m.source.sky, &source.sky, LAG))
                || self.previous.as_ref().is_some_and(|(sky, before)| {
                    sun_cut(*before, sun) || sky_cut(sky, &source.sky, JUMP)
                }));
        if changed || cut {
            self.pending = None;
        }
        if self.pending.is_none() {
            if !changed
                && self.current.as_ref().is_some_and(|m| {
                    source.pixels.is_some()
                        || (m.source.sky == source.sky && m.sun == sun && m.energy == energy)
                })
            {
                return;
            }
            let mut model = Model::new(source.clone(), sun, size == 16).illuminate(energy);
            if changed {
                self.original = source.pixels.clone();
                self.panorama = (self.original.as_ref())
                    .map(|img| shared_panorama(gpu, img, size as u32, shared));
                self.bind_map(gpu, &model, size == 16);
                if let Some(panorama) = &self.panorama {
                    model.source.pixels = Some(panorama.lit.clone());
                }
            }
            self.pending = Some(Bake::new(model, size));
        }
        let bake = self.pending.as_mut().unwrap();
        for _ in 0..if changed || cut { 6 } else { 1 } {
            bake.step()
        }
        if bake.face != 6 {
            return;
        }
        let bake = self.pending.take().unwrap();
        let mut offset = 0;
        for mip in 0..cube.texture().mip_level_count() {
            let n = (size >> mip) as u32;
            let end = offset + 24 * (n * n) as usize;
            queue.write_texture(
                TexelCopyTextureInfo {
                    mip_level: mip,
                    ..cube.texture().as_image_copy()
                },
                bytemuck::cast_slice(&bake.rgba[offset..end]),
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(8 * n),
                    rows_per_image: Some(n),
                },
                Extent3d {
                    width: n,
                    height: n,
                    depth_or_array_layers: 6,
                },
            );
            offset = end;
        }
        self.sh = bake.sh;
        self.current = Some(bake.model);
    }
    /// Draws a full-screen triangle using the prepared sky bindings.
    /// # Panics
    /// Panics if the sky has no bind group yet.
    pub fn draw(&self, pass: &mut crate::pipeline_stats::FramePass<'_, '_>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, self.group.as_ref().unwrap(), &[]);
        pass.draw(0..3, 0..1);
    }
}

/// The part of a camera's view whose depth can round to that of the far plane, where a sky drawn
/// last would cover it. In an ordinary view that is the last percent of the distance or less. A
/// camera whose far plane is a million times farther than its near plane loses half of it.
pub(crate) struct FarPlane {
    plane: glam::DVec4,
    /// The length of its normal, which turns a distance into one of its values.
    scale: f64,
}

impl FarPlane {
    pub(crate) fn new(view_projection: glam::Mat4) -> Self {
        let clip = view_projection.as_dmat4();
        // The smallest steps of a depth near one, some for the arithmetic of the vertex stage.
        let nearly = 1. - f64::powi(2., -20);
        // Not negative where the depth, z over w, is at least that.
        let plane = clip.row(2) - clip.row(3) * nearly;
        let scale = plane.truncate().length();
        Self { plane, scale }
    }

    /// Whether part of a sphere may lie there. A bound that is not finite does.
    pub(crate) fn touches_sphere(&self, center: Vec3, radius: f32) -> bool {
        self.touches(center, self.scale * f64::from(radius))
    }

    /// Whether part of a box may lie there, given by its corners and grown by `margin`.
    pub(crate) fn touches_box(&self, min: Vec3, max: Vec3, margin: f32) -> bool {
        let half = (max - min).as_dvec3() * 0.5;
        let reach = self.plane.truncate().abs().dot(half) + self.scale * f64::from(margin);
        self.touches((min + max) * 0.5, reach)
    }

    fn touches(&self, center: Vec3, reach: f64) -> bool {
        let clear = self.plane.dot(center.as_dvec3().extend(1.)) + reach < 0.;
        !clear
    }
}

/// Whether the sun is over 15 degrees from where it was for a bake. A whole day in half
/// a minute moves it less than that in the frames one bake takes.
fn sun_cut(baked: Vec3, sun: Vec3) -> bool {
    baked.dot(sun) < 0.9659
}

/// How far a sky may move from one frame to the next before it counts as a cut.
const JUMP: f32 = 0.25;
/// How far it may move from the lighting in use, which is up to twelve frames old, two bakes.
/// A fade that lasts one second covers over a third of its way in that time at 30 frames per
/// second.
const LAG: f32 = 0.5;

/// Whether a sky differs from another by more than `limit`: this part of the brighter sky, or of
/// 1 in a dark one, where a fade up from black would otherwise look like a cut in each frame.
fn sky_cut(previous: &Sky, sky: &Sky, limit: f32) -> bool {
    let far = |a: Vec3, b: Vec3, scale: f32| (a - b).abs().max_element() > limit * scale.max(1.);
    let number = |a: f32, b: f32| far(Vec3::splat(a), Vec3::splat(b), a.max(b));
    match (previous, sky) {
        (
            &Sky::Procedural {
                zenith,
                horizon,
                ground,
                radius_degrees,
            },
            &Sky::Procedural {
                zenith: next_zenith,
                horizon: next_horizon,
                ground: next_ground,
                radius_degrees: next_radius,
            },
        ) => {
            let old = [zenith, horizon, ground];
            let new = [next_zenith, next_horizon, next_ground];
            let brightest = (old.iter().chain(&new)).fold(0_f32, |v, c| v.max(c.max_element()));
            old.into_iter().zip(new).any(|(a, b)| far(a, b, brightest))
                || number(radius_degrees, next_radius)
        }
        (
            &Sky::Physical { rayleigh, mie },
            &Sky::Physical {
                rayleigh: next_rayleigh,
                mie: next_mie,
            },
        ) => number(rayleigh, next_rayleigh) || number(mie, next_mie),
        // Another image is another source, whatever its path.
        (Sky::Panorama { .. }, Sky::Panorama { .. }) => false,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    fn device() -> Result<(Device, Queue), amper_client_core::Error> {
        let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
        desc.backends = Backends::VULKAN;
        let instance = Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        }))?;
        Ok(pollster::block_on(
            adapter.request_device(&DeviceDescriptor::default()),
        )?)
    }
    #[test]
    fn only_what_nears_the_far_plane_touches_it() {
        use glam::camera::rh::{proj::directx, view};
        let eye = Vec3::new(30., 20., 50.);
        let look = view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
        let ahead = -eye.normalize();
        let perspective = |near, far| directx::perspective(1., 1.6, near, far) * look;
        let flat = |near, far| directx::orthographic(-20., 20., -10., 10., near, far) * look;
        for (clip, far, clear) in [
            (perspective(0.1, 500.), 500., 495.),
            (perspective(0.5, 5000.), 5000., 4900.),
            (perspective(0.01, 100_000.), 100_000., 5000.),
            (flat(0.1, 500.), 500., 499.9),
        ] {
            let plane = FarPlane::new(clip);
            // One metre thick, and one metre short of the distance.
            let touches = |distance: f32| {
                let center = eye + ahead * (distance - 1.);
                let sphere = plane.touches_sphere(center, 1.);
                assert_eq!(sphere, plane.touches_box(center, center, 1.));
                sphere
            };
            assert!(!touches(clear), "{far}");
            assert!(touches(far), "{far}");
            assert!(touches(far * 1.1), "{far}");
            assert!(!touches(-far), "behind the camera, {far}");
        }
        let far = FarPlane::new(perspective(0.1, 500.));
        assert!(far.touches_sphere(Vec3::ZERO, f32::INFINITY));
        assert!(far.touches_sphere(Vec3::NAN, 1.));
        assert!(FarPlane::new(glam::Mat4::ZERO).touches_sphere(Vec3::ZERO, 1.));
        // Without a far plane only the depths that round to one count.
        let endless = FarPlane::new(directx::perspective_infinite(1., 1.6, 0.1) * look);
        assert!(!endless.touches_sphere(Vec3::ZERO, 1.));
        assert!(endless.touches_sphere(eye + ahead * 200_000., 1.));
    }
    #[test]
    fn only_a_cut_to_another_hour_skips_the_spread_bake() {
        // Two bakes in a row at 60 frames per second, with a day of 30 seconds.
        let fast = 12. / 60. * 24. / 30.;
        assert!(!sun_cut(sun(9.), sun(9. + fast)));
        assert!(sun_cut(sun(9.), sun(12.)));
        assert!(sun_cut(sun(0.), sun(12.)));
    }
    #[test]
    fn a_fade_of_a_second_is_no_cut_but_another_sky_is() {
        let gray = |v| Sky::Procedural {
            zenith: Vec3::splat(v),
            horizon: Vec3::splat(v),
            ground: Vec3::ZERO,
            radius_degrees: 2.,
        };
        let air = |rayleigh| Sky::Physical { rayleigh, mie: 1. };
        for (rate, end) in [(60, 0.1), (60, 1.), (30, 0.1), (30, 1.)] {
            let at = |frame: i32| gray(end * frame as f32 / rate as f32);
            for frame in 0..=rate - 12 {
                assert!(
                    !sky_cut(&at(frame), &at(frame + 1), JUMP),
                    "{rate} {end} {frame}"
                );
                assert!(
                    !sky_cut(&at(frame), &at(frame + 12), LAG),
                    "{rate} {end} {frame}"
                );
            }
        }
        assert!(!sky_cut(&air(1.), &air(1.2), JUMP));
        assert!(sky_cut(&gray(0.02), &gray(0.8), JUMP));
        assert!(sky_cut(&gray(0.8), &gray(0.02), JUMP));
        assert!(sky_cut(&gray(10.), &gray(20.), JUMP));
        assert!(sky_cut(&air(1.), &air(4.), JUMP));
        assert!(sky_cut(&air(1.), &gray(1.), JUMP));
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn a_fade_bakes_one_face_per_frame_and_ends_on_its_last_colours()
    -> Result<(), amper_client_core::Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let preset = Preset::Medium;
        let cube = cube(&gpu, preset);
        let view = || {
            Pass::new(
                &gpu,
                (preset, preset.samples()),
                TextureFormat::Depth32Float,
                &cube,
            )
        };
        let mut shared = Panoramas::new();
        let mut show = |pass: &mut Pass, sky: Sky| {
            let source = Source { sky, pixels: None };
            let light = crate::DirectionalLight {
                direction: Vec3::Y,
                color: Vec3::ONE,
            };
            let inverse = glam::Mat4::IDENTITY;
            pass.update(&gpu, &cube, &source, light, inverse, &mut shared);
        };
        let dusk = |v: f32| Sky::Procedural {
            zenith: Vec3::splat(v),
            horizon: Vec3::ONE,
            ground: Vec3::ZERO,
            radius_degrees: 2.,
        };
        let air = |rayleigh: f32| Sky::Physical { rayleigh, mie: 1. };
        let fades: [&dyn Fn(f32) -> Sky; 2] = [&dusk, &air];
        let mut pass = view();
        for sky in fades {
            // The other kind of sky is in the pass at this point, or none.
            show(&mut pass, sky(0.5));
            assert!(pass.current.as_ref().unwrap().source.sky == sky(0.5));
            let initial = pass.sh;
            let group = pass.group.clone();
            for frame in 1..=20 {
                let fog_light = pass.sh[0];
                show(&mut pass, sky(0.5 + frame as f32 * 0.01));
                let faces = pass.pending.as_ref().map_or(6, |bake| bake.face);
                assert_eq!(faces, (frame - 1) % 6 + 1, "frame {frame}");
                if faces == 6 {
                    assert_ne!(pass.sh[0], fog_light, "fog picks up the completed bake");
                } else {
                    assert_eq!(pass.sh[0], fog_light, "fog keeps the last complete bake");
                }
                if let Some((_, beta)) = &pass.table {
                    let live = Model::new(
                        Source {
                            sky: sky(0.5 + frame as f32 * 0.01),
                            pixels: None,
                        },
                        Vec3::Y,
                        true,
                    );
                    assert_eq!(*beta, live.beta, "the background follows at once");
                }
            }
            let last = sky(0.5 + 20. * 0.01);
            for _ in 0..12 {
                show(&mut pass, last.clone());
            }
            assert!(pass.pending.is_none());
            assert!(pass.group == group, "a fade keeps its map");
            let mut fresh = view();
            show(&mut fresh, last.clone());
            assert!(pass.current.as_ref().unwrap().source.sky == last);
            assert_ne!(pass.sh, initial, "the fade changes the ambient light");
            assert_eq!(pass.sh, fresh.sh);
        }
        assert!(pass.table.is_some());
        Ok(())
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn a_colour_reversal_close_to_both_bakes_updates_at_once()
    -> Result<(), amper_client_core::Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let preset = Preset::Mobile;
        let cube = cube(&gpu, preset);
        let mut pass = Pass::new(
            &gpu,
            (preset, preset.samples()),
            TextureFormat::Depth32Float,
            &cube,
        );
        let mut shared = Panoramas::new();
        let light = crate::DirectionalLight {
            direction: Vec3::Y,
            color: Vec3::ONE,
        };
        let sky = |v| Sky::Procedural {
            zenith: Vec3::splat(v),
            horizon: Vec3::ONE,
            ground: Vec3::ZERO,
            radius_degrees: 2.,
        };
        let mut show = |pass: &mut Pass, v| {
            let source = Source {
                sky: sky(v),
                pixels: None,
            };
            let inverse = glam::Mat4::IDENTITY;
            pass.update(&gpu, &cube, &source, light, inverse, &mut shared);
        };
        for v in [0.50, 0.55, 0.70] {
            show(&mut pass, v);
        }
        assert_eq!(pass.current.as_ref().unwrap().source.sky, sky(0.50));
        assert_eq!(pass.pending.as_ref().unwrap().model.source.sky, sky(0.55));
        let initial = pass.sh;
        show(&mut pass, 0.35);
        assert!(pass.pending.is_none());
        assert_eq!(pass.current.as_ref().unwrap().source.sky, sky(0.35));
        assert_ne!(pass.sh, initial);
        Ok(())
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn a_reversal_drops_the_bake_under_way() -> Result<(), amper_client_core::Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let preset = Preset::Mobile;
        let cube = cube(&gpu, preset);
        let mut pass = Pass::new(
            &gpu,
            (preset, preset.samples()),
            TextureFormat::Depth32Float,
            &cube,
        );
        let source = Sky::default().load(|_| unreachable!())?;
        let mut shared = Panoramas::new();
        let mut update = |hour, lit_for: f32, what: &str| {
            let light = crate::DirectionalLight {
                direction: sun(hour),
                ..Default::default()
            };
            let inverse = glam::Mat4::IDENTITY;
            pass.update(&gpu, &cube, &source, light, inverse, &mut shared);
            let baked = pass.current.as_ref().unwrap().sun;
            assert!(baked.abs_diff_eq(sun(lit_for), 1e-5), "{what}: {baked}");
        };
        update(12., 12., "first bake");
        // Both hours are 13.5 degrees from noon, and 27 from each other.
        update(12.9, 12., "a small step is spread over frames");
        update(11.1, 11.1, "a jump shows at once");
        // A sun that keeps moving is still baked over six frames, for where it was at first.
        for frame in 1..=6 {
            let lit_for = if frame < 6 { 11.1 } else { 11.11 };
            update(11.1 + frame as f32 * 0.01, lit_for, "a moving sun");
        }
        update(3., 3., "another hour");
        update(3.33, 3., "a small step");
        update(3.93, 3., "a small step while it is baked");
        // 9 and 14 degrees from the two bakes, but 23 from the last frame.
        update(2.4, 2.4, "a jump back close to both bakes");
        Ok(())
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn views_with_one_panorama_share_its_map_and_free_it() -> Result<(), amper_client_core::Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let preset = Preset::Mobile;
        let cube = cube(&gpu, preset);
        let view = || {
            Pass::new(
                &gpu,
                (preset, preset.samples()),
                TextureFormat::Depth32Float,
                &cube,
            )
        };
        let (mut first, mut second) = (view(), view());
        let panorama = |color| Source {
            sky: Sky::Panorama {
                path: "room.hdr".into(),
            },
            pixels: Some(Arc::new(image::Rgb32FImage::from_pixel(
                2048,
                1024,
                image::Rgb(color),
            ))),
        };
        let mut shared = Panoramas::new();
        let mut show = |pass: &mut Pass, source: &Source| {
            let inverse = glam::Mat4::IDENTITY;
            pass.update(
                &gpu,
                &cube,
                source,
                Default::default(),
                inverse,
                &mut shared,
            );
            pass.panorama.clone()
        };
        let room = panorama([4., 2., 1.]);
        let map = show(&mut first, &room).unwrap();
        assert!(Arc::ptr_eq(&map, &show(&mut second, &room).unwrap()));
        assert_eq!(map.map.texture().width(), 1024);
        assert_eq!(map.lit.width(), 64);
        assert!(second.sh[0].abs_diff_eq(Vec3::new(4., 2., 1.), 0.0001));

        let kept = Arc::downgrade(&map);
        drop(map);
        let hall = show(&mut first, &panorama([1.; 3])).unwrap();
        assert!(!std::ptr::eq(Arc::as_ptr(&hall), kept.as_ptr()), "another");
        assert_eq!(kept.strong_count(), 1);
        let gradient = Sky::gradient().load(|_| unreachable!())?;
        assert!(show(&mut second, &gradient).is_none());
        assert_eq!(kept.strong_count(), 0, "the last view frees the map");
        Ok(())
    }
    #[test]
    fn hdr_sh_and_prefilter_preserve_constant_light() {
        let mut bytes = vec![];
        image::codecs::hdr::HdrEncoder::new(&mut bytes)
            .encode(&[image::Rgb([4., 2., 1.]); 32], 8, 4)
            .unwrap();
        let src = Sky::Panorama {
            path: "room.hdr".into(),
        }
        .load(|_| Ok(bytes))
        .unwrap();
        let mut bake = Bake::new(Model::new(src, Vec3::Y, true), 16);
        for _ in 0..6 {
            bake.step();
        }
        assert!(bake.sh[0].abs_diff_eq(Vec3::new(4., 2., 1.), 0.0001));
        assert!(bake.sh[1..].iter().all(|v| v.length() < 0.0001));
        for &texel in bake.rgba.as_chunks::<4>().0 {
            assert_eq!(texel, [0x4400, 0x4000, 0x3c00, 0x3c00]);
        }
    }
    #[test]
    fn panorama_wraps_at_north_and_rejects_bad_bytes() {
        let mut img = image::Rgb32FImage::new(4, 2);
        img.put_pixel(0, 0, image::Rgb([1., 0., 0.]));
        img.put_pixel(3, 0, image::Rgb([0., 1., 0.]));
        assert_eq!(
            panorama(&img, Vec3::new(0., 0.9, 0.1)),
            Vec3::new(0.5, 0.5, 0.)
        );
        assert!(
            Sky::Panorama { path: "x".into() }
                .load(|_| Ok(vec![1, 2]))
                .is_err()
        );
    }
    #[test]
    fn optical_table_tracks_analytic_sky() {
        for hour in [0., 5.9, 6., 7., 12., 17.9, 19.] {
            let source = Sky::default().load(|_| unreachable!()).unwrap();
            let lut = Model::new(source.clone(), sun(hour), false);
            let analytic = Model::new(source, sun(hour), true);
            for i in -100..100 {
                let d = Vec3::new(0., i as f32 / 100., 1.).normalize();
                assert!(lut.sample(d).abs_diff_eq(analytic.sample(d), 0.002));
            }
        }
    }
    #[test]
    fn physical_sky_strip_at_noon_afternoon_and_sunset() {
        for analytic in [false, true] {
            for (hour, range) in [(12., 170..245), (16., 105..170), (18., 25..60)] {
                let model = Model::new(
                    Sky::default().load(|_| unreachable!()).unwrap(),
                    sun(hour),
                    analytic,
                );
                // Meridian perpendicular to the sun path. Mask the solar disk at noon.
                let strip = image::RgbImage::from_fn(1, 91, |_, row| {
                    let (z, y) = (row as f32).to_radians().sin_cos();
                    image::Rgb(model.sample(Vec3::new(0., y, z)).to_array().map(|c| {
                        let s = if c <= 0.0031308 {
                            12.92 * c
                        } else {
                            1.055 * c.powf(1. / 2.4) - 0.055
                        };
                        (s * 255.).round() as u8
                    }))
                });
                let [r, g, b] = strip.get_pixel(0, if hour == 12. { 15 } else { 0 }).0;
                assert!(range.contains(&b), "{hour}: {r} {g} {b}");
                let horizon = strip.get_pixel(0, 90).0;
                if hour == 18. {
                    assert!(r > g && b > g && horizon[0] > r + 40);
                } else {
                    assert!(b > g && g > r && b - r > 40 && horizon[1] > g);
                }
            }
        }
    }
    #[test]
    fn tiny_emitters_survive_reduction() {
        let mut img = image::Rgb32FImage::new(256, 128);
        img.put_pixel(99, 70, image::Rgb([1024., 0., 0.]));
        let shrunk = reduce(&img, 64);
        assert_eq!(shrunk.get_pixel(24, 17).0, [64., 0., 0.]);
        for n in [16, 32, 64] {
            let source = Sky::gradient().load(|_| unreachable!()).unwrap();
            let mut bake = Bake::new(Model::new(source, Vec3::Y, n == 16).illuminate(Vec3::X), n);
            for _ in 0..6 {
                bake.step();
            }
            let center = 4 * (2 * n * n + (n + 1) * n / 2);
            assert!(f16::from_bits(bake.rgba[center]).to_f32() > 0.3);
            assert_eq!(bake.sh[0].y, 0.);
            assert_eq!(bake.sh[0].z, 0.);
        }
    }

    #[test]
    fn minimum_solar_cap_survives_every_mip() {
        let source = Sky::Procedural {
            radius_degrees: 0.01,
            zenith: Vec3::ZERO,
            horizon: Vec3::ZERO,
            ground: Vec3::ZERO,
        }
        .load(|_| unreachable!())
        .unwrap();
        let mut bake = Bake::new(Model::new(source, Vec3::Y, true).illuminate(Vec3::ONE), 16);
        for _ in 0..6 {
            bake.step();
        }
        assert!(bake.sh[0].x > 0.);
        let mut offset = 0;
        for size in [16, 8, 4, 2, 1] {
            let end = offset + 24 * size * size;
            assert!(
                bake.rgba[offset..end]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[0] > 0),
                "size {size}"
            );
            offset = end;
        }
    }
    #[test]
    fn scene_sidecar_round_trip() {
        let asset = SkyAsset {
            sky: Sky::default(),
            hour: Some(6),
        };
        let text = serde_json::to_string_pretty(&asset).unwrap();
        let loaded: SkyAsset = serde_json::from_str(&text).unwrap();
        assert_eq!(asset, loaded);
        let mut light = crate::DirectionalLight::default();
        loaded.apply_hour(&mut light);
        assert!(light.direction.abs_diff_eq(Vec3::X, 1e-5));
    }
    #[test]
    fn animated_face_budget() {
        for (preset, gl, bytes) in [
            (Preset::High, false, 262144),
            (Preset::Medium, false, 65536),
            (Preset::Mobile, false, 16384),
            (Preset::High, true, 16384),
        ] {
            let n = resolution(preset, gl);
            let mut b = Bake::new(
                Model::new(
                    Sky::default().load(|_| unreachable!()).unwrap(),
                    Vec3::Y,
                    n == 16,
                ),
                n,
            );
            assert!(b.rgba.len() * 2 <= bytes);
            b.step();
            assert_eq!(b.face, 1);
        }
    }
}
