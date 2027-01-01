//! A single extra coverage page for faces that could not enter the cache.
//! Pack only quads that survived clipping. They keep their original geometry
//! even if this page has to store a smaller mask.
use super::*;

#[derive(Default)]
pub(super) struct Overflow {
    pub(super) page: Page,
    quads: Vec<(usize, CacheKey)>,
    current: IdMap<CacheKey, Blit>,
    previous: IdMap<CacheKey, Blit>,
}

impl Overflow {
    pub(super) fn cpu_bytes(&self) -> usize {
        self.page.pixels.capacity()
            + vec_bytes(&self.quads)
            + map_entry_bytes(&self.current)
            + map_entry_bytes(&self.previous)
    }

    // At the smallest size each padded mask fits in a 4 by 4 cell even on
    // the web. That leaves a cell for every quad, including a full modal.
    fn pack(&mut self, missing: &IdMap<(CacheKey, u32), MissingGlyph, rustc_hash::FxBuildHasher>) {
        const { assert!((GLYPH_SIDE / 4).pow(2) as usize >= 2 * crate::draw::MAX_QUADS) };
        let mut divisor = 1;
        loop {
            let mut shelf = Shelf::default();
            let fits = self.current.iter_mut().all(|(&key, area)| {
                let [w, h] = missing[&(key, 0)].face_size.map(|v| v.div_ceil(divisor));
                let Some([x, y]) = shelf.place(w, h, GLYPH_SIDE) else {
                    return false;
                };
                *area = Blit { x, y, w, h };
                true
            });
            if fits {
                self.page.shelf = shelf;
                return;
            }
            divisor *= 2;
        }
    }
}

impl Text {
    // The main cache can keep its eviction schedule. Never overwrite pixels
    // referenced by a quad already emitted this frame.
    #[inline]
    pub(super) fn draw_face(
        &mut self,
        paint: &mut Paint,
        key: CacheKey,
        tile: Option<Tile>,
        at: Vec2,
        scale: f32,
        colour: Rgba,
    ) -> Option<[f32; 2]> {
        let (offset, height) = if let Some(tile) = tile {
            draw_tile(paint, tile, at, scale, colour, false);
            (tile.offset.y, tile.region.h)
        } else {
            if self.atlas.missing.is_empty() {
                return None;
            }
            self.draw_missing_face(paint, key, at, scale, colour)?
        };
        let y = at.y + offset * scale;
        Some([y + 0.5 * scale, y + (height as f32 - 0.5) * scale])
    }

    #[cold]
    pub(super) fn draw_missing_face(
        &mut self,
        paint: &mut Paint,
        key: CacheKey,
        at: Vec2,
        scale: f32,
        colour: Rgba,
    ) -> Option<(f32, u32)> {
        let missing = self.atlas.missing.get(&(key, 0))?;
        let [w, h] = missing.face_size;
        let index = paint.instances.len();
        paint.add(
            Rect::new(
                at + missing.offset * scale,
                Vec2::new(w as f32, h as f32) * scale,
            ),
            colour,
            Brush::Glyph {
                uv: [0.; 4],
                page: 0,
                sdf: false,
                sdf_edge: [0.; 2],
            },
        );
        if paint.instances.len() > index {
            self.atlas.overflow.quads.push((index, key));
        }
        Some((missing.offset.y, h))
    }

    /// Resolve the overflow UVs before world quads are compacted.
    pub(crate) fn finish_faces(&mut self, paint: &mut Paint) {
        let atlas = &mut self.atlas;
        let overflow = &mut atlas.overflow;
        if overflow.quads.is_empty() {
            return;
        }
        for &(_, key) in &overflow.quads {
            overflow.current.entry(key).or_insert(Blit {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            });
        }
        overflow.pack(&atlas.missing);
        let page = &mut overflow.page;
        let layer = *page.layer.get_or_insert_with(|| {
            atlas.layers += 1;
            atlas.layers - 1
        });
        if overflow.current != overflow.previous {
            let [_, height] = page.shelf.occupied();
            let len = (height * GLYPH_SIDE) as usize;
            page.pixels.clear();
            page.pixels.reserve_exact(len);
            page.pixels.resize(len, 0);
            for (&key, &area) in &overflow.current {
                let Some(image) = self.swash.get_image_uncached(&mut self.fonts, key) else {
                    continue;
                };
                let (w, h) = (image.placement.width, image.placement.height);
                let channels = if image.content == SwashContent::Mask {
                    1
                } else {
                    4
                };
                // Max pooling preserves thin strokes. Colour glyphs use their alpha mask.
                for (i, pixel) in image.data.chunks_exact(channels).enumerate() {
                    let x = (i as u32 % w) * area.w / w;
                    let y = (i as u32 / w) * area.h / h;
                    let out = &mut page.pixels[((area.y + y) * GLYPH_SIDE + area.x + x) as usize];
                    *out = (*out).max(pixel[channels - 1]);
                }
            }
            // Include cleared gutters in the upload.
            page.dirty = page.bounds();
        }
        for (index, key) in overflow.quads.drain(..) {
            paint.instances[index].place_glyph(layer, overflow.current[&key]);
        }
        std::mem::swap(&mut overflow.current, &mut overflow.previous);
        overflow.current.clear();
    }
}
