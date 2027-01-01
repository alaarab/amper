//! Replay actual tile requests through the same padded shelves as the renderer,
//! without the runtime limit or eviction. No text or pixel data is retained.
use super::*;
use std::collections::BTreeMap;

/// Demand across a sequence of composed frames, with each raster counted once.
#[derive(Debug, Default)]
pub struct GlyphReport {
    /// Width and height of a page in texels.
    pub side: u32,
    /// Shared pages needed for all faces and effects together, in request order.
    pub pages: usize,
    /// Runtime capacity for those pages, excluding the reserved number page.
    pub capacity: usize,
    /// Whether the separate page for floating numbers was used.
    pub numbers: bool,
    /// Tiles too large even for an empty page, excluded from the page count.
    pub oversized: usize,
    /// Rows sorted by face, weight and raster size.
    pub fonts: Vec<GlyphRow>,
}

/// One face, weight and raster size from a glyph measurement.
#[derive(Debug)]
pub struct GlyphRow {
    /// PostScript name of the actual face, including font fallbacks.
    pub font: String,
    /// Weight selected by shaping.
    pub weight: u16,
    /// Raster size in pixels. Shared distance fields use their atlas em size.
    pub size: u16,
    /// Distinct raster keys, including subpixel positions and effects.
    pub tiles: usize,
    /// Texels including all colour or distance planes and their gutters.
    pub texels: u64,
    /// Pages needed by this row in isolation. Rows can share pages.
    pub pages: usize,
}

impl std::fmt::Display for GlyphReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "{} of {} shared pages ({} px), {} number page, {} oversized",
            self.pages,
            self.capacity,
            self.side,
            usize::from(self.numbers),
            self.oversized
        )?;
        for row in &self.fonts {
            writeln!(
                f,
                "{} weight {} at {} px, {} tiles, {} padded texels, {} pages alone",
                row.font, row.weight, row.size, row.tiles, row.texels, row.pages
            )?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Requests {
    pub(super) sizes: IdMap<(CacheKey, u32), [u32; 2]>,
    pub(super) numbers: bool,
}

#[derive(Default)]
struct Packing(Vec<Shelf>);

impl Packing {
    fn place(&mut self, [w, h]: [u32; 2]) -> bool {
        if self
            .0
            .iter_mut()
            .any(|s| s.place(w, h, GLYPH_SIDE).is_some())
        {
            return true;
        }
        let mut shelf = Shelf::default();
        if shelf.place(w, h, GLYPH_SIDE).is_none() {
            return false;
        }
        self.0.push(shelf);
        true
    }
}

impl Text {
    pub(crate) fn start_report(&mut self) {
        self.atlas.requests = Some(Box::default());
    }

    pub(crate) fn finish_report(&mut self) -> GlyphReport {
        let requests = self.atlas.requests.take().expect("measurement started");
        let mut shared = Packing::default();
        let mut rows = BTreeMap::new();
        let mut oversized = 0;
        for ((key, _), size) in requests.sizes {
            let font = self
                .fonts
                .db()
                .face(key.font_id)
                .map_or("unknown", |face| &face.post_script_name);
            let row = (
                font,
                key.font_weight.0,
                f32::from_bits(key.font_size_bits) as u16,
            );
            let (packing, tiles, texels) = rows.entry(row).or_insert((Packing::default(), 0, 0));
            if !shared.place(size) {
                oversized += 1;
            }
            packing.place(size);
            *tiles += 1;
            *texels += u64::from(size[0] + 2) * u64::from(size[1] + 2);
        }
        GlyphReport {
            side: GLYPH_SIDE,
            pages: shared.0.len(),
            capacity: GLYPH_PAGES as usize - 1,
            numbers: requests.numbers,
            oversized,
            fonts: rows
                .into_iter()
                .map(
                    |((font, weight, size), (packing, tiles, texels))| GlyphRow {
                        font: font.to_owned(),
                        weight,
                        size,
                        tiles,
                        texels,
                        pages: packing.0.len(),
                    },
                )
                .collect(),
        }
    }
}
