//! The contact sheet: its layout, a small bitmap font for its labels, and PNG input and output.
//!
//! ```text
//! +---------------------------------------------------------------+
//! | title                                                         |
//! | reference 1        | turntable: front  45 ...                 |
//! | +----------------+ | [tile] [tile] [tile] [tile] ...          |
//! | | reference      | | idle (loop)                              |
//! | +----------------+ | [tile] [tile] [tile] ...                 |
//! +---------------------------------------------------------------+
//! ```

use std::{fs::File, io::BufWriter, path::Path};

use super::Result;

/// Outer sheet padding in pixels.
pub const PAD: u32 = 12;
/// Spacing between adjacent tiles in pixels.
pub const GAP: u32 = 4;
/// Height reserved for the sheet title in pixels.
pub const TITLE: u32 = 34;
/// Height reserved for each row or reference label in pixels.
pub const LABEL: u32 = 22;
/// Font pixels per glyph pixel.
pub const SCALE: u32 = 2;

/// RGB bytes for the sheet canvas behind rows and references.
pub const BACKGROUND: [u8; 3] = [34, 36, 40];
/// RGB backing colour visible through transparent review tiles.
pub const TILE_BACKGROUND: [u8; 3] = [84, 86, 91];
/// RGB colour for row labels and captions.
pub const TEXT: [u8; 3] = [232, 232, 228];
/// RGB highlight colour for the sheet title.
pub const ACCENT: [u8; 3] = [250, 214, 140];

/// The most pixels a sheet or image may have: 64 million, 256 MB of RGBA while it is held.
pub const MAX_PIXELS: u64 = 64_000_000;

/// The longest side of a PNG the sheet reads (a reference, or a rendered frame).
pub const MAX_SIDE: u32 = 16_384;

/// Pixel bounds measured from the upper-left corner of the sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    /// Horizontal pixel offset of the left edge.
    pub x: u32,
    /// Vertical pixel offset of the top edge.
    pub y: u32,
    /// Horizontal extent in pixels.
    pub w: u32,
    /// Vertical extent in pixels.
    pub h: u32,
}

impl Rect {
    /// Exclusive horizontal pixel boundary.
    ///
    /// # Panics
    ///
    /// Panics with overflow checks if the left offset plus width exceeds `u32`.
    pub fn right(self) -> u32 {
        self.x + self.w
    }

    /// Exclusive vertical pixel boundary.
    ///
    /// # Panics
    ///
    /// Panics with overflow checks if the top offset plus height exceeds `u32`.
    pub fn bottom(self) -> u32 {
        self.y + self.h
    }
}

/// Label and ordered image slots for a turntable or animation strip.
#[derive(Debug)]
pub struct Row {
    /// Pixel bounds for the strip heading.
    pub label: Rect,
    /// Square render positions in display order.
    pub tiles: Vec<Rect>,
}

/// Placement of one source image and its caption in the reference column.
#[derive(Debug)]
pub struct Reference {
    /// Pixel bounds reserved for the reference name.
    pub label: Rect,
    /// Aspect-fitted destination bounds for the source image.
    pub image: Rect,
}

/// Canvas dimensions and pixel placements for composing a contact sheet.
#[derive(Debug)]
pub struct Layout {
    /// Total canvas width in pixels including padding.
    pub width: u32,
    /// Total canvas height in pixels including padding.
    pub height: u32,
    /// Bounds for the heading above the contact sheet.
    pub title: Rect,
    /// Render strips ordered from top to bottom.
    pub rows: Vec<Row>,
    /// Reference image slots in input order.
    pub references: Vec<Reference>,
}

/// Places `rows` of square `tile`s (each entry is a row's tile count) to the right of a
/// column holding each reference scaled to fit two tiles square, aspect kept. Refuses a
/// sheet over [`MAX_PIXELS`].
pub fn layout(tile: u32, rows: &[usize], references: &[[u32; 2]]) -> Result<Layout> {
    size(tile, rows, references)?;
    let column = if references.is_empty() { 0 } else { 2 * tile };
    let top = PAD + TITLE;
    let mut placed = Vec::with_capacity(references.len());
    let mut y = top;
    for &[w, h] in references {
        let (w, h) = fit([w.max(1), h.max(1)], [column, column]);
        let label = Rect {
            x: PAD,
            y,
            w: column,
            h: LABEL,
        };
        let image = Rect {
            x: PAD + (column - w) / 2,
            y: y + LABEL,
            w,
            h,
        };
        y = image.bottom() + GAP;
        placed.push(Reference { label, image });
    }
    let references_bottom = placed
        .last()
        .map_or(top, |reference| reference.image.bottom());

    let left = if column == 0 { PAD } else { PAD + column + PAD };
    let columns = rows.iter().copied().max().unwrap_or(0) as u32;
    let mut grid = Vec::with_capacity(rows.len());
    let mut y = top;
    for &count in rows {
        let label = Rect {
            x: left,
            y,
            w: columns * tile + columns.saturating_sub(1) * GAP,
            h: LABEL,
        };
        let tiles = (0..count as u32)
            .map(|index| Rect {
                x: left + index * (tile + GAP),
                y: y + LABEL,
                w: tile,
                h: tile,
            })
            .collect();
        y += LABEL + tile + GAP;
        grid.push(Row { label, tiles });
    }
    let grid_right = left + columns * tile + columns.saturating_sub(1) * GAP;
    let grid_bottom = grid.last().map_or(top, |row| row.label.bottom() + tile);
    let width = grid_right
        .max(left + column)
        .max(PAD + text_width("x") * 24)
        + PAD;
    let height = grid_bottom.max(references_bottom) + PAD;
    debug_assert_eq!(size(tile, rows, references), Ok((width, height)));
    Ok(Layout {
        width,
        height,
        title: Rect {
            x: PAD,
            y: PAD,
            w: width - 2 * PAD,
            h: TITLE - GAP,
        },
        rows: grid,
        references: placed,
    })
}

/// The sheet's width and height, worked out in 64 bits and refused over [`MAX_PIXELS`]
/// before [`layout`] places anything in 32 bits.
fn size(tile: u32, rows: &[usize], references: &[[u32; 2]]) -> Result<(u32, u32)> {
    let (tile64, pad, gap, label) = (
        u64::from(tile),
        u64::from(PAD),
        u64::from(GAP),
        u64::from(LABEL),
    );
    let top = pad + u64::from(TITLE);
    let column = tile.saturating_mul(2);
    let (column64, references_bottom) = if references.is_empty() {
        (0, top)
    } else {
        let images: u64 = references
            .iter()
            .map(|&[w, h]| label + u64::from(fit([w.max(1), h.max(1)], [column, column]).1))
            .sum();
        (
            u64::from(column),
            top + images + gap * (references.len() as u64 - 1),
        )
    };
    let count = rows.len() as u64;
    let grid_bottom = if count == 0 {
        top
    } else {
        top + count * (label + tile64) + gap * (count - 1)
    };
    let columns = rows.iter().copied().max().unwrap_or(0) as u64;
    let left = if column64 == 0 {
        pad
    } else {
        2 * pad + column64
    };
    let grid_right = left + columns * tile64 + columns.saturating_sub(1) * gap;
    let width = grid_right
        .max(left + column64)
        .max(pad + u64::from(text_width("x")) * 24)
        + pad;
    let height = grid_bottom.max(references_bottom) + pad;
    if width.saturating_mul(height) > MAX_PIXELS {
        return Err(format!(
            "the sheet would be {width} x {height} pixels, over the limit of {} million; \
             lower review.tile, review.poses or review.turntable in art.json, or list fewer \
             clips or references",
            MAX_PIXELS / 1_000_000
        ));
    }
    // Each is at most MAX_PIXELS, so fits in 32 bits.
    Ok((width as u32, height as u32))
}

/// The largest size with `size`'s aspect inside `bounds`.
pub fn fit([w, h]: [u32; 2], [bw, bh]: [u32; 2]) -> (u32, u32) {
    // Compare w / h with bw / bh in integers.
    if u64::from(w) * u64::from(bh) >= u64::from(h) * u64::from(bw) {
        (
            bw,
            ((u64::from(h) * u64::from(bw) / u64::from(w)) as u32).max(1),
        )
    } else {
        (
            ((u64::from(w) * u64::from(bh) / u64::from(h)) as u32).max(1),
            bh,
        )
    }
}

/// An RGBA image.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    /// Number of pixels in each image row.
    pub width: u32,
    /// Number of image rows.
    pub height: u32,
    /// Tightly packed row-major red, green, blue and alpha bytes.
    pub rgba: Vec<u8>,
}

impl Image {
    /// A `width` by `height` image filled with `rgb`, refused over [`MAX_PIXELS`].
    pub fn new(width: u32, height: u32, rgb: [u8; 3]) -> Result<Self> {
        let pixels = u64::from(width) * u64::from(height);
        if pixels > MAX_PIXELS {
            return Err(format!(
                "a {width} x {height} image is over the limit of {} million pixels",
                MAX_PIXELS / 1_000_000
            ));
        }
        Ok(Self {
            width,
            height,
            rgba: [rgb[0], rgb[1], rgb[2], 255].repeat(pixels as usize),
        })
    }

    /// Where pixel (x, y) starts in `rgba`, in `usize` so a large image cannot overflow it.
    fn at(&self, x: u32, y: u32) -> usize {
        (y as usize * self.width as usize + x as usize) * 4
    }

    /// Read four RGBA bytes at zero-based pixel coordinates.
    ///
    /// # Panics
    ///
    /// Panics if the computed byte range lies outside the buffer.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let at = self.at(x, y);
        self.rgba[at..at + 4].try_into().unwrap()
    }

    fn put(&mut self, x: u32, y: u32, rgb: [u8; 3], alpha: u8) {
        if x >= self.width || y >= self.height {
            return;
        }
        let at = self.at(x, y);
        let a = u32::from(alpha);
        for channel in 0..3 {
            let under = u32::from(self.rgba[at + channel]);
            self.rgba[at + channel] =
                ((u32::from(rgb[channel]) * a + under * (255 - a) + 127) / 255) as u8;
        }
        self.rgba[at + 3] = 255;
    }

    /// Paint an opaque RGB rectangle clipped to the image bounds.
    ///
    /// # Panics
    ///
    /// Panics if a painted pixel exceeds the RGBA buffer. With overflow checks, computing the
    /// bottom edge or, for nonzero height, the right edge can also panic.
    pub fn fill(&mut self, rect: Rect, rgb: [u8; 3]) {
        for y in rect.y..rect.bottom() {
            for x in rect.x..rect.right() {
                self.put(x, y, rgb, 255);
            }
        }
    }

    /// Draws `source` scaled to `rect`, blended by its alpha: area averages when shrinking,
    /// nearest pixels when growing.
    pub fn draw(&mut self, source: &Image, rect: Rect) {
        self.resample(source, rect, false);
    }

    /// Resample to the requested pixel dimensions, preserving transparency unless given an RGB
    /// background.
    ///
    /// # Errors
    ///
    /// Rejects output above the pixel budget.
    ///
    /// # Panics
    ///
    /// Panics if source pixels required for sampling are missing.
    #[cfg(feature = "golden")]
    pub fn downsample(
        source: &Image,
        [w, h]: [u32; 2],
        background: Option<[u8; 3]>,
    ) -> Result<Self> {
        let mut image = Self::new(w, h, background.unwrap_or_default())?;
        if background.is_none() {
            image.rgba.fill(0);
        }
        image.resample(source, Rect { x: 0, y: 0, w, h }, background.is_none());
        Ok(image)
    }

    fn resample(&mut self, source: &Image, rect: Rect, transparent: bool) {
        // In 64 bits: a tall source times a tall rect, or a large shrink's sums, pass u32.
        let span = |at: u32, size: u32, out: u32| {
            let scale = |at: u32| (u64::from(at) * u64::from(size) / u64::from(out)) as u32;
            let start = scale(at);
            (start, scale(at + 1).max(start + 1))
        };
        for dy in 0..rect.h {
            let (y0, y1) = span(dy, source.height, rect.h);
            for dx in 0..rect.w {
                let (x0, x1) = span(dx, source.width, rect.w);
                let mut sum = [0u64; 4];
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let p = source.pixel(sx, sy);
                        let a = u64::from(p[3]);
                        for channel in 0..3 {
                            sum[channel] += u64::from(p[channel]) * a;
                        }
                        sum[3] += a;
                    }
                }
                let count = u64::from(y1 - y0) * u64::from(x1 - x0);
                if sum[3] > 0 {
                    let rgb = [0, 1, 2].map(|channel| (sum[channel] / sum[3]) as u8);
                    let alpha = (sum[3] / count) as u8;
                    if transparent {
                        let at = self.at(dx, dy);
                        self.rgba[at..at + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], alpha]);
                    } else {
                        self.put(rect.x + dx, rect.y + dy, rgb, alpha);
                    }
                }
            }
        }
    }

    /// Draws `text` in the bitmap font, clipped to `width` pixels.
    pub fn text(&mut self, x: u32, y: u32, width: u32, text: &str, rgb: [u8; 3]) {
        let mut pen = x;
        for c in text.chars() {
            if pen + 5 * SCALE > x + width {
                break;
            }
            for (row, bits) in glyph(c).iter().enumerate() {
                for column in 0..5u32 {
                    if bits >> (4 - column) & 1 == 1 {
                        for sy in 0..SCALE {
                            for sx in 0..SCALE {
                                self.put(
                                    pen + column * SCALE + sx,
                                    y + row as u32 * SCALE + sy,
                                    rgb,
                                    255,
                                );
                            }
                        }
                    }
                }
            }
            pen += 6 * SCALE;
        }
    }

    /// One line of text in a label strip, centred on its height.
    pub fn label(&mut self, rect: Rect, text: &str, rgb: [u8; 3]) {
        let y = rect.y + rect.h.saturating_sub(7 * SCALE) / 2;
        self.text(rect.x, y, rect.w, text, rgb);
    }

    /// A tile's caption in its bottom-left corner.
    pub fn caption(&mut self, rect: Rect, text: &str) {
        self.text(
            rect.x + 6,
            rect.bottom() - 7 * SCALE - 6,
            rect.w.saturating_sub(12),
            text,
            TEXT,
        );
    }

    /// Decode a PNG frame into RGBA8, expanding grayscale to equal RGB components.
    ///
    /// # Errors
    ///
    /// Reports file and decoding errors, unsupported colour data or sides longer than 16,384
    /// pixels.
    pub fn read_png(path: &Path) -> Result<Self> {
        let fail = |error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
        let file = File::open(path).map_err(|error| fail(&error))?;
        let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
        decoder.set_transformations(
            png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
        );
        let mut reader = decoder.read_info().map_err(|error| fail(&error))?;
        let (width, height) = (reader.info().width, reader.info().height);
        if width.max(height) > MAX_SIDE {
            return Err(fail(&format!(
                "{width} x {height} pixels; an image may be at most {MAX_SIDE} pixels on a side"
            )));
        }
        let size = reader
            .output_buffer_size()
            .ok_or_else(|| fail(&"image too large"))?;
        let mut data = vec![0; size];
        let info = reader.next_frame(&mut data).map_err(|error| fail(&error))?;
        let data = &data[..info.buffer_size()];
        let rgba = match info.color_type {
            png::ColorType::Rgba => data.to_vec(),
            png::ColorType::GrayscaleAlpha => data
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|&[value, alpha]| [value, value, value, alpha])
                .collect(),
            other => return Err(fail(&format!("unexpected PNG colour type {other:?}"))),
        };
        Ok(Self {
            width: info.width,
            height: info.height,
            rgba,
        })
    }

    /// Save an RGB PNG without alpha, creating parent directories as needed.
    ///
    /// # Errors
    ///
    /// Reports directory, file and PNG encoding failures.
    pub fn write_png(&self, path: &Path) -> Result<()> {
        self.encode(path, false)
    }

    /// Save a PNG retaining the alpha channel, creating parent directories as needed.
    ///
    /// # Errors
    ///
    /// Reports directory, file and PNG encoding failures.
    #[cfg(feature = "golden")]
    pub fn write_rgba(&self, path: &Path) -> Result<()> {
        self.encode(path, true)
    }

    fn encode(&self, path: &Path, alpha: bool) -> Result<()> {
        let fail = |error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(|error| fail(&error))?;
        }
        let file = File::create(path).map_err(|error| fail(&error))?;
        let mut encoder = png::Encoder::new(BufWriter::new(file), self.width, self.height);
        encoder.set_color(if alpha {
            png::ColorType::Rgba
        } else {
            png::ColorType::Rgb
        });
        encoder.set_depth(png::BitDepth::Eight);
        let rgb: Vec<u8>;
        let bytes = if alpha {
            &self.rgba
        } else {
            rgb = self
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|&[r, g, b, _]| [r, g, b])
                .collect();
            &rgb
        };
        let mut writer = encoder.write_header().map_err(|error| fail(&error))?;
        writer
            .write_image_data(bytes)
            .map_err(|error| fail(&error))?;
        writer.finish().map_err(|error| fail(&error))
    }
}

/// Horizontal advance in pixels for all characters at the sheet's bitmap font scale.
pub fn text_width(text: &str) -> u32 {
    text.chars().count() as u32 * 6 * SCALE
}

/// 5 by 7 glyphs, one byte a row, the leftmost pixel in bit 4. Letters are drawn in capitals.
fn glyph(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0A],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x11, 0x0A, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ' ' => [0; 7],
        '.' => [0, 0, 0, 0, 0, 0x0C, 0x0C],
        ',' => [0, 0, 0, 0, 0x0C, 0x04, 0x08],
        ':' => [0, 0x0C, 0x0C, 0, 0x0C, 0x0C, 0],
        '-' => [0, 0, 0, 0x1F, 0, 0, 0],
        '_' => [0, 0, 0, 0, 0, 0, 0x1F],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '/' => [0, 0x01, 0x02, 0x04, 0x08, 0x10, 0],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '+' => [0, 0x04, 0x04, 0x1F, 0x04, 0x04, 0],
        '=' => [0, 0, 0x1F, 0, 0x1F, 0, 0],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        '\'' => [0x0C, 0x04, 0x08, 0, 0, 0, 0],
        _ => [0x0E, 0x11, 0x01, 0x02, 0x04, 0, 0x04],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tile 1024, a 36-view turntable and 20 clips of 12 poses: over a gigabyte of pixels.
    #[test]
    fn a_sheet_over_the_pixel_limit_is_refused() {
        let mut rows = vec![36];
        rows.extend([12; 20]);
        let error = layout(1024, &rows, &[]).unwrap_err();
        assert!(error.contains("over the limit of 64 million"), "{error}");
        assert!(error.contains("review.tile"), "{error}");
        // Many references on their own count too.
        assert!(layout(1024, &[1], &[[1, 1]; 40]).is_err());
        assert!(layout(320, &[8, 5, 5, 5], &[[1, 1]]).is_ok());
    }

    /// A 1 x 3,000,000 source shrunk into a 2,048 px column: `dy * height` passes u32.
    #[test]
    fn a_very_tall_image_draws_its_rows_in_place() {
        let height = 3_000_000;
        let mut rgba = Vec::with_capacity(height as usize * 4);
        for y in 0..height {
            rgba.extend(if y < height / 2 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            });
        }
        let source = Image {
            width: 1,
            height,
            rgba,
        };
        let mut canvas = Image::new(1, 2048, [0, 0, 0]).unwrap();
        canvas.draw(
            &source,
            Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 2048,
            },
        );
        assert_eq!(canvas.pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(canvas.pixel(0, 1023), [255, 0, 0, 255]);
        assert_eq!(canvas.pixel(0, 1024), [0, 0, 255, 255]);
        assert_eq!(canvas.pixel(0, 2047), [0, 0, 255, 255]);
    }

    #[test]
    fn a_png_over_the_side_limit_is_refused_before_it_is_decoded() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/amper-art-test")
            .join(format!("tall-png-{}", std::process::id()));
        let path = folder.join("tall.png");
        Image::new(1, MAX_SIDE + 1, [9, 9, 9])
            .unwrap()
            .write_png(&path)
            .unwrap();
        let error = Image::read_png(&path).expect_err("read a 16385 px tall PNG");
        assert!(error.contains("1 x 16385 pixels"), "{error}");
        assert!(error.contains("at most 16384 pixels on a side"), "{error}");
        Image::new(1, MAX_SIDE, [9, 9, 9])
            .unwrap()
            .write_png(&path)
            .unwrap();
        assert_eq!(Image::read_png(&path).unwrap().height, MAX_SIDE);
    }

    #[test]
    fn an_image_too_large_to_address_is_refused() {
        let error = Image::new(70_000, 70_000, [0; 3]).unwrap_err();
        assert!(error.contains("70000 x 70000"), "{error}");
    }

    fn overlap(a: Rect, b: Rect) -> bool {
        a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
    }

    fn every_rect(layout: &Layout) -> Vec<Rect> {
        let mut rects = vec![layout.title];
        for row in &layout.rows {
            rects.push(row.label);
            rects.extend(&row.tiles);
        }
        for reference in &layout.references {
            rects.push(reference.label);
            rects.push(reference.image);
        }
        rects
    }

    #[test]
    fn a_turntable_and_two_clips_beside_one_reference() {
        let layout = layout(100, &[8, 5, 5], &[[320, 176]]).unwrap();
        // References: two tiles wide; the grid: eight tiles and seven gaps.
        assert_eq!(
            layout.references[0].image,
            Rect {
                x: PAD,
                y: PAD + TITLE + LABEL,
                w: 200,
                h: 110
            }
        );
        let left = PAD + 200 + PAD;
        assert_eq!(
            layout.rows[0].tiles[0],
            Rect {
                x: left,
                y: PAD + TITLE + LABEL,
                w: 100,
                h: 100
            }
        );
        assert_eq!(layout.rows[0].tiles[7].right(), left + 8 * 100 + 7 * GAP);
        assert_eq!(
            layout.rows[2].tiles[0].y,
            PAD + TITLE + 3 * LABEL + 2 * (100 + GAP)
        );
        assert_eq!(layout.width, left + 8 * 100 + 7 * GAP + PAD);
        assert_eq!(layout.height, layout.rows[2].tiles[0].bottom() + PAD);
    }

    #[test]
    fn nothing_overlaps_and_everything_is_inside() {
        for (rows, references) in [
            (vec![8, 5], vec![[320, 176], [100, 400]]),
            (vec![1], vec![]),
            (vec![36, 12, 12, 12], vec![[4000, 3000]]),
            (vec![4], vec![[64, 64], [64, 64], [64, 64], [64, 64]]),
        ] {
            let layout = layout(96, &rows, &references).unwrap();
            let rects = every_rect(&layout);
            for (i, a) in rects.iter().enumerate() {
                assert!(
                    a.right() <= layout.width && a.bottom() <= layout.height,
                    "{a:?} outside"
                );
                for b in &rects[i + 1..] {
                    assert!(
                        !overlap(*a, *b),
                        "{a:?} overlaps {b:?} in {rows:?} {references:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn references_keep_their_aspect() {
        assert_eq!(fit([320, 176], [200, 200]), (200, 110));
        assert_eq!(fit([100, 400], [200, 200]), (50, 200));
        assert_eq!(fit([64, 64], [200, 200]), (200, 200));
        let layout = layout(64, &[1], &[[100, 400]]).unwrap();
        let image = layout.references[0].image;
        assert_eq!((image.w, image.h), (32, 128));
        assert_eq!(image.x, PAD + (128 - 32) / 2, "centred in its column");
    }

    #[test]
    fn transparent_tiles_show_the_tile_background_and_shrink_by_averaging() {
        let mut canvas = Image::new(2, 1, TILE_BACKGROUND).unwrap();
        let mut source = Image::new(4, 2, [200, 0, 0]).unwrap();
        // Left half opaque red, right half fully transparent.
        for y in 0..2 {
            for x in 2..4 {
                let at = ((y * 4 + x) * 4 + 3) as usize;
                source.rgba[at] = 0;
            }
        }
        canvas.draw(
            &source,
            Rect {
                x: 0,
                y: 0,
                w: 2,
                h: 1,
            },
        );
        assert_eq!(canvas.pixel(0, 0), [200, 0, 0, 255]);
        assert_eq!(
            canvas.pixel(1, 0),
            [
                TILE_BACKGROUND[0],
                TILE_BACKGROUND[1],
                TILE_BACKGROUND[2],
                255
            ]
        );
    }

    #[test]
    fn text_is_clipped_to_its_width() {
        let mut canvas = Image::new(40, 20, [0, 0, 0]).unwrap();
        canvas.text(0, 0, 24, "IIII", [255, 255, 255]);
        // Two glyphs fit in 24 pixels (each advances 12); the third column would start at 24.
        assert_eq!(
            canvas.pixel(2 * SCALE + 12, 0)[0],
            255,
            "the second I's top bar"
        );
        assert!((24..40).all(|x| (0..20).all(|y| canvas.pixel(x, y)[0] == 0)));
    }
}
