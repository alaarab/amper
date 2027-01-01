pub mod locale;
mod overflow;
#[cfg(feature = "dev")]
pub(crate) mod report;
mod rich;
use crate::{
    LabelEffects, Rgba,
    data::{FontStyle, TextOverflow},
    draw::{Blit, Brush, GLYPH_PAGES, GLYPH_SIDE, Paint, Rect, Renderer, Shelf, alpha},
    world::TextEffect,
};
use amper_client_core::{DataPath, Error, IdMap, map_entry_bytes, vec_bytes};
use amper_render::wgpu::Queue;
use cosmic_text::{
    Attrs, Buffer, CacheKey, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Wrap,
    fontdb,
};
use glam::Vec2;
pub use rich::{RichText, TextAlign};
use unicode_segmentation::UnicodeSegmentation;

const FAST: &[u8] = b"0123456789 .,/:+-%kmsx";
const SDF: &[u8] = b"0123456789+-%k";
const SPREAD: u32 = 8;
/// Frames between two attempts to make room for text that needs more than all pages.
const CROWDED_PAUSE: u32 = 256;
/// Initial gap between rounds when the visible glyphs look small enough to fit.
const CROWDED_CHANGE: u32 = 16;
/// ASCII glyphs rasterised per frame for sizes first laid out after load.
const WARM_PER_FRAME: usize = 48;
/// Sizes waiting to be warmed. A resize or a UI-scale drag passes through many sizes; the
/// oldest are dropped, and whatever is drawn at them is rasterised on demand anyway.
const WARM_QUEUE: usize = 64;

/// The printable ASCII glyphs of one font at one size still to be rasterised, from `next`.
struct Warming {
    style: FontStyle,
    pixels: TextSize,
    next: u8,
}

#[derive(Clone, Copy)]
struct Glyph {
    key: CacheKey,
    tile: Option<Tile>,
    at: Vec2,
    cluster: usize,
    end: usize,
    edges: [f32; 2],
    line_top: f32,
}

#[derive(Clone, Copy)]
struct Tile {
    channels: u8,
    scale: f32,
    page: u32,
    layer: u32,
    region: Blit,
    offset: Vec2,
}

#[derive(Default)]
struct Page {
    layer: Option<u32>,
    pixels: Vec<u8>,
    shelf: Shelf,
    used: u64,
    /// The atlas generation in which the page was last emptied.
    emptied: u64,
    dirty: Option<Blit>,
}

impl Page {
    fn allocate(&mut self, width: u32, height: u32) -> Option<Blit> {
        let [x, y] = self.shelf.place(width, height, GLYPH_SIDE)?;
        // Keep the atlas stride for batched uploads, allocating only as glyph rows are used.
        let len = ((y + height + 1) * GLYPH_SIDE) as usize;
        if len > self.pixels.capacity() {
            let capacity = (self.pixels.capacity() * 2)
                .max(len)
                .min((GLYPH_SIDE * GLYPH_SIDE) as usize);
            self.pixels.reserve_exact(capacity - self.pixels.len());
        }
        if len > self.pixels.len() {
            self.pixels.resize(len, 0);
        }
        Some(Blit {
            x,
            y,
            w: width,
            h: height,
        })
    }

    fn write(&mut self, area: Blit, source: &[u8]) {
        for row in 0..area.h {
            let dst = ((area.y + row) * GLYPH_SIDE + area.x) as usize;
            let src = (row * area.w) as usize;
            self.pixels[dst..dst + area.w as usize]
                .copy_from_slice(&source[src..src + area.w as usize]);
        }
        self.dirty = Some(self.dirty.map_or(area, |previous| previous.union(area)));
    }

    fn reset(&mut self) {
        self.dirty = self.bounds();
        self.shelf = Shelf::default();
        self.pixels.fill(0);
    }

    fn bounds(&self) -> Option<Blit> {
        let [w, h] = self.shelf.occupied();
        (w > 0).then_some(Blit { x: 0, y: 0, w, h })
    }
}

fn fits_page(size: [u32; 2]) -> bool {
    size.into_iter().all(|side| side <= GLYPH_SIDE - 2)
}

struct MissingGlyph {
    size: [u32; 2],
    face_size: [u32; 2],
    offset: Vec2,
    requested: u64,
}

#[derive(Default)]
struct Atlas {
    pages: [Page; GLYPH_PAGES as usize],
    layers: u32,
    // Keys come from the shaper and the requested field size.
    glyphs: IdMap<(CacheKey, u32), Option<Tile>, rustc_hash::FxBuildHasher>,
    frame: u64,
    generation: u64,
    retry_next_frame: bool,
    /// Frames since the start of this round, zero outside crowding.
    crowded: u32,
    gap: u32,
    /// Padded areas of distinct tiles drawn this frame while crowded. Failed placements
    /// already have their own set in `missing`.
    visible: IdMap<(CacheKey, u32), u32, rustc_hash::FxBuildHasher>,
    /// The size of each glyph that found no room, so that it is not rasterised in every frame.
    missing: IdMap<(CacheKey, u32), MissingGlyph, rustc_hash::FxBuildHasher>,
    /// The size of the last area that found no room.
    refused: [u32; 2],
    face_size: [u32; 2],
    offset: Vec2,
    overflow: overflow::Overflow,
    #[cfg(feature = "dev")]
    requests: Option<Box<report::Requests>>,
    /// Set while glyphs are prepared that no text shows yet: they take only spare room.
    preparing: bool,
    /// A prepared glyph found no spare room.
    no_spare: bool,
}

impl Atlas {
    fn all_pages(&self) -> impl Iterator<Item = &Page> {
        self.pages.iter().chain([&self.overflow.page])
    }

    fn reset_page(&mut self, i: usize) {
        self.pages[i].reset();
        self.generation = self.generation.wrapping_add(1);
        self.pages[i].emptied = self.generation;
    }

    /// The page to empty next, unless this frame uses them all. In play every page was used in the
    /// last frame, so the one emptied longest ago follows: the pages take turns, and each loses
    /// the glyphs nobody shows. Prepared glyphs never take a page that the last frame showed.
    fn oldest(&self) -> Option<usize> {
        let shown =
            |used: u64| used == self.frame || self.preparing && used.wrapping_add(1) == self.frame;
        (0..self.pages.len() - 1)
            .filter(|&i| !shown(self.pages[i].used))
            .min_by_key(|&i| (self.pages[i].used, self.pages[i].emptied))
    }

    fn evict(&mut self, i: usize) {
        self.glyphs
            .retain(|_, tile| tile.is_some_and(|tile| tile.page as usize != i));
        self.reset_page(i);
    }

    fn tracking_tiles(&self) -> bool {
        #[cfg(feature = "dev")]
        if self.requests.is_some() {
            return true;
        }
        self.crowded != 0
    }

    fn record_size(&mut self, _glyph: (CacheKey, u32), _size: [u32; 2]) {
        #[cfg(feature = "dev")]
        if !self.preparing
            && let Some(requests) = &mut self.requests
        {
            requests.sizes.insert(_glyph, _size);
        }
    }

    fn note_tile(&mut self, glyph: (CacheKey, u32), tile: Tile) {
        if self.tracking_tiles() {
            // Colour and distance fields stack their planes with two rows between them.
            let height = if tile.channels == 1 {
                tile.region.h
            } else {
                (tile.region.h + 2) * u32::from(tile.channels)
            };
            self.record_size(glyph, [tile.region.w, height]);
            if self.crowded != 0 {
                self.visible
                    .insert(glyph, (tile.region.w + 2) * (height + 2));
            }
        }
    }

    fn cached(&mut self, glyph: (CacheKey, u32)) -> Option<Option<Tile>> {
        let cached = *self.glyphs.get(&glyph)?;
        if let Some(tile) = cached {
            self.pages[tile.page as usize].used = self.frame;
            self.note_tile(glyph, tile);
        }
        Some(cached)
    }

    /// Called after discarding failures that were not requested again.
    fn visible_area(&self) -> u64 {
        let found = self.visible.values().map(|&area| u64::from(area));
        let missing = self.missing.values().map(|glyph| {
            let [w, h] = glyph.size;
            u64::from((w + 2) * (h + 2))
        });
        found.chain(missing).sum()
    }

    /// A single visible glyph can pin a page of obsolete tiles. Give each evictable page
    /// one turn before waiting for another round.
    fn make_room(&mut self) {
        // Shelf leaves the tail of each row unused and raises it to its tallest tile.
        // Allow a quarter for these gaps, equivalent to losing one tile per four across.
        const ROOM: u64 = ((GLYPH_PAGES - 1) * GLYPH_SIDE * GLYPH_SIDE * 3 / 4) as u64;
        if self.crowded == 0 {
            self.gap = CROWDED_CHANGE;
        } else if self.crowded >= CROWDED_PAUSE
            || (self.crowded >= self.gap && self.visible_area() <= ROOM)
        {
            self.crowded = 0;
            self.gap = (self.gap * 2).min(CROWDED_PAUSE);
        }
        self.visible.clear();
        if self.crowded < GLYPH_PAGES - 1
            && let Some(i) = self.oldest()
        {
            self.evict(i);
        }
        self.crowded += 1;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Whether a glyph that found no room before finds none now either. It is asked for again in
    /// the next frame.
    fn still_missing(&mut self, glyph: &(CacheKey, u32)) -> bool {
        let Some(missing) = self.missing.get_mut(glyph) else {
            return false;
        };
        missing.requested = self.frame;
        let [width, height] = missing.size;
        self.record_size(*glyph, [width, height]);
        if !fits_page([width, height]) {
            self.retry_next_frame = true;
            return true;
        }
        let room = self.oldest().is_some()
            || self.pages[..self.pages.len() - 1]
                .iter()
                .any(|page| page.shelf.fits(width, height, GLYPH_SIDE));
        self.retry_next_frame |= !room;
        !room
    }

    /// Keeps the tile of a glyph, or its size if it found no room. One that is larger than a page
    /// never finds any.
    fn keep(&mut self, glyph: (CacheKey, u32), tile: Option<Tile>) -> Option<Tile> {
        if tile.is_none() {
            self.record_size(glyph, self.refused);
        }
        if let Some(placed) = tile {
            self.missing.swap_remove(&glyph);
            self.glyphs.insert(glyph, tile);
            self.note_tile(glyph, placed);
        } else if glyph.1 == 0 || fits_page(self.refused) {
            // Even a colour glyph whose stacked planes exceed a page can
            // draw from a single coverage mask.
            self.retry_next_frame |= !self.preparing;
            self.missing.insert(
                glyph,
                MissingGlyph {
                    size: self.refused,
                    face_size: self.face_size,
                    offset: self.offset,
                    requested: self.frame,
                },
            );
        }
        tile
    }

    fn add(
        &mut self,
        width: u32,
        height: u32,
        offset: Vec2,
        data: &[u8],
        sdf: bool,
    ) -> Option<Tile> {
        self.refused = [width, height];
        self.face_size = self.refused;
        self.offset = offset;
        if width == 0 || height == 0 || width > GLYPH_SIDE - 2 || height > GLYPH_SIDE - 2 {
            return None;
        }
        // Reserve the last layer for stable SDF UVs. Coverage pages may be evicted
        // after their last frame of use, so current geometry always sees its glyphs.
        let last = self.pages.len() - 1;
        let mut range = if sdf { last..last + 1 } else { 0..last };
        let place = range.find_map(|i| self.pages[i].allocate(width, height).map(|area| (i, area)));
        let (i, region) = match place {
            Some(place) => place,
            None if !sdf => {
                let Some(i) = self.oldest() else {
                    if self.preparing {
                        self.no_spare = true;
                    } else {
                        // A missing glyph or a coverage fallback may fit once pages can be evicted.
                        self.retry_next_frame = true;
                    }
                    return None;
                };
                self.evict(i);
                (i, self.pages[i].allocate(width, height)?)
            }
            None => return None,
        };
        // Keep logical page indices stable, including the last page for numbers.
        // Only GPU layers are numbered in order of first use.
        let layer = *self.pages[i].layer.get_or_insert_with(|| {
            self.layers += 1;
            self.layers - 1
        });
        self.pages[i].used = self.frame;
        self.pages[i].write(region, data);
        Some(Tile {
            channels: 1,
            scale: 1.,
            page: i as u32,
            layer,
            region,
            offset,
        })
    }

    // Pack planes with transparent gutters in one allocation. Eviction and
    // upload remain atomic and the R8 GPU budget stays constant.
    fn planes(&mut self, w: u32, h: u32, offset: Vec2, bytes: &[u8], channels: u8) -> Option<Tile> {
        let stride = (h + 2) * w;
        let mut packed = vec![0; stride as usize * channels as usize];
        for (i, pixel) in bytes.chunks_exact(channels as usize).enumerate() {
            for (j, &v) in pixel.iter().enumerate() {
                packed[j * stride as usize + i] = v;
            }
        }
        let placed = self.add(w, (h + 2) * u32::from(channels), offset, &packed, false);
        self.face_size = [w, h];
        let mut tile = placed?;
        tile.region.h = h;
        tile.channels = channels;
        Some(tile)
    }

    fn take_uploads(&mut self, renderer: &Renderer, queue: &Queue, new: bool) {
        for page in self.pages.iter_mut().chain([&mut self.overflow.page]) {
            let dirty = page.dirty.take();
            let region = if new { page.bounds() } else { dirty };
            if let Some(region) = region {
                renderer.upload_glyphs(queue, page.layer.unwrap(), &page.pixels, region);
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Digit {
    glyph: Option<Glyph>,
    /// Where the glyph starts in its cell, before rounding to a pixel.
    x: f32,
    advance: f32,
}

struct FastRun {
    digits: [Digit; FAST.len()],
    line_height: f32,
    /// The printable ASCII glyphs were asked for too.
    letters: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TextSize {
    font: u16,
    line: u16,
}

impl TextSize {
    fn new(font: u16, multiple: f32) -> Self {
        Self {
            font,
            line: (f32::from(font) * multiple).ceil() as u16,
        }
    }
}

type RunFormat = (usize, TextSize, Option<u32>, u64, u32);

/// Text as composed in the last frame, in logical display pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextMetrics {
    /// Font size after scaling and rounding.
    pub font_size: f32,
    /// Width and height of the final run, including any ellipsis, before clipping.
    pub measured: Vec2,
    /// Width and height of the text box.
    pub available: Vec2,
    /// The box clipped the run or an ellipsis replaced part of the text.
    pub truncated: bool,
}

struct Resolved {
    owner: std::sync::Arc<()>,
    generation: u64,
    em: u16,
    pages: [bool; GLYPH_PAGES as usize],
}

#[derive(Default)]
pub(crate) struct Run {
    /// Extra advance in reference units, independent of the current font and its digit cache.
    pub(crate) spacing_override: Option<f32>,
    /// Shows digits only, so that the letters of its size are not worth preparing.
    pub(crate) digits_only: bool,
    truncated: bool,
    glyphs: Vec<Glyph>,
    resolved: Option<Resolved>,
    pub(crate) text: String,
    format: Option<RunFormat>,
    pub(crate) size: Vec2,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Fit {
    pub(crate) wrap: bool,
    pub(crate) overflow: TextOverflow,
    pub(crate) bounds: Vec2,
}

#[derive(Default)]
pub(crate) struct FittedRun {
    run: Run,
    source_format: Option<RunFormat>,
    fit: Option<Fit>,
}

impl FittedRun {
    pub(crate) fn cpu_bytes(&self) -> usize {
        self.run.cpu_bytes()
    }
}

fn caret_edges(x: f32, width: f32, rtl: bool) -> [f32; 2] {
    if rtl { [x + width, x] } else { [x, x + width] }
}

impl Run {
    pub(crate) fn spacing(&self, style: &FontStyle) -> f32 {
        self.spacing_override
            .unwrap_or(f32::from_bits(style.spacing_bits))
    }

    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) fn line_caret(&self, top: f32, byte: usize) -> f32 {
        self.glyphs
            .iter()
            .find(|g| (g.line_top - top).abs() < 1. && g.cluster == byte)
            .map_or(0., |g| g.edges[0])
    }

    pub(crate) fn baseline(&self) -> f32 {
        self.glyphs.first().map_or(0., |glyph| glyph.at.y)
    }

    pub(crate) fn metrics(
        &self,
        motion: f32,
        available: Vec2,
        factor: f32,
        clip: bool,
    ) -> Option<TextMetrics> {
        let (_, size, _, revision, _) = self.format?;
        if revision == 0 {
            return None;
        }
        let measured = self.size * motion;
        Some(TextMetrics {
            font_size: f32::from(size.font) * motion / factor,
            measured: measured / factor,
            available: available / factor,
            truncated: self.truncated || (clip && measured.cmpgt(available).any()),
        })
    }

    pub(crate) fn cpu_bytes(&self) -> usize {
        vec_bytes(&self.glyphs) + self.text.capacity()
    }

    /// Return the fraction of a shaped cluster before a grapheme boundary.
    /// Fonts without ligature caret positions get equal grapheme advances.
    fn cluster_fraction(&self, g: &Glyph, byte: usize) -> f32 {
        use unicode_segmentation::UnicodeSegmentation;
        if byte <= g.cluster {
            return 0.;
        }
        if byte >= g.end {
            return 1.;
        }
        let Some(cluster) = self.text.get(g.cluster..g.end) else {
            return 0.;
        };
        let mut before = 0;
        let mut total = 0;
        for (i, grapheme) in cluster.grapheme_indices(true) {
            total += 1;
            if g.cluster + i + grapheme.len() <= byte {
                before += 1;
            }
        }
        before as f32 / total as f32
    }

    /// Map a logical byte range to the visual intervals of a single-line edit.
    /// The glyph list can run in either direction within each bidi run.
    pub(crate) fn selection_spans(&self, range: std::ops::Range<usize>) -> Vec<[f32; 2]> {
        let mut spans: Vec<_> = self
            .glyphs
            .iter()
            .filter(|g| g.cluster < range.end && range.start < g.end)
            .map(|g| {
                let x =
                    |byte| g.edges[0] + (g.edges[1] - g.edges[0]) * self.cluster_fraction(g, byte);
                let (a, b) = (x(range.start), x(range.end));
                [a.min(b), a.max(b)]
            })
            .collect();
        spans.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
        let mut count = 0;
        for i in 0..spans.len() {
            let [left, right] = spans[i];
            if count > 0 && left <= spans[count - 1][1] + 0.01 {
                spans[count - 1][1] = spans[count - 1][1].max(right);
            } else {
                spans[count] = [left, right];
                count += 1;
            }
        }
        spans.truncate(count);
        spans
    }

    /// The caret's x before the text byte `byte`. A byte inside a shaped cluster (between a
    /// letter and its accent) gives the start of that cluster's glyph, not the line's end.
    pub(crate) fn caret(&self, byte: usize) -> f32 {
        let end = byte >= self.text.len();
        let Some(last) = self
            .glyphs
            .iter()
            .filter(|g| g.cluster <= byte)
            .max_by_key(|g| g.cluster)
        else {
            return 0.;
        };
        if byte > last.cluster && byte < last.end {
            let fraction = self.cluster_fraction(last, byte);
            if fraction > 0. {
                return last.edges[0] + (last.edges[1] - last.edges[0]) * fraction;
            }
        }
        let rtl = last.edges[0] > last.edges[1];
        let extreme = if rtl == end { f32::min } else { f32::max };
        let edge = usize::from(end);
        self.glyphs
            .iter()
            .filter(|g| g.cluster == last.cluster)
            .fold(last.edges[edge], |x, g| extreme(x, g.edges[edge]))
    }
}

pub(crate) struct Text {
    owner: std::sync::Arc<()>,
    rich: Vec<rich::Command>,
    imports: IdMap<(fontdb::ID, u16), amper_assets::font::FontAtlas>,
    pub(crate) scale_factor: f32,
    pub(crate) quality: amper_render::Preset,
    fonts: FontSystem,
    font_file_bytes: usize,
    swash: SwashCache,
    shaping: Buffer,
    atlas: Atlas,
    #[cfg(test)]
    pub(crate) tile_lookups: usize,
    /// Glyphs whose picture or distance field was made.
    #[cfg(test)]
    rasterised: usize,
    /// Runs laid out or fitted because the cached one did not match.
    #[cfg(test)]
    pub(crate) laid_out: usize,
    fast: IdMap<(usize, TextSize), FastRun>,
    warming: std::collections::VecDeque<Warming>,
    sdf: [(Option<Tile>, f32); SDF.len()],
    sdf_family: Option<String>,
    /// Names a game gave its fonts, each with the face that file holds.
    aliases: IdMap<String, Face>,
    revision: u64,
}

/// One face of a loaded font file, as a style selects it.
#[derive(Clone)]
struct Face {
    id: fontdb::ID,
    family: String,
    /// A family name that no other face has, so that a role finds its own file and no equal one.
    own: String,
    weight: fontdb::Weight,
    /// The weights a variable font draws.
    weights: Option<[u16; 2]>,
    stretch: fontdb::Stretch,
    style: fontdb::Style,
}

/// The weight nearest to `asked` that a face draws. The shaper leaves out a face without the exact
/// weight and tries fonts of other families before it, a list that differs between platforms.
fn drawn_weight(
    asked: fontdb::Weight,
    face: fontdb::Weight,
    weights: Option<[u16; 2]>,
) -> fontdb::Weight {
    weights.map_or(face, |[min, max]| fontdb::Weight(asked.0.clamp(min, max)))
}

impl Default for Text {
    fn default() -> Self {
        Self {
            scale_factor: 1.0,
            quality: amper_render::Preset::Mobile,
            owner: Default::default(),
            rich: Vec::new(),
            imports: IdMap::new(),
            fonts: FontSystem::new_with_locale_and_db("en-US".into(), fontdb::Database::new()),
            font_file_bytes: 0,
            swash: SwashCache::new(),
            shaping: Buffer::new_empty(Metrics::new(22.0, 27.5)),
            atlas: Atlas::default(),
            #[cfg(test)]
            tile_lookups: 0,
            #[cfg(test)]
            rasterised: 0,
            #[cfg(test)]
            laid_out: 0,
            fast: IdMap::new(),
            warming: std::collections::VecDeque::with_capacity(WARM_QUEUE),
            sdf: [(None, 0.0); SDF.len()],
            sdf_family: None,
            aliases: IdMap::new(),
            revision: 0,
        }
    }
}

/// What a style's `font` selects: a name the game registered, a loaded family (with a
/// ` Semibold` or ` Bold` suffix for its weight), or the default face for no name. A name
/// that matches nothing falls back to the default face in shaping.
/// `weight` and `slant` replace those of the face.
fn attributes<'a>(
    db: &fontdb::Database,
    aliases: &'a IdMap<String, Face>,
    family: &'a str,
    weight: Option<fontdb::Weight>,
    slant: Option<fontdb::Style>,
) -> Attrs<'a> {
    let role = aliases.get(family);
    let mut attrs = if let Some(face) = role {
        Attrs::new()
            .family(Family::Name(&face.family))
            .weight(face.weight)
            .stretch(face.stretch)
            .style(face.style)
    } else if let Some(family) = family.strip_suffix(" Semibold") {
        Attrs::new()
            .family(Family::Name(family))
            .weight(fontdb::Weight::SEMIBOLD)
    } else if let Some(family) = family.strip_suffix(" Bold") {
        Attrs::new()
            .family(Family::Name(family))
            .weight(fontdb::Weight::BOLD)
    } else if !family.is_empty() {
        Attrs::new().family(Family::Name(family))
    } else {
        Attrs::new().family(Family::SansSerif)
    };
    attrs.weight = weight.unwrap_or(attrs.weight);
    attrs.style = slant.unwrap_or(attrs.style);
    let Some(face) = role else {
        return attrs;
    };
    let own = if attrs.weight == face.weight {
        face.weight
    } else {
        drawn_weight(attrs.weight, face.weight, face.weights)
    };
    // The family may have a bold or italic cut for what was asked. Without one the role keeps
    // its own face and not an equal one.
    if (weight.is_some() || slant.is_some())
        && let Some(cut) = best_match(db, &attrs).and_then(|id| db.face(id))
    {
        let different =
            (cut.weight, cut.stretch, cut.style) != (face.weight, face.stretch, face.style);
        let drawn = different.then(|| cut_weight(db, cut, attrs.weight));
        if drawn == Some(attrs.weight) {
            return attrs;
        }
        // The query compares stated weights. A file with the same stated weight as the
        // role can still reach the requested weight on its axis.
        if own != attrs.weight
            && db.faces().any(|other| {
                other.id != face.id
                    && (!different || other.id != cut.id)
                    && other.stretch == face.stretch
                    && other.style == cut.style
                    && other.families.iter().any(|(name, _)| name == &face.family)
                    && cut_weight(db, other, attrs.weight) == attrs.weight
            })
        {
            return attrs;
        }
        if let Some(drawn) = drawn
            && (face.weights.is_none() || own != attrs.weight)
        {
            attrs.weight = drawn;
            return attrs;
        }
    }
    attrs.family = Family::Name(&face.own);
    attrs.weight = own;
    attrs
}

fn cut_weight(
    db: &fontdb::Database,
    cut: &fontdb::FaceInfo,
    asked: fontdb::Weight,
) -> fontdb::Weight {
    if cut.weight == asked {
        return asked;
    }
    let weights = db
        .with_face_data(cut.id, amper_assets::font::weight_range)
        .flatten();
    drawn_weight(asked, cut.weight, weights)
}

fn best_match(db: &fontdb::Database, attrs: &Attrs<'_>) -> Option<fontdb::ID> {
    db.query(&fontdb::Query {
        families: &[attrs.family],
        weight: attrs.weight,
        stretch: attrs.stretch,
        style: attrs.style,
    })
}

fn fallback_spans<'a, 't>(
    fonts: &mut FontSystem,
    aliases: &IdMap<String, Face>,
    text: &'t str,
    family: &'a str,
    fallbacks: &'a [String],
    attrs: impl Fn(&fontdb::Database, &'a str) -> Attrs<'a>,
    spans: &mut Vec<(&'t str, Attrs<'a>)>,
) {
    if fallbacks.is_empty() {
        spans.push((text, attrs(fonts.db(), family)));
        return;
    }
    // The first name can be a role, a loaded family or empty for the default face.
    let first = aliases
        .get(family)
        .map(|face| (face.id, face.weight))
        .or_else(|| {
            let attrs = attrs(fonts.db(), family);
            Some((best_match(fonts.db(), &attrs)?, attrs.weight))
        })
        .map(|(id, weight)| (family, id, weight));
    // Keep combining sequences together and coalesce adjacent clusters so
    // ligatures, joining and kerning see the complete run in each face.
    let faces = first
        .into_iter()
        .chain(fallbacks.iter().filter_map(|name| {
            let face = aliases.get(name)?;
            Some((name.as_str(), face.id, face.weight))
        }))
        .filter_map(|(name, id, weight)| Some((name, fonts.get_font(id, weight)?)))
        .collect::<Vec<_>>();

    let mut current = family;
    let mut start = 0;
    for (i, cluster) in text.grapheme_indices(true) {
        let selected = faces
            .iter()
            .find(|(_, font)| {
                let map = font.as_swash().charmap();
                cluster
                    .chars()
                    .all(|c| matches!(c, '\u{200d}' | '\u{fe0e}' | '\u{fe0f}') || map.map(c) != 0)
            })
            .map_or(family, |(name, _)| *name);
        if current != selected {
            if start < i {
                spans.push((&text[start..i], attrs(fonts.db(), current)));
            }
            start = i;
            current = selected;
        }
    }
    spans.push((&text[start..], attrs(fonts.db(), current)));
}

impl Text {
    pub(crate) fn atlas_height(&self) -> u32 {
        self.atlas
            .all_pages()
            .map(|page| page.shelf.resident_height())
            .max()
            .unwrap()
    }

    pub(crate) fn atlas_layers(&self) -> u32 {
        self.atlas.layers
    }

    #[cfg(feature = "dev")]
    pub(crate) fn occupied(&self) -> Vec<[u32; 2]> {
        let mut bounds = vec![[0; 2]; self.atlas.layers as usize];
        for page in self.atlas.all_pages() {
            if let Some(layer) = page.layer {
                bounds[layer as usize] = page.shelf.occupied();
            }
        }
        bounds
    }

    #[cfg(test)]
    pub(crate) fn cached_tiles(&self) -> usize {
        self.atlas.glyphs.len()
    }

    #[cfg(test)]
    pub(crate) fn atlas_pixels(&self) -> impl Iterator<Item = &[u8]> {
        self.atlas.pages.iter().map(|page| page.pixels.as_slice())
    }

    pub(crate) fn cpu_atlas_bytes(&self) -> usize {
        self.atlas
            .pages
            .iter()
            .map(|page| page.pixels.capacity())
            .sum::<usize>()
            + map_entry_bytes(&self.atlas.glyphs)
            + map_entry_bytes(&self.atlas.missing)
            + map_entry_bytes(&self.atlas.visible)
            + self.atlas.overflow.cpu_bytes()
    }

    pub(crate) fn cpu_font_bytes(&self) -> usize {
        let shaping = self
            .shaping
            .lines
            .iter()
            .map(|line| {
                let shape = line.shape_opt().map_or(0, |shape| {
                    vec_bytes(&shape.spans)
                        + shape
                            .spans
                            .iter()
                            .map(|span| {
                                vec_bytes(&span.words)
                                    + vec_bytes(&span.decoration_spans)
                                    + span
                                        .words
                                        .iter()
                                        .map(|word| vec_bytes(&word.glyphs))
                                        .sum::<usize>()
                            })
                            .sum::<usize>()
                });
                let layout = line.layout_opt().map_or(0, |layout| {
                    vec_bytes(layout)
                        + layout
                            .iter()
                            .map(|row| vec_bytes(&row.glyphs) + vec_bytes(&row.decorations))
                            .sum::<usize>()
                });
                line.text().len() + shape + layout
            })
            .sum::<usize>();
        self.font_file_bytes
            + self
                .imports
                .values()
                .map(|v| v.pixel_bytes())
                .sum::<usize>()
            + vec_bytes(&self.shaping.lines)
            + shaping
            + map_entry_bytes(&self.fast)
            + self.warming.capacity() * size_of::<Warming>()
            + self
                .warming
                .iter()
                .map(|job| job.style.family.capacity())
                .sum::<usize>()
            + self.sdf_family.as_ref().map_or(0, String::capacity)
    }

    /// Loads a font file and names its first face, so a style's `font` can ask for a role
    /// (`display`, `body`) whatever family the file holds. Naming a role again repoints it.
    pub(crate) fn load_font_as(&mut self, name: &str, path: &DataPath) -> Result<(), Error> {
        if name.is_empty() {
            return Err(path.error("a font needs a name"));
        }
        let (mut face, added) = self.load_face(path)?;
        self.name_face(&mut face);
        let same = self.aliases.get(name).is_some_and(|old| old.id == face.id);
        if added || !same {
            self.aliases.insert(name.to_owned(), face);
            self.fonts_changed();
        }
        Ok(())
    }

    /// Gives the face a family name of its own beside the one in its file.
    fn name_face(&mut self, face: &mut Face) {
        let db = self.fonts.db_mut();
        let Some(mut info) = db.face(face.id).cloned() else {
            return;
        };
        // Another role may have named this face already. A zero in the file's own name is no mark.
        let named = |name: &str| {
            name.strip_prefix(&face.family)
                .and_then(|rest| rest.strip_prefix('\0'))
                .is_some_and(|number| number.parse::<u64>().is_ok())
        };
        if let Some((own, _)) = info.families.iter().find(|(name, _)| named(name)) {
            face.own = own.clone();
            return;
        }
        // A face that gets a name is new to its role, and that raises the revision.
        let own = format!("{}\0{}", face.family, self.revision);
        info.families.push((own.clone(), fontdb::Language::Unknown));
        db.remove_face(face.id);
        face.id = db.push_face_info(info);
        face.own = own;
    }

    pub(crate) fn load_font(&mut self, path: &DataPath) -> Result<(), Error> {
        let (_, added) = self.load_face(path)?;
        if added {
            self.fonts_changed();
        }
        Ok(())
    }

    /// Has all text laid out again.
    fn fonts_changed(&mut self) {
        self.fast.clear();
        self.warming.clear();
        self.revision += 1;
        self.sdf_family = None;
    }

    pub(crate) fn has_alias(&self, name: &str) -> bool {
        self.aliases.contains_key(name)
    }

    pub(crate) fn alias_names(&self) -> Vec<String> {
        self.aliases.keys().cloned().collect()
    }

    /// The first face of a font file, and whether the file was not loaded before.
    fn load_face(&mut self, path: &DataPath) -> Result<(Face, bool), Error> {
        let bytes = path.read()?;
        // The database never lets go of a file, so one that is loaded again keeps its faces.
        let loaded = self
            .fonts
            .db()
            .faces()
            .filter(|face| {
                matches!(&face.source, fontdb::Source::Binary(data)
                    if AsRef::<[u8]>::as_ref(&**data) == &*bytes)
            })
            .min_by_key(|face| face.index)
            .map(|face| face.id);
        let mut added = 0;
        let first = if let Some(id) = loaded {
            id
        } else {
            let bytes = bytes.into_owned();
            added = bytes.capacity();
            let ids = self
                .fonts
                .db_mut()
                .load_font_source(fontdb::Source::Binary(std::sync::Arc::new(bytes)));
            *ids.first()
                .ok_or_else(|| path.error("font has no usable faces"))?
        };
        let db = self.fonts.db_mut();
        let weights = db
            .with_face_data(first, amper_assets::font::weight_range)
            .flatten();
        let Some(face) = db.face(first).and_then(|face| {
            Some(Face {
                id: first,
                family: face.families.first()?.0.clone(),
                own: String::new(),
                weights,
                weight: face.weight,
                stretch: face.stretch,
                style: face.style,
            })
        }) else {
            return Err(path.error("font face has no family name"));
        };
        self.font_file_bytes += added;
        if self.revision == 0 {
            // The first font loaded is the default face and the fallback for unknown names.
            db.set_sans_serif_family(face.family.clone());
        }
        Ok((face, loaded.is_none()))
    }

    #[cfg(feature = "dev")]
    pub(crate) fn prepare_code_font(&mut self) {
        const FONT: &[u8] = include_bytes!("../fonts/DejaVuSansMono.ttf");
        if self
            .fonts
            .db()
            .faces()
            .any(|f| f.post_script_name == "DejaVuSansMono")
        {
            return;
        }
        self.fonts.db_mut().load_font_data(FONT.to_vec());
        self.font_file_bytes += FONT.len();
        self.revision += 1;
    }

    pub(crate) fn begin(&mut self) {
        let previous = self.atlas.frame;
        self.atlas.frame = previous.wrapping_add(1);
        if std::mem::take(&mut self.atlas.retry_next_frame) {
            self.atlas
                .missing
                .retain(|_, glyph| glyph.requested == previous);
            // The room is for text on screen, so no glyphs are prepared.
            if self
                .atlas
                .missing
                .values()
                .any(|glyph| fits_page(glyph.size))
            {
                self.atlas.make_room();
            } else {
                // Recheck which oversized faces are visible without evicting useful tiles.
                self.atlas.generation = self.atlas.generation.wrapping_add(1);
            }
        } else {
            if self.atlas.crowded != 0 {
                self.atlas.crowded = 0;
                self.atlas.gap = CROWDED_CHANGE;
                self.atlas.visible.clear();
            }
            self.atlas.missing.clear();
            self.warm_glyphs(WARM_PER_FRAME);
        }
    }

    fn shape(
        &mut self,
        text: &str,
        style: &FontStyle,
        pixels: TextSize,
        width: Option<f32>,
        spacing: f32,
    ) {
        let size = f32::from(pixels.font);
        self.shaping
            .set_metrics(Metrics::new(size, f32::from(pixels.line)));
        self.shaping
            .set_size(width.map(|w| (w + spacing).max(0.0)), None);
        self.shaping.set_wrap(if width.is_some() {
            Wrap::WordOrGlyph
        } else {
            Wrap::None
        });
        let attrs = |db: &fontdb::Database, name| {
            attributes(
                db,
                &self.aliases,
                name,
                style.weight.map(fontdb::Weight),
                None,
            )
            .letter_spacing(spacing / size)
            .font_features(style.features.clone())
        };
        let primary = attrs(self.fonts.db(), &style.family);
        if style.fallbacks.is_empty() {
            self.shaping
                .set_text(text, &primary, Shaping::Advanced, None);
        } else {
            let mut spans = Vec::new();
            fallback_spans(
                &mut self.fonts,
                &self.aliases,
                text,
                &style.family,
                &style.fallbacks,
                attrs,
                &mut spans,
            );
            self.shaping
                .set_rich_text(spans, &primary, Shaping::Advanced, None);
        }
        self.shaping.shape_until_scroll(&mut self.fonts, false);
    }

    /// Shapes one ASCII character alone: its glyph, if it has one, and its advance.
    fn ascii(&mut self, c: u8, style: &FontStyle, pixels: TextSize) -> Option<Digit> {
        let bytes = [c];
        self.shape(
            std::str::from_utf8(&bytes).unwrap(),
            style,
            pixels,
            None,
            0.0,
        );
        let run = self.shaping.layout_runs().next()?;
        let glyph = run.glyphs.first().map(|glyph| {
            let p = glyph.physical((0.0, run.line_y), 1.0);
            Glyph {
                key: p.cache_key,
                tile: None,
                at: Vec2::new(p.x as f32, p.y as f32),
                cluster: 0,
                end: 1,
                edges: [glyph.x, glyph.x + glyph.w],
                line_top: 0.0,
            }
        });
        let x = run
            .glyphs
            .first()
            .map_or(0.0, |glyph| glyph.x + glyph.font_size * glyph.x_offset);
        Some(Digit {
            glyph,
            x,
            advance: run.line_w,
        })
    }

    /// Prepares a font at a pixel size the first time it is laid out: the metrics of the
    /// fast number run now, and the printable ASCII glyphs in the atlas so that new text
    /// does not rasterise mid-frame. During the first frame (load) the glyphs are
    /// rasterised here; a size first seen later, as on a resize or while the UI scale is
    /// dragged, is rasterised a few glyphs per frame instead of all in that frame. Without
    /// `letters` only the number run is prepared.
    fn warm(&mut self, index: usize, style: &FontStyle, pixels: TextSize, letters: bool) {
        if !self.fast.contains_key(&(index, pixels)) {
            self.measure_digits(index, style, pixels);
        }
        let fast = &mut self.fast[&(index, pixels)];
        if !letters || std::mem::replace(&mut fast.letters, true) {
            return;
        }
        if !matches!(self.quality, amper_render::Preset::Mobile) {
            return;
        }
        if self.warming.len() == WARM_QUEUE {
            self.warming.pop_front();
        }
        self.warming.push_back(Warming {
            style: style.clone(),
            pixels,
            next: b' ',
        });
        if self.atlas.frame == 0 {
            self.warm_glyphs(usize::MAX);
        }
    }

    fn measure_digits(&mut self, index: usize, style: &FontStyle, pixels: TextSize) {
        let mut fast = FastRun {
            digits: [Digit::default(); FAST.len()],
            line_height: f32::from(pixels.line),
            letters: false,
        };
        for (digit, &c) in fast.digits.iter_mut().zip(FAST) {
            if let Some(shaped) = self.ascii(c, style, pixels) {
                *digit = shaped;
            }
        }
        let width = fast.digits[..10]
            .iter()
            .map(|digit| digit.advance)
            .fold(0.0, f32::max);
        for digit in &mut fast.digits[..10] {
            digit.x += (width - digit.advance) * 0.5;
            digit.advance = width;
        }
        self.fast.insert((index, pixels), fast);
    }

    /// Rasterises up to `budget` queued ASCII glyphs, newest size first: that is the size
    /// on screen once a resize settles. It stops for good when there is no spare room: a glyph
    /// that is needed after all is rasterised when it is drawn.
    fn warm_glyphs(&mut self, mut budget: usize) {
        self.atlas.preparing = true;
        while budget > 0
            && let Some(mut job) = self.warming.pop_back()
        {
            while budget > 0 && job.next <= b'~' {
                if let Some(Digit {
                    glyph: Some(glyph), ..
                }) = self.ascii(job.next, &job.style, job.pixels)
                {
                    self.tile(glyph.key);
                }
                if std::mem::take(&mut self.atlas.no_spare) {
                    self.warming.clear();
                    self.atlas.preparing = false;
                    return;
                }
                job.next += 1;
                budget -= 1;
            }
            if job.next <= b'~' {
                self.warming.push_back(job);
            }
        }
        self.atlas.preparing = false;
    }

    /// The font size of a style at a scale, in whole pixels.
    pub(crate) fn font_pixels(&self, style: &FontStyle, scale: f32) -> u16 {
        let base = (f32::from(style.size) * scale).round().clamp(1.0, 512.0);
        let floor = (f32::from_bits(style.min_text_px_bits) * self.scale_factor).ceil();
        base.max(floor) as u16
    }

    pub(crate) fn layout(
        &mut self,
        index: usize,
        style: &FontStyle,
        scale: f32,
        width: Option<f32>,
        text: &str,
        run: &mut Run,
    ) {
        let font = self.font_pixels(style, scale);
        let spacing = run.spacing(style) * scale;
        self.layout_pixels(index, style, (font, spacing), width, text, run);
    }

    /// Lay out a run with independently scaled font size and letter spacing in pixels.
    pub(crate) fn layout_pixels(
        &mut self,
        index: usize,
        style: &FontStyle,
        (font, spacing): (u16, f32),
        width: Option<f32>,
        text: &str,
        run: &mut Run,
    ) {
        let px = TextSize::new(font, f32::from_bits(style.line_height_bits));
        let width = width.map(|w| w.round().max(1.0));
        let key = (
            index,
            px,
            width.map(f32::to_bits),
            self.revision,
            spacing.to_bits(),
        );
        if run.format == Some(key) && run.text == text {
            return;
        }
        #[cfg(test)]
        {
            self.laid_out += 1;
        }
        run.format = Some(key);
        run.text.clear();
        run.text.push_str(text);
        run.glyphs.clear();
        run.resolved = None;
        run.size = Vec2::ZERO;
        if self.revision == 0 {
            return;
        }
        let fast_digits = style.features.features.is_empty();
        if fast_digits || style.tabular {
            self.warm(index, style, px, !run.digits_only);
        }
        if width.is_none()
            && fast_digits
            && text.bytes().any(|c| c.is_ascii_digit())
            && text.bytes().all(|b| FAST.contains(&b))
        {
            let fast = &self.fast[&(index, px)];
            let mut x = 0.0;
            for (cluster, byte) in text.bytes().enumerate() {
                let index = FAST.iter().position(|&b| b == byte).unwrap();
                let digit = fast.digits[index];
                if let Some(mut glyph) = digit.glyph {
                    // Whole-pixel cells would open uneven gaps in small text.
                    let (pixel, bin) = cosmic_text::SubpixelBin::new(x + digit.x);
                    glyph.at.x = pixel as f32;
                    glyph.key.x_bin = bin;
                    glyph.edges = [x, x + digit.advance];
                    glyph.cluster = cluster;
                    glyph.end = cluster + 1;
                    run.glyphs.push(glyph);
                }
                x += digit.advance + spacing;
            }
            run.size = Vec2::new((x - spacing).ceil(), fast.line_height);
            return;
        }
        self.shape(text, style, px, width, spacing);
        // Tabular digits in running text take the number run's digit width, each centred in
        // it, and push the rest of their line along. Wrapped text keeps its shaped widths:
        // the lines were broken with them.
        let digit =
            (style.tabular && width.is_none()).then(|| self.fast[&(index, px)].digits[0].advance);
        for line in self.shaping.layout_runs() {
            let mut pushed = 0.0;
            // Accumulate extra width from the left edge. RTL glyphs arrive rightmost first.
            let reverse = line.rtl && digit.is_some();
            let first = run.glyphs.len();
            for i in 0..line.glyphs.len() {
                let glyph = &line.glyphs[if reverse {
                    line.glyphs.len() - 1 - i
                } else {
                    i
                }];
                let mut shift = pushed;
                if let Some(digit) = digit
                    && glyph.end == glyph.start + 1
                    && line.text.as_bytes()[glyph.start].is_ascii_digit()
                {
                    shift += (digit + spacing - glyph.w) * 0.5;
                    pushed += digit + spacing - glyph.w;
                }
                let physical = glyph.physical((shift, line.line_y), 1.0);
                run.glyphs.push(Glyph {
                    key: physical.cache_key,
                    tile: None,
                    at: Vec2::new(physical.x as f32, physical.y as f32),
                    cluster: glyph.start,
                    end: glyph.end,
                    edges: caret_edges(glyph.x + shift, glyph.w, glyph.level.is_rtl()),
                    line_top: line.line_top,
                });
            }
            if reverse {
                run.glyphs[first..].reverse();
            }
            run.size.x = run.size.x.max((line.line_w + pushed - spacing).ceil());
            run.size.y = run.size.y.max(line.line_top + line.line_height);
        }
    }

    /// Reflow against the final box, keeping the intrinsic run available for layout.
    pub(crate) fn fit<'a>(
        &mut self,
        source: &'a mut Run,
        style: &FontStyle,
        fit: Fit,
        cache: &'a mut FittedRun,
    ) -> &'a mut Run {
        let Fit {
            wrap,
            overflow,
            bounds,
        } = fit;
        if !wrap
            && (overflow == TextOverflow::Clip
                || (source.size.x <= bounds.x && !source.text.contains(['\n', '\r'])))
        {
            return source;
        }
        if cache.source_format == source.format
            && cache.fit == Some(fit)
            && cache.run.text == source.text
        {
            return &mut cache.run;
        }
        #[cfg(test)]
        {
            self.laid_out += 1;
        }
        cache.source_format = source.format;
        cache.fit = Some(fit);
        let run = &mut cache.run;
        run.format = source.format;
        run.truncated = false;
        run.text.clone_from(&source.text);
        run.glyphs.clear();
        run.resolved = None;
        run.size = Vec2::ZERO;
        let Some((_, px, _, revision, spacing)) = source.format else {
            return run;
        };
        if revision == 0 || bounds.x <= 0.0 || bounds.y <= 0.0 {
            run.truncated = !source.text.is_empty();
            return run;
        }
        let spacing = f32::from_bits(spacing);
        self.shape(&source.text, style, px, wrap.then_some(bounds.x), spacing);

        let mut lines = self.shaping.layout_runs().peekable();
        let mut last = None;
        while let Some(line) = lines.next() {
            if overflow == TextOverflow::Ellipsis {
                let bottom = line.line_top + line.line_height;
                if wrap && bottom > bounds.y {
                    run.truncated = true;
                    break;
                }
                if line.line_w - spacing > bounds.x
                    || lines
                        .peek()
                        .is_some_and(|next| !wrap || next.line_top + next.line_height > bounds.y)
                {
                    let start = line.glyphs.iter().map(|g| g.start).min().unwrap_or(0);
                    let end = line.glyphs.iter().map(|g| g.end).max().unwrap_or(start);
                    let mut boundaries = line
                        .text
                        .grapheme_indices(true)
                        .map(|(start, _)| start)
                        .chain([line.text.len()])
                        .skip_while(|&boundary| boundary < start);
                    let start = boundaries.next().unwrap_or(end).min(end);
                    let end = boundaries
                        .take_while(|&boundary| boundary <= end)
                        .last()
                        .unwrap_or(start);
                    last = Some((&line.text[start..end], line.line_top));
                    break;
                }
            }
            Self::append_line(run, line, 0.0, spacing);
        }
        if let Some((text, top)) = last {
            run.truncated = true;
            // The line borrows the shaping buffer, which is reused for the candidates.
            let text = text.trim_end().to_owned();
            self.append_ellipsis(run, &text, style, (px, spacing), bounds.x, top);
        }
        run
    }

    fn append_ellipsis(
        &mut self,
        run: &mut Run,
        text: &str,
        style: &FontStyle,
        metrics: (TextSize, f32),
        width: f32,
        top: f32,
    ) {
        let (px, spacing) = metrics;
        self.shape("…", style, px, None, spacing);
        let marker = if self
            .shaping
            .layout_runs()
            .any(|line| line.glyphs.iter().any(|g| g.glyph_id != 0))
        {
            "…"
        } else {
            "..."
        };

        // Search grapheme prefixes and measure the complete candidate, including
        // kerning and any shaping changes at the new end of the line.
        let ends: Vec<_> = text
            .grapheme_indices(true)
            .map(|(start, _)| start)
            .chain([text.len()])
            .collect();
        let mut candidate = String::new();
        let fitting = ends.partition_point(|&end| {
            candidate.clear();
            candidate.push_str(text[..end].trim_end());
            candidate.push_str(marker);
            self.shape(&candidate, style, px, None, spacing);
            self.shaping
                .layout_runs()
                .all(|line| line.line_w - spacing <= width)
        });
        if let Some(&end) = fitting.checked_sub(1).and_then(|i| ends.get(i)) {
            candidate.clear();
            candidate.push_str(text[..end].trim_end());
            candidate.push_str(marker);
            self.shape(&candidate, style, px, None, spacing);
            for line in self.shaping.layout_runs() {
                Self::append_line(run, line, top, spacing);
            }
        }
    }

    fn append_line(run: &mut Run, line: cosmic_text::LayoutRun<'_>, top: f32, spacing: f32) {
        run.glyphs.extend(line.glyphs.iter().map(|glyph| {
            let physical = glyph.physical((0.0, top + line.line_y), 1.0);
            Glyph {
                key: physical.cache_key,
                tile: None,
                at: Vec2::new(physical.x as f32, physical.y as f32),
                cluster: glyph.start,
                end: glyph.end,
                edges: caret_edges(glyph.x, glyph.w, glyph.level.is_rtl()),
                line_top: top + line.line_top,
            }
        }));
        run.size.x = run.size.x.max((line.line_w - spacing).ceil());
        run.size.y = run.size.y.max(top + line.line_top + line.line_height);
    }

    fn field_em(&self) -> u16 {
        if cfg!(feature = "webgl2") {
            return 0;
        }
        match self.quality {
            amper_render::Preset::Mobile => 0,
            amper_render::Preset::Medium => 32,
            _ => 48,
        }
    }

    fn tile(&mut self, key: CacheKey) -> Option<Tile> {
        self.tile_at(key, self.field_em())
    }

    fn tile_at(&mut self, key: CacheKey, em: u16) -> Option<Tile> {
        if em != 0
            && key.flags.is_empty()
            && let Some(tile) = self.msdf(key, em)
        {
            return Some(tile);
        }
        self.tile_with_field(key, 0)
    }

    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) fn editor_fonts(&mut self) {
        self.fonts.db_mut().load_system_fonts();
        self.revision += 1;
    }
    pub(crate) fn bake_atlas(
        &mut self,
        name: &str,
        em: u16,
        samples: &[&str],
    ) -> Result<amper_assets::font::FontAtlas, Error> {
        let face = self.aliases.get(name).ok_or("unknown font alias")?.id;
        let style = FontStyle {
            family: name.to_owned(),
            ..Default::default()
        };
        let mut ids = std::collections::BTreeSet::new();
        for sample in samples {
            self.shape(sample, &style, TextSize::new(32, 1.25), None, 0.);
            for line in self.shaping.layout_runs() {
                ids.extend(
                    line.glyphs
                        .iter()
                        .filter(|g| g.font_id == face)
                        .map(|g| g.glyph_id),
                );
            }
        }
        self.fonts
            .db()
            .with_face_data(face, |data, index| {
                amper_assets::font::FontAtlas::bake(data, index, em, ids)
            })
            .flatten()
            .ok_or_else(|| "invalid font or em size".into())
    }

    pub(crate) fn install_atlas(
        &mut self,
        name: &str,
        atlas: amper_assets::font::FontAtlas,
    ) -> Result<(), Error> {
        let face = self.aliases.get(name).ok_or("unknown font alias")?;
        if self
            .fonts
            .db()
            .with_face_data(face.id, |bytes, index| atlas.matches(bytes, index))
            != Some(true)
        {
            return Err("stale or invalid font atlas".into());
        }
        let key = (face.id, atlas.em());
        // The atlas of a file that no name plays any more goes. Names with the same file share one.
        let faces = &self.aliases;
        self.imports
            .retain(|(id, _), _| faces.values().any(|face| face.id == *id));
        let replaced = match self.imports.get_mut(&key) {
            Some(shared) => shared.extend(atlas).err(),
            None => Some(atlas),
        };
        if let Some(atlas) = replaced {
            self.imports.insert(key, atlas);
        }
        Ok(())
    }

    /// Whether a variable font draws this glyph at another weight than its default. Fields hold
    /// the default outline only.
    fn other_weight(&mut self, key: CacheKey) -> bool {
        self.fonts
            .get_font(key.font_id, key.font_weight)
            .is_some_and(|font| {
                font.as_swash()
                    .variations()
                    .find_by_tag(u32::from_be_bytes(*b"wght"))
                    .is_some_and(|axis| {
                        let weight = f32::from(key.font_weight.0);
                        weight.clamp(axis.min_value(), axis.max_value()) != axis.default_value()
                    })
            })
    }

    fn msdf_key(mut key: CacheKey, em: u16) -> (CacheKey, u32) {
        key.font_size_bits = f32::from(em).to_bits();
        key.x_bin = cosmic_text::SubpixelBin::Zero;
        key.y_bin = cosmic_text::SubpixelBin::Zero;
        (key, u32::MAX)
    }

    fn msdf(&mut self, key: CacheKey, em: u16) -> Option<Tile> {
        #[cfg(test)]
        {
            self.tile_lookups += 1;
        }
        let scale = f32::from_bits(key.font_size_bits) / f32::from(em);
        // One field serves every position, so the fraction of a pixel moves the quad instead.
        let fraction = Vec2::new(key.x_bin.as_float(), key.y_bin.as_float());
        let cache = Self::msdf_key(key, em);
        let tile = if let Some(cached) = self.atlas.cached(cache) {
            cached?
        } else if self.other_weight(key) {
            self.atlas.glyphs.insert(cache, None);
            return None;
        } else {
            if self.atlas.still_missing(&cache) {
                return None;
            }
            #[cfg(test)]
            {
                self.rasterised += 1;
            }
            let tile = if let Some(([w, h], offset, rgb)) = self
                .imports
                .get(&(key.font_id, em))
                .and_then(|v| v.get(key.glyph_id))
            {
                self.atlas.planes(w, h, offset.into(), rgb, 3)
            } else {
                let Some(field) = self
                    .fonts
                    .db()
                    .with_face_data(key.font_id, |data, index| {
                        amper_assets::font::import_msdf(data, index, key.glyph_id, em)
                    })
                    .flatten()
                else {
                    self.atlas.glyphs.insert(cache, None);
                    return None;
                };
                let (w, h) = field.pixels.dimensions();
                self.atlas
                    .planes(w, h, field.offset.into(), &field.pixels, 3)
            };
            self.atlas.keep(cache, tile)?
        };
        Some(Tile {
            scale,
            offset: tile.offset + fraction / scale,
            ..tile
        })
    }

    fn tile_with_field(&mut self, key: CacheKey, spread: u32) -> Option<Tile> {
        #[cfg(test)]
        {
            self.tile_lookups += 1;
        }
        let cache = (key, spread);
        if let Some(tile) = self.atlas.cached(cache) {
            return tile;
        }
        if self.atlas.still_missing(&cache) {
            return None;
        }
        #[cfg(test)]
        {
            self.rasterised += 1;
        }
        let image = self.swash.get_image_uncached(&mut self.fonts, key);
        let Some(image) = image else {
            self.atlas.glyphs.insert(cache, None);
            return None;
        };
        let p = image.placement;
        if p.width == 0 || p.height == 0 {
            self.atlas.glyphs.insert(cache, None);
            return None;
        }
        let offset = Vec2::new(p.left as f32, -p.top as f32);
        if spread == 0 && image.content == SwashContent::Color {
            let tile = self.atlas.planes(p.width, p.height, offset, &image.data, 4);
            return self.atlas.keep(cache, tile);
        }
        let coverage;
        let data = if image.content == SwashContent::Mask {
            &image.data
        } else {
            coverage = image
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|rgba| rgba[3])
                .collect::<Vec<_>>();
            &coverage
        };
        let width = p.width + 2 * spread;
        let height = p.height + 2 * spread;
        let field;
        let data = if spread == 0 {
            data
        } else {
            field = distance_field(data, p.width, p.height, spread);
            &field
        };
        // World label glyphs share the evictable pages with coverage glyphs.
        let tile = self.atlas.add(
            width,
            height,
            offset - Vec2::splat(spread as f32),
            data,
            false,
        );
        self.atlas.keep(cache, tile)
    }

    // Hard shadows, outline steps and the face draw in layer order from the same tiles.
    // Gradients use coverage even when the other layers use distance fields.
    fn resolve(&mut self, run: &mut Run, em: u16) {
        if let Some(resolved) = &run.resolved
            && resolved.generation == self.atlas.generation
            && resolved.em == em
            && std::sync::Arc::ptr_eq(&resolved.owner, &self.owner)
        {
            for (page, used) in self.atlas.pages.iter_mut().zip(resolved.pages) {
                if used {
                    page.used = self.atlas.frame;
                }
            }
            if self.atlas.tracking_tiles() {
                for glyph in &run.glyphs {
                    if let Some(tile) = glyph.tile {
                        let cache = if tile.channels == 3 {
                            Self::msdf_key(glyph.key, em)
                        } else {
                            (glyph.key, 0)
                        };
                        self.atlas.note_tile(cache, tile);
                    }
                }
            }
            return;
        }
        let mut pages = [false; GLYPH_PAGES as usize];
        for glyph in &mut run.glyphs {
            glyph.tile = self.tile_at(glyph.key, em);
            if let Some(tile) = glyph.tile {
                pages[tile.page as usize] = true;
            }
        }
        // A lookup can evict another page. Every page we just used is pinned for this frame.
        run.resolved = Some(Resolved {
            owner: self.owner.clone(),
            generation: self.atlas.generation,
            em,
            pages,
        });
    }

    pub(crate) fn draw(
        &mut self,
        run: &mut Run,
        origin: Vec2,
        scale: f32,
        colour: Rgba,
        paint: &mut Paint,
    ) {
        self.resolve(run, self.field_em());
        for glyph in &run.glyphs {
            if let Some(tile) = glyph.tile {
                draw_tile(paint, tile, origin + glyph.at * scale, scale, colour, false);
            } else if !self.atlas.missing.is_empty() {
                self.draw_missing_face(paint, glyph.key, origin + glyph.at * scale, scale, colour);
            }
        }
    }

    pub(crate) fn draw_gradient(
        &mut self,
        run: &mut Run,
        origin: Vec2,
        scale: f32,
        colour: Rgba,
        gradient: [Rgba; 2],
        paint: &mut Paint,
    ) {
        self.resolve(run, 0);
        let ends = gradient.map(|ink| std::array::from_fn(|i| ink[i] * colour[i]));
        for line in run.glyphs.chunk_by(|a, b| a.line_top == b.line_top) {
            // Include clipped glyphs in the line bounds so scrolling cannot shift the colours.
            let start = paint.instances.len();
            let mut first = f32::INFINITY;
            let mut last = f32::NEG_INFINITY;
            for glyph in line {
                let at = origin + glyph.at * scale;
                if let Some([top, bottom]) =
                    self.draw_face(paint, glyph.key, glyph.tile, at, scale, colour)
                {
                    first = first.min(top);
                    last = last.max(bottom);
                }
            }
            for quad in &mut paint.instances[start..] {
                quad.text_gradient(ends, first, (last - first).max(0.0001));
            }
        }
    }

    /// The field lives at the font's raster scale. Motion scales its quad with the face.
    pub(crate) fn draw_soft_layers(
        &mut self,
        run: &Run,
        layers: [Option<(Vec2, Rgba, f32)>; 2],
        scale: f32,
        motion: f32,
        paint: &mut Paint,
    ) {
        let layers = layers
            .into_iter()
            .flatten()
            .filter(|(_, ink, _)| ink[3] > 0.0);
        let reach = layers
            .clone()
            .map(|(_, _, radius)| radius)
            .fold(0.0, f32::max)
            * scale;
        let spread = field_spread(reach);
        for (origin, ink, radius) in layers {
            let radius = (radius * scale).min(spread as f32 - 2.0) / (2.0 * spread as f32);
            for glyph in &run.glyphs {
                if let Some(tile) = self.tile_with_field(glyph.key, spread) {
                    let size = Vec2::new(tile.region.w as f32, tile.region.h as f32);
                    paint.add(
                        Rect::new(origin + (glyph.at + tile.offset) * motion, size * motion),
                        ink,
                        Brush::SoftGlyph {
                            uv: tile.region.uv(GLYPH_SIDE),
                            page: tile.layer,
                            radius,
                        },
                    );
                }
            }
        }
    }

    /// Motion scales the face and its effects together about the origin.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_label_effects(
        &mut self,
        run: &mut Run,
        origin: Vec2,
        scale: f32,
        motion: f32,
        colour: Rgba,
        effects: LabelEffects,
        paint: &mut Paint,
    ) {
        let effects = effects.layers();
        if effects.clone().next().is_none() {
            self.draw(run, origin, motion, colour, paint);
            return;
        }
        let reach = effects
            .clone()
            .map(|layer| match layer {
                TextEffect::Outline(outline) => outline.width,
                TextEffect::Shadow(shadow) => shadow.softness,
            })
            .fold(0.0, f32::max)
            * scale;
        let spread = field_spread(reach);
        let normalize = |pixels: f32| pixels.min(spread as f32 - 2.0) / (2.0 * spread as f32);
        let layers = effects
            .map(|layer| match layer {
                TextEffect::Shadow(shadow) => (
                    Vec2::from(shadow.offset) * scale,
                    alpha(shadow.colour, colour[3]),
                    [0.0, normalize(shadow.softness * scale)],
                    false,
                ),
                TextEffect::Outline(outline) => (
                    Vec2::ZERO,
                    alpha(outline.colour, colour[3]),
                    [normalize(outline.width * scale), 0.0],
                    false,
                ),
            })
            .chain(std::iter::once((Vec2::ZERO, colour, [0.0; 2], true)));
        for (offset, colour, edge, face) in layers {
            for glyph in &run.glyphs {
                let at = origin + (glyph.at + offset) * motion;
                if face
                    && let Some(tile) = self.tile(glyph.key)
                    && tile.channels > 1
                {
                    draw_tile(paint, tile, at, motion, colour, false);
                } else if let Some(tile) = self.tile_with_field(glyph.key, spread) {
                    draw_glyph(paint, tile, at, motion, colour, Some(edge));
                } else if face {
                    let tile = self.tile(glyph.key);
                    self.draw_face(paint, glyph.key, tile, at, motion, colour);
                }
            }
        }
    }

    pub(crate) fn prepare_number_font(&mut self, family: &str) {
        #[cfg(feature = "dev")]
        if self.revision != 0
            && let Some(requests) = &mut self.atlas.requests
        {
            requests.numbers = true;
        }
        if self.revision == 0 || self.sdf_family.as_deref() == Some(family) {
            return;
        }
        self.sdf_family = Some(family.to_owned());
        self.atlas.reset_page(GLYPH_PAGES as usize - 1);
        self.sdf.fill((None, 0.0));
        let style = FontStyle {
            family: family.to_owned(),
            ..Default::default()
        };
        for (index, &byte) in SDF.iter().enumerate() {
            let bytes = [byte];
            self.shape(
                std::str::from_utf8(&bytes).unwrap(),
                &style,
                TextSize::new(64, crate::data::DEFAULT_LINE_HEIGHT),
                None,
                0.0,
            );
            let Some(run) = self.shaping.layout_runs().next() else {
                continue;
            };
            let Some(glyph) = run.glyphs.first() else {
                continue;
            };
            let g = glyph.physical((0.0, 0.0), 1.0);
            let advance = run.line_w.ceil();
            let Some(image) = self.swash.get_image_uncached(&mut self.fonts, g.cache_key) else {
                continue;
            };
            let p = image.placement;
            if image.content != SwashContent::Mask || p.width == 0 || p.height == 0 {
                continue;
            }
            let width = p.width + 2 * SPREAD;
            let height = p.height + 2 * SPREAD;
            let sdf = distance_field(&image.data, p.width, p.height, SPREAD);
            let offset = Vec2::new(
                (g.x + p.left) as f32 - SPREAD as f32,
                (g.y - p.top) as f32 - SPREAD as f32,
            );
            self.sdf[index] = (self.atlas.add(width, height, offset, &sdf, true), advance);
        }
    }

    pub(crate) fn number(
        &self,
        text: &str,
        anchor: Vec2,
        px: f32,
        colour: Rgba,
        paint: &mut Paint,
    ) {
        let entries = text
            .bytes()
            .filter_map(|byte| SDF.iter().position(|&digit| digit == byte))
            .map(|i| self.sdf[i]);
        let scale = px / 64.0;
        let width = entries.clone().map(|(_, advance)| advance).sum::<f32>() * scale;
        let mut at = anchor - Vec2::new(width * 0.5, 0.0);
        for (tile, advance) in entries {
            if let Some(tile) = tile {
                draw_tile(paint, tile, at, scale, colour, true);
            }
            at.x += advance * scale;
        }
    }

    pub(crate) fn upload(&mut self, renderer: &Renderer, queue: &Queue, new: bool) {
        self.atlas.take_uploads(renderer, queue, new);
    }
}

fn draw_tile(paint: &mut Paint, tile: Tile, at: Vec2, scale: f32, colour: Rgba, sdf: bool) {
    draw_glyph(paint, tile, at, scale, colour, sdf.then_some([0.0; 2]));
}

fn draw_glyph(
    paint: &mut Paint,
    tile: Tile,
    at: Vec2,
    scale: f32,
    colour: Rgba,
    edge: Option<[f32; 2]>,
) {
    let start = paint.instances.len();
    let scale = scale * tile.scale;
    let rect = Rect::new(
        at + tile.offset * scale,
        Vec2::new(tile.region.w as f32, tile.region.h as f32) * scale,
    );
    paint.add(
        rect,
        colour,
        Brush::Glyph {
            uv: tile.region.uv(GLYPH_SIDE),
            page: tile.layer,
            sdf: edge.is_some(),
            sdf_edge: edge.unwrap_or_default(),
        },
    );
    if tile.channels > 1
        && let Some(quad) = paint.instances.get_mut(start)
    {
        quad.glyph_planes(
            tile.channels,
            (tile.region.h + 2) as f32 / GLYPH_SIDE as f32,
            scale * amper_assets::font::RANGE,
        );
    }
}

fn field_spread(reach: f32) -> u32 {
    ((reach.ceil() as u32).min(126) + 2)
        .next_power_of_two()
        .max(SPREAD)
}

fn distance_field(source: &[u8], width: u32, height: u32, spread: u32) -> Vec<u8> {
    let stride = (width + 2 * spread) as usize;
    let rows = (height + 2 * spread) as usize;
    let pad = spread as usize;
    let radius = spread as i32;
    let mut signs = vec![0; stride * rows];
    for (src, row) in source
        .chunks_exact(width as usize)
        .zip(signs.chunks_exact_mut(stride).skip(pad))
    {
        for (value, sign) in src.iter().zip(&mut row[pad..]) {
            *sign = usize::from(*value >= 128);
        }
    }

    // Find the nearest inside and outside pixels on each row. The vertical pass
    // combines those horizontal distances with the row offset for Euclidean distance.
    let mut horizontal = vec![[0; 2]; signs.len()];
    for (signs, distances) in signs
        .chunks_exact(stride)
        .zip(horizontal.chunks_exact_mut(stride))
    {
        let mut nearest = [radius; 2];
        for (&sign, distance) in signs.iter().zip(distances.iter_mut()) {
            nearest[sign] = 0;
            *distance = nearest;
            nearest = nearest.map(|d| (d + 1).min(radius));
        }
        nearest = [radius; 2];
        for (&sign, distance) in signs.iter().zip(distances.iter_mut()).rev() {
            nearest[sign] = 0;
            for class in 0..2 {
                distance[class] = distance[class].min(nearest[class]);
            }
            nearest = nearest.map(|d| (d + 1).min(radius));
        }
    }

    let mut result = Vec::with_capacity(signs.len());
    for (index, &sign) in signs.iter().enumerate() {
        let target = 1 - sign;
        let mut squared = horizontal[index][target].pow(2);
        for dy in 1..radius {
            let vertical = dy * dy;
            if vertical >= squared {
                break;
            }
            let offset = dy as usize * stride;
            for neighbor in [index.checked_sub(offset), Some(index + offset)] {
                if let Some(distance) = neighbor.and_then(|i| horizontal.get(i)) {
                    squared = squared.min(vertical + distance[target].pow(2));
                }
            }
        }
        let d = ((squared as f32).sqrt() - 0.5) / spread as f32;
        result.push(((0.5 + if sign == 1 { d * 0.5 } else { -d * 0.5 }) * 255.0).round() as u8);
    }
    result
}

#[cfg(all(test, not(target_arch = "wasm32")))]
impl Text {
    pub(crate) fn grow_coverage_page(&mut self, height: u32) {
        self.atlas.pages[0].allocate(1, height - 2).unwrap();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn script_goldens() {
        let mut text = inter();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for (font, path, sample) in [
            ("display", "", "office AV"),
            (
                "ar",
                "../../tests/golden/ui-kit/fonts/NotoSansArabic.ttf",
                "سلام",
            ),
            ("he", "src/text/fixtures/notosanshebrew.ttf", "אבג"),
            ("zh", "src/text/fixtures/notosanssc.ttf", "中文。日本語"),
            ("emoji", "src/text/fixtures/notoemoji.ttf", "😀"),
        ] {
            if !path.is_empty() {
                text.load_font_as(font, &DataPath::new(root.join(path)))
                    .unwrap();
            }
            text.shape(
                sample,
                &FontStyle {
                    family: font.into(),
                    ..Default::default()
                },
                TextSize::new(20, 1.25),
                (font == "zh").then_some(61.),
                0.,
            );
            let rows = text
                .shaping
                .layout_runs()
                .map(|l| {
                    l.glyphs
                        .iter()
                        .map(|g| (g.glyph_id, g.x.round() as i32))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            let expected = match font {
                "display" => vec![vec![
                    (775, 0),
                    (645, 12),
                    (645, 19),
                    (679, 26),
                    (582, 31),
                    (612, 42),
                    (1681, 54),
                    (2, 60),
                    (453, 72),
                ]],
                "ar" => vec![vec![(1070, 22), (700, 10), (764, 0)]],
                "he" => vec![vec![(1, 18), (2, 7), (3, 0)]],
                "zh" => vec![
                    vec![(2, 0), (3, 20), (1, 40)],
                    vec![(4, 0), (5, 20), (6, 40)],
                ],
                "emoji" => vec![vec![(1, 0)]],
                _ => unreachable!(),
            };
            assert_eq!(rows, expected, "{font}");
        }
        let key = text.shaping.layout_runs().next().unwrap().glyphs[0]
            .physical((0., 0.), 1.)
            .cache_key;
        assert_eq!(text.tile(key).unwrap().channels, 4);
        let tile = text.tile(key).unwrap();
        let page = &text.atlas.pages[tile.page as usize];
        let stride = ((tile.region.h + 2) * GLYPH_SIDE) as usize;
        let start = (tile.region.y * GLYPH_SIDE + tile.region.x) as usize;
        assert!(
            (start..start + (tile.region.h * GLYPH_SIDE) as usize)
                .any(|i| page.pixels[i] > page.pixels[i + stride]
                    && page.pixels[i + stride] > page.pixels[i + 2 * stride]
                    && page.pixels[i + 3 * stride] > 128)
        );
    }

    #[test]
    fn glyph_placements_match_032() {
        let pixels = vec![0; (GLYPH_SIDE * GLYPH_SIDE) as usize];
        // Reuse CPU backing storage across independent single-frame workloads.
        let mut atlas = Atlas::default();
        for seed in 1..=1024 {
            atlas.frame += 1;
            for page in &mut atlas.pages {
                page.shelf = Shelf::default();
            }
            crate::draw::compare_placements(seed, GLYPH_SIDE, GLYPH_PAGES, true, |w, h, sdf| {
                atlas
                    .add(w, h, Vec2::ZERO, &pixels, sdf)
                    .map(|t| (t.page, [t.region.x, t.region.y]))
            });
        }
    }

    #[test]
    fn coverage_layers_fill_at_full_width() {
        let mut atlas = Atlas {
            frame: 1,
            ..Default::default()
        };
        let pixels = vec![255; 510 * 510];
        let per_layer = (GLYPH_SIDE / 512).pow(2);
        for i in 0..per_layer * (GLYPH_PAGES - 1) {
            let tile = atlas.add(510, 510, Vec2::ZERO, &pixels, false).unwrap();
            assert_eq!(tile.page, i / per_layer);
        }
        assert!(atlas.add(510, 510, Vec2::ZERO, &pixels, false).is_none());
    }

    #[test]
    fn all_four_glyph_layers_work_with_early_or_late_numbers() {
        let side = GLYPH_SIDE - 2;
        let pixels = vec![255; (side * side) as usize];
        for numbers in 0..GLYPH_PAGES {
            let mut text = Text::default();
            text.atlas.frame += 1;
            for page in 0..GLYPH_PAGES {
                let tile = text
                    .atlas
                    .add(side, side, Vec2::ZERO, &pixels, page == numbers)
                    .unwrap();
                let logical = if page == numbers {
                    GLYPH_PAGES - 1
                } else {
                    page - u32::from(page > numbers)
                };
                assert_eq!(tile.page, logical);
                assert_eq!(tile.layer, page);
                assert_eq!(text.atlas_layers(), page + 1);
            }
            assert!(text.atlas.add(1, 1, Vec2::ZERO, &[1], false).is_none());
            text.atlas.frame += 1;
            let reused = text.atlas.add(1, 1, Vec2::ZERO, &[1], false).unwrap();
            assert_ne!(reused.layer, numbers);
        }
    }

    fn fill_coverage_pages(atlas: &mut Atlas) {
        // Make all shelves full without allocating the unused pixels.
        let side = GLYPH_SIDE - 2;
        for page in &mut atlas.pages[..GLYPH_PAGES as usize - 1] {
            page.shelf = Shelf::default();
            page.shelf.place(side, side, GLYPH_SIDE).unwrap();
            page.used = atlas.frame;
        }
    }

    #[test]
    fn cached_letters_pin_their_page_and_survive_eviction() {
        let mut text = inter();
        let mut run = Run::default();
        text.layout(0, &FontStyle::default(), 1., None, "AB", &mut run);
        let mut paint = Paint {
            clip: Rect::new(Vec2::ZERO, Vec2::splat(200.)),
            ..Default::default()
        };
        let mut letters = |text: &mut Text| {
            paint.clear();
            text.draw(&mut run, Vec2::ZERO, 1., [1.; 4], &mut paint);
            let pages = text.atlas_pixels().collect::<Vec<_>>();
            paint
                .instances
                .iter()
                .map(|q| q.glyph_pixels(&pages))
                .collect::<Vec<_>>()
        };
        text.begin();
        let original = letters(&mut text);
        assert_eq!(original.len(), 2);
        assert_ne!(original[0], original[1]);
        text.begin();
        text.tile_lookups = 0;
        assert_eq!(letters(&mut text), original);
        assert_eq!(text.tile_lookups, 0);
        assert_eq!(text.atlas.pages[0].used, text.atlas.frame);

        fill_coverage_pages(&mut text.atlas);
        text.begin();
        let replacement = text.atlas.add(1, 1, Vec2::ZERO, &[255], false).unwrap();
        assert_eq!(replacement.page, 0);
        assert_eq!(letters(&mut text), original);
        assert_eq!(text.tile_lookups, 2);
    }

    #[test]
    fn pages_in_use_are_emptied_in_turn() {
        let mut atlas = Atlas::default();
        fill_coverage_pages(&mut atlas);
        let mut emptied = Vec::new();
        for _ in 0..6 {
            atlas.frame += 1;
            let tile = atlas.add(1, 1, Vec2::ZERO, &[255], false).unwrap();
            emptied.push(tile.page);
            // Text on every page is drawn, and no room is left.
            fill_coverage_pages(&mut atlas);
        }
        assert_eq!(emptied, [0, 1, 2, 0, 1, 2]);
    }

    #[test]
    fn preparing_letters_keeps_the_pages_on_screen() {
        let mut text = inter();
        text.begin();
        let mut run = Run::default();
        text.layout(0, &FontStyle::default(), 1., None, "A", &mut run);
        assert!(!text.warming.is_empty());
        fill_coverage_pages(&mut text.atlas);
        let generation = text.atlas.generation;
        text.begin();
        assert_eq!(text.atlas.generation, generation, "no page was emptied");
        assert!(text.warming.is_empty());
        text.resolve(&mut run, 0);
        assert!(run.glyphs[0].tile.is_some(), "drawn letters still get room");
        assert!(!text.atlas.retry_next_frame);
    }

    #[test]
    fn a_full_atlas_retries_missing_letters_next_frame() {
        let mut text = inter();
        text.begin();
        let mut run = Run::default();
        text.layout(0, &FontStyle::default(), 1., None, "A", &mut run);
        text.warming.clear();
        fill_coverage_pages(&mut text.atlas);
        text.resolve(&mut run, 0);
        assert!(run.glyphs[0].tile.is_none());
        text.begin();
        text.resolve(&mut run, 0);
        assert!(run.glyphs[0].tile.is_some());
    }

    /// Lays out one letter without preparing the others of its size.
    fn letter(text: &mut Text, letter: &str) -> Run {
        let mut run = Run::default();
        text.layout(0, &FontStyle::default(), 1., None, letter, &mut run);
        text.warming.clear();
        run
    }

    fn pin_full_pages(text: &mut Text, old: &mut [Run]) {
        for (page, run) in old.iter_mut().enumerate() {
            text.resolve(run, 0);
            assert_eq!(run.glyphs[0].tile.unwrap().page as usize, page);
            let shelf = &mut text.atlas.pages[page].shelf;
            if shelf.occupied()[1] < GLYPH_SIDE {
                let rest = GLYPH_SIDE - shelf.occupied()[1] - 2;
                shelf.place(GLYPH_SIDE - 2, rest, GLYPH_SIDE).unwrap();
            }
        }
    }

    #[test]
    fn new_letters_find_room_while_old_ones_stay_on_every_page() {
        let mut text = inter();
        text.begin();
        let mut old = ["A", "B", "C"].map(|c| letter(&mut text, c));
        pin_full_pages(&mut text, &mut old);
        let mut new = letter(&mut text, "D");
        text.resolve(&mut new, 0);
        assert!(new.glyphs[0].tile.is_none());
        let mut frame = || {
            text.begin();
            // The old letters are drawn first and pin their pages.
            for run in &mut old {
                text.resolve(run, 0);
            }
            text.resolve(&mut new, 0);
            let shown = old.iter().chain([&new]).all(|r| r.glyphs[0].tile.is_some());
            (shown, text.atlas.generation)
        };
        let shown: Vec<_> = (0..6).map(|_| frame()).collect();
        assert!(shown[2..].iter().all(|(shown, _)| *shown), "{shown:?}");
        assert!(shown[3..].iter().all(|(_, g)| *g == shown[2].1), "settled");
    }

    #[test]
    fn a_new_letter_that_fits_gets_room_during_the_crowding_pause() {
        let mut text = inter();
        text.begin();
        let mut old = ["A", "B", "C"].map(|c| letter(&mut text, c));
        let mut missing = letter(&mut text, "D");
        for _ in 0..GLYPH_PAGES {
            pin_full_pages(&mut text, &mut old);
            text.resolve(&mut missing, 0);
            assert!(missing.glyphs[0].tile.is_none());
            text.begin();
        }
        // A single letter pins each full page. Only the last request changes.
        let mut new = letter(&mut text, "E");
        for (page, run) in old.iter_mut().enumerate() {
            text.resolve(run, 0);
            assert_eq!(run.glyphs[0].tile.unwrap().page as usize, page);
        }
        text.resolve(&mut new, 0);
        assert!(new.glyphs[0].tile.is_none());
        for _ in 0..CROWDED_CHANGE {
            text.begin();
            for run in &mut old {
                text.resolve(run, 0);
                assert!(run.glyphs[0].tile.is_some());
            }
            text.resolve(&mut new, 0);
        }
        assert!(new.glyphs[0].tile.is_some());
    }

    // Four padded tiles across and four down, on either page size.
    fn squares(text: &mut Text) -> impl Fn(&mut Atlas, u16) -> bool + use<> {
        let mut key = letter(text, "A").glyphs[0].key;
        key.font_size_bits = 512f32.to_bits();
        key.x_bin = cosmic_text::SubpixelBin::Zero;
        key.y_bin = cosmic_text::SubpixelBin::Zero;
        let side = GLYPH_SIDE / 4 - 2;
        let pixels = vec![255; (side * side) as usize];
        move |atlas: &mut Atlas, glyph_id| {
            let mut glyph = key;
            glyph.glyph_id = glyph_id;
            let cache = (glyph, 0);
            if let Some(tile) = atlas.cached(cache) {
                return tile.is_some();
            }
            if atlas.still_missing(&cache) {
                return false;
            }
            let tile = atlas.add(side, side, Vec2::ZERO, &pixels, false);
            atlas.keep(cache, tile).is_some()
        }
    }

    #[test]
    fn an_oversized_glyph_does_not_evict_a_page_it_can_never_use() {
        let mut text = inter();
        text.begin();
        let key = letter(&mut text, "A").glyphs[0].key;
        let cache = (key, 0);
        let tile = text.atlas.add(GLYPH_SIDE, 1, Vec2::ZERO, &[], false);
        assert!(text.atlas.keep(cache, tile).is_none());
        text.begin();
        assert!(text.atlas.pages.iter().all(|page| page.emptied == 0));
        assert!(text.atlas.still_missing(&cache));
    }

    #[test]
    fn letters_draw_from_real_masks_even_when_no_cache_page_can_be_spared() {
        let mut text = inter();
        text.begin();
        let mut run = letter(&mut text, "AB");
        let mut paint = Paint {
            clip: Rect::new(Vec2::ZERO, Vec2::splat(300.)),
            ..Paint::default()
        };
        let mut draw = |text: &mut Text| {
            paint.clear();
            text.draw(&mut run, Vec2::ZERO, 1., [1.; 4], &mut paint);
            text.finish_faces(&mut paint);
            let mut pages = vec![&[][..]; text.atlas_layers() as usize];
            for page in text.atlas.all_pages() {
                if let Some(layer) = page.layer {
                    pages[layer as usize] = &page.pixels;
                }
            }
            paint
                .instances
                .iter()
                .map(|q| q.glyph_pixels(&pages))
                .collect::<Vec<_>>()
        };
        let mut normal = inter();
        normal.begin();
        let expected = draw(&mut normal);
        assert_eq!(expected.len(), 2);
        assert_ne!(expected[0], expected[1]);
        for frame in 0..=CROWDED_PAUSE {
            text.begin();
            fill_coverage_pages(&mut text.atlas);
            assert_eq!(draw(&mut text), expected, "frame {frame}");
            let dirty = text.atlas.overflow.page.dirty.take();
            assert_eq!(dirty.is_some(), frame == 0);
        }
        text.begin();
        assert_eq!(draw(&mut text), expected);
        assert!(text.atlas.missing.is_empty());
    }

    #[cfg(feature = "dev")]
    #[test]
    fn the_report_counts_refused_tiles_and_packs_their_gutters() {
        let mut text = inter();
        text.begin();
        let draw = squares(&mut text);
        text.start_report();
        for id in 1..=49 {
            assert_eq!(draw(&mut text.atlas, id), id <= 48);
        }
        let report = text.finish_report();
        assert_eq!(report.pages, 4, "{report}");
        assert_eq!(report.fonts[0].tiles, 49);
        assert_eq!(
            report.fonts[0].texels,
            49 * u64::from(GLYPH_SIDE / 4).pow(2)
        );
    }

    #[cfg(feature = "dev")]
    #[test]
    fn the_report_counts_quarter_positions_but_shares_distance_fields() {
        let mut text = inter();
        text.begin();
        let mut key = letter(&mut text, "A").glyphs[0].key;
        for em in [0, 32] {
            text.start_report();
            use cosmic_text::SubpixelBin::*;
            for bin in [Zero, One, Two, Three, Zero] {
                key.x_bin = bin;
                let tile = text.tile_at(key, em).unwrap();
                assert_eq!(tile.channels, if em == 0 { 1 } else { 3 });
            }
            let report = text.finish_report();
            assert_eq!(
                report.fonts[0].tiles,
                if em == 0 { 4 } else { 1 },
                "{report}"
            );
        }
    }

    #[test]
    fn fewer_letters_during_eviction_free_a_page_on_the_next_round() {
        let mut text = inter();
        text.begin();
        let draw = squares(&mut text);
        for _ in 0..2 {
            for id in 1..=49 {
                assert_eq!(draw(&mut text.atlas, id), id != 49);
            }
            text.begin();
        }
        // The first page was refilled before letters 2 through 16 disappeared.
        // Letter 1 still pins it while the other two pages take their turns.
        let mut shown = false;
        for frame in 1..=CROWDED_CHANGE + 3 {
            assert!(draw(&mut text.atlas, 1));
            for id in 17..=48 {
                assert!(draw(&mut text.atlas, id));
            }
            shown = draw(&mut text.atlas, 49);
            if frame <= 2 {
                assert!(!shown);
                assert_eq!(
                    text.atlas.visible_area(),
                    34 * u64::from(GLYPH_SIDE / 4).pow(2)
                );
            }
            text.begin();
        }
        assert!(shown);
        assert_eq!(text.atlas.crowded, 0);
    }

    #[test]
    fn copies_of_one_letter_take_less_room_than_three_distinct_letters() {
        let mut text = inter();
        text.begin();
        let draw = squares(&mut text);
        for _ in 0..2 {
            for id in 1..=49 {
                assert_eq!(draw(&mut text.atlas, id), id != 49);
            }
            text.begin();
        }
        let area = u64::from(GLYPH_SIDE / 4).pow(2);
        for _ in 1..CROWDED_CHANGE {
            for id in (1..=5).chain(17..=49) {
                assert_eq!(draw(&mut text.atlas, id), id != 49);
            }
            assert_eq!(text.atlas.visible_area(), 38 * area);
            text.begin();
        }
        for id in [1, 2, 4, 4, 4].into_iter().chain(17..=49) {
            assert_eq!(draw(&mut text.atlas, id), id != 49);
        }
        assert_eq!(text.atlas.visible_area(), 36 * area);
        text.begin();
        for id in [1, 2, 4].into_iter().chain(17..=49) {
            assert!(draw(&mut text.atlas, id));
        }
    }

    #[test]
    fn a_cached_run_counts_once_in_either_draw_order() {
        let mut text = inter();
        text.begin();
        let mut run = Run::default();
        let mut draw = |text: &mut Text, index| {
            let style = FontStyle {
                size: [22, 40][index],
                ..Default::default()
            };
            text.layout(index, &style, 1., None, "A", &mut run);
            text.resolve(&mut run, 0);
        };
        draw(&mut text, 0);
        assert_eq!(text.atlas.visible.capacity(), 0);
        text.atlas.crowded = 1;
        text.tile_lookups = 0;
        for index in [0, 0, 1] {
            draw(&mut text, index);
        }
        assert_eq!(text.tile_lookups, 1);
        assert_eq!(text.atlas.visible.len(), 2);
        let area = text.atlas.visible_area();
        text.atlas.visible.clear();
        text.tile_lookups = 0;
        for index in [0, 1, 0] {
            draw(&mut text, index);
        }
        assert_eq!(text.tile_lookups, 3);
        assert_eq!(text.atlas.visible.len(), 2);
        assert_eq!(text.atlas.visible_area(), area);
    }

    #[test]
    fn a_cached_distance_field_counts_all_three_planes_once() {
        let mut text = inter();
        text.begin();
        let mut run = letter(&mut text, "11");
        text.atlas.crowded = 1;
        text.resolve(&mut run, 32);
        let tile = run.glyphs[0].tile.unwrap();
        assert_eq!(tile.channels, 3);
        let area = u64::from((tile.region.w + 2) * ((tile.region.h + 2) * 3 + 2));
        assert_eq!(text.atlas.visible_area(), area);
        text.resolve(&mut run, 32);
        assert_eq!(text.atlas.visible_area(), area);
    }

    #[test]
    fn letters_that_change_every_frame_do_not_empty_pages_every_frame() {
        let mut text = inter();
        text.begin();
        let draw = squares(&mut text);
        let mut emptied = 0;
        for frame in 0..CROWDED_PAUSE {
            for id in 1..=48 {
                assert!(draw(&mut text.atlas, id));
            }
            assert!(!draw(&mut text.atlas, 49 + frame as u16));
            let before = text.atlas.pages.each_ref().map(|page| page.emptied);
            text.begin();
            emptied += u32::from(before != text.atlas.pages.each_ref().map(|page| page.emptied));
        }
        assert_eq!(emptied, 3);
    }

    #[test]
    fn unsuccessful_rounds_double_the_gap_until_every_letter_fits() {
        let mut text = inter();
        text.begin();
        let mut run = letter(&mut text, "A");
        for gap in [16, 32, 64, 128, 256, 256] {
            for frame in 0..gap {
                // Even a small set can fail to pack. Leave no usable shelf space.
                fill_coverage_pages(&mut text.atlas);
                text.resolve(&mut run, 0);
                assert!(run.glyphs[0].tile.is_none());
                let before = text.atlas.pages.each_ref().map(|page| page.emptied);
                text.begin();
                let after = text.atlas.pages.each_ref().map(|page| page.emptied);
                assert_eq!(before != after, frame < 3, "gap {gap}, frame {frame}");
                assert_eq!(text.atlas.gap, gap);
            }
        }
        text.resolve(&mut run, 0);
        assert!(run.glyphs[0].tile.is_some());
        text.begin();
        assert_eq!(text.atlas.gap, CROWDED_CHANGE);
        assert_eq!(text.atlas.crowded, 0);
        assert!(text.atlas.visible.is_empty());
    }

    #[test]
    fn missing_letters_are_forgotten_when_gone_or_placed() {
        let mut text = inter();
        text.begin();
        let mut kept = letter(&mut text, "A");
        for c in ["B", "C", "D", "E", "F"] {
            let mut other = letter(&mut text, c);
            fill_coverage_pages(&mut text.atlas);
            text.resolve(&mut kept, 0);
            text.resolve(&mut other, 0);
            assert!(text.atlas.missing.len() <= 3);
            text.begin();
            assert_eq!(text.atlas.missing.len(), 2);
        }
        assert_eq!(text.rasterised, 6);
        text.resolve(&mut kept, 0);
        assert!(kept.glyphs[0].tile.is_some());
        assert!(!text.atlas.missing.contains_key(&(kept.glyphs[0].key, 0)));
    }

    #[test]
    fn text_that_needs_more_than_all_pages_is_not_made_again_every_frame() {
        let mut text = inter();
        text.begin();
        let mut run = letter(&mut text, "A");
        let draw = squares(&mut text);
        for id in 1..=48 {
            assert!(draw(&mut text.atlas, id));
        }
        text.resolve(&mut run, 0);
        assert_eq!(text.rasterised, 1);
        let mut emptied = 0;
        for _ in 0..CROWDED_PAUSE {
            text.begin();
            let pages = &text.atlas.pages[..GLYPH_PAGES as usize - 1];
            emptied += pages
                .iter()
                .filter(|page| page.shelf.occupied() == [0; 2])
                .count();
            // The text drawn first fills every page again.
            for id in 1..=48 {
                assert!(draw(&mut text.atlas, id));
            }
            text.resolve(&mut run, 0);
            assert!(run.glyphs[0].tile.is_none());
        }
        assert_eq!(emptied, GLYPH_PAGES as usize - 1);
        assert_eq!(text.rasterised, 1);
        // Once a page is no longer needed, the letter gets its room at once.
        text.begin();
        for page in &mut text.atlas.pages[1..] {
            page.used = text.atlas.frame;
        }
        text.resolve(&mut run, 0);
        assert!(run.glyphs[0].tile.is_some());
    }

    #[test]
    fn cached_tiles_keep_subpixel_offsets_and_follow_size_and_quality() {
        let mut text = inter();
        text.quality = amper_render::Preset::Medium;
        let style = FontStyle {
            family: "display".into(),
            size: 40,
            ..Default::default()
        };
        let mut run = Run::default();
        text.layout(0, &style, 1., None, "11", &mut run);
        text.resolve(&mut run, 32);
        text.begin();
        text.tile_lookups = 0;
        text.resolve(&mut run, 32);
        assert_eq!(text.tile_lookups, 0);
        let first = run.glyphs[0].tile.unwrap();
        let second = run.glyphs[1].tile.unwrap();
        let shift = (first.offset.x - second.offset.x) * first.scale;
        assert!((shift - 0.25).abs() < 1e-4);

        text.layout(0, &style, 2., None, "11", &mut run);
        text.resolve(&mut run, 32);
        assert_eq!(run.glyphs[0].tile.unwrap().scale, first.scale * 2.);
        text.resolve(&mut run, 0);
        assert_eq!(run.glyphs[0].tile.unwrap().channels, 1);
    }

    #[test]
    fn scalable_atlas_reuses_the_same_outline() {
        let mut text = inter();
        let mut key = text
            .ascii(b'A', &FontStyle::default(), TextSize::new(20, 1.25))
            .unwrap()
            .glyph
            .unwrap()
            .key;
        let first = text.msdf(key, 32).unwrap();
        key.font_size_bits = 80f32.to_bits();
        let next = text.msdf(key, 32).unwrap();
        assert_eq!(first.scale * 4., next.scale);
        assert_eq!(text.atlas.glyphs.len(), 1);
        assert!(text.cpu_atlas_bytes() < (GLYPH_SIDE * GLYPH_SIDE) as usize);
    }
    use super::*;

    #[test]
    fn only_the_default_weight_of_a_variable_font_uses_a_distance_field() {
        let mut variable = Text::default();
        variable
            .load_font(&crate::test_font("NotoSansArabic.ttf"))
            .unwrap();
        for (mut text, weight, field) in [
            (variable, [None, Some(400), Some(700)], [true, true, false]),
            (inter(), [None, Some(400), Some(700)], [true; 3]),
        ] {
            text.quality = amper_render::Preset::High;
            let drawn = weight.map(|weight| {
                let style = FontStyle {
                    weight,
                    ..Default::default()
                };
                let digit = text.ascii(b'1', &style, TextSize::new(20, 1.25)).unwrap();
                let key = digit.glyph.unwrap().key;
                let field = text.msdf(key, 48).is_some();
                assert!(field || text.tile(key).unwrap().channels == 1);
                field
            });
            assert_eq!(drawn, field);
        }
    }

    #[test]
    fn distance_field_text_keeps_the_fraction_of_a_pixel() {
        let mut text = inter();
        let mut key = text
            .ascii(b'1', &FontStyle::default(), TextSize::new(20, 1.25))
            .unwrap()
            .glyph
            .unwrap()
            .key;
        key.x_bin = cosmic_text::SubpixelBin::Zero;
        let whole = text.msdf(key, 48).unwrap();
        key.x_bin = cosmic_text::SubpixelBin::Three;
        let moved = text.msdf(key, 48).unwrap();
        let shift = (moved.offset - whole.offset) * moved.scale;
        assert!((shift.x - 0.75).abs() < 1e-4 && shift.y == 0., "{shift}");
        assert_eq!(text.atlas.glyphs.len(), 1, "both positions share one field");
    }

    pub(super) fn inter() -> Text {
        let mut text = Text::default();
        text.load_font_as(
            "display",
            &DataPath::new(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
            ),
        )
        .unwrap();
        text
    }

    #[test]
    fn tabular_digits_use_their_own_line_after_a_break() {
        let mut text = inter();
        let style = FontStyle {
            family: "display".into(),
            size: 40,
            tabular: true,
            ..Default::default()
        };
        let mut run = Run::default();
        text.layout(0, &style, 1., None, "a\n1111", &mut run);
        let ones = run.size.x;
        text.layout(0, &style, 1., None, "a\n8888", &mut run);
        assert_eq!(ones, run.size.x);
    }

    #[test]
    fn numeric_defaults_keep_cached_digits_and_tnum_selects_alternates() {
        let mut text = inter();
        let mut style = FontStyle {
            family: "display".into(),
            size: 40,
            ..Default::default()
        };
        let mut run = Run::default();
        text.layout(0, &style, 1., None, "11", &mut run);
        assert_eq!(run.size, Vec2::new(52., 48.));
        // Each digit takes 25.75 pixels, so they start at 3.5 and 29.25.
        assert_eq!(
            run.glyphs
                .iter()
                .map(|g| (g.key.glyph_id, g.at.x, g.key.x_bin))
                .collect::<Vec<_>>(),
            [
                (1295, 3., cosmic_text::SubpixelBin::Two),
                (1295, 29., cosmic_text::SubpixelBin::One)
            ]
        );
        assert_eq!(text.fast.len(), 1);
        style.features = crate::data::font_features(Some(&serde_json::json!({"tnum":1}))).unwrap();
        text.layout(1, &style, 1., None, "11", &mut run);
        assert_ne!(run.glyphs[0].key.glyph_id, 1295);
        assert_eq!(text.fast.len(), 1);
    }

    #[test]
    fn selection_inside_a_ligature_agrees_with_the_caret() {
        let mut text = inter();
        let mut run = Run::default();
        let style = FontStyle {
            family: "display".into(),
            size: 40,
            ..Default::default()
        };
        text.layout(0, &style, 1., None, "fi", &mut run);
        // Keep this independent of which optional ligatures the test font enables.
        run.glyphs.truncate(1);
        run.glyphs[0].end = 2;
        run.glyphs[0].edges = [0., 20.];
        assert_eq!(run.caret(1), 10.);
        assert_eq!(run.selection_spans(1..2), [[10., 20.]]);
        run.glyphs[0].edges = [20., 0.];
        assert_eq!(run.selection_spans(1..2), [[0., 10.]]);
    }

    #[test]
    fn rtl_tabular_digits_keep_the_rightmost_letter_in_place() {
        let mut text = inter();
        text.load_font_as("body", &crate::test_font("NotoSansArabic.ttf"))
            .unwrap();
        let style = FontStyle {
            family: "display".into(),
            fallbacks: vec!["body".into()],
            size: 40,
            tabular: true,
            ..Default::default()
        };
        let mut run = Run::default();
        let mut letter = |value| {
            text.layout(0, &style, 1., None, value, &mut run);
            run.glyphs.iter().find(|g| g.cluster == 0).unwrap().at.x
        };
        assert_eq!(letter("ع 1111"), letter("ع 8888"));
        text.layout(0, &style, 1., None, "عرب", &mut run);
        assert!(run.caret(0) > run.caret("ع".len()));
        assert!(run.caret("ع".len()) > run.caret("عرب".len()));
        assert!(run.caret("عرب".len()).abs() < 0.01);
    }

    #[test]
    fn a_font_loaded_again_keeps_one_copy_and_still_repoints_its_role() {
        let mut text = Text::default();
        let fonts = ["Inter-Regular.ttf", "NotoSansArabic.ttf"].map(crate::test_font);
        let mut load = |font| {
            text.load_font_as("body", font).unwrap();
            (
                text.aliases["body"].id,
                text.fonts.db().len(),
                text.font_file_bytes,
            )
        };
        let (inter, one, _) = load(&fonts[0]);
        let (noto, two, bytes) = load(&fonts[1]);
        assert_ne!(inter, noto);
        assert!(two > one);
        for _ in 0..3 {
            assert_eq!(load(&fonts[0]), (inter, two, bytes));
            assert_eq!(load(&fonts[1]), (noto, two, bytes));
        }
    }

    #[test]
    fn ordered_fallback_precedes_automatic_selection() {
        let mut text = inter();
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/golden/ui-kit/fonts/NotoSansArabic.ttf");
        text.load_font_as("body", &DataPath::new(&file)).unwrap();
        // Give a second copy a distinct family so both candidates cover the
        // same Arabic character without depending on installed system fonts.
        let mut data = std::fs::read(file).unwrap();
        for i in 0..data.len() - 8 {
            if &data[i..i + 8] == b"\0N\0o\0t\0o" {
                data[i + 1] = b'Z';
            }
        }
        text.load_font_as("symbols", &DataPath::from_bytes("copy.ttf", data, 0))
            .unwrap();
        let mut style = FontStyle {
            family: "display".into(),
            ..Default::default()
        };
        let mut run = Run::default();
        for (i, (chain, expected)) in [
            (vec![], "body"),
            (vec!["symbols", "body"], "symbols"),
            (vec!["body", "symbols"], "body"),
            (vec![], "body"),
        ]
        .into_iter()
        .enumerate()
        {
            style.fallbacks = chain.into_iter().map(String::from).collect();
            text.layout(i, &style, 1., None, "ع", &mut run);
            assert_eq!(
                run.glyphs[0].key.font_id, text.aliases[expected].id,
                "case {i}"
            );
        }
    }

    #[test]
    fn roles_with_the_same_file_share_its_face_and_its_atlas() {
        let regular = crate::test_font("Inter-Regular.ttf")
            .read()
            .unwrap()
            .into_owned();
        // Equal in family, weight, width and slant, but other files.
        let [second, third] = [1, 2].map(|zeros| {
            let mut data = regular.clone();
            data.resize(regular.len() + zeros, 0);
            data
        });
        let file = |data: &Vec<u8>| DataPath::from_bytes("font.ttf", data.clone(), 0);
        let mut text = Text::default();
        for data in [&regular, &second, &third] {
            text.load_font(&file(data)).unwrap();
        }
        let faces = text.fonts.db().len();
        let glyph = |text: &mut Text, role: &str| {
            let style = FontStyle {
                family: role.into(),
                ..Default::default()
            };
            let digit = text.ascii(b'A', &style, TextSize::new(20, 1.25)).unwrap();
            digit.glyph.unwrap().key
        };
        let mut ids = Vec::new();
        for (data, roles) in [
            (&regular, ["display", "body"]),
            (&second, ["title", "label"]),
            (&third, ["number", "chat"]),
        ] {
            let [first, other] = roles;
            text.load_font_as(first, &file(data)).unwrap();
            let id = text.aliases[first].id;
            let atlas = text.bake_atlas(first, 32, &["A"]).unwrap();
            text.install_atlas(first, atlas).unwrap();
            // A second name, and the first one loaded again.
            for role in [other, first] {
                text.load_font_as(role, &file(data)).unwrap();
                assert_eq!(text.aliases[role].id, id, "{role}");
                let key = glyph(&mut text, role);
                assert_eq!(key.font_id, id, "{role}");
                let baked = text.imports.get(&(key.font_id, 32u16)).unwrap();
                assert!(baked.get(key.glyph_id).is_some(), "{role}");
            }
            ids.push((first, id));
        }
        assert_eq!(text.fonts.db().len(), faces);
        for (role, id) in &ids {
            assert_eq!(glyph(&mut text, role).font_id, *id, "{role} keeps its file");
        }
        assert!(ids[0].1 != ids[1].1 && ids[1].1 != ids[2].1 && ids[0].1 != ids[2].1);
    }

    #[test]
    fn roles_play_their_own_file_of_one_family() {
        let regular = crate::test_font("Inter-Regular.ttf")
            .read()
            .unwrap()
            .into_owned();
        let record = regular.windows(4).position(|tag| tag == b"OS/2").unwrap();
        let start: [u8; 4] = regular[record + 8..record + 12].try_into().unwrap();
        let start = u32::from_be_bytes(start) as usize;
        // The width class, or the weight class, of a copy.
        let copy = |field: usize, value: u16| {
            let mut data = regular.clone();
            data[start + field..start + field + 2].copy_from_slice(&value.to_be_bytes());
            data
        };
        let mut other = regular.clone();
        other.push(0);
        let mut text = Text::default();
        let load = |text: &mut Text, role: &str, data: Vec<u8>| {
            text.load_font_as(role, &DataPath::from_bytes(role.to_owned(), data, 0))
                .unwrap();
            text.aliases[role].id
        };
        let drawn = |text: &mut Text, role: &str, weight| {
            let style = FontStyle {
                family: role.into(),
                weight,
                ..Default::default()
            };
            let digit = text.ascii(b'A', &style, TextSize::new(20, 1.25)).unwrap();
            digit.glyph.unwrap().key.font_id
        };
        let body = load(&mut text, "body", regular.clone());
        let narrow = load(&mut text, "narrow", copy(6, 3));
        let same = load(&mut text, "same", other.clone());
        for (role, id) in [("body", body), ("narrow", narrow), ("same", same)] {
            assert_eq!(drawn(&mut text, role, None), id, "{role}");
            assert_eq!(drawn(&mut text, role, Some(700)), id, "{role} in bold");
        }
        assert!(body != narrow && body != same && narrow != same);

        // A bold cut of the family still serves all of its roles.
        let bold = load(&mut text, "bold", copy(4, 700));
        for role in ["body", "same", "bold"] {
            assert_eq!(drawn(&mut text, role, Some(700)), bold, "{role}");
        }
        assert_eq!(drawn(&mut text, "same", None), same);

        let moved = load(&mut text, "body", other);
        assert_ne!(moved, body);
        assert_eq!(drawn(&mut text, "body", None), moved);
    }

    /// Where a table of a font file starts, and where its tag stands in the directory.
    fn table(data: &[u8], tag: &[u8; 4]) -> [usize; 2] {
        let record = data.windows(4).position(|at| at == tag).unwrap();
        let start: [u8; 4] = data[record + 8..record + 12].try_into().unwrap();
        [u32::from_be_bytes(start) as usize, record]
    }

    fn role_glyph(text: &mut Text, role: &str, weight: u16) -> CacheKey {
        let style = FontStyle {
            family: role.into(),
            weight: Some(weight),
            ..Default::default()
        };
        let digit = text.ascii(b'1', &style, TextSize::new(20, 1.25)).unwrap();
        digit.glyph.unwrap().key
    }

    fn rich_glyph(text: &mut Text, markup: &str) -> CacheKey {
        let mut paragraph = RichText::new(markup, "body", 20);
        text.queue_rich(&mut paragraph, Rect::new(Vec2::ZERO, Vec2::splat(400.)), 0.);
        let line = text.shaping.layout_runs().next().unwrap();
        line.glyphs[0].physical((0., line.line_y), 1.).cache_key
    }

    #[test]
    fn bold_italic_uses_the_variable_italic_face() {
        let upright = crate::test_font("NotoSansArabic.ttf");
        let mut italic = upright.read().unwrap().into_owned();
        let [os2, _] = table(&italic, b"OS/2");
        // Set italic and clear regular in fsSelection.
        italic[os2 + 63] = 1;
        let mut text = Text::default();
        text.load_font_as("body", &upright).unwrap();
        text.load_font(&DataPath::from_bytes("italic.ttf", italic, 0))
            .unwrap();
        let id = text
            .fonts
            .db()
            .faces()
            .find(|face| face.style == fontdb::Style::Italic)
            .unwrap()
            .id;
        let key = rich_glyph(&mut text, "[b][i]1[/i][/b]");
        assert_eq!(key.font_id, id);
        assert_eq!(key.font_weight, fontdb::Weight::BOLD);
    }

    #[test]
    fn a_role_keeps_its_file_in_a_weight_the_file_lacks() {
        // The variable font under a family name that the shaper tries first on Linux and iOS.
        let mut noto = crate::test_font("NotoSansArabic.ttf")
            .read()
            .unwrap()
            .into_owned();
        let [names, _] = table(&noto, b"name");
        let count = usize::from(noto[names + 3]);
        for record in (0..count).map(|i| names + 6 + 12 * i) {
            if noto[record + 7] == 1 {
                let length = "Noto Sans".len() as u16 * 2;
                noto[record + 8..record + 10].copy_from_slice(&length.to_be_bytes());
            }
        }
        let mut text = inter();
        text.load_font_as("body", &DataPath::from_bytes("noto.ttf", noto, 0))
            .unwrap();
        assert_eq!(text.aliases["body"].family, "Noto Sans");
        for (role, weight, drawn) in [
            ("display", 700, 400),
            ("display", 100, 400),
            ("body", 700, 700),
            ("body", 1000, 900),
        ] {
            let key = role_glyph(&mut text, role, weight);
            assert_eq!(key.font_id, text.aliases[role].id, "{role} {weight}");
            assert_eq!(key.font_weight.0, drawn, "{role} {weight}");
        }
    }

    #[test]
    fn a_static_role_uses_a_variable_face_for_bold() {
        let variable = crate::test_font("NotoSansArabic.ttf");
        let mut regular = variable.read().unwrap().into_owned();
        let [_, axes] = table(&regular, b"fvar");
        regular[axes..axes + 4].copy_from_slice(b"fzzz");
        let mut text = Text::default();
        text.load_font_as("body", &DataPath::from_bytes("regular.ttf", regular, 0))
            .unwrap();
        text.load_font(&variable).unwrap();
        let body = text.aliases["body"].id;
        let id = text
            .fonts
            .db()
            .faces()
            .find(|face| face.id != body)
            .unwrap()
            .id;
        assert_eq!(role_glyph(&mut text, "body", 400).font_id, body);
        for key in [
            rich_glyph(&mut text, "[b]1[/b]"),
            role_glyph(&mut text, "body", 700),
        ] {
            assert_eq!(key.font_id, id);
            assert_eq!(key.font_weight, fontdb::Weight::BOLD);
        }
    }

    #[test]
    fn a_variable_role_keeps_its_file_beside_an_equal_one_and_a_semibold() {
        let first = crate::test_font("NotoSansArabic.ttf")
            .read()
            .unwrap()
            .into_owned();
        let mut second = first.clone();
        second.push(0);
        // Without the table of its axes the font is a static one.
        let mut semibold = first.clone();
        let [os2, _] = table(&semibold, b"OS/2");
        semibold[os2 + 4..os2 + 6].copy_from_slice(&600u16.to_be_bytes());
        let [_, axes] = table(&semibold, b"fvar");
        semibold[axes..axes + 4].copy_from_slice(b"fzzz");

        let mut text = Text::default();
        for (role, data) in [("body", first), ("label", second), ("semibold", semibold)] {
            text.load_font_as(role, &DataPath::from_bytes(role, data, 0))
                .unwrap();
        }
        assert!(text.aliases["semibold"].weights.is_none());
        for (role, weight, file) in [
            ("body", 700, "body"),
            ("label", 700, "label"),
            ("label", 600, "semibold"),
            ("semibold", 700, "body"),
        ] {
            let key = role_glyph(&mut text, role, weight);
            assert_eq!(key.font_id, text.aliases[file].id, "{role} {weight}");
        }
    }

    #[test]
    fn roles_with_the_same_file_add_to_one_atlas_until_the_file_is_replaced() {
        let regular = crate::test_font("Inter-Regular.ttf");
        let mut changed = regular.read().unwrap().into_owned();
        changed.push(0);
        let changed = DataPath::from_bytes("changed.ttf", changed, 0);
        let mut text = Text::default();
        for role in ["display", "body"] {
            text.load_font_as(role, &regular).unwrap();
        }
        let install = |text: &mut Text, role: &str, sample: &str| {
            let atlas = text.bake_atlas(role, 32, &[sample]).unwrap();
            text.install_atlas(role, atlas).unwrap();
            let style = FontStyle {
                family: role.into(),
                ..Default::default()
            };
            let digit = text.ascii(sample.as_bytes()[0], &style, TextSize::new(20, 1.25));
            digit.unwrap().glyph.unwrap().key.glyph_id
        };
        let a = install(&mut text, "display", "A");
        let b = install(&mut text, "body", "B");
        let old = (text.aliases["body"].id, 32u16);
        assert!(text.imports[&old].get(a).is_some(), "both atlases are kept");
        assert!(text.imports[&old].get(b).is_some());

        // One name still plays the old file, then none.
        text.load_font_as("display", &changed).unwrap();
        install(&mut text, "display", "A");
        let new = (text.aliases["display"].id, 32u16);
        assert!(text.imports.contains_key(&old) && text.imports[&new].get(b).is_none());
        text.load_font_as("body", &changed).unwrap();
        install(&mut text, "body", "B");
        assert_eq!(text.imports.len(), 1, "the new atlas replaces the old");
        assert!(text.imports[&new].get(a).is_some() && text.imports[&new].get(b).is_some());
    }

    #[test]
    fn loading_the_same_file_again_lays_out_no_text() {
        let [first, second] = ["Inter-Regular.ttf", "NotoSansArabic.ttf"].map(crate::test_font);
        let mut text = Text::default();
        text.load_font_as("body", &first).unwrap();
        text.load_font(&second).unwrap();
        let style = FontStyle {
            family: "body".into(),
            ..Default::default()
        };
        let mut run = Run::default();
        text.layout(0, &style, 1., None, "text", &mut run);
        let laid_out = text.laid_out;
        for _ in 0..3 {
            text.load_font_as("body", &first).unwrap();
            text.load_font(&first).unwrap();
            text.load_font(&second).unwrap();
            text.layout(0, &style, 1., None, "text", &mut run);
        }
        assert_eq!(text.laid_out, laid_out);
        // A new name, and one that moves to a file loaded before, show in the text.
        text.load_font_as("title", &second).unwrap();
        text.layout(0, &style, 1., None, "text", &mut run);
        assert_eq!(text.laid_out, laid_out + 1);
        text.load_font_as("body", &second).unwrap();
        text.layout(0, &style, 1., None, "text", &mut run);
        assert_eq!(text.laid_out, laid_out + 2);
        let id = text.aliases["body"].id;
        assert_eq!(role_glyph(&mut text, "body", 400).font_id, id);
    }

    #[test]
    fn a_zero_in_the_family_name_of_a_file_is_not_a_private_name() {
        let mut first = crate::test_font("Inter-Regular.ttf")
            .read()
            .unwrap()
            .into_owned();
        let [names, _] = table(&first, b"name");
        let strings = names + usize::from(first[names + 4]) * 256 + usize::from(first[names + 5]);
        let count = usize::from(first[names + 3]);
        for record in (0..count).map(|i| names + 6 + 12 * i) {
            if first[record + 7] == 1 {
                let field = |at: usize| usize::from(first[at]) * 256 + usize::from(first[at + 1]);
                let end = strings + field(record + 10) + field(record + 8);
                first[end - 2..end].fill(0);
            }
        }
        let mut second = first.clone();
        second.push(0);
        let mut text = Text::default();
        for (role, data) in [("body", first), ("label", second)] {
            text.load_font_as(role, &DataPath::from_bytes(role, data, 0))
                .unwrap();
        }
        assert_eq!(text.aliases["label"].family, "Inte\0");
        for role in ["body", "label"] {
            let id = text.aliases[role].id;
            assert_eq!(role_glyph(&mut text, role, 400).font_id, id, "{role}");
        }
    }

    #[test]
    fn kern_zero_widens_inter_av() {
        let mut text = inter();
        let mut style = FontStyle {
            size: 40,
            ..Default::default()
        };
        let mut run = Run::default();
        text.layout(0, &style, 1., None, "AV", &mut run);
        assert_eq!(run.size.x, 52.);
        style.features = crate::data::font_features(Some(&serde_json::json!({"kern":0}))).unwrap();
        text.layout(1, &style, 1., None, "AV", &mut run);
        assert!(run.size.x > 52., "{}", run.size.x);
    }

    #[test]
    fn floating_numbers_use_the_style_font_after_a_change() {
        let mut text = Text::default();
        text.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        text.load_font(&crate::test_font("NotoSansArabic.ttf"))
            .unwrap();
        text.prepare_number_font("Inter");
        let inter = text
            .sdf
            .map(|(tile, advance)| (tile.unwrap().region.w, advance));
        text.prepare_number_font("Noto Sans Arabic");
        let noto = text
            .sdf
            .map(|(tile, advance)| (tile.unwrap().region.w, advance));
        assert_ne!(inter, noto);
        text.prepare_number_font("Inter");
        assert_eq!(
            text.sdf
                .map(|(tile, advance)| (tile.unwrap().region.w, advance)),
            inter
        );
    }

    #[test]
    fn wrapped_baselines_and_numbers_follow_line_height() {
        let mut text = Text::default();
        text.load_font(&DataPath::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
        ))
        .unwrap();
        let mut run = Run::default();
        let mut style = FontStyle {
            size: 30,
            ..Default::default()
        };
        for (multiple, step) in [(1.2_f32, 36.), (1., 30.), (1.5, 45.), (1.2, 36.)] {
            style.line_height_bits = multiple.to_bits();
            text.layout(0, &style, 1., Some(35.), "WWW", &mut run);
            let y = run.glyphs.iter().map(|g| g.at.y).collect::<Vec<_>>();
            assert_eq!(y, [y[0], y[0] + step, y[0] + 2. * step]);
            assert_eq!(run.size.y, 3. * step);
            text.layout(0, &style, 1., None, "123", &mut run);
            assert_eq!(run.size.y, step);
        }
    }

    #[test]
    fn spacing_changes_the_wrap_boundary() {
        let mut text = Text::default();
        text.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        let mut run = Run::default();
        let mut style = FontStyle::default();
        text.layout(0, &style, 1.0, None, "IIII", &mut run);
        let width = run.size.x + 12.0;
        let height = run.size.y;
        style.spacing_bits = 4.0f32.to_bits();
        text.layout(1, &style, 1.0, Some(width), "IIII", &mut run);
        assert_eq!(run.size.y, height);
        text.layout(1, &style, 1.0, Some(width - 2.0), "IIII", &mut run);
        assert_eq!(run.size.y, height * 2.0);
    }

    #[test]
    fn a_size_first_seen_after_load_is_warmed_a_few_glyphs_per_frame() {
        let mut text = Text::default();
        text.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        let style = FontStyle {
            family: "Inter".into(),
            size: 20,
            ..Default::default()
        };
        let mut run = Run::default();
        // At load, the first layout of a size rasterises its printable ASCII glyphs.
        text.layout(0, &style, 1.0, None, "Play", &mut run);
        let loaded = text.atlas.glyphs.len();
        assert!(loaded >= 90, "{loaded} glyphs warmed at load");

        // Once frames run, a new size (a resize, a UI-scale step) rasterises nothing in
        // the frame that first lays it out, and its number run is ready at once.
        text.begin();
        text.layout(0, &style, 1.5, None, "Play", &mut run);
        text.layout(0, &style, 1.5, None, "12:30", &mut run);
        assert_eq!((run.glyphs.len(), run.size.x > 0.0), (5, true));
        assert_eq!(
            text.atlas.glyphs.len(),
            loaded,
            "the new size was rasterised in the frame that first laid it out"
        );
        // The glyphs arrive over the next frames, a bounded number in each.
        let mut frames = 0;
        while text.atlas.glyphs.len() < loaded * 2 {
            let before = text.atlas.glyphs.len();
            text.begin();
            assert!(text.atlas.glyphs.len() - before <= WARM_PER_FRAME);
            frames += 1;
            assert!(frames <= 3, "warming did not finish");
        }
    }
}
