use amper_client_core::{Error, IdMap};
use amper_render::pipeline_stats::{FramePass, FrameUploads};
use amper_render::{GpuCx, TargetId, WorldUiDepth, wgpu::*};
use arrayvec::ArrayVec;
use bytemuck::{Pod, Zeroable};
use glam::Vec2;
use std::{collections::BTreeMap, ops::Range};

pub type Rgba = [f32; 4];
pub(crate) const MAX_QUADS: usize = 32_768;
pub(crate) const GLYPH_SIDE: u32 = if cfg!(target_arch = "wasm32") {
    1024
} else {
    2048
};
pub(crate) const GLYPH_PAGES: u32 = 4;
const IMAGE_SIDE: u32 = 2048;
const IMAGE_PAGES: u32 = if cfg!(target_arch = "wasm32") { 4 } else { 8 };

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub min: Vec2,
    pub size: Vec2,
}

impl Rect {
    pub fn new(min: Vec2, size: Vec2) -> Self {
        Self { min, size }
    }

    pub fn max(self) -> Vec2 {
        self.min + self.size
    }

    pub fn center(self) -> Vec2 {
        self.min + self.size * 0.5
    }

    pub fn contains(self, point: Vec2) -> bool {
        point.cmpge(self.min).all() && point.cmplt(self.max()).all()
    }

    pub fn intersects(self, other: Self) -> bool {
        self.min.cmplt(other.max()).all() && other.min.cmplt(self.max()).all()
    }

    pub(crate) fn intersect(self, other: Self) -> Self {
        let min = self.min.max(other.min);
        Self::new(min, (self.max().min(other.max()) - min).max(Vec2::ZERO))
    }

    pub(crate) fn snapped(self) -> Self {
        let min = self.min.round();
        Self::new(min, self.max().round() - min)
    }

    pub(crate) fn bounds(self) -> [f32; 4] {
        let [x, y] = self.min.to_array();
        let [right, bottom] = self.max().to_array();
        [x, y, right, bottom]
    }
}

/// Rigid transform from layout pixels to viewport pixels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rotation {
    axis: Vec2,
    shift: Vec2,
}

impl Rotation {
    pub(crate) const IDENTITY: Self = Self {
        axis: Vec2::X,
        shift: Vec2::ZERO,
    };

    pub(crate) fn about(self, degrees: f32, pivot: Vec2) -> Self {
        if degrees == 0.0 {
            return self;
        }
        let axis = Vec2::from_angle(degrees.to_radians());
        Self {
            axis: self.axis.rotate(axis),
            shift: self.shift + self.axis.rotate(pivot - axis.rotate(pivot)),
        }
    }

    pub(crate) fn inverse(self, point: Vec2) -> Vec2 {
        Vec2::new(self.axis.x, -self.axis.y).rotate(point - self.shift)
    }

    pub(crate) fn bounds(self, rect: Rect) -> Rect {
        if self.axis == Vec2::X && self.shift == Vec2::ZERO {
            return rect;
        }
        let half = rect.size * 0.5;
        let extent = self.axis.abs() * half.x + self.axis.perp().abs() * half.y;
        Rect::new(
            self.axis.rotate(rect.center()) + self.shift - extent,
            extent * 2.0,
        )
    }
}

/// Keep at most seven gaps worth skipping between the first and last changed quads.
fn changed(old: &[Instance], new: &[Instance]) -> ArrayVec<Range<usize>, 8> {
    let mut ranges = ArrayVec::<Range<usize>, 8>::new();
    let mut changes = (0..old.len().min(new.len()))
        .filter(|&i| bytemuck::bytes_of(&old[i]) != bytemuck::bytes_of(&new[i]))
        // A new tail is one contiguous change.
        .chain((new.len() > old.len()).then_some(old.len()));
    let Some(first) = changes.next() else {
        return ranges;
    };
    let mut start = first;
    let mut end = first + 1;
    for at in changes {
        if at - end >= 16 {
            ranges.push(start..end);
            start = at;
            if ranges.is_full() {
                // Join the closest neighbours, including the new gap in the choice.
                let gap = |i: usize| ranges[i].start - ranges[i - 1].end;
                let i = (1..ranges.len()).min_by_key(|&i| gap(i)).unwrap();
                if at - end <= gap(i) {
                    start = ranges.pop().unwrap().start;
                } else {
                    let next = ranges.remove(i);
                    ranges[i - 1].end = next.end;
                }
            }
        }
        end = at + 1;
    }
    if new.len() > old.len() {
        end = new.len();
    }
    ranges.push(start..end);
    // One write when splitting saves at most an eighth of the span.
    if ranges.len() > 1 && ranges.iter().map(Range::len).sum::<usize>() * 8 >= (end - first) * 7 {
        ranges.truncate(1);
        ranges[0].end = end;
    }
    ranges
}

#[test]
fn only_the_quads_between_the_first_and_last_change_are_sent() {
    let quads = |marks: &[u8]| -> Vec<Instance> {
        let quad = |&mark| bytemuck::pod_read_unaligned(&[mark; size_of::<Instance>()]);
        marks.iter().map(quad).collect()
    };
    let sent = |old: &[u8], new: &[u8]| {
        let ranges = changed(&quads(old), &quads(new));
        match ranges.as_slice() {
            [] => 0..0,
            [range] if !range.is_empty() => range.clone(),
            _ => panic!("expected at most one nonempty upload"),
        }
    };
    assert_eq!(sent(&[], &[1, 2]), 0..2);
    assert_eq!(sent(&[1, 2, 3], &[1, 2, 3]), 0..0);
    assert_eq!(sent(&[1, 2, 3], &[1, 2]), 0..0);
    assert_eq!(sent(&[1, 2, 3, 4], &[1, 9, 3, 9]), 1..4);
    assert_eq!(sent(&[1, 2, 3, 4], &[1, 9, 3, 4]), 1..2);
    assert_eq!(sent(&[1, 2], &[1, 2, 3, 4]), 2..4);
}

#[test]
fn distant_quad_changes_send_two_small_ranges() {
    let old = vec![Instance::zeroed(); 3001];
    let mut new = old.clone();
    new[1].colour[0] = 1.;
    new[3000].colour[0] = 1.;
    assert_eq!(changed(&old, &new).as_slice(), [1..2, 3000..3001]);
    assert_eq!(changed(&old[..3000], &new).as_slice(), [1..2, 3000..3001]);
    new[17].colour[0] = 1.;
    assert_eq!(changed(&old, &new).as_slice(), [1..18, 3000..3001]);
}

#[test]
fn quad_uploads_bound_the_write_count_and_keep_dense_changes_together() {
    let old = vec![Instance::zeroed(); 512];
    let mut new = old.clone();
    for i in (0..256).step_by(32) {
        new[i].colour[0] = 1.;
    }
    new[511].colour[0] = 1.;
    let ranges = changed(&old, &new);
    assert_eq!(ranges.len(), 8);
    assert_eq!(ranges[7], 511..512);
    assert_eq!(ranges.iter().map(Range::len).sum::<usize>(), 9 + 31);

    for quad in &mut new {
        quad.colour[0] = 1.;
    }
    new[200..220].copy_from_slice(&old[200..220]);
    let ranges = changed(&old, &new);
    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0], 0..512);
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct Instance {
    rect: [f32; 4],
    clip: [f32; 4],
    colour: Rgba,
    border: Rgba,
    uv: [f32; 4],
    parameters: [f32; 4],
    rotation: [f32; 4],
    mask: Mask,
    // Text clip in layout pixels, or all zeroes when the viewport clip is sufficient.
    local_clip: [f32; 4],
}

/// Atlas bounds and the two affine rows mapping screen pixels to unit mask UVs.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct Mask {
    uv: [f32; 4],
    x: [f32; 4],
    y: [f32; 4],
}

impl Mask {
    const EMPTY: Self = Self {
        uv: [0.0; 4],
        x: [0.0, 0.0, 0.0, -1.0],
        y: [0.0; 4],
    };
}

impl Instance {
    pub(crate) fn fade_plate(&mut self, amount: f32) {
        self.colour[3] *= amount;
    }

    pub(crate) fn visible_bounds(&self) -> Rect {
        let rect = |[x, y, r, b]: [f32; 4]| Rect::new(Vec2::new(x, y), Vec2::new(r - x, b - y));
        let [x, y, dx, dy] = self.rotation;
        Rotation {
            axis: Vec2::new(x, y),
            shift: Vec2::new(dx, dy),
        }
        .bounds(rect(self.rect))
        .intersect(rect(self.clip))
    }

    pub(crate) fn glyph_planes(&mut self, channels: u8, stride: f32, range: f32) {
        self.parameters = [
            if channels == 3 { 8. } else { 9. },
            self.parameters[1],
            stride,
            self.parameters[3],
        ];
        self.border[2] = range;
    }

    pub(crate) fn silhouette(&mut self) {
        if self.parameters[0] == 9. {
            let offset = self.parameters[2] * 3.;
            self.uv[1] += offset;
            self.uv[3] += offset;
            self.parameters[0] = 1.;
        }
    }

    /// Screen glyphs can use the depth slot for the vertical span in line coordinates.
    pub(crate) fn text_gradient(&mut self, [top, bottom]: [Rgba; 2], first: f32, span: f32) {
        if self.parameters[0] >= 8. {
            return;
        }
        self.parameters[0] = 7.0;
        self.parameters[2] = (self.rect[1] - first) / span;
        self.parameters[3] = (self.rect[3] - self.rect[1]) / span;
        self.colour = top;
        self.border = bottom;
    }

    /// Whether the scene may hide this quad, for world UI.
    pub(crate) fn hidden_by_scene(&self) -> bool {
        self.parameters[3] >= 0.0
    }
}

#[cfg(test)]
impl Instance {
    pub(crate) fn show_through_scene(&mut self) {
        self.parameters[3] = -1.0;
    }

    pub(crate) fn glyph_pixels(&self, pages: &[&[u8]]) -> Vec<Vec<f32>> {
        let [kind, page, radius, _] = self.parameters;
        let [x, y, right, bottom] = self.uv.map(|v| (v * GLYPH_SIDE as f32) as usize);
        (y..bottom)
            .map(|row| {
                (x..right)
                    .map(|col| {
                        let mask =
                            f32::from(pages[page as usize][row * GLYPH_SIDE as usize + col]) / 255.;
                        if kind == 1. {
                            return mask;
                        }
                        assert_eq!(kind, 6.);
                        let t = ((mask - 0.5 + radius) / (2. * radius)).clamp(0., 1.);
                        t * t * (3. - 2. * t)
                    })
                    .collect()
            })
            .collect()
    }

    pub(crate) fn ink_at(&self, y: f32) -> Rgba {
        let [kind, _, start, span] = self.parameters;
        assert_eq!(kind, 7.);
        let t = (start + span * y).clamp(0., 1.);
        std::array::from_fn(|i| self.colour[i] * (1. - t) + self.border[i] * t)
    }

    pub(crate) fn assert_same_text_space(&self, face: &Self) {
        assert_ne!(self.rotation[1], 0.);
        assert_ne!(self.local_clip, [0.; 4]);
        assert!(self.mask.x[3] > 0.);
        assert_eq!(self.clip, face.clip);
        assert_eq!(self.local_clip, face.local_clip);
        assert_eq!(self.rotation, face.rotation);
        assert_eq!(
            bytemuck::bytes_of(&self.mask),
            bytemuck::bytes_of(&face.mask)
        );
    }

    /// Left, top, right, bottom in viewport pixels.
    pub(crate) fn bounds(&self) -> [f32; 4] {
        self.rect
    }

    pub(crate) fn colour(&self) -> Rgba {
        self.colour
    }

    pub(crate) fn is_glyph(&self) -> bool {
        matches!(self.parameters[0], 1.0 | 2.0 | 6.0 | 7.0)
    }

    pub(crate) fn is_image(&self) -> bool {
        self.parameters[0] == 3.0
    }

    /// A gradient quad's end colour and its angle in degrees.
    pub(crate) fn gradient(&self) -> Option<(Rgba, f32)> {
        ((5.0..6.0).contains(&self.parameters[0]))
            .then(|| (self.uv, self.parameters[0].fract() * 360.0))
    }

    pub(crate) fn uv(&self) -> [f32; 4] {
        self.uv
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Brush {
    Solid {
        radius: f32,
        border: Rgba,
        width: f32,
    },
    /// A rounded rectangle whose fill runs from the quad's colour to `to` along `angle`
    /// (degrees, as CSS counts them).
    Gradient {
        radius: f32,
        border: Rgba,
        width: f32,
        to: Rgba,
        angle: f32,
    },
    SoftGlyph {
        uv: [f32; 4],
        page: u32,
        radius: f32,
    },
    Glyph {
        uv: [f32; 4],
        page: u32,
        sdf: bool,
        sdf_edge: [f32; 2],
    },
    Image {
        uv: [f32; 4],
        page: u32,
    },
    Target {
        id: TargetId,
        multiply: bool,
        radius: f32,
    },
    Radial(f32),
}

impl Brush {
    pub(crate) const SOLID: Self = Self::Solid {
        radius: 0.0,
        border: [0.0; 4],
        width: 0.0,
    };
}

#[derive(Default, Clone, Copy)]
pub(crate) struct ImageFill {
    pub cell: Option<[u32; 3]>,
    pub slice: Option<(f32, f32)>,
    pub tile_scale: Option<f32>,
    pub multiply: bool,
}

pub(crate) struct Paint {
    pub(crate) limit: usize,
    pub(crate) multiply: Vec<Range<u32>>,
    pub(crate) instances: Vec<Instance>,
    pub(crate) targets: Vec<(u32, TargetId, bool)>,
    pub(crate) clip: Rect,
    pub(crate) local_clip: Option<Rect>,
    pub(crate) rotation: Rotation,
    pub(crate) world_depth: Option<f32>,
    pub(crate) mask: Option<Mask>,
}

impl Default for Paint {
    fn default() -> Self {
        Self {
            limit: MAX_QUADS,
            instances: Vec::with_capacity(MAX_QUADS),
            targets: Vec::new(),
            multiply: Vec::new(),
            clip: Rect::default(),
            local_clip: None,
            rotation: Rotation::IDENTITY,
            world_depth: None,
            mask: None,
        }
    }
}

impl Paint {
    pub(crate) fn clear(&mut self) {
        self.limit = MAX_QUADS;
        self.instances.clear();
        self.targets.clear();
        self.multiply.clear();
        self.local_clip = None;
    }

    pub(crate) fn clip_text(&mut self, rect: Rect) {
        self.clip = self.clip.intersect(self.rotation.bounds(rect));
        self.local_clip = (self.rotation.axis != Vec2::X).then_some(rect);
    }

    pub(crate) fn add(&mut self, rect: Rect, colour: Rgba, brush: Brush) {
        if !rect.min.is_finite()
            || !rect.size.is_finite()
            || rect.size.min_element() <= 0.0
            || (colour[3] <= 0.0
                && !matches!(brush, Brush::Solid { border, width, .. } if width > 0.0 && border[3] > 0.0)
                && !matches!(brush, Brush::Gradient { border, width, to, .. }
                    if to[3] > 0.0 || (width > 0.0 && border[3] > 0.0)))
            || !self.rotation.bounds(rect).intersects(self.clip)
            || self.instances.len() >= self.limit
        {
            return;
        }
        let mut instance = Instance {
            rotation: [
                self.rotation.axis.x,
                self.rotation.axis.y,
                self.rotation.shift.x,
                self.rotation.shift.y,
            ],
            rect: rect.bounds(),
            clip: self.clip.bounds(),
            colour,
            mask: self.mask.unwrap_or_else(Mask::zeroed),
            local_clip: self.local_clip.map_or([0.0; 4], Rect::bounds),
            ..Instance::zeroed()
        };
        match brush {
            Brush::Solid {
                radius,
                border,
                width,
            } => {
                instance.parameters = [0.0, radius.max(0.0), width.max(0.0), 0.0];
                instance.border = border;
            }
            Brush::Gradient {
                radius,
                border,
                width,
                to,
                angle,
            } => {
                // The kind's fraction is the angle in turns; the end colour rides in `uv`.
                let turn = (angle / 360.0).rem_euclid(1.0).min(0.999);
                instance.parameters = [5.0 + turn, radius.max(0.0), width.max(0.0), 0.0];
                instance.border = border;
                instance.uv = to;
            }
            Brush::SoftGlyph { uv, page, radius } => {
                instance.parameters = [6.0, page as f32, radius, 0.0];
                instance.uv = uv;
            }
            Brush::Glyph {
                uv,
                page,
                sdf,
                sdf_edge,
            } => {
                instance.parameters = [if sdf { 2.0 } else { 1.0 }, page as f32, 0.0, 0.0];
                instance.border[..2].copy_from_slice(&sdf_edge);
                instance.uv = uv;
            }
            Brush::Image { uv, page } => {
                instance.parameters = [3.0, page as f32, 0.0, 0.0];
                instance.uv = uv;
            }
            Brush::Target {
                id,
                radius,
                multiply,
            } => {
                self.targets
                    .push((self.instances.len() as u32, id, multiply));
                instance.parameters[1] = radius.max(0.0);
                instance.uv = [0.0, 0.0, 1.0, 1.0];
            }
            Brush::Radial(progress) => {
                instance.parameters = [4.0, progress.clamp(0.0, 1.0), 0.0, 0.0];
            }
        }
        instance.parameters[3] = self.world_depth.unwrap_or(-1.0);
        self.instances.push(instance);
    }
}

pub(crate) fn alpha(mut color: Rgba, opacity: f32) -> Rgba {
    color[3] *= opacity.clamp(0.0, 1.0);
    color
}

pub(crate) fn opaque([r, g, b]: [f32; 3]) -> Rgba {
    [r, g, b, 1.0]
}

#[derive(Default)]
pub(crate) struct Shelf {
    right: u32,
    x: u32,
    y: u32,
    height: u32,
}

impl Shelf {
    // Doubling keeps V scaling exact and bounds height growth to four
    // replacements at 2048. Array layers share the tallest page's height.
    pub(crate) fn resident_height(&self) -> u32 {
        self.occupied()[1].max(128).next_power_of_two()
    }

    pub(crate) fn occupied(&self) -> [u32; 2] {
        [self.right, self.y + self.height]
    }

    /// The corner a padded area would get, and the height of the row it joins.
    fn spot(&self, width: u32, height: u32, side: u32) -> Option<(u32, u32, u32)> {
        if width > side || height > side {
            return None;
        }
        let (x, y, previous_height) = if self.x + width > side {
            (0, self.y + self.height, 0)
        } else {
            (self.x, self.y, self.height)
        };
        (y + height <= side).then_some((x, y, previous_height))
    }

    pub(crate) fn fits(&self, width: u32, height: u32, side: u32) -> bool {
        self.spot(width + 2, height + 2, side).is_some()
    }

    pub(crate) fn place(&mut self, width: u32, height: u32, side: u32) -> Option<[u32; 2]> {
        let width = width.checked_add(2)?;
        let height = height.checked_add(2)?;
        let (x, y, previous_height) = self.spot(width, height, side)?;
        self.x = x + width;
        self.right = self.right.max(self.x);
        self.y = y;
        self.height = previous_height.max(height);
        Some([x + 1, y + 1])
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Blit {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
}

impl Blit {
    pub(crate) fn uv(self, side: u32) -> [f32; 4] {
        let scale = 1.0 / side as f32;
        [
            self.x as f32 * scale,
            self.y as f32 * scale,
            (self.x + self.w) as f32 * scale,
            (self.y + self.h) as f32 * scale,
        ]
    }

    pub(crate) fn union(self, next: Self) -> Self {
        let x = self.x.min(next.x);
        let y = self.y.min(next.y);
        Self {
            x,
            y,
            w: (self.x + self.w).max(next.x + next.w) - x,
            h: (self.y + self.h).max(next.y + next.h) - y,
        }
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
    fn with_gutter(self) -> Self {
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

    fn height(&self) -> u32 {
        self.pages
            .iter()
            .map(|page| page.shelf.resident_height())
            .max()
            .unwrap_or(1)
    }

    fn allocated_layers(&self) -> u32 {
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

const MULTIPLY_BLEND: BlendState = BlendState {
    color: BlendComponent {
        src_factor: BlendFactor::Dst,
        dst_factor: BlendFactor::OneMinusSrcAlpha,
        operation: BlendOperation::Add,
    },
    alpha: BlendComponent::OVER,
};

// A caller can record a draw and keep its encoder across another upload.
// Only explicitly destroy textures whose draws all have a known submission.
#[derive(Default)]
struct AtlasUse {
    recorded: std::cell::Cell<bool>,
    unconfirmed: bool,
    replaced: Option<Texture>,
}

impl AtlasUse {
    fn begin_upload(&mut self) {
        self.unconfirmed |= self.recorded.take();
        // A caller without a submission hook still gets normal handle lifetimes.
        self.replaced = None;
    }

    fn replace(&mut self, old: Texture) {
        if cfg!(any(target_arch = "wasm32", test)) && !self.unconfirmed {
            self.replaced = Some(old);
        }
        self.unconfirmed = false;
    }

    fn submitted(&mut self) {
        self.recorded.set(false);
        if let Some(old) = self.replaced.take() {
            old.destroy();
        }
    }
}

pub(crate) struct Renderer {
    pipeline: RenderPipeline,
    multiply_pipeline: RenderPipeline,
    target_pipelines: [Option<RenderPipeline>; 2],
    /// The atlas pipeline with the scene depth test, bound only for world UI quads.
    world_pipeline: RenderPipeline,
    target_groups: BTreeMap<(TargetId, bool), TargetGroup>,
    target_stamp: u64,
    format: TextureFormat,
    instances: Buffer,
    /// What `instances` holds. Quads a shorter frame left behind stay in both.
    sent: Vec<Instance>,
    /// How many quads the last upload drew. `sent` keeps the longest list.
    drawn: usize,
    /// Whether the last upload left the picture as the one before it.
    pub(crate) still: bool,
    viewport: Buffer,
    atlas: Texture,
    glyph_use: AtlasUse,
    images: Texture,
    image_use: AtlasUse,
    image_pages: u32,
    sampler: Sampler,
    group: BindGroup,
    size: [u32; 2],
    srgb: bool,
}

// A target's bind group becomes invalid when its attachment changes (resize or a new
// lifetime of the ID). `stamp` marks it seen during this frame's lookup pass.
struct TargetGroup {
    view: TextureView,
    group: BindGroup,
    stamp: u64,
}

fn texture(
    device: &Device,
    label: &str,
    [width, height]: [u32; 2],
    pages: u32,
    format: TextureFormat,
) -> Texture {
    amper_client_core::heap_scope!(
        Wgpu,
        device.create_texture(&TextureDescriptor {
            label: Some(label),
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: pages,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::TEXTURE_BINDING
                | TextureUsages::COPY_DST
                | TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    )
}

/// Array layers to allocate so `pages` logical pages can be sampled through a
/// `texture_2d_array`.
///
/// wgpu-hal's GLES backend picks the GL texture target when the texture is created, from
/// its layer count: one layer becomes `GL_TEXTURE_2D`, two or more
/// `GL_TEXTURE_2D_ARRAY`. The view dimension asked for later is ignored, so sampling a
/// one-layer texture through a `texture_2d_array` on GL reads whatever array is bound to
/// that unit instead. Pad the allocation to two layers on GL; only the logical page count
/// reaches the shader, so the spare layer is never sampled. It does cost memory: on the
/// padded backend a 2048x2048 RGBA page is 16 MB, so one page doubles.
fn array_layers(pages: u32, gl: bool) -> u32 {
    if gl { pages.max(2) } else { pages.max(1) }
}

/// How many image pages the texture should hold when it has `held` and `needed` are in use.
/// It gives memory back only when half would do, so it does not grow and shrink in turn,
/// and keeps one page once it had any.
fn image_layers(held: u32, needed: u32) -> u32 {
    let needed = needed.max(held.min(1));
    if needed * 2 <= held {
        needed
    } else {
        needed.max(held)
    }
}

fn glyph_texture(device: &Device, pages: u32, height: u32) -> Texture {
    texture(
        device,
        "UI glyph atlas",
        [GLYPH_SIDE, height],
        array_layers(pages, device.adapter_info().backend == Backend::Gl),
        TextureFormat::R8Unorm,
    )
}

fn image_texture_layers(device: &Device, pages: u32) -> u32 {
    let gl = device.adapter_info().backend == Backend::Gl;
    // The limit clamp only guards an adapter that cannot hold two array layers, where the
    // D2Array glyph binding is unsupported anyway.
    array_layers(pages, gl).min(device.limits().max_texture_array_layers.max(1))
}

fn image_texture(device: &Device, pages: u32, height: u32) -> Texture {
    texture(
        device,
        "UI image atlas",
        if pages == 0 {
            [1, 1]
        } else {
            [IMAGE_SIDE, height]
        },
        image_texture_layers(device, pages),
        TextureFormat::Rgba8Unorm,
    )
}

/// Copies what an atlas holds into the same place of its replacement.
fn copy_layers(gpu: &GpuCx<'_>, old: &Texture, new: &Texture) {
    let layers = old.depth_or_array_layers().min(new.depth_or_array_layers());
    amper_client_core::heap_scope!(Wgpu, {
        // Commit independently of the caller's encoder, so later writes land on top.
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_texture(
            old.as_image_copy(),
            new.as_image_copy(),
            Extent3d {
                width: old.width(),
                height: old.height().min(new.height()),
                depth_or_array_layers: layers,
            },
        );
        gpu.queue.submit([encoder.finish()]);
    });
}

fn bind_textures(
    device: &Device,
    pipeline: &RenderPipeline,
    viewport: &Buffer,
    atlas: &Texture,
    images: &Texture,
    sampler: &Sampler,
) -> BindGroup {
    let array_view = |texture: &Texture| {
        texture.create_view(&TextureViewDescriptor {
            dimension: Some(TextureViewDimension::D2Array),
            ..Default::default()
        })
    };
    device.create_bind_group(&BindGroupDescriptor {
        label: Some("UI textures and viewport"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: viewport.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: BindingResource::TextureView(&array_view(atlas)),
            },
            BindGroupEntry {
                binding: 2,
                resource: BindingResource::TextureView(&array_view(images)),
            },
            BindGroupEntry {
                binding: 3,
                resource: BindingResource::Sampler(sampler),
            },
        ],
    })
}

fn ui_pipeline(
    device: &Device,
    format: TextureFormat,
    fragment: &str,
    blend: BlendState,
    collector: &amper_render::pipeline_stats::PipelineCollector,
    cache: Option<&PipelineCache>,
    layout: Option<&PipelineLayout>,
) -> RenderPipeline {
    let shader = collector.create_shader_module(
        device,
        ShaderModuleDescriptor {
            label: Some("amper UI"),
            source: ShaderSource::Wgsl(include_str!("ui.wgsl").into()),
        },
    );
    const ATTRS: [VertexAttribute; 11] = vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 8 => Float32x4, 9 => Float32x4, 10 => Float32x4];
    collector.create_render_pipeline(
        device,
        amper_render::pipeline_stats::PipelineOrigin::Ui,
        &RenderPipelineDescriptor {
            label: Some("amper UI"),
            layout,
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                compilation_options: Default::default(),
                buffers: &[Some(VertexBufferLayout {
                    array_stride: size_of::<Instance>() as u64,
                    step_mode: VertexStepMode::Instance,
                    attributes: &ATTRS,
                })],
            },
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some(fragment),
                compilation_options: Default::default(),
                targets: &[Some(ColorTargetState {
                    format,
                    blend: Some(blend),
                    write_mask: ColorWrites::ALL,
                })],
            }),
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            multiview_mask: None,
            cache,
        },
    )
}

impl Renderer {
    #[cfg(feature = "dev")]
    pub(crate) fn atlas_usage(
        &self,
        text: &crate::text::Text,
        images: &Images,
    ) -> [crate::AtlasUsage; 2] {
        let usage = |texture: &Texture, bpp: u64, mut occupied: Vec<[u32; 2]>| {
            let layers = texture.depth_or_array_layers();
            occupied.resize(layers as usize, [0; 2]);
            crate::AtlasUsage {
                bytes: u64::from(texture.width())
                    * u64::from(texture.height())
                    * u64::from(layers)
                    * bpp,
                layers,
                occupied,
            }
        };
        let mut bounds = vec![[0; 2]; images.pages.len()];
        for image in images.names.values() {
            let ImageRegion { page, blit } = image.region;
            let [x, y] = &mut bounds[page as usize];
            *x = (*x).max(blit.x + blit.w + 1);
            *y = (*y).max(blit.y + blit.h + 1);
        }
        [
            usage(&self.atlas, 1, text.occupied()),
            usage(&self.images, 4, bounds),
        ]
    }

    pub(crate) fn new(
        device: &Device,
        format: TextureFormat,
        images: &mut Images,
        text: &crate::text::Text,
        collector: amper_render::pipeline_stats::PipelineCollector,
        cache: Option<&PipelineCache>,
    ) -> Self {
        let texture_entry = |binding| BindGroupLayoutEntry {
            binding,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2Array,
                multisampled: false,
            },
            count: None,
        };
        let atlas_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("UI textures and viewport"),
            entries: &[
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::VERTEX_FRAGMENT,
                    ty: BindingType::Buffer {
                        ty: BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: BufferSize::new(16),
                    },
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
                BindGroupLayoutEntry {
                    binding: 3,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        // Screen UI binds the atlas group alone, so a frame with no world UI records no
        // depth bind. Both pipelines share the atlas group through its explicit layout.
        let layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("UI atlas"),
            bind_group_layouts: &[Some(&atlas_layout)],
            immediate_size: 0,
        });
        let depth_layout = WorldUiDepth::layout(device);
        let world_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("world UI atlas"),
            bind_group_layouts: &[Some(&atlas_layout), Some(&depth_layout)],
            immediate_size: 0,
        });
        let world_pipeline = ui_pipeline(
            device,
            format,
            "fragment_world",
            BlendState::ALPHA_BLENDING,
            &collector,
            cache,
            Some(&world_layout),
        );
        let pipeline = ui_pipeline(
            device,
            format,
            "fragment",
            BlendState::ALPHA_BLENDING,
            &collector,
            cache,
            Some(&layout),
        );
        let multiply_pipeline = ui_pipeline(
            device,
            format,
            "fragment_multiply",
            MULTIPLY_BLEND,
            &collector,
            cache,
            Some(&layout),
        );
        let instances = Self::instance_buffer(device, MAX_QUADS);
        let viewport = Self::buffer(device, "UI viewport", BufferUsages::UNIFORM, 16);
        let atlas = glyph_texture(device, text.atlas_layers(), text.atlas_height());
        let limits = device.limits();
        images.page_limit = if limits.max_texture_dimension_2d < IMAGE_SIDE {
            0
        } else {
            IMAGE_PAGES.min(limits.max_texture_array_layers)
        };
        let image_pages = images.allocated_layers();
        let images = image_texture(device, image_pages, images.height());
        let sampler = device.create_sampler(&SamplerDescriptor {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..Default::default()
        });
        let group = bind_textures(device, &pipeline, &viewport, &atlas, &images, &sampler);
        Self {
            pipeline,
            multiply_pipeline,
            target_pipelines: [None, None],
            world_pipeline,
            target_groups: BTreeMap::new(),
            target_stamp: 0,
            format,
            instances,
            sent: Vec::with_capacity(2_048),
            drawn: 0,
            still: false,
            viewport,
            atlas,
            glyph_use: AtlasUse::default(),
            images,
            image_use: AtlasUse::default(),
            image_pages,
            sampler,
            group,
            size: [0; 2],
            srgb: format.is_srgb(),
        }
    }

    pub(crate) fn begin_upload(&mut self) {
        self.glyph_use.begin_upload();
        self.image_use.begin_upload();
    }

    pub(crate) fn submitted(&mut self) {
        self.glyph_use.submitted();
        self.image_use.submitted();
    }

    /// Fits the image texture to the pages in use, keeping what it holds. True if there is a
    /// new texture, which must be bound.
    fn fit_images(&mut self, gpu: &GpuCx<'_>, images: &Images, new: bool) -> bool {
        let pages = image_layers(self.image_pages, images.allocated_layers());
        let mut height = images.height();
        if pages >= self.image_pages {
            height = height.max(self.images.height());
        }
        let was = std::mem::replace(&mut self.image_pages, pages);
        // Another page count can need the same layers, because GL pads one page to two.
        let resized = pages > 0
            && (self.images.height() < height
                || was != pages
                    && (was == 0
                        || height < self.images.height()
                        || self.images.depth_or_array_layers()
                            != image_texture_layers(gpu.device, pages)));
        if resized {
            let texture = image_texture(gpu.device, pages, height);
            // A new renderer's texture holds nothing yet, and one without pages is a placeholder.
            if !new && was > 0 {
                copy_layers(gpu, &self.images, &texture);
            }
            self.image_use
                .replace(std::mem::replace(&mut self.images, texture));
        }
        if resized || was != pages {
            // The page count is part of the viewport uniform: write it with the next quads.
            self.size = [0; 2];
        }
        resized
    }

    /// Gives empty image pages back in a frame that draws nothing.
    pub(crate) fn shrink_images(&mut self, gpu: &GpuCx<'_>, images: &Images) {
        if image_layers(self.image_pages, images.allocated_layers()) < self.image_pages
            && self.fit_images(gpu, images, false)
        {
            self.rebind(gpu.device);
        }
    }

    fn rebind(&mut self, device: &Device) {
        self.group = bind_textures(
            device,
            &self.pipeline,
            &self.viewport,
            &self.atlas,
            &self.images,
            &self.sampler,
        );
        self.target_groups.clear();
    }

    fn instance_buffer(device: &Device, quads: usize) -> Buffer {
        Self::buffer(
            device,
            "UI instances",
            BufferUsages::VERTEX,
            (quads * size_of::<Instance>()) as u64,
        )
    }

    fn buffer(device: &Device, label: &str, usage: BufferUsages, size: u64) -> Buffer {
        amper_client_core::heap_scope!(
            Wgpu,
            device.create_buffer(&BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        )
    }

    pub(crate) fn upload(
        &mut self,
        gpu: &GpuCx<'_>,
        size: [u32; 2],
        paint: &Paint,
        images: &mut Images,
        text: &mut crate::text::Text,
        new: bool,
    ) -> FrameUploads {
        let resized = self.fit_images(gpu, images, new);
        let image_pages = self.image_pages;
        let glyph_pages = text.atlas_layers();
        let glyph_height = text.atlas_height().max(self.atlas.height());
        let glyphs_grew =
            self.atlas.depth_or_array_layers() < glyph_pages || self.atlas.height() < glyph_height;
        if glyphs_grew {
            let texture = glyph_texture(gpu.device, glyph_pages, glyph_height);
            self.glyph_use
                .replace(std::mem::replace(&mut self.atlas, texture));
        }
        if resized || glyphs_grew {
            self.rebind(gpu.device);
        }
        // A replacement texture needs even the clean pages from previous frames.
        text.upload(self, gpu.queue, new || glyphs_grew);
        let viewport_changed = self.size != size;
        if viewport_changed {
            let [w, h] = size;
            amper_client_core::heap_scope!(
                Wgpu,
                gpu.queue.write_buffer(
                    &self.viewport,
                    0,
                    bytemuck::bytes_of(&[
                        w as f32,
                        h as f32,
                        self.srgb as u8 as f32,
                        image_pages as f32,
                    ]),
                )
            );
            self.size = size;
        }
        // Only a modal above a busy screen can need a second budget. A fresh buffer
        // also needs the prefix that matched the previous frame.
        if size_of_val(paint.instances.as_slice()) as u64 > self.instances.size() {
            self.instances = Self::instance_buffer(gpu.device, 2 * MAX_QUADS);
            self.sent.clear();
        }
        let changed = changed(&self.sent, &paint.instances);
        self.still = !new
            && !viewport_changed
            && !images.dirty
            && changed.is_empty()
            && self.drawn == paint.instances.len();
        self.drawn = paint.instances.len();
        let mut instance_bytes = 0;
        for range in changed {
            instance_bytes += range.len() * size_of::<Instance>();
            let known = self.sent.len().min(range.end);
            self.sent[range.start..known].copy_from_slice(&paint.instances[range.start..known]);
            self.sent
                .extend_from_slice(&paint.instances[known..range.end]);
            amper_client_core::heap_scope!(
                Wgpu,
                gpu.queue.write_buffer(
                    &self.instances,
                    (range.start * size_of::<Instance>()) as u64,
                    bytemuck::cast_slice(&paint.instances[range]),
                )
            );
        }
        if std::mem::take(&mut images.dirty) || new {
            for (name, image) in images.names.iter_mut() {
                let ImageRegion { page, blit } = image.region;
                if page < image_pages
                    && (std::mem::take(&mut image.dirty) || new && image.restore(name))
                {
                    let area = blit.with_gutter();
                    upload(
                        gpu.queue,
                        &self.images,
                        page,
                        &image.pixels,
                        area,
                        area.w * 4,
                    );
                    image.dirty = false;
                    if image.source.is_some() {
                        image.pixels = Vec::new();
                    }
                }
            }
        }
        FrameUploads {
            uniform_bytes: usize::from(viewport_changed) * size_of::<[f32; 4]>(),
            instance_bytes,
        }
    }

    pub(crate) fn upload_glyphs(&self, queue: &Queue, page: u32, pixels: &[u8], blit: Blit) {
        let offset = (blit.y * GLYPH_SIDE + blit.x) as usize;
        upload(
            queue,
            &self.atlas,
            page,
            &pixels[offset..],
            blit,
            GLYPH_SIDE,
        );
    }

    pub(crate) fn upload_targets<'a>(
        &mut self,
        gpu: &amper_render::GpuCx<'_>,
        targets: &[(u32, TargetId, bool)],
        mut color: impl FnMut(TargetId) -> Option<&'a TextureView>,
    ) {
        self.target_stamp = self.target_stamp.wrapping_add(1);
        let stamp = self.target_stamp;
        for &(_, id, multiply) in targets {
            let key = (id, multiply);
            let Some(view) = color(id) else {
                self.target_groups.remove(&key);
                continue;
            };
            if self
                .target_groups
                .get(&key)
                .is_some_and(|entry| &entry.view == view)
            {
                if let Some(entry) = self.target_groups.get_mut(&key) {
                    entry.stamp = stamp;
                }
                continue;
            }
            let pipeline = self.target_pipelines[usize::from(multiply)].get_or_insert_with(|| {
                ui_pipeline(
                    gpu.device,
                    self.format,
                    "fragment_target",
                    if multiply {
                        MULTIPLY_BLEND
                    } else {
                        BlendState::PREMULTIPLIED_ALPHA_BLENDING
                    },
                    &gpu.collector,
                    gpu.cache,
                    None,
                )
            });
            let mask_atlas = self.images.create_view(&TextureViewDescriptor {
                dimension: Some(TextureViewDimension::D2Array),
                ..Default::default()
            });
            let group = gpu.device.create_bind_group(&BindGroupDescriptor {
                label: Some("UI render target"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    BindGroupEntry {
                        binding: 0,
                        resource: self.viewport.as_entire_binding(),
                    },
                    BindGroupEntry {
                        binding: 2,
                        resource: BindingResource::TextureView(&mask_atlas),
                    },
                    BindGroupEntry {
                        binding: 3,
                        resource: BindingResource::Sampler(&self.sampler),
                    },
                    BindGroupEntry {
                        binding: 4,
                        resource: BindingResource::TextureView(view),
                    },
                ],
            });
            self.target_groups.insert(
                key,
                TargetGroup {
                    view: view.clone(),
                    group,
                    stamp,
                },
            );
        }
        self.target_groups.retain(|_, entry| entry.stamp == stamp);
    }

    pub(crate) fn draw(
        &self,
        pass: &mut FramePass<'_, '_>,
        range: Range<u32>,
        targets: &[(u32, TargetId, bool)],
        multiply: &[Range<u32>],
        depth: Option<&WorldUiDepth>,
    ) {
        if range.is_empty() {
            return;
        }
        // Target masks also sample the image atlas.
        self.glyph_use.recorded.set(true);
        self.image_use.recorded.set(true);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.set_scissor_rect(0, 0, self.size[0], self.size[1]);

        let mut start = range.start;
        let first = targets.partition_point(|&(index, ..)| index < start);
        for &(index, id, target_multiply) in targets[first..]
            .iter()
            .take_while(|&&(index, ..)| index < range.end)
        {
            self.draw_atlas(pass, start..index, multiply, depth);
            if let Some(TargetGroup { group, .. }) = self.target_groups.get(&(id, target_multiply))
            {
                pass.set_pipeline(
                    self.target_pipelines[usize::from(target_multiply)]
                        .as_ref()
                        .expect("target pipeline initialized"),
                );
                pass.set_bind_group(0, group, &[]);
                pass.draw(0..6, index..index + 1);
            }
            start = index + 1;
        }
        self.draw_atlas(pass, start..range.end, multiply, depth);
    }

    fn draw_atlas(
        &self,
        pass: &mut FramePass<'_, '_>,
        range: Range<u32>,
        multiply: &[Range<u32>],
        depth: Option<&WorldUiDepth>,
    ) {
        if range.is_empty() {
            return;
        }
        if let Some(depth) = depth {
            pass.set_pipeline(&self.world_pipeline);
            pass.set_bind_group(1, depth.bind_group(), &[]);
            pass.set_bind_group(0, &self.group, &[]);
            pass.draw(0..6, range);
            return;
        }
        pass.set_bind_group(0, &self.group, &[]);
        let mut start = range.start;
        for span in &multiply[multiply.partition_point(|span| span.end <= start)..] {
            if span.start >= range.end {
                break;
            }
            if start < span.start {
                pass.set_pipeline(&self.pipeline);
                pass.draw(0..6, start..span.start);
            }
            let end = range.end.min(span.end);
            pass.set_pipeline(&self.multiply_pipeline);
            pass.draw(0..6, start.max(span.start)..end);
            start = end;
        }
        if start < range.end {
            pass.set_pipeline(&self.pipeline);
            pass.draw(0..6, start..range.end);
        }
    }
}

fn upload(queue: &Queue, texture: &Texture, page: u32, pixels: &[u8], area: Blit, stride: u32) {
    amper_client_core::heap_scope!(
        Wgpu,
        queue.write_texture(
            TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: Origin3d {
                    x: area.x,
                    y: area.y,
                    z: page,
                },
                aspect: TextureAspect::All,
            },
            pixels,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
            Extent3d {
                width: area.w,
                height: area.h,
                depth_or_array_layers: 1,
            },
        )
    );
}

#[cfg(feature = "dev")]
impl Instance {
    /// Fit a fully laid out device into a preview tile. Keep atlas UVs unchanged.
    pub(crate) fn fit_device(&mut self, offset: Vec2, scale: f32) {
        let transform = |bounds: &mut [f32; 4]| {
            for pair in bounds.as_chunks_mut::<2>().0 {
                pair[0] = pair[0] * scale + offset.x;
                pair[1] = pair[1] * scale + offset.y;
            }
        };
        transform(&mut self.rect);
        transform(&mut self.clip);
        if self.local_clip != [0.; 4] {
            transform(&mut self.local_clip);
        }
        let [x, y, dx, dy] = self.rotation;
        let shift = Vec2::new(dx, dy) * scale + offset - Vec2::new(x, y).rotate(offset);
        self.rotation = [x, y, shift.x, shift.y];
        for row in [&mut self.mask.x, &mut self.mask.y] {
            row[0] /= scale;
            row[1] /= scale;
            row[2] -= row[0] * offset.x + row[1] * offset.y;
        }
        if matches!(self.parameters[0] as u32, 0 | 5) {
            self.parameters[1] *= scale;
            self.parameters[2] *= scale;
        }
    }
}

#[cfg(test)]
pub(crate) fn compare_placements(
    seed: u32,
    side: u32,
    pages: u32,
    glyphs: bool,
    mut allocate: impl FnMut(u32, u32, bool) -> Option<(u32, [u32; 2])>,
) {
    // Frozen copy of v0.3.2 Shelf::place, independent of the resident texture.
    #[derive(Default)]
    struct Original {
        x: u32,
        y: u32,
        height: u32,
    }

    impl Original {
        fn place(&mut self, width: u32, height: u32, side: u32) -> Option<[u32; 2]> {
            let width = width.checked_add(2)?;
            let height = height.checked_add(2)?;
            if width > side || height > side {
                return None;
            }
            let (x, y, previous_height) = if self.x + width > side {
                (0, self.y + self.height, 0)
            } else {
                (self.x, self.y, self.height)
            };
            if y + height > side {
                return None;
            }
            self.x = x + width;
            self.y = y;
            self.height = previous_height.max(height);
            Some([x + 1, y + 1])
        }
    }

    let mut cursors: Vec<_> = (0..pages).map(|_| Original::default()).collect();
    let mut placed = vec![Vec::<Blit>::new(); pages as usize];
    let mut state = seed;
    let mut random = |max| {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        1 + (state >> 8) % max
    };
    // Keep going after misses so a failed wrap cannot silently advance a cursor.
    for entry in 0..96 {
        let sdf = glyphs && random(4) == 1;
        let limit = if seed.is_multiple_of(2) {
            side / 3
        } else {
            side - 2
        };
        let (w, h) = (random(limit), random(limit));
        let expected = (0..pages)
            .filter(|&page| !glyphs || (page == pages - 1) == sdf)
            .find_map(|page| {
                cursors[page as usize]
                    .place(w, h, side)
                    .map(|at| (page, at))
            });
        let actual = allocate(w, h, sdf);
        assert_eq!(actual, expected, "seed {seed}, entry {entry}, {w}x{h}");
        if let Some((page, [x, y])) = actual {
            assert!(page < pages && x > 0 && y > 0 && x + w < side && y + h < side);
            let area = Blit { x, y, w, h }.with_gutter();
            let prior = &mut placed[page as usize];
            assert!(prior.iter().all(|b| area.x + area.w <= b.x
                || b.x + b.w <= area.x
                || area.y + area.h <= b.y
                || b.y + b.h <= area.y));
            prior.push(area);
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

#[cfg(all(test, not(target_arch = "wasm32")))]
impl Renderer {
    pub(crate) fn replaced_atlases(&self) -> usize {
        usize::from(self.image_use.replaced.is_some())
            + usize::from(self.glyph_use.replaced.is_some())
    }

    pub(crate) fn image_pages(&self) -> u32 {
        self.image_pages
    }

    /// Layers the image texture really has.
    pub(crate) fn image_layers(&self) -> u32 {
        self.images.depth_or_array_layers()
    }

    pub(crate) fn assert_atlas_heights(&self, height: u32) {
        assert_eq!(self.images.height(), height);
        assert_eq!(self.atlas.height(), height);
    }
}

#[cfg(test)]
mod tests {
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
    fn array_textures_allocate_at_least_two_layers() {
        // The UI shader samples both atlases through `texture_2d_array`. wgpu-hal's GLES
        // backend creates a one-layer D2 texture as GL_TEXTURE_2D and then ignores the
        // array view, so such a layer would sample the glyph atlas. Both atlases must
        // therefore allocate at least two layers.
        const { assert!(GLYPH_PAGES >= 2) };
        assert_eq!(array_layers(0, true), 2);
        assert_eq!(array_layers(1, true), 2);
        assert_eq!(array_layers(2, true), 2);
        assert_eq!(array_layers(3, true), 3);
        assert_eq!(array_layers(0, false), 1);
        assert_eq!(array_layers(1, false), 1);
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

#[cfg(test)]
#[test]
fn world_glyph_planes_keep_occlusion_depth_and_use_alpha_for_shadows() {
    for depth in [None, Some(0.25)] {
        let mut paint = Paint {
            clip: Rect::new(Vec2::ZERO, Vec2::splat(80.)),
            world_depth: depth,
            ..Default::default()
        };
        paint.add(
            paint.clip,
            [1.; 4],
            Brush::Glyph {
                uv: [0., 0., 0.1, 0.1],
                page: 0,
                sdf: false,
                sdf_edge: [0.; 2],
            },
        );
        let quad = &mut paint.instances[0];
        for channels in [3, 4] {
            quad.glyph_planes(channels, 0.125, 16.);
            assert_eq!(quad.parameters[3], depth.unwrap_or(-1.));
        }
        quad.silhouette();
        assert_eq!(quad.parameters[0], 1.);
        assert_eq!(quad.uv[1], 0.375);
    }
}
