//! Import a shaped outline into a linear, multi-channel signed distance field.
use fdsm::{
    bezier::scanline::FillRule, generate::generate_msdf, render::correct_sign_msdf, shape::Shape,
    transform::Transform,
};
use fdsm::{
    bezier::{Point, Segment},
    shape::Contour,
};
use nalgebra::{Affine2, Matrix3};
use skrifa::{
    FontRef, GlyphId, MetadataProvider,
    instance::{LocationRef, Size},
    outline::{DrawSettings, OutlinePen},
    raw::TableProvider,
};

/// Keep the original curves for distance evaluation, including the closing edge.
#[derive(Default)]
struct Outline {
    shape: Shape<Contour>,
    pen: Point,
    first: Point,
}

/// The whole weights the `wght` axis of a variable font reaches, or `None` for a font without one.
pub fn weight_range(data: &[u8], index: u32) -> Option<[u16; 2]> {
    let axes = FontRef::from_index(data, index).ok()?.axes();
    let axis = axes.get_by_tag(skrifa::Tag::new(b"wght"))?;
    let range = [axis.min_value().ceil(), axis.max_value().floor()].map(|weight| weight as u16);
    (range[0] <= range[1]).then_some(range)
}

fn point(x: f32, y: f32) -> Point {
    Point::new(x.into(), y.into())
}
impl Outline {
    fn push(&mut self, edge: Segment) {
        self.pen = edge.end();
        if let Some(contour) = self.shape.contours.last_mut() {
            contour.segments.push(edge);
        }
    }
}
impl OutlinePen for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        self.pen = point(x, y);
        self.first = self.pen;
        self.shape.contours.push(Contour::default());
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.push(Segment::line(self.pen, point(x, y)));
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.push(Segment::quad(self.pen, point(cx, cy), point(x, y)));
    }
    fn curve_to(&mut self, cx: f32, cy: f32, dx: f32, dy: f32, x: f32, y: f32) {
        self.push(Segment::cubic(
            self.pen,
            point(cx, cy),
            point(dx, dy),
            point(x, y),
        ));
    }
    fn close(&mut self) {
        if self.first != self.pen {
            self.push(Segment::line(self.pen, self.first));
        }
    }
}

/// Full distance range, in atlas pixels.
pub const RANGE: f32 = 8.0;

/// A padded distance field for a single glyph.
pub struct FontTile {
    /// Offset from the glyph origin to the tile's top left in atlas pixels, with Y increasing
    /// downwards.
    pub offset: [f32; 2],
    /// Linear RGB8 distance samples spanning [`RANGE`] atlas pixels.
    pub pixels: image::RgbImage,
}

/// The caller caches tiles by face, glyph ID and em size. Bitmap strikes and
/// empty outlines return None so that the normal raster path can handle them.
pub fn import_msdf(bytes: &[u8], index: u32, glyph: u16, em: u16) -> Option<FontTile> {
    let face = FontRef::from_index(bytes, index).ok()?;
    if face.colr().is_ok() || face.cbdt().is_ok() {
        return None;
    }
    let id = GlyphId::new(glyph.into());
    let location = LocationRef::default();
    let b = face.glyph_metrics(Size::unscaled(), location).bounds(id)?;
    // TrueType fonts store this box beside the outline, so a damaged file can turn it inside out.
    // Without this check the tile could get a width of 0, which `fdsm` reads out of bounds.
    if b.x_min >= b.x_max || b.y_min >= b.y_max {
        return None;
    }
    let s = f64::from(em) / f64::from(face.head().ok()?.units_per_em());
    let pad = f64::from(RANGE) / 2. + 1.;
    let x = (f64::from(b.x_min) * s).floor() - pad;
    let y = (-f64::from(b.y_max) * s).floor() - pad;
    let w = (f64::from(b.x_max) * s - x + pad).ceil() as u32;
    let h = (-f64::from(b.y_min) * s - y + pad).ceil() as u32;
    // A size is 0 as well when a damaged file states no units per em.
    if em == 0 || !(1..=256).contains(&w) || !(1..=256).contains(&h) {
        return None;
    }
    let mut outline = Outline::default();
    face.outline_glyphs()
        .get(id)?
        .draw(
            DrawSettings::unhinted(Size::unscaled(), location),
            &mut outline,
        )
        .ok()?;
    outline.close();
    let mut shape = outline.shape;
    shape.contours.retain(|c| !c.segments.is_empty());
    if shape.contours.is_empty() {
        return None;
    }
    shape.transform(&Affine2::from_matrix_unchecked(Matrix3::new(
        s, 0., -x, 0., -s, -y, 0., 0., 1.,
    )));
    let colored = Shape::edge_coloring_simple(shape, 0.03, 69441337420);
    let shape = colored.prepare();
    let mut pixels = image::Rgb32FImage::new(w, h);
    generate_msdf(&shape, RANGE.into(), &mut pixels);
    correct_sign_msdf(&mut pixels, &shape, FillRule::Nonzero);
    fdsm::correct_error::correct_error_msdf(
        &mut pixels,
        &colored,
        &shape,
        RANGE.into(),
        &Default::default(),
    );
    let pixels = image::DynamicImage::ImageRgb32F(pixels).into_rgb8();
    Some(FontTile {
        offset: [x as f32, y as f32],
        pixels,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn import_outline() {
        let data = include_bytes!("../../../tests/golden/ui-kit/fonts/Inter-Regular.ttf");
        let a = FontRef::from_index(data, 0)
            .unwrap()
            .charmap()
            .map('A')
            .unwrap();
        let tile = import_msdf(data, 0, a.to_u32() as u16, 32).unwrap();
        assert!(tile.offset[1] < 0.);
        assert!(tile.pixels.pixels().any(|p| p[0] != p[1]));
        assert!(tile.pixels.pixels().any(|p| p.0.iter().all(|&v| v > 128)));
        assert!(import_msdf(&[], 0, 0, 32).is_none());
    }

    #[test]
    fn a_glyph_box_turned_inside_out_or_empty_gives_no_tile() {
        let mut data =
            include_bytes!("../../../tests/golden/ui-kit/fonts/Inter-Regular.ttf").to_vec();
        let id = |character| {
            let face = FontRef::from_index(&data, 0).unwrap();
            face.charmap().map(character).unwrap().to_u32() as u16
        };
        let (a, space) = (id('A'), id(' '));
        assert!(import_msdf(&data, 0, space, 32).is_none());

        let long = |at: usize| u32::from_be_bytes(*data[at..].first_chunk().unwrap()) as usize;
        let table = |tag: &[u8; 4]| {
            let record = (12_usize..)
                .step_by(16)
                .find(|&at| data[at..].starts_with(tag));
            long(record.unwrap() + 8)
        };
        assert_eq!(data[table(b"head") + 51], 1, "offsets of four bytes");
        // The header of a glyph: contour count, then the least x and y, then the greatest x and y.
        let units = table(b"head") + 18;
        let header = table(b"glyf") + long(table(b"loca") + 4 * usize::from(a));
        for greatest in [header + 6, header + 8] {
            let least = greatest - 4;
            let kept = [data[greatest], data[greatest + 1]];
            for value in [i16::MIN.to_be_bytes(), [data[least], data[least + 1]]] {
                data[greatest..greatest + 2].copy_from_slice(&value);
                assert!(import_msdf(&data, 0, a, 32).is_none());
            }
            data[greatest..greatest + 2].copy_from_slice(&kept);
        }
        assert!(import_msdf(&data, 0, a, 32).is_some());
        data[units..units + 2].fill(0);
        assert!(import_msdf(&data, 0, a, 32).is_none());
    }
}

/// Portable import artifact for one face and resolution. Store alongside the
/// original font. The original remains necessary for shaping and cache misses.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct FontAtlas {
    version: u32,
    digest: [u8; 32],
    index: u32,
    em: u16,
    tiles: std::collections::BTreeMap<u16, StoredTile>,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredTile {
    size: [u32; 2],
    offset: [f32; 2],
    rgb: Vec<u8>,
}
fn digest(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).into()
}
impl FontAtlas {
    /// Bake the glyphs reached by the project's shaped strings, including ligatures.
    pub fn bake(
        bytes: &[u8],
        index: u32,
        em: u16,
        ids: impl IntoIterator<Item = u16>,
    ) -> Option<Self> {
        FontRef::from_index(bytes, index).ok()?;
        if !matches!(em, 32 | 48) {
            return None;
        }
        let tiles = ids
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .filter_map(|id| {
                let tile = import_msdf(bytes, index, id, em)?;
                Some((
                    id,
                    StoredTile {
                        size: tile.pixels.dimensions().into(),
                        offset: tile.offset,
                        rgb: tile.pixels.into_raw(),
                    },
                ))
            })
            .collect();
        Some(Self {
            version: 1,
            digest: digest(bytes),
            index,
            em,
            tiles,
        })
    }
    /// Checks the font digest, face index, atlas version, resolution and tile storage.
    pub fn matches(&self, data: &[u8], index: u32) -> bool {
        self.version == 1
            && self.index == index
            && self.digest == digest(data)
            && matches!(self.em, 32 | 48)
            && self.tiles.values().all(|t| {
                let [w, h] = t.size;
                (1..=256).contains(&w)
                    && (1..=256).contains(&h)
                    && t.rgb.len() == (w * h * 3) as usize
                    && t.offset.iter().all(|v| v.is_finite() && v.abs() < 4096.)
            })
    }
    /// Adds the tiles of another atlas of the same font, face and resolution. Where both have a
    /// glyph, the added one stays.
    /// # Errors
    /// Hands back an atlas of another font file, face or resolution.
    pub fn extend(&mut self, other: Self) -> Result<(), Self> {
        if (self.digest, self.index, self.em) != (other.digest, other.index, other.em) {
            return Err(other);
        }
        self.tiles.extend(other.tiles);
        Ok(())
    }
    /// Returns the baked resolution in pixels per em, 32 or 48 for a validated atlas.
    pub fn em(&self) -> u16 {
        self.em
    }
    /// Returns the glyph's size and offset in atlas pixels and packed RGB8 bytes, or `None` on a
    /// cache miss.
    pub fn get(&self, glyph: u16) -> Option<([u32; 2], [f32; 2], &[u8])> {
        let tile = self.tiles.get(&glyph)?;
        Some((tile.size, tile.offset, &tile.rgb))
    }
    /// Returns the total capacity in bytes of all tile pixel buffers.
    pub fn pixel_bytes(&self) -> usize {
        self.tiles.values().map(|t| t.rgb.capacity()).sum()
    }
}
#[test]
fn persistent_atlas_round_trip() {
    let data = include_bytes!("../../../tests/golden/ui-kit/fonts/Inter-Regular.ttf");
    let atlas = FontAtlas::bake(data, 0, 32, [2, 2]).unwrap();
    let bytes = serde_json::to_vec(&atlas).unwrap();
    let decoded: FontAtlas = serde_json::from_slice(&bytes).unwrap();
    assert!(decoded.matches(data, 0));
    assert!(!decoded.matches(b"replaced", 0));
    assert_eq!(decoded.get(2).unwrap(), atlas.get(2).unwrap());
}
