//! Named pictures and the sheet they share on the graphics card.
use super::{Blit, Brush, ImageFill, Mask, Paint, Rect, Rgba, Rotation, Shelf, upload};
use amper_client_core::{Error, IdMap};
use amper_render::{
    TargetId,
    wgpu::{Limits, Queue, Texture},
};
use glam::Vec2;
use ruzstd::{
    decoding::StreamingDecoder,
    encoding::{CompressionLevel, compress_to_vec},
};
use std::{borrow::Cow, cell::Cell, io::Read, ops::Range, time::Duration};
use web_time::Instant;

pub(super) const IMAGE_SIDE: u32 = 2048;
const IMAGE_PAGES: u32 = if cfg!(target_arch = "wasm32") { 4 } else { 8 };

/// How many image pages the texture should hold when it has `held` and `needed` are in use.
/// It gives memory back only when half would do, so it does not grow and shrink in turn,
/// and keeps one page once it had any.
pub(super) fn image_layers(held: u32, needed: u32) -> u32 {
    let needed = needed.max(held.min(1));
    if needed * 2 <= held {
        needed
    } else {
        needed.max(held)
    }
}

/// Added to the slot of a picture that is drawn before it is on the sheet. [`Images::settle`] puts
/// the real place in before the quads go to the graphics card.
const WAITING: u32 = 1 << 16;
/// Frames a picture on demand stays on the sheet after it was last drawn.
const KEEP: u64 = 600;
/// Frames a picture is safe from one that is only loaded ahead.
const RECENT: u64 = 60;
/// Frames between two looks at whether the sheet can be packed tighter.
const TIDY: u64 = 64;
/// What pictures that can wait may load in one frame. One strip always loads.
const STEP_BYTES: usize = 1 << 20;
const STEP_TIME: Duration = Duration::from_millis(2);
/// Bytes of the kept pixels that are compressed in a frame with nothing else to load.
const PACK_BYTES: usize = 8 << 10;
/// How often a picture is asked for without any upload before `prefetch` gives up waiting for one.
const PATIENCE: u32 = 120;
/// Ends the name under which a picture's preview is kept.
const PREVIEW: char = '\0';

#[derive(Clone, Copy, Debug, PartialEq)]
struct ImageRegion {
    page: u32,
    blit: Blit,
}

/// Supplies one strip of an image's RGBA8 pixels, or `None` while they are not there yet.
type StripSource = Box<dyn Fn(u32) -> Result<Option<Vec<u8>>, Error>>;

/// A picture for [`Ui::register_image_on_demand`](crate::Ui::register_image_on_demand).
pub struct OnDemandImage {
    size: [u32; 2],
    rows: u32,
    source: StripSource,
    preview: Option<([u32; 2], Vec<u8>)>,
}

impl OnDemandImage {
    /// A picture whose `source` returns all its RGBA8 pixels at once. It is called each time the
    /// picture is needed again, on the thread that draws.
    pub fn new(size: [u32; 2], source: impl Fn() -> Result<Vec<u8>, Error> + 'static) -> Self {
        Self::in_strips(size, size[1], move |_| source().map(Some))
    }

    /// A picture that arrives in strips of `rows` rows, from the top, so that a large one does not
    /// hold up a frame. `source` gets the number of a strip and returns its RGBA8 pixels; the last
    /// strip may be shorter. It returns `None` while the pixels are not there yet, for example
    /// during a download, and is then asked again in a later frame.
    pub fn in_strips(
        size: [u32; 2],
        rows: u32,
        source: impl Fn(u32) -> Result<Option<Vec<u8>>, Error> + 'static,
    ) -> Self {
        Self {
            size,
            rows,
            source: Box::new(source),
            preview: None,
        }
    }

    /// A small version of the picture, which stays in memory and is drawn, stretched, until the
    /// picture is there. Give it the same shape; 16 to 64 texels on the longer side do.
    pub fn preview(mut self, size: [u32; 2], rgba: Vec<u8>) -> Self {
        self.preview = Some((size, rgba));
        self
    }
}

struct Source {
    read: StripSource,
    rows: u32,
    /// Loads when needed, and not when it is registered.
    on_demand: bool,
}

/// Room on the sheet.
#[derive(Clone, Copy)]
struct Place {
    region: ImageRegion,
    /// How often the picture's sides are halved in it.
    halved: u32,
    /// Whether the texture holds anything of it.
    on_card: bool,
    /// Where the texture still has it after the sheet was packed anew.
    moved: Option<ImageRegion>,
}

impl Place {
    fn new(region: ImageRegion, halved: u32) -> Self {
        Self {
            region,
            halved,
            on_card: false,
            moved: None,
        }
    }
}

/// A picture on its way to the sheet. What is shown of it stays until all of it is there.
struct Load {
    /// Without one the rows gather in memory, because only the room of the small copy on the sheet
    /// can take them.
    place: Option<Place>,
    /// The strip to read next.
    next: u32,
    /// Rows read that do not make up a whole row at the smaller size yet.
    carry: Vec<u8>,
    /// With gutter.
    gathered: Vec<u8>,
    /// Rows done, at the size it gets.
    row: u32,
}

impl Load {
    fn new(place: Option<Place>) -> Self {
        Self {
            place,
            next: 0,
            carry: Vec::new(),
            gathered: Vec::new(),
            row: 0,
        }
    }
}

/// Rows to upload, with gutter, and how far below the region's gutter they start.
struct Rows {
    region: ImageRegion,
    top: u32,
    texels: Vec<u8>,
}

struct Image {
    /// Names the picture in a quad until its place is known.
    slot: u32,
    size: [u32; 2],
    msdf_range: f32,
    /// The whole picture on the sheet, once this frame's uploads are done.
    shown: Option<Place>,
    load: Option<Load>,
    /// With gutter. Empty when all of it is in `packed`, or on the card and there is a `source`.
    pixels: Vec<u8>,
    /// The same bytes, each `PACK_BYTES` compressed on their own.
    packed: Vec<Vec<u8>>,
    /// The frame that registered it.
    since: u64,
    /// `pixels` are to be uploaded.
    dirty: bool,
    source: Option<Source>,
    pending: Vec<Rows>,
    /// The last frame that drew it or asked for it.
    used: Cell<u64>,
    /// Drawn this frame without being on the sheet at full size.
    wanted: Cell<bool>,
    /// To be loaded in the frames that have time for it.
    asked: bool,
    /// Until this frame there is no use in looking for room, or for more room, again.
    stuck: u64,
    /// Only the search ahead of a draw found no room. A draw may take more.
    ahead: bool,
    /// Until this frame a source that failed is left alone.
    failed: u64,
    /// How often `prefetch` was called since the upload with this number.
    waited: (u64, u32),
}

/// Rows with a gutter at the sides, and one above and below where the picture ends there. The gutter
/// repeats the edge texels for linear filtering. They go to the end of `out`.
fn with_gutter(rgba: &[u8], width: u32, above: bool, below: bool, out: &mut Vec<u8>) {
    let row_bytes = width as usize * 4;
    let rows = rgba.len() / row_bytes;
    let lines = usize::from(above) + rows + usize::from(below);
    let start = out.len();
    out.resize(start + (row_bytes + 8) * lines, 0);
    for (line, dest) in out[start..].chunks_exact_mut(row_bytes + 8).enumerate() {
        let row = line.saturating_sub(usize::from(above)).min(rows - 1);
        let source = &rgba[row * row_bytes..][..row_bytes];
        dest[..4].copy_from_slice(&source[..4]);
        dest[4..4 + row_bytes].copy_from_slice(source);
        dest[4 + row_bytes..].copy_from_slice(&source[row_bytes - 4..]);
    }
}

/// Half as wide and high, at least one texel. Clear texels lend no colour to their neighbours.
fn halve(rgba: &[u8], [w, h]: [u32; 2]) -> Vec<u8> {
    let texel = |x: u32, y: u32| {
        let at = (y.min(h - 1) * w + x.min(w - 1)) as usize * 4;
        <[u8; 4]>::try_from(&rgba[at..at + 4])
            .unwrap()
            .map(u32::from)
    };
    let [out_w, out_h] = [w, h].map(|side| (side / 2).max(1));
    (0..out_h)
        .flat_map(|y| (0..out_w).map(move |x| (2 * x, 2 * y)))
        .flat_map(|(x, y)| {
            let four = [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)].map(|(x, y)| texel(x, y));
            let alpha: u32 = four.iter().map(|t| t[3]).sum();
            let colour = |c: usize| {
                let sum: u32 = four.iter().map(|t| t[c] * t[3]).sum();
                ((sum + alpha / 2) / alpha.max(1)) as u8
            };
            [colour(0), colour(1), colour(2), ((alpha + 2) / 4) as u8]
        })
        .collect()
}

/// What came of reading a strip.
enum Step {
    Waiting,
    Read { bytes: usize, last: bool },
}

impl Image {
    fn write(&mut self, rgba: &[u8]) {
        self.pixels.clear();
        with_gutter(rgba, self.size[0], true, true, &mut self.pixels);
        self.dirty = true;
    }

    /// Compresses the next piece of pixels that only wait for a lost sheet. Returns false if there
    /// is nothing to do, as for a picture that changes often.
    fn pack(&mut self, now: u64) -> bool {
        if self.pixels.len() < PACK_BYTES || self.dirty || now - self.since < RECENT {
            return false;
        }
        let Some(piece) = self.pixels.chunks(PACK_BYTES).nth(self.packed.len()) else {
            self.pixels = Vec::new();
            return true;
        };
        let mut packed = compress_to_vec(piece, CompressionLevel::Fastest);
        packed.shrink_to_fit();
        self.packed.push(packed);
        true
    }

    /// A range of its kept pixels, with gutter.
    fn kept(&self, range: Range<usize>) -> Result<Cow<'_, [u8]>, Error> {
        if !self.pixels.is_empty() {
            return Ok(Cow::Borrowed(&self.pixels[range]));
        }
        let first = range.start / PACK_BYTES;
        let mut pixels = Vec::with_capacity(range.len() + 2 * PACK_BYTES);
        for piece in &self.packed[first..range.end.div_ceil(PACK_BYTES)] {
            StreamingDecoder::new(piece.as_slice())?.read_to_end(&mut pixels)?;
        }
        let skip = range.start - first * PACK_BYTES;
        pixels.truncate(skip + range.len());
        pixels.drain(..skip);
        Ok(Cow::Owned(pixels))
    }

    fn is_on_demand(&self) -> bool {
        self.source.as_ref().is_some_and(|source| source.on_demand)
    }

    /// Its region if that holds the picture at full size.
    fn full(&self) -> Option<ImageRegion> {
        self.shown
            .filter(|place| place.halved == 0)
            .map(|place| place.region)
    }

    fn places(&self) -> impl Iterator<Item = &Place> {
        (self.shown.iter()).chain(self.load.iter().filter_map(|load| load.place.as_ref()))
    }

    fn places_mut(&mut self) -> impl Iterator<Item = &mut Place> {
        (self.shown.iter_mut()).chain(self.load.iter_mut().filter_map(|load| load.place.as_mut()))
    }

    /// Forgets its places. The caller gives the room back.
    fn leave(&mut self) {
        self.shown = None;
        self.load = None;
        self.dirty = false;
        self.stuck = 0;
        self.pending.clear();
        if self.source.is_some() {
            self.pixels = Vec::new();
        }
    }

    fn strip_rows(&self) -> u32 {
        // Kept pixels can be read from any row on.
        self.source.as_ref().map_or(64, |source| source.rows)
    }

    /// The RGBA8 pixels of a strip, or `None` while the source does not have them.
    fn strip(&self, strip: u32) -> Result<Option<Vec<u8>>, Error> {
        let [w, h] = self.size;
        let first = strip * self.strip_rows();
        let rows = self.strip_rows().min(h - first);
        let Some(source) = &self.source else {
            let stride = w as usize * 4 + 8;
            let start = (first as usize + 1) * stride;
            let kept = self.kept(start..start + rows as usize * stride)?;
            let rows = kept.chunks_exact(stride);
            return Ok(Some(
                rows.flat_map(|row| &row[4..stride - 4]).copied().collect(),
            ));
        };
        match (source.read)(strip)? {
            Some(rgba) if rgba.len() != (w * rows * 4) as usize => {
                Err("its source gave another size".into())
            }
            rgba => Ok(rgba),
        }
    }

    /// Reads the next strip of its load.
    fn step(&mut self) -> Result<Step, Error> {
        let next = self.load.as_ref().expect("a load").next;
        let Some(mut rows) = self.strip(next)? else {
            return Ok(Step::Waiting);
        };
        let bytes = rows.len();
        let last = (next + 1) * self.strip_rows() >= self.size[1];
        let load = self.load.as_mut().expect("a load");
        load.next += 1;
        let halved = load.place.map_or(0, |place| place.halved);
        let [mut w, h] = self.size;
        let height = (h >> halved).max(1);
        if halved > 0 {
            let row_bytes = w as usize * 4;
            load.carry.append(&mut rows);
            let block = 1 << halved;
            let held = (load.carry.len() / row_bytes) as u32;
            // Rows that do not fill the last block are left out, unless there is no other.
            let mut take = if h < block && last {
                held
            } else {
                held / block * block
            };
            rows = load.carry.drain(..take as usize * row_bytes).collect();
            for _ in 0..halved {
                if !rows.is_empty() {
                    rows = halve(&rows, [w, take]);
                }
                w = (w / 2).max(1);
                take = (take / 2).max(1);
            }
        }
        let count = (rows.len() / (w as usize * 4)) as u32;
        match load.place {
            _ if count == 0 => {}
            None => {
                let (above, below) = (load.row == 0, load.row + count == height);
                with_gutter(&rows, w, above, below, &mut load.gathered);
            }
            Some(Place { region, .. }) => {
                let mut texels = Vec::new();
                let (above, below) = (load.row == 0, load.row + count == height);
                with_gutter(&rows, w, above, below, &mut texels);
                self.pending.push(Rows {
                    region,
                    top: if above { 0 } else { load.row + 1 },
                    texels,
                });
            }
        }
        load.row += count;
        Ok(Step::Read { bytes, last })
    }
}

#[derive(Clone, Default)]
struct ImagePage {
    shelf: Shelf,
    free: Vec<Blit>,
    live: usize,
}

impl ImagePage {
    fn allocate(&mut self, w: u32, h: u32) -> Option<Blit> {
        let [x, y] = self
            .reuse(w + 2, h + 2)
            .or_else(|| self.shelf.place(w, h, IMAGE_SIDE))?;
        self.live += 1;
        Some(Blit { x, y, w, h })
    }

    fn reuse(&mut self, w: u32, h: u32) -> Option<[u32; 2]> {
        let (index, _) = self
            .free
            .iter()
            .enumerate()
            .filter(|(_, area)| area.w >= w && area.h >= h)
            .min_by_key(|(_, area)| area.w * area.h)?;
        let area = self.free.swap_remove(index);
        let (right, below) = (area.w - w, area.h - h);
        // Split along the shorter remainder to leave room for other large images.
        if right > 0 {
            self.free.push(Blit {
                x: area.x + w,
                y: area.y,
                w: right,
                h: if right <= below { area.h } else { h },
            });
        }
        if below > 0 {
            self.free.push(Blit {
                x: area.x,
                y: area.y + h,
                w: if right <= below { w } else { area.w },
                h: below,
            });
        }
        Some([area.x + 1, area.y + 1])
    }

    fn release(&mut self, blit: Blit) {
        self.live -= 1;
        if self.live == 0 {
            self.shelf = Shelf::default();
            self.free.clear();
            return;
        }
        let mut area = blit.with_gutter();
        while let Some(index) = self.free.iter().position(|other| area.joins(*other)) {
            area = area.union(self.free.swap_remove(index));
        }
        self.free.push(area);
    }
}

impl Blit {
    pub(super) fn with_gutter(self) -> Self {
        Self {
            x: self.x - 1,
            y: self.y - 1,
            w: self.w + 2,
            h: self.h + 2,
        }
    }

    fn joins(self, other: Self) -> bool {
        (self.x == other.x
            && self.w == other.w
            && (self.y + self.h == other.y || other.y + other.h == self.y))
            || (self.y == other.y
                && self.h == other.h
                && (self.x + self.w == other.x || other.x + other.w == self.x))
    }
}

/// A place on the first page with room, or on a new page while there may be one.
fn allocate(pages: &mut Vec<ImagePage>, limit: u32, w: u32, h: u32) -> Option<ImageRegion> {
    let known = pages.iter_mut().take(limit as usize).enumerate();
    for (page, atlas) in known {
        if let Some(blit) = atlas.allocate(w, h) {
            return Some(ImageRegion {
                page: page as u32,
                blit,
            });
        }
    }
    let page = pages.len() as u32;
    if page >= limit {
        return None;
    }
    let mut atlas = ImagePage::default();
    let blit = atlas.allocate(w, h).expect("validated UI image dimensions");
    pages.push(atlas);
    Some(ImageRegion { page, blit })
}

/// Gives room back, and forgets empty pages at the end, so the next texture can be smaller.
fn release(pages: &mut Vec<ImagePage>, region: ImageRegion) {
    pages[region.page as usize].release(region.blit);
    while pages.pop_if(|page| page.live == 0).is_some() {}
}

/// What `Images::pack` finds a place for.
struct Item {
    index: usize,
    /// Which of the picture's places, or `NEW`.
    place: usize,
    sides: [u32; 2],
}

/// What the sheet looks like once a picture has got room.
struct Plan {
    pages: Vec<ImagePage>,
    leave: Vec<usize>,
    region: ImageRegion,
}

/// The place of a picture on screen that has no room at its full size yet. Sorts after the others.
const NEW: usize = usize::MAX;

pub(crate) struct Images {
    pages: Vec<ImagePage>,
    names: IdMap<String, Image>,
    dirty: bool,
    targets: IdMap<String, TargetId>,
    page_limit: u32,
    /// Counts composed frames.
    frame: u64,
    slots: u32,
    /// A picture found no room, so the sheet should be packed anew.
    crowded: bool,
    /// Whether pictures are still to come.
    busy: bool,
    /// Counts the frames that had an upload.
    uploads: u64,
}

impl Default for Images {
    fn default() -> Self {
        Self {
            pages: Vec::new(),
            names: IdMap::new(),
            dirty: false,
            targets: IdMap::new(),
            page_limit: IMAGE_PAGES,
            frame: 1,
            slots: 0,
            crowded: false,
            busy: false,
            uploads: 0,
        }
    }
}

impl Images {
    pub(crate) fn cpu_bytes(&self) -> usize {
        use amper_client_core::{map_entry_bytes, vec_bytes};

        vec_bytes(&self.pages)
            + self
                .pages
                .iter()
                .map(|page| vec_bytes(&page.free))
                .sum::<usize>()
            + map_entry_bytes(&self.names)
            + self
                .names
                .iter()
                .map(|(name, image)| {
                    let pending = image.pending.iter().map(|rows| rows.texels.capacity());
                    let load = (image.load.iter())
                        .map(|load| load.carry.capacity() + load.gathered.capacity());
                    let packed = image.packed.iter().map(Vec::capacity);
                    name.capacity()
                        + image.pixels.capacity()
                        + pending.chain(packed).chain(load).sum::<usize>()
                })
                .sum::<usize>()
    }

    /// The corner of each page's area in use.
    #[cfg(feature = "dev")]
    pub(super) fn occupied(&self) -> Vec<[u32; 2]> {
        let mut bounds = vec![[0; 2]; self.pages.len()];
        for place in self.names.values().flat_map(Image::places) {
            let ImageRegion { page, blit } = place.region;
            let [x, y] = &mut bounds[page as usize];
            *x = (*x).max(blit.x + blit.w + 1);
            *y = (*y).max(blit.y + blit.h + 1);
        }
        bounds
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Whether pictures are still loading.
    pub(crate) fn is_busy(&self) -> bool {
        self.busy
    }

    pub(super) fn fit_device(&mut self, limits: &Limits) {
        self.page_limit = if limits.max_texture_dimension_2d < IMAGE_SIDE {
            0
        } else {
            IMAGE_PAGES.min(limits.max_texture_array_layers)
        };
    }

    pub(super) fn height(&self) -> u32 {
        self.pages
            .iter()
            .map(|page| page.shelf.resident_height())
            .max()
            .unwrap_or(1)
    }

    pub(super) fn allocated_layers(&self) -> u32 {
        (self.pages.len() as u32).min(self.page_limit)
    }

    fn leave(&mut self, index: usize) {
        for place in self.names[index].places() {
            release(&mut self.pages, place.region);
        }
        self.names[index].leave();
    }

    /// Starts a frame, before anything asks where a picture is. A renderer that is `gone` took
    /// the sheet with it.
    pub(crate) fn begin(&mut self, gone: bool) {
        self.frame += 1;
        if gone {
            // Pictures on demand come back as they did at first: what is drawn at once or behind
            // its preview, the others when there is time.
            for index in 0..self.names.len() {
                let image = &mut self.names[index];
                if image.is_on_demand() && image.places().any(|place| place.on_card) {
                    image.asked = true;
                    self.leave(index);
                }
            }
        }
        if self.frame.is_multiple_of(TIDY) {
            self.tidy();
        }
    }

    /// Packs the sheet anew, if that frees at least half of the pages or makes room for pictures on
    /// screen that found none.
    fn tidy(&mut self) {
        let now = self.frame;
        let recent = |image: &Image, frames: u64| now - image.used.get() <= frames;
        let packed = if std::mem::take(&mut self.crowded) {
            let new: Vec<_> = (self.names.values().enumerate())
                .filter(|(_, image)| {
                    recent(image, 1) && image.full().is_none() && image.load.is_none()
                })
                .filter(|(_, image)| now >= image.failed)
                .map(|(index, image)| Item {
                    index,
                    place: NEW,
                    sides: image.size,
                })
                .collect();
            if new.is_empty() {
                return;
            }
            // As few pictures leave as will do.
            [u64::MAX, RECENT, 1]
                .into_iter()
                .find_map(|frames| self.pack(|image| recent(image, frames), &new))
        } else if self.names.values().any(Image::is_on_demand) {
            let held = self.pages.len() as u32;
            self.pack(|image| !image.is_on_demand() || recent(image, KEEP), &[])
                .filter(|(pages, _)| image_layers(held, pages.len() as u32) < held)
        } else {
            None
        };
        let Some((pages, mut regions)) = packed else {
            return;
        };
        let stays = |image: &Image, regions: &[ImageRegion]| {
            let count = image.places().count();
            regions.len() >= count && image.places().zip(regions).all(|(p, new)| p.region == *new)
        };
        let same = pages.len() == self.pages.len()
            && (self.names.values().zip(&regions))
                .all(|(image, regions)| regions.is_empty() || stays(image, regions));
        self.pages = pages;
        for (image, regions) in self.names.values_mut().zip(&mut regions) {
            let count = image.places().count();
            if regions.len() > count {
                // Its room at full size, last in the list.
                image.load = regions
                    .pop()
                    .map(|region| Load::new(Some(Place::new(region, 0))));
                image.asked = true;
            }
            if regions.is_empty() && count > 0 {
                image.leave();
            }
            let mut pending = std::mem::take(&mut image.pending);
            for (place, region) in image.places_mut().zip(regions) {
                let old = std::mem::replace(&mut place.region, *region);
                for rows in &mut pending {
                    if rows.region == old {
                        rows.region = *region;
                    }
                }
                if place.on_card && !same {
                    place.moved.get_or_insert(old);
                }
            }
            image.pending = pending;
        }
    }

    /// The pages that hold the pictures `keep` picks and the `new` ones, tallest first, and by index
    /// the regions of each picture's places, with that of a new one at the end.
    #[allow(clippy::type_complexity)]
    fn pack(
        &self,
        keep: impl Fn(&Image) -> bool,
        new: &[Item],
    ) -> Option<(Vec<ImagePage>, Vec<Vec<ImageRegion>>)> {
        let mut items: Vec<_> = (self.names.iter().enumerate())
            .filter(|(_, (name, image))| name.ends_with(PREVIEW) || keep(image))
            .flat_map(|(index, (_, image))| {
                image.places().enumerate().map(move |(place, at)| Item {
                    index,
                    place,
                    sides: [at.region.blit.w, at.region.blit.h],
                })
            })
            .chain(new.iter().map(|item| Item { ..*item }))
            .collect();
        items.sort_by_key(|item| std::cmp::Reverse([item.sides[1], item.sides[0]]));
        let mut pages = Vec::new();
        let mut placed = Vec::with_capacity(items.len());
        for Item {
            index,
            place,
            sides,
        } in items
        {
            let region = allocate(&mut pages, self.page_limit, sides[0], sides[1])?;
            placed.push((index, place, region));
        }
        placed.sort_unstable_by_key(|&(index, place, _)| (index, place));
        let mut regions = vec![Vec::new(); self.names.len()];
        for (index, _, region) in placed {
            regions[index].push(region);
        }
        Some((pages, regions))
    }

    /// Finds the picture at `index` room with these sides. If there is none, others last drawn before
    /// the frame `before` have to leave, the longest unused first and pictures on demand before the
    /// rest. With `swap` the small copy of the picture itself makes way too. `None` if all that does
    /// not help.
    fn plan(&self, index: usize, [w, h]: [u32; 2], before: u64, swap: bool) -> Option<Plan> {
        let mut pages = self.pages.clone();
        if swap {
            release(&mut pages, self.names[index].shown?.region);
        }
        let mut leave = Vec::new();
        if let Some(region) = allocate(&mut pages, self.page_limit, w, h) {
            return Some(Plan {
                pages,
                leave,
                region,
            });
        }
        let mut unused: Vec<_> = (self.names.iter().enumerate())
            .filter(|&(other, (name, image))| {
                other != index
                    && image.used.get() < before
                    && image.places().next().is_some()
                    && !name.ends_with(PREVIEW)
            })
            .map(|(index, (_, image))| (!image.is_on_demand(), image.used.get(), index))
            .collect();
        unused.sort_unstable();
        for (_, _, other) in unused {
            for place in self.names[other].places() {
                release(&mut pages, place.region);
            }
            leave.push(other);
            if let Some(region) = allocate(&mut pages, self.page_limit, w, h) {
                return Some(Plan {
                    pages,
                    leave,
                    region,
                });
            }
        }
        None
    }

    fn carry_out(&mut self, plan: Plan) -> ImageRegion {
        self.pages = plan.pages;
        for other in plan.leave {
            self.names[other].leave();
        }
        plan.region
    }

    fn make_room(&mut self, index: usize, sides: [u32; 2], before: u64) -> Option<ImageRegion> {
        let plan = self.plan(index, sides, before, false)?;
        Some(self.carry_out(plan))
    }

    /// Finds a drawn picture room at its full size, or else at the largest size that is better than
    /// what is shown of it. One that is only loaded ahead takes nothing from pictures drawn lately
    /// and waits for its full size.
    fn start(&mut self, index: usize) -> bool {
        let image = &self.names[index];
        let (size, small) = (image.size, image.shown.map(|place| place.halved));
        let drawn = image.used.get() == self.frame;
        let before = if drawn {
            self.frame
        } else {
            self.frame.saturating_sub(RECENT)
        };
        let mut load = self
            .make_room(index, size, before)
            .map(|region| Load::new(Some(Place::new(region, 0))));
        if load.is_none() && drawn {
            if small.is_some() && self.plan(index, size, before, true).is_some() {
                load = Some(Load::new(None));
            } else {
                self.crowded = true;
                let least = small.unwrap_or(size[0].max(size[1]).ilog2() + 1);
                load = (1..least).find_map(|halved| {
                    let sides = size.map(|side| (side >> halved).max(1));
                    let region = self.make_room(index, sides, before)?;
                    Some(Load::new(Some(Place::new(region, halved))))
                });
            }
        }
        let image = &mut self.names[index];
        image.load = load;
        if image.load.is_none() {
            image.stuck = self.frame + TIDY;
            image.ahead = !drawn;
            image.asked = false;
        }
        image.load.is_some()
    }

    /// Reads one strip of a picture's load. Returns the bytes, or `None` if it has to wait or failed.
    fn step(&mut self, index: usize) -> Option<usize> {
        let (name, image) = self.names.get_index_mut(index).unwrap();
        match image.step() {
            Ok(Step::Read { bytes, last }) => {
                self.dirty = true;
                if last {
                    self.finish(index);
                }
                Some(bytes)
            }
            Ok(Step::Waiting) => None,
            Err(error) => {
                log::warn!("UI image {}: {error}", name.trim_end_matches(PREVIEW));
                image.failed = self.frame + KEEP;
                image.asked = false;
                // What is shown of it stays.
                if let Some(place) = image.load.take().and_then(|load| load.place) {
                    image.pending.retain(|rows| rows.region != place.region);
                    release(&mut self.pages, place.region);
                }
                None
            }
        }
    }

    /// Shows a picture whose load is complete.
    fn finish(&mut self, index: usize) {
        let load = self.names[index].load.take().expect("a load");
        let mut place = load.place;
        if place.is_none()
            && let Some(plan) = self.plan(index, self.names[index].size, self.frame, true)
        {
            let region = self.carry_out(plan);
            place = Some(Place::new(region, 0));
            let image = &mut self.names[index];
            image.shown = None;
            image.pending = vec![Rows {
                region,
                top: 0,
                texels: load.gathered,
            }];
        }
        let image = &mut self.names[index];
        image.asked = false;
        // Time to look for more room again.
        image.stuck = self.frame + TIDY;
        image.ahead = false;
        if let Some(place) = place
            && let Some(old) = image.shown.replace(place)
        {
            release(&mut self.pages, old.region);
        }
    }

    /// Gets a drawn picture that has nothing to show instead onto the sheet for this frame.
    fn load_now(&mut self, index: usize) {
        if self.names[index].load.is_none() && !self.start(index) {
            return;
        }
        self.names[index].asked = true;
        while self.names[index].load.is_some() {
            if self.step(index).is_none() {
                return;
            }
        }
    }

    /// Loads strips of the pictures that can wait, those on screen first, until the frame has
    /// spent its share.
    fn load_ahead(&mut self, now: impl Fn() -> Instant) {
        let mut asked: Vec<_> = (self.names.values().enumerate())
            .filter(|(_, image)| image.asked)
            .map(|(index, image)| (std::cmp::Reverse(image.used.get()), index))
            .collect();
        asked.sort_unstable();
        let start = now();
        let mut bytes = 0;
        for (_, index) in asked {
            if self.names[index].load.is_none() && !self.start(index) {
                // Looking for room takes time as well.
                if now().duration_since(start) >= STEP_TIME {
                    return;
                }
                continue;
            }
            while self.names[index].load.is_some() {
                if bytes > 0 && (bytes >= STEP_BYTES || now().duration_since(start) >= STEP_TIME) {
                    return;
                }
                match self.step(index) {
                    Some(count) => bytes += count,
                    None => break,
                }
            }
        }
    }

    /// Loads what the composed frame draws and what was asked for, and points the quads of pictures
    /// that were not on the sheet at their place, or at their preview. Once for each composed frame:
    /// a picture that grows in a second upload would leave quads at its old place.
    pub(super) fn settle(&mut self, paint: &mut Paint) {
        self.settle_with_clock(paint, Instant::now);
    }

    fn settle_with_clock(&mut self, paint: &mut Paint, clock: impl Fn() -> Instant) {
        self.uploads += 1;
        let now = self.frame;
        let wanted: Vec<usize> = (self.names.values().enumerate())
            .filter(|(_, image)| image.wanted.take())
            .map(|(index, _)| index)
            .collect();
        let mut places = Vec::with_capacity(wanted.len());
        for index in wanted {
            let (name, image) = self.names.get_index(index).unwrap();
            let mut shown = index;
            let can = image.full().is_none()
                && now >= image.failed
                && (now >= image.stuck || image.ahead);
            if image.shown.is_some() {
                self.names[index].asked |= can;
            } else if let Some(preview) = self.names.get_index_of(&format!("{name}{PREVIEW}")) {
                shown = preview;
                self.names[index].asked |= can;
                self.names[preview].used.set(now);
                if self.names[preview].shown.is_none() {
                    self.load_now(preview);
                }
            } else if now >= image.failed {
                self.load_now(index);
            }
            places.push((index, shown));
        }
        self.load_ahead(clock);
        let mut places: Vec<_> = places
            .into_iter()
            .filter_map(|(index, shown)| {
                let image = &self.names[index];
                let place = image.shown.or(self.names[shown].shown)?;
                Some((image.slot, image.size, place.region))
            })
            .collect();
        places.sort_unstable_by_key(|place| place.0);
        if !places.is_empty() {
            point_at(paint, &places);
        }
        self.busy = self.names.values().any(|image| image.asked);
        if !self.busy && !self.dirty {
            let _ = self.names.values_mut().any(|image| image.pack(now));
        }
    }

    /// Where pictures the texture holds have moved to, as pairs of old and new places.
    pub(super) fn take_moves(&mut self) -> Vec<[(u32, Blit); 2]> {
        (self.names.values_mut().flat_map(Image::places_mut))
            .filter_map(|place| Some([place.moved.take()?, place.region]))
            .map(|pair| pair.map(|region| (region.page, region.blit.with_gutter())))
            .collect()
    }

    pub(super) fn upload(&mut self, queue: &Queue, sheet: &Texture, pages: u32, new: bool) {
        if new {
            self.restore();
        }
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        for image in self.names.values_mut() {
            if std::mem::take(&mut image.dirty)
                && let Some(region) = image.full()
            {
                let texels = if image.source.is_some() {
                    std::mem::take(&mut image.pixels)
                } else {
                    Vec::new()
                };
                let texels = if texels.is_empty() {
                    &image.pixels
                } else {
                    &texels
                };
                send(queue, sheet, pages, region, 0, texels);
                image.shown.as_mut().unwrap().on_card = true;
            }
            for Rows {
                region,
                top,
                texels,
            } in std::mem::take(&mut image.pending)
            {
                send(queue, sheet, pages, region, top, &texels);
                for place in image.places_mut().filter(|place| place.region == region) {
                    place.on_card = true;
                }
            }
        }
    }

    /// Reads again what a lost texture held. This frame's quads already point at the places.
    fn restore(&mut self) {
        self.dirty = true;
        for index in 0..self.names.len() {
            let image = &mut self.names[index];
            // A source that failed under the old renderer gets another chance.
            image.failed = 0;
            if let Some(place) = image.load.as_ref().and_then(|load| load.place)
                && place.on_card
            {
                image.load = None;
                image.pending.retain(|rows| rows.region != place.region);
                release(&mut self.pages, place.region);
            }
            let Some(place) = self.names[index].shown.filter(|place| place.on_card) else {
                continue;
            };
            let image = &mut self.names[index];
            if place.halved == 0 && !image.pixels.is_empty() {
                image.dirty = true;
                continue;
            }
            // Read it into the same region. The full picture may have started to load in this frame.
            let growing = image.load.take();
            image.shown = None;
            image.load = Some(Load::new(Some(Place::new(place.region, place.halved))));
            while self.names[index].load.is_some() {
                if self.step(index).is_none() {
                    break;
                }
            }
            let Some(growing) = growing else {
                continue;
            };
            let image = &mut self.names[index];
            image.asked = true;
            if image.load.is_none() {
                image.load = Some(growing);
            } else if let Some(place) = growing.place {
                image.pending.retain(|rows| rows.region != place.region);
                release(&mut self.pages, place.region);
            }
        }
    }

    fn check(size: [u32; 2], bytes: Option<usize>) -> Result<(), Error> {
        let [w, h] = size;
        if w == 0
            || h == 0
            || w > IMAGE_SIDE - 2
            || h > IMAGE_SIDE - 2
            || bytes.is_some_and(|bytes| bytes != (w * h * 4) as usize)
        {
            return Err("invalid UI image dimensions or RGBA pixels".into());
        }
        Ok(())
    }

    /// The entry for `name` without pixels or source, but with the room it had if `keep_room`.
    fn entry(&mut self, name: &str, size: [u32; 2], keep_room: bool) -> &mut Image {
        self.targets.swap_remove(name);
        self.slots = (self.slots + 1) % (1 << 23);
        let mut image = Image {
            slot: self.slots,
            size,
            msdf_range: 0.0,
            shown: None,
            load: None,
            pixels: Vec::new(),
            packed: Vec::new(),
            since: self.frame,
            dirty: false,
            source: None,
            pending: Vec::new(),
            used: Cell::new(self.frame),
            wanted: Cell::new(false),
            asked: false,
            stuck: 0,
            ahead: false,
            failed: 0,
            waited: (0, 0),
        };
        if let Some(index) = self.names.get_index_of(name) {
            let old = &mut self.names[index];
            image.slot = old.slot;
            // It may have been drawn already in the frame under way.
            image.wanted = old.wanted.clone();
            if keep_room && old.size == size && old.full().is_some() {
                image.pixels = std::mem::take(&mut old.pixels);
                image.shown = old.shown.take();
            }
            self.leave(index);
        }
        self.names.insert(name.to_owned(), image);
        self.names.get_mut(name).unwrap()
    }

    /// Registers an image with room on the sheet right away, if any is free. Without, it gets room
    /// when it is drawn.
    pub(crate) fn register(
        &mut self,
        name: &str,
        size: [u32; 2],
        rgba: &[u8],
    ) -> Result<(), Error> {
        Self::check(size, Some(rgba.len()))?;
        self.remove(&format!("{name}{PREVIEW}"));
        self.entry(name, size, true).write(rgba);
        self.place_free(name);
        Ok(())
    }

    fn place_free(&mut self, name: &str) {
        let image = self.names.get_mut(name).unwrap();
        if image.shown.is_none() {
            let [w, h] = image.size;
            image.shown = allocate(&mut self.pages, self.page_limit, w, h)
                .map(|region| Place::new(region, 0));
        }
        if image.shown.is_none() {
            // There is nothing to upload to until it is drawn.
            image.leave();
        }
        self.dirty = true;
    }

    pub(crate) fn register_from(
        &mut self,
        name: &str,
        size: [u32; 2],
        source: impl Fn() -> Result<Vec<u8>, Error> + 'static,
    ) -> Result<(), Error> {
        let rgba = source()?;
        Self::check(size, Some(rgba.len()))?;
        self.remove(&format!("{name}{PREVIEW}"));
        let image = self.entry(name, size, true);
        image.write(&rgba);
        image.source = Some(Source {
            read: Box::new(move |_| source().map(Some)),
            rows: size[1],
            on_demand: false,
        });
        self.place_free(name);
        Ok(())
    }

    pub(crate) fn register_on_demand(
        &mut self,
        name: &str,
        image: OnDemandImage,
    ) -> Result<(), Error> {
        Self::check(image.size, None)?;
        if image.rows == 0 {
            return Err("a UI image needs strips of at least one row".into());
        }
        if let Some((size, rgba)) = &image.preview {
            Self::check(*size, Some(rgba.len()))?;
        }
        self.remove(&format!("{name}{PREVIEW}"));
        self.entry(name, image.size, false).source = Some(Source {
            read: image.source,
            rows: image.rows.min(image.size[1]),
            on_demand: true,
        });
        if let Some((size, rgba)) = image.preview {
            self.register(&format!("{name}{PREVIEW}"), size, &rgba)?;
        }
        Ok(())
    }

    /// Asks for a picture on demand. True once there is nothing to wait for.
    pub(crate) fn prefetch(&mut self, name: &str) -> bool {
        let (now, uploads) = (self.frame, self.uploads);
        let Some(image) = self.names.get_mut(name) else {
            return true;
        };
        // Not as one that is drawn, which may take the room of others.
        image.used.set(image.used.get().max(now.saturating_sub(2)));
        if image.waited.0 != uploads {
            image.waited = (uploads, 0);
        }
        image.waited.1 += 1;
        let done = image.full().is_some()
            || !image.is_on_demand()
            || now < image.stuck
            || now < image.failed
            || image.waited.1 > PATIENCE;
        image.asked |=
            image.full().is_none() && image.is_on_demand() && now >= image.failed.max(image.stuck);
        self.busy |= !done;
        done
    }

    pub(crate) fn register_msdf(
        &mut self,
        name: &str,
        size: [u32; 2],
        rgba: &[u8],
        range: f32,
    ) -> Result<(), Error> {
        if !range.is_finite() || range <= 0.0 {
            return Err("invalid MSDF pixel range".into());
        }
        self.register(name, size, rgba)?;
        self.names.get_mut(name).unwrap().msdf_range = range;
        Ok(())
    }

    pub(crate) fn register_target(&mut self, name: &str, id: TargetId) {
        if let Some(current) = self.targets.get_mut(name) {
            *current = id;
        } else {
            self.unregister(name);
            self.targets.insert(name.to_owned(), id);
        }
    }

    fn remove(&mut self, name: &str) -> bool {
        let Some(index) = self.names.get_index_of(name) else {
            return false;
        };
        self.leave(index);
        self.names.swap_remove(name);
        true
    }

    pub(crate) fn unregister(&mut self, name: &str) -> bool {
        self.remove(&format!("{name}{PREVIEW}"));
        self.targets.swap_remove(name).is_some() || self.remove(name)
    }

    pub(crate) fn clear(&mut self, prefix: &str) -> usize {
        let before = self.targets.len();
        self.targets.retain(|name, _| !name.starts_with(prefix));
        let mut count = before - self.targets.len();
        let pages = &mut self.pages;
        self.names.retain(|name, image| {
            if !name.starts_with(prefix) {
                return true;
            }
            for place in image.places() {
                release(pages, place.region);
            }
            count += usize::from(!name.ends_with(PREVIEW));
            false
        });
        count
    }

    pub(crate) fn has_mask_image(&self, name: &str) -> bool {
        self.names.contains_key(name)
    }

    /// The page and area a quad should sample. A picture that is not on the sheet gets a stand-in
    /// that `settle` replaces.
    fn place_of(&self, image: &Image) -> ImageRegion {
        image.full().unwrap_or(ImageRegion {
            page: WAITING + image.slot,
            blit: Blit {
                x: 1,
                y: 1,
                w: image.size[0],
                h: image.size[1],
            },
        })
    }

    /// Notes that this frame draws the picture.
    fn mark(&self, image: &Image) {
        image.used.set(self.frame);
        if image.full().is_none() {
            image.wanted.set(true);
        }
    }

    pub(crate) fn mask(&self, name: &str, rect: Rect, rotation: Rotation) -> Mask {
        let Some(image) = self.names.get(name) else {
            return Mask::EMPTY;
        };
        if rect.size.min_element() <= 0.0 || !rect.size.is_finite() {
            return Mask::EMPTY;
        }
        self.mark(image);
        let region = self.place_of(image);
        let origin = (rotation.inverse(Vec2::ZERO) - rect.min) / rect.size;
        Mask {
            uv: region.blit.uv(IMAGE_SIDE),
            x: [
                rotation.axis.x / rect.size.x,
                rotation.axis.y / rect.size.x,
                origin.x,
                region.page as f32 + 1.0,
            ],
            y: [
                -rotation.axis.y / rect.size.y,
                rotation.axis.x / rect.size.y,
                origin.y,
                0.0,
            ],
        }
    }

    /// The atlas rectangle of a registered image, as left, top, right, bottom texture
    /// coordinates.
    #[cfg(test)]
    pub(crate) fn region(&self, name: &str) -> Option<[f32; 4]> {
        Some(self.names.get(name)?.full()?.blit.uv(IMAGE_SIDE))
    }

    pub(crate) fn draw_target(
        &self,
        name: &str,
        rect: Rect,
        radius: f32,
        multiply: bool,
        tint: Rgba,
        paint: &mut Paint,
    ) -> bool {
        let Some(&id) = self.targets.get(name) else {
            return false;
        };
        paint.add(
            rect,
            tint,
            Brush::Target {
                id,
                radius,
                multiply,
            },
        );
        true
    }

    pub(crate) fn draw(
        &self,
        name: &str,
        rect: Rect,
        fill: ImageFill,
        tint: Rgba,
        paint: &mut Paint,
    ) {
        let Some(image) = self.names.get(name) else {
            return;
        };
        let ImageRegion {
            page,
            blit: mut region,
        } = self.place_of(image);
        if let Some([cols, rows, index]) = fill.cell {
            if !region.w.is_multiple_of(cols) || !region.h.is_multiple_of(rows) {
                return;
            }
            region.w /= cols;
            region.h /= rows;
            region.x += index % cols * region.w;
            region.y += index / cols * region.h;
        }
        let start = paint.instances.len();
        if let Some((source, scale)) = fill.slice.filter(|_| fill.tile_scale.is_none()) {
            // A stretched MSDF center needs at least one source texel for its distance range.
            let center = if image.msdf_range > 0.0 { 1.0 } else { 0.0 };
            let s = source.min((region.w.min(region.h) as f32 - center) * 0.5);
            let d = (s * scale).min(rect.size.min_element() * 0.5);
            let [x, y, right, bottom] = rect.bounds();
            let xs = [x, x + d, right - d, right];
            let ys = [y, y + d, bottom - d, bottom];
            let [u, v, ur, vb] = region.uv(IMAGE_SIDE);
            let t = s / IMAGE_SIDE as f32;
            let us = [u, u + t, ur - t, ur];
            let vs = [v, v + t, vb - t, vb];
            for row in 0..3 {
                for col in 0..3 {
                    let min = Vec2::new(xs[col], ys[row]);
                    let max = Vec2::new(xs[col + 1], ys[row + 1]);
                    paint.add(
                        Rect::new(min, max - min),
                        tint,
                        Brush::Image {
                            uv: [us[col], vs[row], us[col + 1], vs[row + 1]],
                            page,
                        },
                    );
                }
            }
        } else {
            paint.add(
                rect,
                tint,
                Brush::Image {
                    uv: region.uv(IMAGE_SIDE),
                    page,
                },
            );
            if let Some(scale) = fill.tile_scale
                && let Some(instance) = paint.instances.get_mut(start)
            {
                instance.parameters[2] = scale;
            }
        }
        if image.msdf_range > 0.0 {
            for quad in &mut paint.instances[start..] {
                let [x, y, r, b] = quad.rect;
                let [u, v, s, t] = quad.uv;
                let scale = fill.tile_scale.unwrap_or_else(|| {
                    ((r - x) / (s - u)).min((b - y) / (t - v)) / IMAGE_SIDE as f32
                });
                quad.border[0] = (scale * image.msdf_range).max(1.0);
            }
        }
        if fill.cell.is_some() {
            // Clamp the outer frame edges only. Shared slice boundaries sample continuously.
            let [l, t, r, b] = region.uv(IMAGE_SIDE);
            let half = 0.5 / IMAGE_SIDE as f32;
            for quad in &mut paint.instances[start..] {
                // Negative tile scale encodes the left bound. Keep border.x free for MSDF.
                quad.parameters[2] = -(l + half);
                quad.border[1..].copy_from_slice(&[t + half, r - half, b - half]);
            }
        }
        let end = paint.instances.len() as u32;
        // One scrolled or clipped away does not have to be there.
        if (start as u32) < end {
            self.mark(image);
        }
        if fill.multiply && (start as u32) < end {
            if let Some(last) = paint.multiply.last_mut()
                && last.end == start as u32
            {
                last.end = end;
            } else {
                paint.multiply.push(start as u32..end);
            }
        }
    }
}

fn send(queue: &Queue, sheet: &Texture, pages: u32, region: ImageRegion, top: u32, texels: &[u8]) {
    let area = region.blit.with_gutter();
    let rows = texels.len() as u32 / (area.w * 4);
    debug_assert!(top + rows <= area.h && texels.len() as u32 == rows * area.w * 4);
    // A device with fewer pages than expected leaves out what lies on the others.
    if region.page < pages {
        let rows = Blit {
            y: area.y + top,
            h: rows,
            ..area
        };
        upload(queue, sheet, region.page, texels, rows, area.w * 4);
    }
}

/// Turns the stand-in coordinates of the pictures in `places`, sorted by slot, into those of their
/// place on the sheet, which can hold them at another size.
fn point_at(paint: &mut Paint, places: &[(u32, [u32; 2], ImageRegion)]) {
    let side = IMAGE_SIDE as f32;
    let find = |page: f32| {
        let slot = (page as u32).checked_sub(WAITING)?;
        let index = places.binary_search_by_key(&slot, |place| place.0).ok()?;
        let (_, size, ImageRegion { page, blit }) = places[index];
        let scale = [
            blit.w as f32 / size[0] as f32,
            blit.h as f32 / size[1] as f32,
        ];
        let corner = [blit.x as f32, blit.y as f32];
        // `inset` moves a coordinate back onto a texel's edge while it is scaled.
        let map = move |uv: f32, axis: usize, inset: f32| {
            (corner[axis] + (uv * side - inset - 1.0) * scale[axis] + inset) / side
        };
        Some((page as f32, scale[0], map))
    };
    for quad in &mut paint.instances {
        if quad.parameters[0] == 3.0
            && let Some((page, scale, map)) = find(quad.parameters[1])
        {
            quad.parameters[1] = page;
            quad.uv = std::array::from_fn(|i| map(quad.uv[i], i % 2, 0.0));
            if quad.parameters[2] > 0.0 {
                quad.parameters[2] /= scale;
            } else if quad.parameters[2] < 0.0 {
                // A cell of a sheet: its bounds lie half a texel inside.
                quad.parameters[2] = -map(-quad.parameters[2], 0, 0.5);
                quad.border[1] = map(quad.border[1], 1, 0.5);
                quad.border[2] = map(quad.border[2], 0, -0.5);
                quad.border[3] = map(quad.border[3], 1, -0.5);
            }
        }
        if let Some((page, _, map)) = find(quad.mask.x[3] - 1.0) {
            quad.mask.x[3] = page + 1.0;
            quad.mask.uv = std::array::from_fn(|i| map(quad.mask.uv[i], i % 2, 0.0));
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
impl Images {
    // A real spill requires a nearly full 2048-row page. Temporarily block
    // page zero so we can exercise page one even at the smallest height.
    pub(crate) fn register_second_page(&mut self, name: &str, pixels: &[u8]) {
        let first = std::mem::take(&mut self.pages[0]);
        self.pages[0].shelf.place(2046, 2046, IMAGE_SIDE).unwrap();
        self.register(name, [8, 8], pixels).unwrap();
        self.pages[0] = first;
        assert_eq!(self.names.get(name).unwrap().full().unwrap().page, 1);
    }
}

#[cfg(test)]
impl Images {
    fn allocate(&mut self, w: u32, h: u32) -> Option<ImageRegion> {
        allocate(&mut self.pages, self.page_limit, w, h)
    }

    pub(crate) fn is_ready(&self, name: &str) -> bool {
        self.names[name].shown.is_some()
    }

    pub(crate) fn is_packed(&self, name: &str) -> bool {
        self.names[name].pixels.is_empty() && !self.names[name].packed.is_empty()
    }

    pub(crate) fn limit_pages(&mut self, pages: u32) {
        self.page_limit = pages;
    }
}

#[cfg(test)]
mod tests {
    use super::super::compare_placements;
    use super::*;
    use std::rc::Rc;

    #[test]
    fn msdf_range_scales_with_pixels_and_resets_on_raster_replacement() -> Result<(), Error> {
        let mut images = Images::default();
        let rect = Rect::new(Vec2::ZERO, Vec2::splat(32.0));
        let mut paint = Paint {
            clip: rect,
            ..Paint::default()
        };
        let rgba = [128; 8 * 8 * 4];
        images.register_msdf("a", [8, 8], &rgba, 4.0)?;
        assert!(images.register_msdf("a", [8, 8], &rgba, f32::NAN).is_err());
        for range in [16.0, 0.0] {
            images.draw("a", rect, ImageFill::default(), [1.; 4], &mut paint);
            assert_eq!(paint.instances.last().unwrap().border[0], range);
            images.register("a", [8, 8], &rgba)?;
        }
        Ok(())
    }

    #[test]
    fn animated_msdf_slices_keep_range_and_clamp_to_the_selected_cell() -> Result<(), Error> {
        let mut images = Images::default();
        images.register_msdf("pulse", [16, 8], &[128; 16 * 8 * 4], 4.)?;
        let rect = Rect::new(Vec2::ZERO, Vec2::splat(16.));
        let mut paint = Paint {
            clip: rect,
            ..Paint::default()
        };
        let [u, v, _, b] = images.region("pulse").unwrap();
        let texel = 1. / IMAGE_SIDE as f32;
        for index in 0..2 {
            paint.instances.clear();
            let fill = ImageFill {
                cell: Some([2, 1, index]),
                slice: Some((2., 2.)),
                ..Default::default()
            };
            images.draw("pulse", rect, fill, [1.; 4], &mut paint);
            let left = u + index as f32 * 8. * texel;
            assert_eq!(paint.instances.len(), 9);
            for quad in &paint.instances {
                assert_eq!(quad.parameters[2], -(left + 0.5 * texel));
                assert_eq!(
                    quad.border,
                    [8., v + 0.5 * texel, left + 7.5 * texel, b - 0.5 * texel]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn an_oversized_slice_keeps_a_finite_msdf_center() -> Result<(), Error> {
        let mut images = Images::default();
        images.register_msdf("pulse", [16, 8], &[128; 16 * 8 * 4], 4.)?;
        let rect = Rect::new(Vec2::ZERO, Vec2::splat(16.));
        let mut paint = Paint {
            clip: rect,
            ..Paint::default()
        };
        let fill = ImageFill {
            cell: Some([2, 1, 1]),
            slice: Some((8., 1.)),
            ..Default::default()
        };
        images.draw("pulse", rect, fill, [1.; 4], &mut paint);
        assert_eq!(paint.instances.len(), 9);
        assert!(paint.instances[4].border[0].is_finite());
        Ok(())
    }

    #[test]
    fn image_draws_more_than_one_page() -> Result<(), Error> {
        let mut images = Images::default();
        let mut paint = Paint {
            clip: Rect::new(Vec2::ZERO, Vec2::splat(96.0)),
            ..Paint::default()
        };
        let size = [2046, 1024];
        let rgba = vec![255; (size[0] * size[1] * 4) as usize];
        for (i, name) in ["first", "second", "third"].into_iter().enumerate() {
            images.register(name, size, &rgba)?;
            let rect = Rect::new(Vec2::new(i as f32 * 32.0, 0.0), Vec2::splat(32.0));
            images.draw(
                name,
                rect,
                ImageFill {
                    slice: (i == 2).then_some((8.0, 1.0)),
                    ..Default::default()
                },
                [1.0; 4],
                &mut paint,
            );
        }

        assert_eq!(paint.instances.len(), 11);
        let pages: Vec<_> = paint
            .instances
            .iter()
            .map(|quad| quad.parameters[1] as u32)
            .collect();
        assert_eq!(pages, [0, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
        Ok(())
    }

    #[test]
    fn previews_and_backgrounds_fit_native_and_web_page_limits() {
        for page_limit in [8, 4] {
            let mut images = Images {
                page_limit,
                ..Default::default()
            };
            for x in [1, 899] {
                let preview = images.allocate(896, 504).unwrap();
                assert_eq!((preview.page, preview.blit.x, preview.blit.y), (0, x, 1));
            }
            for page in 0..page_limit {
                let bg = images.allocate(1920, 1080).unwrap();
                assert_eq!(
                    (bg.page, bg.blit.x, bg.blit.y),
                    (page, 1, if page == 0 { 507 } else { 1 })
                );
            }
            assert!(images.allocate(1920, 1080).is_none());
        }
    }

    #[test]
    fn image_placements_match_032() {
        for seed in 1..=3072 {
            let page_limit = if seed % 4 < 2 { 4 } else { 8 };
            let mut images = Images {
                page_limit,
                ..Default::default()
            };
            compare_placements(seed, IMAGE_SIDE, page_limit, false, |w, h, _| {
                images
                    .allocate(w, h)
                    .map(|r| (r.page, [r.blit.x, r.blit.y]))
            });
        }
    }

    #[test]
    fn all_image_pages_fill_after_growth() {
        let mut images = Images::default();
        for i in 0..16 * IMAGE_PAGES {
            assert_eq!(images.allocate(510, 510).unwrap().page, i / 16);
        }
        assert!(images.allocate(510, 510).is_none());
    }

    #[test]
    fn image_pages_go_back_when_half_would_do() -> Result<(), Error> {
        assert_eq!(image_layers(0, 0), 0);
        assert_eq!(image_layers(0, 3), 3);
        assert_eq!(image_layers(3, 8), 8);
        assert_eq!(image_layers(8, 5), 8);
        assert_eq!(image_layers(8, 4), 4);
        assert_eq!(image_layers(8, 0), 1);
        assert_eq!(image_layers(1, 0), 1);

        // Only pages at the end can go: images keep their place.
        let mut images = Images::default();
        let size = [1200, 1200];
        let rgba = vec![255; (size[0] * size[1] * 4) as usize];
        for name in ["a", "b", "c", "d"] {
            images.register(name, size, &rgba)?;
        }
        assert_eq!(images.allocated_layers(), 4);
        images.unregister("c");
        assert_eq!(images.allocated_layers(), 4);
        images.unregister("d");
        assert_eq!(images.allocated_layers(), 2);
        images.register("b", [8, 8], &[255; 8 * 8 * 4])?;
        assert_eq!(images.allocated_layers(), 1);
        images.clear("");
        assert_eq!(images.allocated_layers(), 0);
        Ok(())
    }

    #[test]
    fn named_image_release_reuses_space_and_preserves_other_images() -> Result<(), Error> {
        let mut images = Images::default();
        let mut paint = Paint {
            clip: Rect::new(Vec2::ZERO, Vec2::splat(32.0)),
            ..Paint::default()
        };
        let rect = paint.clip;
        let size = [1022, 2046];
        let rgba = vec![255; (size[0] * size[1] * 4) as usize];
        for name in ["menu/first", "hud/keep", "menu/second"] {
            images.register(name, size, &rgba)?;
            images.draw(name, rect, ImageFill::default(), [1.0; 4], &mut paint);
        }
        let [first, kept, second] = paint.instances[..] else {
            panic!("expected three images");
        };
        assert!(images.unregister("menu/first"));
        assert!(!images.unregister("menu/first"));
        images.register("menu/replacement", size, &rgba)?;
        paint.instances.clear();
        images.draw(
            "menu/replacement",
            rect,
            ImageFill::default(),
            [1.0; 4],
            &mut paint,
        );
        assert_eq!(paint.instances[0].uv, first.uv);
        assert_eq!(paint.instances[0].parameters, first.parameters);

        assert_eq!(images.clear("menu/"), 2);
        assert_eq!(images.clear("menu/"), 0);
        paint.instances.clear();
        for name in ["menu/first", "menu/replacement", "menu/second", "hud/keep"] {
            images.draw(name, rect, ImageFill::default(), [1.0; 4], &mut paint);
        }
        assert_eq!(paint.instances.len(), 1);
        assert_eq!(paint.instances[0].uv, kept.uv);
        assert_eq!(paint.instances[0].parameters, kept.parameters);

        // With the first page still partly occupied, a full-page image can use
        // the second page only if clearing its last image reclaimed the page.
        let full = [2046, 2046];
        images.register(
            "results/full",
            full,
            &vec![255; (full[0] * full[1] * 4) as usize],
        )?;
        paint.instances.clear();
        images.draw(
            "results/full",
            rect,
            ImageFill::default(),
            [1.0; 4],
            &mut paint,
        );
        assert_eq!(paint.instances[0].parameters, second.parameters);
        Ok(())
    }

    fn solid(size: [u32; 2], shade: u8) -> Vec<u8> {
        vec![shade; (size[0] * size[1] * 4) as usize]
    }

    /// Composes and settles a frame that draws `names`.
    fn frame(images: &mut Images, names: &[&str]) -> Paint {
        let rect = Rect::new(Vec2::ZERO, Vec2::splat(64.0));
        let mut paint = Paint {
            clip: rect,
            ..Paint::default()
        };
        images.begin(false);
        for name in names {
            images.draw(name, rect, ImageFill::default(), [1.; 4], &mut paint);
        }
        // wall-clock: epoch for a frozen clock so only the byte budget advances.
        let now = Instant::now();
        images.settle_with_clock(&mut paint, || now);
        paint
    }

    fn on_sheet(paint: &Paint) -> bool {
        (paint.instances.iter()).all(|quad| quad.parameters[1] < WAITING as f32)
    }

    #[test]
    fn a_full_sheet_makes_room_for_what_is_drawn() -> Result<(), Error> {
        let mut images = Images::default();
        images.limit_pages(2);
        let size = [2046, 2046];
        for name in ["a", "b", "c", "d"] {
            images.register(name, size, &solid(size, 9))?;
        }
        assert_eq!(images.pages.len(), 2);
        assert!(!images.is_ready("c"));
        for drawn in [["a", "b"], ["c", "d"], ["b", "c"]] {
            let paint = frame(&mut images, &drawn);
            assert!(on_sheet(&paint));
            assert_ne!(
                paint.instances[0].parameters[1],
                paint.instances[1].parameters[1]
            );
            for name in ["a", "b", "c", "d"] {
                assert_eq!(images.is_ready(name), drawn.contains(&name), "{name}");
            }
        }
        // It can never fit.
        assert!(
            images
                .register("e", [2047, 1], &solid([2047, 1], 0))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn a_frame_that_draws_too_much_shrinks_a_picture_until_there_is_room() -> Result<(), Error> {
        let mut images = Images::default();
        images.limit_pages(1);
        images.register("a", [2046, 1500], &solid([2046, 1500], 9))?;
        images.register("b", [2000, 1000], &solid([2000, 1000], 7))?;
        let paint = frame(&mut images, &["a", "b"]);
        assert!(on_sheet(&paint));
        let [left, _, right, _] = paint.instances[1].uv;
        assert_eq!((right - left) * IMAGE_SIDE as f32, 1000.);
        for _ in 0..TIDY + 20 {
            frame(&mut images, &["b"]);
        }
        assert_eq!(images.names["b"].shown.unwrap().halved, 0);
        assert!(!images.is_busy());
        Ok(())
    }

    #[test]
    fn a_picture_on_demand_is_read_when_it_is_drawn_and_leaves_when_it_is_not() -> Result<(), Error>
    {
        let mut images = Images::default();
        let reads = Rc::new(Cell::new(0));
        let size = [1200, 1200];
        for name in ["a", "b", "c", "d"] {
            let reads = reads.clone();
            let source = move || {
                reads.set(reads.get() + 1);
                Ok(solid(size, 9))
            };
            images.register_on_demand(name, OnDemandImage::new(size, source))?;
        }
        assert_eq!((reads.get(), images.pages.len()), (0, 0));
        assert!(on_sheet(&frame(&mut images, &["a", "b", "c", "d"])));
        assert_eq!((reads.get(), images.pages.len()), (4, 4));
        for _ in 0..KEEP + TIDY {
            frame(&mut images, &["d"]);
        }
        assert_eq!((reads.get(), images.pages.len()), (4, 1));
        assert!(on_sheet(&frame(&mut images, &["a", "d"])));
        assert_eq!(reads.get(), 5);
        Ok(())
    }

    #[test]
    fn the_strip_budget_stops_at_the_deadline_and_restarts_each_frame() -> Result<(), Error> {
        let mut images = Images::default();
        // wall-clock: epoch for the clock advanced by each strip.
        let now = Rc::new(Cell::new(Instant::now()));
        let clock = now.clone();
        let image = OnDemandImage::in_strips([8, 4], 1, move |_| {
            clock.set(clock.get() + STEP_TIME / 2);
            Ok(Some(solid([8, 1], 9)))
        });
        images.register_on_demand("sky", image)?;
        assert!(!images.prefetch("sky"));
        for ready in [false, true] {
            images.begin(false);
            let start = now.get();
            images.settle_with_clock(&mut Paint::default(), || now.get());
            assert_eq!(now.get() - start, STEP_TIME);
            assert_eq!(images.is_ready("sky"), ready);
        }
        Ok(())
    }

    #[test]
    fn strips_wait_behind_the_preview_and_keep_to_the_budget() -> Result<(), Error> {
        let mut images = Images::default();
        let size = [1024, 2000];
        let there = Rc::new(Cell::new(false));
        let ready = there.clone();
        let image = OnDemandImage::in_strips(size, 128, move |strip| {
            let rows = 128.min(2000 - strip * 128);
            Ok(ready.get().then(|| solid([1024, rows], 9)))
        });
        images.register_on_demand("sky", image.preview([8, 16], solid([8, 16], 9)))?;
        let width = |paint: &Paint| {
            let [left, _, right, _] = paint.instances[0].uv;
            (right - left) * IMAGE_SIDE as f32
        };
        // A download that has not come yet.
        for _ in 0..3 {
            assert_eq!(width(&frame(&mut images, &["sky"])), 8.);
            assert!(images.is_busy());
        }
        there.set(true);
        let mut frames = 0;
        while !images.is_ready("sky") {
            // It shows in the frame that uploads its last strip.
            let shown = width(&frame(&mut images, &["sky"]));
            assert_eq!(shown, if images.is_ready("sky") { 1024. } else { 8. });
            let sent: usize = images.names["sky"]
                .pending
                .drain(..)
                .map(|rows| rows.texels.len())
                .sum();
            assert!(sent > 0 && sent < STEP_BYTES + 2 * 128 * 1026 * 4, "{sent}");
            frames += 1;
        }
        assert!(frames >= 8, "{frames}");
        assert_eq!(width(&frame(&mut images, &["sky"])), 1024.);
        assert!(!images.is_busy());
        Ok(())
    }

    #[test]
    fn prefetching_ends_for_pictures_that_come_fail_or_find_no_room() -> Result<(), Error> {
        let mut images = Images::default();
        images.limit_pages(1);
        let size = [2046, 2046];
        for name in ["first", "second"] {
            let image = OnDemandImage::new(size, move || Ok(solid(size, 9)));
            images.register_on_demand(name, image)?;
        }
        let broken = OnDemandImage::new([8, 8], || Err("gone".into()));
        images.register_on_demand("broken", broken)?;
        let names = ["first", "second", "broken", "unknown"];
        let mut frames = 0;
        while !names
            .map(|name| images.prefetch(name))
            .iter()
            .all(|&done| done)
        {
            frame(&mut images, &[]);
            frames += 1;
            assert!(frames < 10);
        }
        assert!(images.is_ready("first") && !images.is_ready("second"));
        // Drawn, it comes all the same. A broken one draws nothing.
        assert!(on_sheet(&frame(&mut images, &["second"])));
        assert!(!on_sheet(&frame(&mut images, &["broken"])));
        Ok(())
    }

    #[test]
    fn kept_pixels_are_compressed_when_idle_and_come_back_whole() -> Result<(), Error> {
        let mut images = Images::default();
        let size = [300, 200];
        let rgba: Vec<u8> = (0..300 * 200 * 4u32).map(|i| (i / 40) as u8).collect();
        images.register("a", size, &rgba)?;
        images.register("busy", size, &rgba)?;
        let raw = images.cpu_bytes();
        images.dirty = false;
        images
            .names
            .values_mut()
            .for_each(|image| image.dirty = false);
        for _ in 0..RECENT + 40 {
            frame(&mut images, &["a"]);
            // As a film does.
            images.names.get_mut("busy").unwrap().since = images.frame;
        }
        assert!(images.names["a"].pixels.is_empty());
        assert!(!images.names["busy"].pixels.is_empty());
        assert!(images.cpu_bytes() < raw * 2 / 3);
        assert_eq!(
            images.names["a"].strip(1)?.unwrap()[..],
            rgba[64 * 1200..128 * 1200]
        );
        assert_eq!(
            images.names["a"].kept(0..302 * 202 * 4)?[..],
            images.names["busy"].pixels[..]
        );
        images.register("a", size, &rgba)?;
        assert!(images.names["a"].packed.is_empty());
        images.limit_pages(1);
        images.register("full", [2046, 2046], &solid([2046, 2046], 9))?;
        for image in images.names.values_mut() {
            image.dirty = false;
        }
        images.dirty = false;
        assert!(!images.is_ready("full"));
        for _ in 0..RECENT + 2 * 2048 + 100 {
            frame(&mut images, &[]);
        }
        assert!(images.is_packed("full"));
        frame(&mut images, &["full"]);
        assert!(images.is_ready("full") && !images.is_ready("a"));
        let rows = images.names["full"].pending.iter();
        assert_eq!(
            rows.map(|rows| rows.texels.len()).sum::<usize>(),
            2048 * 2048 * 4
        );
        Ok(())
    }

    /// Stands in for the upload that follows a frame.
    fn sent(images: &mut Images) {
        images.dirty = false;
        for image in images.names.values_mut() {
            image.dirty = false;
            image.pending.clear();
            image.places_mut().for_each(|place| place.on_card = true);
        }
    }

    /// Every upload lies in the region it is for.
    fn fits(images: &Images) -> bool {
        images.names.values().flat_map(|i| &i.pending).all(|rows| {
            let area = rows.region.blit.with_gutter();
            let count = rows.texels.len() as u32 / (area.w * 4);
            rows.texels.len() as u32 == count * area.w * 4 && rows.top + count <= area.h
        })
    }

    #[test]
    fn a_shrunken_picture_waits_for_its_strips() -> Result<(), Error> {
        let mut images = Images::default();
        images.limit_pages(1);
        images.register("a", [2046, 1500], &solid([2046, 1500], 9))?;
        let have = Rc::new(Cell::new(3));
        let there = have.clone();
        let source = move |strip| Ok((strip < there.get()).then(|| solid([2000, 100], 7)));
        let picture = OnDemandImage::in_strips([2000, 1000], 100, source);
        images.register_on_demand("b", picture)?;
        for _ in 0..3 {
            frame(&mut images, &["a", "b"]);
            assert!(!images.is_ready("b") && fits(&images));
            sent(&mut images);
        }
        have.set(10);
        assert!(on_sheet(&frame(&mut images, &["a", "b"])) && fits(&images));
        assert_eq!(images.names["b"].shown.unwrap().halved, 1);
        Ok(())
    }

    #[test]
    fn a_picture_with_a_preview_shrinks_too_and_drives_out_none_for_nothing() -> Result<(), Error> {
        let mut images = Images::default();
        images.limit_pages(1);
        images.register("a", [2046, 1500], &solid([2046, 1500], 9))?;
        let picture = OnDemandImage::new([2000, 1000], || Ok(solid([2000, 1000], 7)));
        let picture = picture.preview([32, 16], solid([32, 16], 7));
        images.register_on_demand("b", picture)?;
        images.register("other", [8, 8], &solid([8, 8], 7))?;
        let mut repacked = 0;
        for _ in 0..4 * TIDY {
            frame(&mut images, &["a", "b"]);
            sent(&mut images);
            repacked += images.take_moves().len();
        }
        assert_eq!(images.names["b"].shown.unwrap().halved, 1);
        assert!(images.is_ready("other") && !images.is_busy());
        assert_eq!(repacked, 0);
        Ok(())
    }

    #[test]
    fn a_shrunken_picture_grows_in_strips_where_its_small_copy_was() -> Result<(), Error> {
        let mut images = Images::default();
        images.limit_pages(1);
        images.register("a", [2046, 1000], &solid([2046, 1000], 9))?;
        let (have, reads) = (Rc::new(Cell::new(true)), Rc::new(Cell::new(0)));
        let (there, read) = (have.clone(), reads.clone());
        let picture = OnDemandImage::in_strips([2046, 1500], 50, move |_| {
            read.set(read.get() + 1);
            if there.get() {
                Ok(Some(solid([2046, 50], 7)))
            } else {
                Err("gone".into())
            }
        });
        images.register_on_demand("b", picture)?;
        frame(&mut images, &["a", "b"]);
        sent(&mut images);
        assert_eq!(images.names["b"].shown.unwrap().halved, 1);
        // The small copy stays while the source fails.
        have.set(false);
        for _ in 0..2 * TIDY {
            assert!(on_sheet(&frame(&mut images, &["b"])) && fits(&images));
            sent(&mut images);
        }
        have.set(true);
        let mut most = 0;
        for _ in 0..KEEP + 2 * TIDY {
            reads.set(0);
            assert!(on_sheet(&frame(&mut images, &["b"])) && fits(&images));
            sent(&mut images);
            most = most.max(reads.get());
        }
        assert_eq!(images.names["b"].shown.unwrap().halved, 0);
        assert!((1..=3).contains(&most), "{most} strips in one frame");
        assert!(!images.is_busy());
        Ok(())
    }

    #[test]
    fn a_source_that_failed_is_asked_again() -> Result<(), Error> {
        let mut images = Images::default();
        let works = Rc::new(Cell::new(true));
        let source = works.clone();
        images.register_from("a", [8, 8], move || {
            if source.get() {
                Ok(solid([8, 8], 1))
            } else {
                Err("busy".into())
            }
        })?;
        images.leave(0);
        works.set(false);
        assert!(!on_sheet(&frame(&mut images, &["a"])));
        works.set(true);
        for _ in 0..KEEP {
            frame(&mut images, &["a"]);
        }
        assert!(images.is_ready("a"));
        Ok(())
    }

    #[test]
    fn a_host_without_uploads_does_not_wait_for_ever() -> Result<(), Error> {
        let mut images = Images::default();
        let picture = OnDemandImage::new([8, 8], || Ok(solid([8, 8], 7)));
        images.register_on_demand("a", picture)?;
        assert!(!images.prefetch("a"));
        assert!((0..200).any(|_| {
            images.begin(true);
            images.prefetch("a")
        }));
        Ok(())
    }

    #[test]
    fn a_picture_replaced_after_it_was_drawn_still_shows() -> Result<(), Error> {
        let mut images = Images::default();
        images.limit_pages(1);
        images.register("full", [2046, 2046], &solid([2046, 2046], 9))?;
        images.register("a", [8, 8], &solid([8, 8], 9))?;
        let rect = Rect::new(Vec2::ZERO, Vec2::splat(64.0));
        let mut paint = Paint {
            clip: rect,
            ..Paint::default()
        };
        images.begin(false);
        images.draw("a", rect, ImageFill::default(), [1.0; 4], &mut paint);
        images.register("a", [8, 8], &solid([8, 8], 8))?;
        images.settle(&mut paint);
        assert!(on_sheet(&paint));
        Ok(())
    }

    /// The books of the sheet agree with the places: none overlap, and rows go to a place.
    fn check_books(images: &Images) {
        let places: Vec<_> = images.names.values().flat_map(Image::places).collect();
        for (page, atlas) in images.pages.iter().enumerate() {
            let on = places.iter().filter(|p| p.region.page == page as u32);
            assert_eq!(atlas.live, on.count(), "page {page}");
        }
        let areas = places.iter().map(|p| (p.region.page, p.region.blit));
        let mut areas: Vec<_> = areas
            .map(|(page, blit)| (page, blit.with_gutter()))
            .collect();
        for (page, atlas) in images.pages.iter().enumerate() {
            areas.extend(atlas.free.iter().map(|&free| (page as u32, free)));
        }
        for (i, (page, a)) in areas.iter().enumerate() {
            assert!(a.x + a.w <= IMAGE_SIDE && a.y + a.h <= IMAGE_SIDE);
            for (other, b) in &areas[..i] {
                let apart =
                    a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
                assert!(page != other || apart, "{a:?} {b:?}");
            }
        }
        for image in images.names.values() {
            for rows in &image.pending {
                assert!(image.places().any(|place| place.region == rows.region));
            }
        }
        assert!(fits(images));
    }

    #[test]
    fn the_books_agree_whatever_a_game_does() -> Result<(), Error> {
        for seed in 1..=4u32 {
            let mut state = seed.wrapping_mul(0x9e37_79b9);
            let mut random = move |below: u32| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state % below
            };
            let mut images = Images::default();
            images.limit_pages(1);
            let works = Rc::new(Cell::new(0));
            for _ in 0..100 {
                let name = format!("p{}", random(9));
                let size = [400 + random(1600), 1 + random(500)];
                match random(12) {
                    0 | 1 => images.register(&name, size, &solid(size, 5))?,
                    2 => images.register_from(&name, size, move || Ok(solid(size, 6)))?,
                    3 | 4 => {
                        let works = works.clone();
                        let source = move |strip: u32| match works.get() {
                            0 => Err("gone".into()),
                            1 => Ok(None),
                            _ => Ok(Some(solid([size[0], 200.min(size[1] - strip * 200)], 7))),
                        };
                        let mut picture = OnDemandImage::in_strips(size, 200, source);
                        if random(2) == 0 {
                            picture = picture.preview([4, 4], solid([4, 4], 7));
                        }
                        images.register_on_demand(&name, picture)?;
                    }
                    5 => _ = images.unregister(&name),
                    6 => _ = images.prefetch(&name),
                    7 => works.set(random(6)),
                    // Time goes by.
                    8 => images.frame += u64::from(random(2) * 700),
                    _ => {}
                }
                let names: Vec<_> = (0..random(5)).map(|_| format!("p{}", random(9))).collect();
                frame(
                    &mut images,
                    &names.iter().map(String::as_str).collect::<Vec<_>>(),
                );
                check_books(&images);
                if random(8) == 0 {
                    images.restore();
                    check_books(&images);
                }
                images.take_moves();
                sent(&mut images);
            }
        }
        Ok(())
    }

    #[test]
    fn a_picture_that_starts_to_grow_survives_a_new_renderer() -> Result<(), Error> {
        let mut images = Images::default();
        images.limit_pages(2);
        for (name, size) in [
            ("a", [2046, 2046]),
            ("c", [2046, 1500]),
            ("b", [2046, 1000]),
        ] {
            images.register(name, size, &solid(size, 9))?;
        }
        frame(&mut images, &["a", "c", "b"]);
        sent(&mut images);
        assert_eq!(images.names["b"].shown.unwrap().halved, 1);
        images.frame += 80;
        images.begin(true);
        let rect = Rect::new(Vec2::ZERO, Vec2::splat(64.0));
        let mut paint = Paint {
            clip: rect,
            ..Paint::default()
        };
        for name in ["c", "b"] {
            images.draw(name, rect, ImageFill::default(), [1.0; 4], &mut paint);
        }
        images.settle(&mut paint);
        assert!(images.names["b"].load.is_some());
        images.restore();
        check_books(&images);
        assert!(images.is_ready("b") && images.names["b"].load.is_some());
        for _ in 0..40 {
            sent(&mut images);
            frame(&mut images, &["c", "b"]);
            check_books(&images);
        }
        assert_eq!(images.names["b"].shown.unwrap().halved, 0);
        Ok(())
    }

    #[test]
    fn a_picture_comes_back_at_once_when_there_is_room() -> Result<(), Error> {
        let size = [2000, 1900];
        let picture = || {
            OnDemandImage::new(size, move || Ok(solid(size, 9))).preview([8, 8], solid([8, 8], 9))
        };
        let mut images = Images::default();
        images.limit_pages(1);
        images.register_on_demand("a", picture())?;
        images.register_on_demand("b", picture())?;
        for name in ["a", "b", "a"] {
            frame(&mut images, &[name]);
            assert!(images.is_ready(name));
        }
        // Loading ahead takes nothing from pictures drawn lately. Drawing does.
        images.prefetch("b");
        frame(&mut images, &["a"]);
        assert!(images.prefetch("b") && !images.is_ready("b"));
        frame(&mut images, &["b"]);
        assert!(images.is_ready("b"));
        Ok(())
    }

    #[test]
    fn previews_go_with_their_picture() -> Result<(), Error> {
        let mut images = Images::default();
        let image = || {
            OnDemandImage::new([8, 8], || Ok(solid([8, 8], 9))).preview([2, 2], solid([2, 2], 9))
        };
        images.register_on_demand("menu/a", image())?;
        images.register_on_demand("menu/b", image())?;
        assert!(images.unregister("menu/a"));
        assert_eq!(images.clear("menu/"), 1);
        images.register_on_demand("c", image())?;
        images.register("c", [8, 8], &solid([8, 8], 9))?;
        assert_eq!(images.names.len(), 1);
        assert!(images.unregister("c"));
        assert_eq!((images.names.len(), images.pages.len()), (0, 0));
        Ok(())
    }

    #[test]
    fn coordinates_scale_with_the_place_a_picture_gets() -> Result<(), Error> {
        let mut images = Images::default();
        images.limit_pages(1);
        let rect = Rect::new(Vec2::ZERO, Vec2::splat(64.0));
        let fills = [
            ImageFill {
                cell: Some([2, 1, 1]),
                ..Default::default()
            },
            ImageFill {
                tile_scale: Some(2.),
                ..Default::default()
            },
        ];
        // The first picture fills the sheet, so the second one is halved.
        images.register("full", [2046, 1900], &solid([2046, 1900], 9))?;
        images.register("sheet", [256, 256], &solid([256, 256], 9))?;
        let mut paint = Paint {
            clip: rect,
            ..Paint::default()
        };
        images.begin(false);
        images.draw("full", rect, ImageFill::default(), [1.; 4], &mut paint);
        for fill in fills {
            images.draw("sheet", rect, fill, [1.; 4], &mut paint);
        }
        paint.mask = Some(images.mask("sheet", rect, Rotation::IDENTITY));
        images.draw("full", rect, ImageFill::default(), [1.; 4], &mut paint);
        images.settle(&mut paint);
        let blit = images.names["sheet"].shown.unwrap().region.blit;
        assert_eq!([blit.w, blit.h], [128, 128]);
        let side = IMAGE_SIDE as f32;
        let corner = [blit.x as f32, blit.y as f32];
        let [_, cell, tile, masked] = &paint.instances[..] else {
            panic!("four quads");
        };
        let texels = |uv: [f32; 4]| std::array::from_fn(|i| uv[i] * side - corner[i % 2]);
        assert_eq!(texels(cell.uv), [64., 0., 128., 128.]);
        assert_eq!(-cell.parameters[2] * side - corner[0], 64.5);
        assert_eq!(cell.border[1] * side - corner[1], 0.5);
        assert_eq!(cell.border[2] * side - corner[0], 127.5);
        assert_eq!(cell.border[3] * side - corner[1], 127.5);
        assert_eq!(texels(tile.uv), [0., 0., 128., 128.]);
        assert_eq!(tile.parameters[2], 4.);
        assert_eq!(texels(masked.mask.uv), [0., 0., 128., 128.]);
        assert_eq!(masked.mask.x[3], 1.);
        Ok(())
    }
}
