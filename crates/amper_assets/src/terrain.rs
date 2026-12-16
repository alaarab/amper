//! Terrain images use +X across and +Z down, with the first sample at the origin.
use crate::{Texture, TextureUsage};
use amper_client_core::Error;
use serde::{Deserialize, Serialize};

/// Number of cells along each edge of a terrain chunk.
pub const CHUNK: usize = 32;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Source images, world scale and ordered edits needed to reconstruct a terrain.
pub struct Manifest {
    /// Name of an 8- or 16-bit grayscale PNG with 32n + 1 samples per axis (33 to 4097).
    pub heightmap: String,
    /// Positive finite distance in metres between adjacent height samples.
    pub spacing: f32,
    /// Heights in metres for black and white, in ascending order with a finite span that may be zero.
    pub elevation: [f32; 2],
    /// RGBA weight map names, one per group of up to four consecutive layers.
    pub splats: Vec<String>,
    /// sRGB albedo with linear relief in alpha. RGBA channels in each splat follow this order.
    pub layers: Vec<String>,
    /// Positive finite default distance in metres between texture repeats.
    pub tile_metres: f32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Positive finite repeat distances in metres for successive layers, with omitted layers using `tile_metres`.
    pub periods: Vec<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Brush strokes to replay in order after loading the images.
    pub strokes: Vec<Stroke>,
    /// Linear tangent normals in RGB and perceptual roughness in alpha.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detail: Vec<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
/// Operation applied at each point of a terrain stroke.
pub enum Tool {
    /// Raises the surface by up to one metre per dab.
    Raise,
    /// Lowers the surface by up to one metre per dab.
    Lower,
    /// Blends each height toward the mean of four axial samples, repeating heights at the edges.
    Smooth,
    /// Blends heights toward a fixed elevation.
    Flatten(
        /// Finite target height in metres.
        f32,
    ),
    /// Blends weights toward a single layer.
    Paint(
        /// Zero-based index into the loaded layers.
        usize,
    ),
    /// Opens holes in cells with positive brush weight.
    Cut,
    /// Closes holes in cells with positive brush weight.
    Fill,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
/// Brush settings shared by an ordered sequence of dabs.
pub struct Stroke {
    /// Operation to perform at each point.
    pub tool: Tool,
    /// Brush radius in grid intervals, from 1 to 4097 inclusive.
    pub radius: f32,
    /// Peak brush weight from 0 to 1 inclusive.
    pub strength: f32,
    /// Fraction of the radius over which weight tapers off, from 0 to 1 with a minimum effective value of 0.0001.
    pub falloff: f32,
    /// Zero-based `[x, z]` sample coordinates in application order.
    pub points: Vec<[usize; 2]>,
}

#[derive(Clone)]
/// A height grid with cell holes, layer textures and editable blend weights.
pub struct Terrain {
    holes: Vec<bool>,
    mobile: Option<Texture>,
    periods: Vec<f32>,
    width: usize,
    heights: Vec<f32>,
    spacing: f32,
    tile_metres: f32,
    splats: Vec<Texture>,
    layers: Vec<Texture>,
    detail: Vec<Texture>,
}

impl Manifest {
    /// Serializes the manifest as indented JSON with a trailing newline.
    ///
    /// # Errors
    /// Returns an error if JSON serialization fails.
    pub fn json(&self) -> Result<String, Error> {
        Ok(serde_json::to_string_pretty(self)? + "\n")
    }

    /// Supply PNG bytes from disk or an in-memory asset bundle.
    pub fn load(
        &self,
        mut read: impl FnMut(&str) -> Result<Vec<u8>, Error>,
    ) -> Result<Terrain, Error> {
        let [low, high] = self.elevation;
        if !(1..=32).contains(&self.layers.len())
            || self.splats.len() != self.layers.len().div_ceil(4)
            || ![self.spacing, self.tile_metres]
                .iter()
                .all(|x| x.is_finite() && *x > 0.)
            || !(high >= low && (high - low).is_finite())
        {
            return Err("invalid terrain dimensions or layer count".into());
        }
        let mut reader =
            png::Decoder::new(std::io::Cursor::new(read(&self.heightmap)?)).read_info()?;
        let info = reader.info();
        let width = info.width as usize;
        let depth = info.height as usize;
        if info.color_type != png::ColorType::Grayscale
            || !matches!(
                info.bit_depth,
                png::BitDepth::Eight | png::BitDepth::Sixteen
            )
            || [width, depth]
                .iter()
                .any(|&n| n <= 1 || !(n - 1).is_multiple_of(CHUNK) || n > 4097)
        {
            return Err(
                "expected a grayscale 8/16-bit heightmap with 32n+1 samples per axis (33..4097)"
                    .into(),
            );
        }
        let mut pixels = vec![0; reader.output_buffer_size().ok_or("heightmap too large")?];
        let frame = reader.next_frame(&mut pixels)?;
        if frame.width as usize != width || frame.height as usize != depth {
            return Err("partial heightmap frame".into());
        }
        let heights = pixels
            .chunks_exact(pixels.len() / (width * depth))
            .map(|p| {
                let h = if p.len() == 2 {
                    u16::from_be_bytes([p[0], p[1]])
                } else {
                    u16::from(p[0]) * 257
                };
                low + (high - low) * (f32::from(h) / 65535.)
            })
            .collect();
        let mut images = |names: &[String], usage| {
            names
                .iter()
                .map(|name| {
                    let bytes = read(name)?;
                    let info = png::Decoder::new(std::io::Cursor::new(&bytes)).read_info()?;
                    let size = info.info();
                    if size.color_type != png::ColorType::Rgba || size.width.max(size.height) > 2048
                    {
                        return Err("terrain maps must be RGBA PNG up to 2048 per axis".into());
                    }
                    Texture::from_png(name.clone(), usage, &bytes)
                })
                .collect::<Result<Vec<_>, Error>>()
        };
        let splats = images(&self.splats, TextureUsage::Data)?;
        if splats.len() > 2
            && splats.iter().any(|m| {
                m.mips[0].width != splats[0].mips[0].width
                    || m.mips[0].height != splats[0].mips[0].height
            })
        {
            return Err("terrain with over eight layers needs matching splat sizes".into());
        }
        let layers = images(&self.layers, TextureUsage::Color)?;
        if !self.detail.is_empty() && self.detail.len() != layers.len() {
            return Err("expected one detail map per layer".into());
        }
        let detail = images(&self.detail, TextureUsage::Data)?;
        let tile = &layers[0].mips[0];
        if tile.width.max(tile.height) > 510
            || layers
                .iter()
                .chain(&detail)
                .any(|l| l.mips[0].width != tile.width || l.mips[0].height != tile.height)
        {
            return Err("terrain tiles must match and fit in 510 by 510".into());
        }
        if self.periods.len() > layers.len()
            || self.periods.iter().any(|p| !p.is_finite() || *p <= 0.)
        {
            return Err("invalid tile period".into());
        }
        let mut field = Terrain {
            mobile: None,
            holes: vec![false; width * depth],
            periods: self.periods.clone(),
            width,
            heights,
            spacing: self.spacing,
            tile_metres: self.tile_metres,
            splats,
            layers,
            detail,
        };
        for stroke in &self.strokes {
            for &point in &stroke.points {
                field.dab(stroke, point)?;
            }
        }
        Ok(field)
    }
}

enum Change {
    Height(usize, f32),
    Hole(usize, bool),
    Weight(usize, usize, [u8; 4]),
    MobileCreated,
}

/// Reversible edits for one stroke. Oversized strokes fall back to manifest replay.
#[derive(Default)]
pub struct StrokeUndo {
    changes: Vec<Change>,
    overflow: bool,
}
impl StrokeUndo {
    fn push(&mut self, c: Change) {
        if self.changes.len() >= 262144 {
            self.overflow = true;
        }
        if !self.overflow {
            self.changes.push(c);
        }
    }
    /// Reverses the stroke on its original terrain, returning false without changes if the log overflowed.
    ///
    /// # Panics
    /// Panics if a recorded index is out of bounds or a required mobile map is missing.
    pub fn restore(self, field: &mut Terrain) -> bool {
        if self.overflow {
            return false;
        }
        for change in self.changes.into_iter().rev() {
            match change {
                Change::Height(i, h) => field.heights[i] = h,
                Change::Hole(i, cut) => field.holes[i] = cut,
                Change::MobileCreated => field.mobile = None,
                Change::Weight(k, i, pixel) => {
                    let map = if k == 8 {
                        field.mobile.as_mut().unwrap()
                    } else {
                        &mut field.splats[k]
                    };
                    map.mips[0].bytes[i..i + 4].copy_from_slice(&pixel);
                }
            }
        }
        true
    }
}

impl Terrain {
    /// Returns the repeat distance in metres for zero-based layer `i`, falling back to the default for any missing override.
    pub fn period(&self, i: usize) -> f32 {
        self.periods.get(i).copied().unwrap_or(self.tile_metres)
    }
    /// Returns the first four layer weights as a texture unaffected by painting higher layers.
    pub fn mobile_splat(&self) -> &Texture {
        self.mobile.as_ref().unwrap_or(&self.splats[0])
    }
    /// Reports whether a cell is cut out, clamping each grid index to the last cell on its axis.
    pub fn hole(&self, x: usize, z: usize) -> bool {
        self.holes[z.min(self.dimensions()[1] - 2) * self.width + x.min(self.width - 2)]
    }
    /// Applies one dab at the supplied `[x, z]` sample regardless of the stroke’s point list.
    ///
    /// # Errors
    /// Returns an error for an out-of-bounds point, invalid brush settings, unknown layer or non-finite height.
    pub fn dab(&mut self, b: &Stroke, point: [usize; 2]) -> Result<(), Error> {
        self.dab_with_undo(b, point, None)
    }
    /// Applies one dab at the supplied `[x, z]` sample and optionally records changes for undo.
    ///
    /// # Errors
    /// Returns an error for an out-of-bounds point, invalid brush settings, unknown layer or non-finite height.
    pub fn dab_with_undo(
        &mut self,
        b: &Stroke,
        [x, z]: [usize; 2],
        mut undo: Option<&mut StrokeUndo>,
    ) -> Result<(), Error> {
        let mut record = |c| {
            if let Some(log) = undo.as_deref_mut() {
                log.push(c)
            }
        };
        let [w, d] = self.dimensions();
        if x >= w
            || z >= d
            || !(0.0..=1.).contains(&b.strength)
            || !(0.0..=1.).contains(&b.falloff)
            || !(1.0..=4097.).contains(&b.radius)
            || matches!(b.tool,Tool::Flatten(h) if !h.is_finite())
        {
            return Err("invalid terrain brush".into());
        }
        let weight = |dx: f32, dz: f32| {
            let r = (dx * dx + dz * dz).sqrt() / b.radius;
            if r >= 1. {
                0.
            } else {
                b.strength * ((1. - r) / b.falloff.max(0.0001)).min(1.)
            }
        };
        if let Tool::Paint(layer) = b.tool {
            if layer >= self.layers.len() {
                return Err("unknown terrain layer".into());
            }
            if layer >= 4 && self.mobile.is_none() {
                record(Change::MobileCreated);
                self.mobile = Some(self.splats[0].clone());
            }
            let mobile = self.mobile.iter_mut().filter(|_| layer < 4).map(|m| (8, m));
            for (k, map) in self.splats.iter_mut().enumerate().chain(mobile) {
                map.mips.truncate(1);
                let m = &mut map.mips[0];
                let sx = (w - 1) as f32 / m.width as f32;
                let sz = (d - 1) as f32 / m.height as f32;
                let range = |c: usize, s: f32, n: u32| {
                    ((c as f32 - b.radius) / s) as usize
                        ..(((c as f32 + b.radius) / s) as usize + 1).min(n as usize)
                };
                for j in range(z, sz, m.height) {
                    for i in range(x, sx, m.width) {
                        let a = weight(
                            (i as f32 + 0.5) * sx - x as f32,
                            (j as f32 + 0.5) * sz - z as f32,
                        );
                        if a == 0. {
                            continue;
                        }
                        let offset = (j * m.width as usize + i) * 4;
                        let old: [u8; 4] = m.bytes[offset..offset + 4].try_into().unwrap();
                        for (c, v) in m.bytes[offset..offset + 4].iter_mut().enumerate() {
                            let target = if (k % 8) * 4 + c == layer { 255. } else { 0. };
                            *v = (*v as f32 * (1. - a) + target * a + 0.5) as u8;
                        }
                        if old != m.bytes[offset..offset + 4] {
                            record(Change::Weight(k, offset, old));
                        }
                    }
                }
            }
            return Ok(());
        }
        let r = b.radius as usize;
        let mut updates = Vec::new();
        for j in z.saturating_sub(r)..=(z + r).min(d - 1) {
            for i in x.saturating_sub(r)..=(x + r).min(w - 1) {
                let a = weight(i.abs_diff(x) as f32, j.abs_diff(z) as f32);
                if a == 0. {
                    continue;
                }
                let idx = j * w + i;
                let h = self.heights[idx];
                let target = match b.tool {
                    Tool::Raise => h + 1.,
                    Tool::Lower => h - 1.,
                    Tool::Flatten(v) => v,
                    Tool::Smooth => {
                        (self.sample(i.saturating_sub(1), j)
                            + self.sample((i + 1).min(w - 1), j)
                            + self.sample(i, j.saturating_sub(1))
                            + self.sample(i, (j + 1).min(d - 1)))
                            * 0.25
                    }
                    Tool::Cut | Tool::Fill => {
                        let cell = j.min(d - 2) * w + i.min(w - 2);
                        if self.holes[cell] != (b.tool == Tool::Cut) {
                            record(Change::Hole(cell, self.holes[cell]));
                            self.holes[cell] = b.tool == Tool::Cut;
                        }
                        continue;
                    }
                    Tool::Paint(_) => unreachable!(),
                };
                let value = h + (target - h) * a;
                if !value.is_finite() {
                    return Err("invalid height".into());
                }
                if h == value {
                    continue;
                }
                record(Change::Height(idx, h));
                if b.tool == Tool::Smooth {
                    updates.push((idx, value));
                } else {
                    self.heights[idx] = value;
                }
            }
        }
        for (idx, h) in updates {
            self.heights[idx] = h
        }
        Ok(())
    }

    /// Returns the sample counts along X and Z, including the outermost border.
    pub fn dimensions(&self) -> [usize; 2] {
        [self.width, self.heights.len() / self.width]
    }
    /// Returns the distance in metres between adjacent samples.
    pub fn spacing(&self) -> f32 {
        self.spacing
    }
    /// Returns the default layer repeat distance in metres.
    pub fn tile_metres(&self) -> f32 {
        self.tile_metres
    }
    /// Returns RGBA blend maps with four consecutive layer weights per texel.
    pub fn splats(&self) -> &[Texture] {
        &self.splats
    }
    /// Returns one normal and roughness map per layer, or an empty slice if none were supplied.
    pub fn detail(&self) -> &[Texture] {
        &self.detail
    }
    /// Returns the albedo and relief tiles in blend channel order.
    pub fn layers(&self) -> &[Texture] {
        &self.layers
    }
    /// Grid coordinates must lie inside dimensions().
    pub fn sample(&self, x: usize, z: usize) -> f32 {
        self.heights[z * self.width + x]
    }

    /// Bake a row-major navigation mask for a chunk. A cell must support
    /// both triangles at the requested maximum rise per horizontal metre.
    pub fn walkable_cells(&self, chunk: [usize; 2], max_grade: f32) -> Option<Vec<bool>> {
        let [w, d] = self.dimensions();
        let [cx, cz] = chunk;
        if cx >= w / CHUNK || cz >= d / CHUNK || !max_grade.is_finite() || max_grade < 0. {
            return None;
        }
        let rise = max_grade * self.spacing;
        let mut mask = Vec::with_capacity(CHUNK * CHUNK);
        bake_cells(
            &mut mask,
            rise,
            |x, z| self.sample(cx * CHUNK + x, cz * CHUNK + z),
            |x, z| self.hole(cx * CHUNK + x, cz * CHUNK + z),
        );
        Some(mask)
    }
    /// World height on the full-resolution triangles, independent of render LOD.
    pub fn height_at(&self, x: f32, world_z: f32) -> Option<f32> {
        let [w, d] = self.dimensions().map(|n| n - 1);
        if !(0. ..=w as f32 * self.spacing).contains(&x)
            || !(0. ..=d as f32 * self.spacing).contains(&world_z)
        {
            return None;
        }
        let x = x / self.spacing;
        let z = world_z / self.spacing;
        let i = (x as usize).min(w - 1);
        let j = (z as usize).min(d - 1);
        if self.hole(i, j) {
            return None;
        }
        Some(triangle_height(x - i as f32, z - j as f32, |dx, dz| {
            self.sample(i + dx, j + dz)
        }))
    }
}

fn triangle_height(u: f32, v: f32, sample: impl Fn(usize, usize) -> f32) -> f32 {
    let b = sample(1, 0);
    let c = sample(0, 1);
    if u + v <= 1. {
        sample(0, 0) * (1. - u - v) + b * u + c * v
    } else {
        sample(1, 1) * (u + v - 1.) + b * (1. - v) + c * (1. - u)
    }
}

fn bake_cells(
    mask: &mut Vec<bool>,
    rise: f32,
    sample: impl Fn(usize, usize) -> f32,
    hole: impl Fn(usize, usize) -> bool,
) {
    mask.clear();
    let limit = rise * rise;
    for z in 0..CHUNK {
        for x in 0..CHUNK {
            let b = sample(x + 1, z);
            let c = sample(x, z + 1);
            let ok = |a: f32| (a - b) * (a - b) + (a - c) * (a - c) <= limit;
            mask.push(!hole(x, z) && ok(sample(x, z)) && ok(sample(x + 1, z + 1)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn collision_follows_diagonal_and_includes_far_corner() {
        let t = Terrain {
            mobile: None,
            holes: vec![false; 4],
            width: 2,
            heights: vec![0., 2., 4., 10.],
            spacing: 2.,
            tile_metres: 1.,
            periods: vec![],
            splats: vec![],
            layers: vec![],
            detail: vec![],
        };
        assert_eq!(t.height_at(0.5, 0.5), Some(1.5));
        assert_eq!(t.height_at(1.5, 1.5), Some(6.5));
        assert_eq!(t.height_at(2., 2.), Some(10.));
        assert_eq!(t.height_at(-0.1, 0.), None);
        assert_eq!(t.height_at(f32::NAN, 1.), None);
    }
    #[test]
    fn stable_order_and_invalid_layer_counts() {
        let mut m = Manifest {
            heightmap: "h".into(),
            spacing: 1.,
            elevation: [0., 1.],
            splats: vec!["s".into()],
            layers: vec!["b".into(), "a".into()],
            tile_metres: 1.,
            periods: vec![],
            strokes: vec![],
            detail: vec![],
        };
        let json = m.json().unwrap();
        assert_eq!(
            serde_json::from_str::<Manifest>(&json)
                .unwrap()
                .json()
                .unwrap(),
            json
        );
        for n in [0, 5, 9, 33] {
            m.layers.resize(n, String::new());
            assert!(m.load(|_| panic!()).is_err());
        }
    }
}

pub mod stream;
