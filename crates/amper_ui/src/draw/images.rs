//! Named pictures and the sheet they share on the graphics card.
use super::{Blit, Brush, ImageFill, Mask, Paint, Rect, Rgba, Rotation, Shelf, upload};
use amper_client_core::{Error, IdMap};
use amper_render::{
    TargetId,
    wgpu::{Limits, Queue, Texture},
};
use glam::Vec2;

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

#[derive(Clone, Copy)]
struct ImageRegion {
    page: u32,
    blit: Blit,
}

/// Supplies an image's RGBA8 pixels whenever a renderer needs them.
pub(crate) type ImageSource = Box<dyn Fn() -> Result<Vec<u8>, Error>>;

struct Image {
    msdf_range: f32,
    region: ImageRegion,
    /// With gutter. Empty once uploaded when there is a `source`.
    pixels: Vec<u8>,
    dirty: bool,
    source: Option<ImageSource>,
}

impl Image {
    fn write(&mut self, rgba: &[u8]) {
        let blit = self.region.blit;
        let row_bytes = (blit.w * 4) as usize;
        let stride = row_bytes + 8;
        self.pixels.resize(stride * (blit.h + 2) as usize, 0);
        for (row, dest) in self.pixels.chunks_exact_mut(stride).enumerate() {
            let src = row.saturating_sub(1).min(blit.h as usize - 1) * row_bytes;
            let source = &rgba[src..src + row_bytes];
            // Extend edge texels into the gutter for linear filtering.
            dest[..4].copy_from_slice(&source[..4]);
            dest[4..4 + row_bytes].copy_from_slice(source);
            dest[4 + row_bytes..].copy_from_slice(&source[row_bytes - 4..]);
        }
        self.dirty = true;
    }

    /// Gets dropped pixels back for a new renderer. Returns whether there is something to upload.
    fn restore(&mut self, name: &str) -> bool {
        if self.pixels.is_empty()
            && let Some(source) = &self.source
        {
            let Blit { w, h, .. } = self.region.blit;
            match source() {
                Ok(rgba) if rgba.len() == (w * h * 4) as usize => self.write(&rgba),
                Ok(_) => log::warn!("UI image {name}: its source gave another size"),
                Err(error) => log::warn!("UI image {name}: {error}"),
            }
        }
        !self.pixels.is_empty()
    }
}

#[derive(Default)]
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

pub(crate) struct Images {
    pages: Vec<ImagePage>,
    names: IdMap<String, Image>,
    dirty: bool,
    targets: IdMap<String, TargetId>,
    page_limit: u32,
}

impl Default for Images {
    fn default() -> Self {
        Self {
            pages: Vec::new(),
            names: IdMap::new(),
            dirty: false,
            targets: IdMap::new(),
            page_limit: IMAGE_PAGES,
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
                .map(|(name, image)| name.capacity() + image.pixels.capacity())
                .sum::<usize>()
    }

    /// The corner of each page's area in use.
    #[cfg(feature = "dev")]
    pub(super) fn occupied(&self) -> Vec<[u32; 2]> {
        let mut bounds = vec![[0; 2]; self.pages.len()];
        for image in self.names.values() {
            let ImageRegion { page, blit } = image.region;
            let [x, y] = &mut bounds[page as usize];
            *x = (*x).max(blit.x + blit.w + 1);
            *y = (*y).max(blit.y + blit.h + 1);
        }
        bounds
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub(super) fn fit_device(&mut self, limits: &Limits) {
        self.page_limit = if limits.max_texture_dimension_2d < IMAGE_SIDE {
            0
        } else {
            IMAGE_PAGES.min(limits.max_texture_array_layers)
        };
    }

    pub(super) fn upload(&mut self, queue: &Queue, sheet: &Texture, pages: u32, new: bool) {
        if !std::mem::take(&mut self.dirty) && !new {
            return;
        }
        for (name, image) in self.names.iter_mut() {
            let ImageRegion { page, blit } = image.region;
            if page < pages && (std::mem::take(&mut image.dirty) || new && image.restore(name)) {
                let area = blit.with_gutter();
                upload(queue, sheet, page, &image.pixels, area, area.w * 4);
                image.dirty = false;
                if image.source.is_some() {
                    image.pixels = Vec::new();
                }
            }
        }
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

    /// Forgets empty pages at the end, so the next texture can be smaller.
    fn trim(&mut self) {
        while self.pages.pop_if(|page| page.live == 0).is_some() {}
    }

    fn allocate(&mut self, w: u32, h: u32) -> Result<ImageRegion, Error> {
        for (page, atlas) in self
            .pages
            .iter_mut()
            .take(self.page_limit as usize)
            .enumerate()
        {
            if let Some(blit) = atlas.allocate(w, h) {
                return Ok(ImageRegion {
                    page: page as u32,
                    blit,
                });
            }
        }
        let page = self.pages.len() as u32;
        if page >= self.page_limit {
            return Err("UI image atlas is full".into());
        }
        let mut atlas = ImagePage::default();
        let blit = atlas.allocate(w, h).expect("validated UI image dimensions");
        self.pages.push(atlas);
        Ok(ImageRegion { page, blit })
    }

    pub(crate) fn register(
        &mut self,
        name: &str,
        size: [u32; 2],
        rgba: &[u8],
    ) -> Result<(), Error> {
        let [w, h] = size;
        if w == 0
            || h == 0
            || w > IMAGE_SIDE - 2
            || h > IMAGE_SIDE - 2
            || rgba.len() != (w * h * 4) as usize
        {
            return Err("invalid UI image dimensions or RGBA pixels".into());
        }
        let previous = self.names.get(name).map(|image| image.region);
        if previous.is_none_or(|region| {
            region.page >= self.page_limit || (w, h) != (region.blit.w, region.blit.h)
        }) {
            // Leave the old image available if the replacement cannot fit.
            let region = self.allocate(w, h)?;
            let image = Image {
                msdf_range: 0.0,
                region,
                pixels: Vec::new(),
                dirty: false,
                source: None,
            };
            if let Some(previous) = previous {
                self.pages[previous.page as usize].release(previous.blit);
                self.trim();
                *self.names.get_mut(name).unwrap() = image;
            } else {
                self.names.insert(name.to_owned(), image);
            }
        }
        let image = self.names.get_mut(name).unwrap();
        image.write(rgba);
        image.msdf_range = 0.0;
        image.source = None;
        self.dirty = true;
        self.targets.swap_remove(name);
        Ok(())
    }

    pub(crate) fn register_from(
        &mut self,
        name: &str,
        size: [u32; 2],
        source: ImageSource,
    ) -> Result<(), Error> {
        self.register(name, size, &source()?)?;
        self.names.get_mut(name).unwrap().source = Some(source);
        Ok(())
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

    pub(crate) fn unregister(&mut self, name: &str) -> bool {
        if self.targets.swap_remove(name).is_some() {
            return true;
        }
        let Some(Image { region, .. }) = self.names.swap_remove(name) else {
            return false;
        };
        self.pages[region.page as usize].release(region.blit);
        self.trim();
        true
    }

    pub(crate) fn clear(&mut self, prefix: &str) -> usize {
        let before = self.names.len() + self.targets.len();
        self.targets.retain(|name, _| !name.starts_with(prefix));
        self.names.retain(|name, Image { region, .. }| {
            if name.starts_with(prefix) {
                self.pages[region.page as usize].release(region.blit);
                false
            } else {
                true
            }
        });
        self.trim();
        before - self.names.len() - self.targets.len()
    }

    pub(crate) fn has_mask_image(&self, name: &str) -> bool {
        self.names.contains_key(name)
    }

    pub(crate) fn mask(&self, name: &str, rect: Rect, rotation: Rotation) -> Mask {
        let Some(image) = self.names.get(name) else {
            return Mask::EMPTY;
        };
        if rect.size.min_element() <= 0.0 || !rect.size.is_finite() {
            return Mask::EMPTY;
        }
        let origin = (rotation.inverse(Vec2::ZERO) - rect.min) / rect.size;
        Mask {
            uv: image.region.blit.uv(IMAGE_SIDE),
            x: [
                rotation.axis.x / rect.size.x,
                rotation.axis.y / rect.size.x,
                origin.x,
                image.region.page as f32 + 1.0,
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
        Some(self.names.get(name)?.region.blit.uv(IMAGE_SIDE))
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
        } = image.region;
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

#[cfg(all(test, not(target_arch = "wasm32")))]
impl Images {
    // A real spill requires a nearly full 2048-row page. Temporarily block
    // page zero so we can exercise page one even at the smallest height.
    pub(crate) fn register_second_page(&mut self, name: &str, pixels: &[u8]) {
        let first = std::mem::take(&mut self.pages[0]);
        self.pages[0].shelf.place(2046, 2046, IMAGE_SIDE).unwrap();
        self.register(name, [8, 8], pixels).unwrap();
        self.pages[0] = first;
        assert_eq!(self.names.get(name).unwrap().region.page, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::super::compare_placements;
    use super::*;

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
            assert!(images.allocate(1920, 1080).is_err());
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
                    .ok()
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
        assert!(images.allocate(510, 510).is_err());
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
}
