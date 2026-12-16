//! Portable diffuse lighting. All coordinates and colours are world-space and linear.
use crate::{Indices, Model};
use amper_client_core::glam::{Vec2, Vec3};
use half::f16;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};

/// Constant, X, Y and Z terms of cosine-convolved L1, in RGB order.
pub type Probe = [Vec3; 4];
/// Maximum total number of probes across all volumes in one bake.
pub const MAX_PROBES: usize = 262144;
/// Maximum edge length of a square lightmap atlas in texels.
pub const MAX_SIDE: usize = 1024;
/// A world-space box sampled on a regular grid of lighting probes.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Volume {
    /// Inclusive lower corner in metres and origin of the probe grid.
    pub min: Vec3,
    /// Inclusive upper corner in metres, which may fall between grid planes.
    pub max: Vec3,
    /// Positive finite distance in metres between adjacent probes on each axis.
    pub spacing: f32,
}
fn bad() -> io::Error {
    io::Error::other("invalid bake bounds, budget or asset format")
}
impl Volume {
    /// Returns probe counts along X, Y and Z, rounding each span up to whole cells plus one
    /// endpoint.
    ///
    /// # Errors
    /// Returns an error for nonfinite values, nonpositive spans or spacing, or a grid exceeding
    /// `MAX_PROBES`.
    pub fn dimensions(&self) -> io::Result<[usize; 3]> {
        let n = ((self.max - self.min) / self.spacing).ceil();
        if !self.min.is_finite()
            || !self.max.is_finite()
            || !n.is_finite()
            || !self.spacing.is_finite()
            || self.spacing <= 0.
            || n.min_element() < 1.
            || (n + 1.).element_product() > MAX_PROBES as f32
        {
            return Err(bad());
        }
        Ok(n.to_array().map(|x| x as usize + 1))
    }
}
/// Probe grids and lightmap chart assignments for a scene.
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Layout {
    /// Probe volumes in sampling order, with earlier volumes taking priority in overlaps.
    pub volumes: Vec<Volume>,
    /// First chart and exclusive end for each static entity.
    pub charts: BTreeMap<String, [usize; 2]>,
    /// Atlas edge length in texels, from zero for no atlas through `MAX_SIDE`.
    pub side: usize,
    /// Edge length of a square chart in texels, at least four for a nonempty atlas.
    pub tile: usize,
}
impl Layout {
    /// Assign UV1 to a fresh model before registration. Split corners at chart seams.
    pub fn prepare_static(&self, id: &str, model: &mut Model) -> io::Result<()> {
        let &[mut chart, end] = self.charts.get(id).ok_or_else(bad)?;
        if self.tile < 4
            || self.side > MAX_SIDE
            || self.side < self.tile
            || chart >= end
            || end > (self.side / self.tile).pow(2)
        {
            return Err(bad());
        }
        // Reject a mismatched source before mutating it, so callers can still render
        // the original model when a bake no longer applies.
        let mut count = 0;
        for mesh in &model.meshes {
            if mesh.skinned {
                return Err(bad());
            }
            for p in &mesh.primitives {
                if !p.indices.len().is_multiple_of(3)
                    || p.indices.iter().any(|i| i as usize >= p.vertices.len())
                    || p.colors
                        .iter()
                        .any(|colors| colors.len() != p.vertices.len())
                {
                    return Err(bad());
                }
                if let Some(coords) = &p.uv1 {
                    if coords.len() != p.vertices.len()
                        || coords.iter().flatten().any(|v| !(0.0..=1.0).contains(v))
                    {
                        return Err(bad());
                    }
                    count += 1;
                } else {
                    count += p.indices.len() / 3
                }
            }
        }
        if count != end - chart {
            return Err(bad());
        }
        let cols = self.side / self.tile;
        let uv = |i: usize, v: Vec2| {
            let origin = Vec2::new((i % cols) as f32, (i / cols) as f32) * self.tile as f32;
            ((origin + 1.5 + v * (self.tile - 3) as f32) / self.side as f32).to_array()
        };
        for mesh in &mut model.meshes {
            for p in &mut mesh.primitives {
                if let Some(coords) = &mut p.uv1 {
                    for v in coords {
                        *v = uv(chart, Vec2::from(*v));
                    }
                    chart += 1;
                } else {
                    let ids: Vec<_> = p.indices.iter().map(|i| i as usize).collect();
                    p.vertices = ids.iter().map(|&i| p.vertices[i]).collect();
                    for colors in &mut p.colors {
                        *colors = ids.iter().map(|&i| colors[i]).collect()
                    }
                    p.indices = Indices::U32((0..ids.len() as u32).collect());
                    p.uv1 = Some(
                        (0..ids.len())
                            .map(|i| uv(chart + i / 3, [Vec2::ZERO, Vec2::X, Vec2::Y][i % 3]))
                            .collect(),
                    );
                    chart += ids.len() / 3;
                }
            }
        }
        debug_assert_eq!(chart, end);
        Ok(())
    }
}
/// Baked diffuse lighting for probe sampling and static lightmaps.
pub struct BakedGi {
    layout: Layout,
    probes: Vec<Probe>,
    /// Linear RGBM with a range of 16.
    atlas: Vec<u8>,
}
impl BakedGi {
    /// Validate all storage before a renderer can upload the atlas.
    pub fn new(layout: Layout, probes: Vec<Probe>, atlas: Vec<u8>) -> io::Result<Self> {
        if Self::sizes(&layout)? != (probes.len(), atlas.len())
            || probes
                .iter()
                .flatten()
                .any(|v| !v.is_finite() || v.abs().max_element() > 65504.)
        {
            return Err(bad());
        }
        Ok(Self {
            layout,
            probes,
            atlas,
        })
    }
    /// Returns the probe grids and chart assignments for this bake.
    pub fn layout(&self) -> &Layout {
        &self.layout
    }
    /// Returns probes in volume order, with X varying fastest, then Y, then Z.
    pub fn probes(&self) -> &[Probe] {
        &self.probes
    }
    /// Returns four bytes per texel in linear RGBM format with a range of 16.
    pub fn atlas(&self) -> &[u8] {
        &self.atlas
    }

    fn sizes(layout: &Layout) -> io::Result<(usize, usize)> {
        if layout.side > MAX_SIDE
            || (layout.side > 0 && layout.tile < 4)
            || layout
                .charts
                .values()
                .any(|&[a, b]| layout.tile < 4 || a >= b || b > (layout.side / layout.tile).pow(2))
        {
            return Err(bad());
        }
        let mut count = 0;
        for volume in &layout.volumes {
            count += volume.dimensions()?.iter().product::<usize>();
            if count > MAX_PROBES {
                return Err(bad());
            }
        }
        Ok((count, layout.side * layout.side * 4))
    }
    /// Encodes the layout, half-precision probe coefficients and atlas as an AGI file.
    ///
    /// # Errors
    /// Returns an error for invalid storage sizes, layout serialization failure or nonfinite
    /// half-precision coefficients.
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        if Self::sizes(&self.layout)? != (self.probes.len(), self.atlas.len()) {
            return Err(bad());
        }
        let meta = serde_json::to_vec(&self.layout)?;
        let mut out = b"AGI\x01".to_vec();
        out.extend((meta.len() as u32).to_le_bytes());
        out.extend(meta);
        for v in self.probes.iter().flatten() {
            for x in v.to_array() {
                let h = f16::from_f32(x);
                if !h.is_finite() {
                    return Err(bad());
                }
                out.extend(h.to_le_bytes());
            }
        }
        out.extend(&self.atlas);
        Ok(out)
    }
    /// Reads a complete version 1 AGI file.
    ///
    /// # Errors
    /// Returns an error for an invalid header or layout, mismatched data lengths or nonfinite probe
    /// coefficients.
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let mut bytes = bytes.strip_prefix(b"AGI\x01").ok_or_else(bad)?;
        let len =
            u32::from_le_bytes(bytes.split_off(..4).ok_or_else(bad)?.try_into().unwrap()) as usize;
        let layout = serde_json::from_slice(bytes.split_off(..len).ok_or_else(bad)?)?;
        let (count, size) = Self::sizes(&layout)?;
        if bytes.len() != count * 24 + size {
            return Err(bad());
        }
        let mut probes = vec![[Vec3::ZERO; 4]; count];
        for v in probes.iter_mut().flatten() {
            *v = Vec3::from(std::array::from_fn::<_, 3, _>(|_| {
                let x = f16::from_le_bytes([bytes[0], bytes[1]]);
                bytes = &bytes[2..];
                x.to_f32()
            }));
            if !v.is_finite() {
                return Err(bad());
            }
        }
        Ok(Self {
            layout,
            probes,
            atlas: bytes.to_vec(),
        })
    }
    /// First containing volume wins. X varies fastest.
    pub fn sample(&self, p: Vec3) -> Option<Probe> {
        let mut offset = 0;
        for v in &self.layout.volumes {
            let [nx, ny, nz] = v.dimensions().ok()?;
            if p.cmpge(v.min).all() && p.cmple(v.max).all() {
                let q = (p - v.min) / v.spacing;
                let mut sum = [Vec3::ZERO; 4];
                for i in 0..8 {
                    let mut index = offset;
                    let mut weight = 1.;
                    for (axis, (size, stride)) in
                        [(nx, 1), (ny, nx), (nz, nx * ny)].into_iter().enumerate()
                    {
                        let bit = (i >> axis) & 1;
                        index += ((q[axis] as usize + bit).min(size - 1)) * stride;
                        let f = q[axis].fract();
                        weight *= if bit == 1 { f } else { 1. - f };
                    }
                    for (s, c) in sum.iter_mut().zip(self.probes.get(index)?) {
                        *s += *c * weight
                    }
                }
                return Some(sum);
            }
            offset += nx * ny * nz;
        }
        None
    }
    /// Samples a world position in metres and packs two half-precision coefficients per word, first
    /// in the low bits. Positions outside all volumes yield six zeros.
    pub fn packed_sample(&self, p: Vec3) -> [u32; 6] {
        let sh = self.sample(p).unwrap_or_default();
        std::array::from_fn(|i| {
            let h = |j: usize| u32::from(f16::from_f32(sh[j / 3][j % 3]).to_bits());
            h(i * 2) | (h(i * 2 + 1) << 16)
        })
    }
}

#[test]
fn bake_roundtrip_and_interpolation() {
    let gi = BakedGi {
        layout: Layout {
            volumes: vec![Volume {
                min: Vec3::ZERO,
                max: Vec3::ONE,
                spacing: 1.,
            }],
            tile: 8,
            ..Default::default()
        },
        probes: (0..8).map(|i| [Vec3::splat(i as f32); 4]).collect(),
        atlas: vec![],
    };
    let bytes = gi.encode().unwrap();
    for end in 0..bytes.len() {
        assert!(BakedGi::decode(&bytes[..end]).is_err())
    }
    let decoded = BakedGi::decode(&bytes).unwrap();
    assert_eq!(
        decoded.sample(Vec3::splat(0.5)),
        Some([Vec3::splat(3.5); 4])
    );
    assert_eq!(decoded.sample(Vec3::ONE), Some([Vec3::splat(7.); 4]));
    assert_eq!(decoded.sample(Vec3::X), Some([Vec3::ONE; 4]));
    assert_eq!(decoded.sample(-Vec3::Y), None);
}

#[test]
fn bake_signed_coefficients_and_volume_offsets() {
    let volume = |x| Volume {
        min: Vec3::X * x,
        max: Vec3::X * x + Vec3::ONE,
        spacing: 1.,
    };
    let layout = Layout {
        volumes: vec![volume(-2.), volume(0.)],
        ..Default::default()
    };
    let mut probes = vec![[Vec3::ZERO; 4]; 8];
    for index in 0..8 {
        let p = Vec3::new(
            (index & 1) as f32,
            ((index >> 1) & 1) as f32,
            ((index >> 2) & 1) as f32,
        );
        probes.push([Vec3::ONE, -p, p * 2., -p * 4.]);
    }
    let gi = BakedGi::new(layout, probes, vec![]).unwrap();
    let p = Vec3::new(0.25, 0.75, 0.5);
    assert_eq!(gi.sample(p), Some([Vec3::ONE, -p, p * 2., -p * 4.]));
    assert_eq!(gi.sample(-Vec3::X), Some([Vec3::ZERO; 4]));
    let packed = gi.packed_sample(p);
    assert_eq!(f16::from_bits((packed[1] >> 16) as u16).to_f32(), -0.25);
    assert_eq!(f16::from_bits((packed[5] >> 16) as u16).to_f32(), -2.);
}

#[test]
fn bake_rejects_invalid_atlas_storage() {
    let mut layout = Layout {
        charts: [("empty".into(), [0, 0])].into(),
        ..Default::default()
    };
    assert!(
        layout
            .prepare_static("empty", &mut Model::default())
            .is_err()
    );
    assert!(BakedGi::new(layout.clone(), vec![], vec![]).is_err());
    layout.side = 8;
    layout.tile = 8;
    layout.charts.clear();
    assert!(BakedGi::new(layout, vec![], vec![0; 255]).is_err());
}
