//! Block compression policies and CPU codecs for texture mips.
use amper_client_core::Error;

use super::{Mip, Texture, TextureFormat, TextureUsage, bc7};

/// Mip-level encoding leaves room for an encoder to optimize block entropy across a mip.
pub trait BlockEncoder {
    /// Chooses the format for all mip levels when encoding or re-encoding a texture.
    fn format(&self, texture: &Texture) -> TextureFormat;
    /// Encodes a tightly packed RGBA8 mip in the requested format.
    ///
    /// # Errors
    /// Returns an error for invalid mip data or an unsupported output format.
    ///
    /// # Panics
    /// The built-in native encoders panic if a worker cannot start or panics.
    fn encode_level(&self, format: TextureFormat, mip: &Mip) -> Result<Vec<u8>, Error>;

    /// Whether packing should decode and re-encode this authored compressed texture.
    fn reencode_compressed(&self, _texture: &Texture) -> bool {
        false
    }
}

/// Offline BC7, BC5 and BC4 encoder.
pub struct RustBlockEncoder;

/// Texture policy for native packing and golden captures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TexturePacking {
    #[default]
    /// Packs RGBA8 colour and data as BC7, normals as BC5 and scalar values as BC4.
    /// Preserves existing block-compressed formats.
    Bc7,
    /// Use BC1/BC3 for color and data when repacking RGBA sources.
    LegacyBc,
    /// Keep color mips in sRGB RGBA8, including precompressed color inputs.
    UncompressedColor,
}

impl BlockEncoder for RustBlockEncoder {
    fn format(&self, texture: &Texture) -> TextureFormat {
        TexturePacking::Bc7.format(texture)
    }

    fn encode_level(&self, format: TextureFormat, mip: &Mip) -> Result<Vec<u8>, Error> {
        encode_level(format, mip)
    }
}

impl BlockEncoder for TexturePacking {
    fn format(&self, texture: &Texture) -> TextureFormat {
        use TextureFormat::*;
        match texture.usage {
            TextureUsage::Normal => Bc5,
            TextureUsage::Scalar => Bc4,
            TextureUsage::Color if *self == Self::UncompressedColor => Rgba8Srgb,
            usage if *self == Self::LegacyBc => {
                let alpha = texture.mips.first().is_some_and(|mip| {
                    mip.bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| pixel[3] != 255)
                });
                match (usage, alpha) {
                    (TextureUsage::Color, false) => Bc1Srgb,
                    (TextureUsage::Color, true) => Bc3Srgb,
                    (_, false) => Bc1,
                    (_, true) => Bc3,
                }
            }
            TextureUsage::Color => Bc7Srgb,
            TextureUsage::Data => Bc7,
        }
    }

    fn encode_level(&self, format: TextureFormat, mip: &Mip) -> Result<Vec<u8>, Error> {
        encode_level(format, mip)
    }

    fn reencode_compressed(&self, texture: &Texture) -> bool {
        *self == Self::UncompressedColor && texture.usage == TextureUsage::Color
    }
}

fn encode_level(format: TextureFormat, mip: &Mip) -> Result<Vec<u8>, Error> {
    if TextureFormat::Rgba8.byte_len(mip.width, mip.height)? != mip.bytes.len() {
        return Err("invalid RGBA mip size".into());
    }
    match format {
        TextureFormat::Rgba8 | TextureFormat::Rgba8Srgb => return Ok(mip.bytes.clone()),
        TextureFormat::Bc1Alpha | TextureFormat::Bc1AlphaSrgb => {
            return Err("the offline encoder uses BC3 or BC7 for graded alpha".into());
        }
        format if format.is_astc() => {
            return Err("the built-in encoder does not write ASTC".into());
        }
        _ => {}
    }
    let mut output = vec![0; format.byte_len(mip.width, mip.height)?];
    #[cfg(not(target_arch = "wasm32"))]
    {
        let block_size = format.block_size();
        let blocks = output.len() / block_size;
        let workers = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(16);
        let chunk_blocks = blocks.div_ceil(workers).max(1024);
        let chunk_bytes = chunk_blocks * block_size;
        if chunk_blocks < blocks {
            std::thread::scope(|scope| {
                let mut chunks = output.chunks_mut(chunk_bytes).enumerate();
                let (_, first) = chunks.next().expect("at least two chunks");
                for (index, bytes) in chunks {
                    scope.spawn(move || encode_blocks(format, mip, index * chunk_blocks, bytes));
                }
                encode_blocks(format, mip, 0, first);
            });
            return Ok(output);
        }
    }
    encode_blocks(format, mip, 0, &mut output);
    Ok(output)
}

fn encode_blocks(format: TextureFormat, mip: &Mip, first: usize, output: &mut [u8]) {
    let wide = mip.width.div_ceil(4) as usize;
    let width = mip.width as usize;
    let height = mip.height as usize;
    for (index, block) in output.chunks_exact_mut(format.block_size()).enumerate() {
        let bx = (first + index) % wide;
        let by = (first + index) / wide;
        let pixels: [[u8; 4]; 16] = std::array::from_fn(|i| {
            let x = (bx * 4 + i % 4).min(width - 1);
            let y = (by * 4 + i / 4).min(height - 1);
            let start = (y * width + x) * 4;
            mip.bytes[start..start + 4]
                .try_into()
                .expect("checked RGBA size")
        });
        match format {
            TextureFormat::Bc4 => block.copy_from_slice(&encode_channel(pixels.map(|p| p[0]))),
            TextureFormat::Bc5 => {
                block[..8].copy_from_slice(&encode_channel(pixels.map(|p| p[0])));
                block[8..].copy_from_slice(&encode_channel(pixels.map(|p| p[1])));
            }
            TextureFormat::Bc3 | TextureFormat::Bc3Srgb => {
                let alpha = pixels.map(|p| p[3]);
                block[..8].copy_from_slice(&fit_channel(&alpha, alpha_range(&alpha)).bytes);
                block[8..].copy_from_slice(&encode_color(&pixels));
            }
            TextureFormat::Bc7 | TextureFormat::Bc7Srgb => {
                block.copy_from_slice(&bc7::encode(&pixels))
            }
            _ => block.copy_from_slice(&encode_color(&pixels)),
        }
    }
}

fn encode_color(pixels: &[[u8; 4]; 16]) -> [u8; 8] {
    // Choose the channel with the largest range. Its extremes pick actual endpoint colors
    // from the tile, keeping the endpoints on the same color axis as the pixels.
    let mut low = [0; 3];
    let mut high = [0; 3];
    for (i, p) in pixels.iter().enumerate() {
        for c in 0..3 {
            if p[c] < pixels[low[c]][c] {
                low[c] = i;
            }
            if p[c] > pixels[high[c]][c] {
                high[c] = i;
            }
        }
    }
    let axis = (0..3)
        .max_by_key(|&c| pixels[high[c]][c] - pixels[low[c]][c])
        .unwrap_or(0);
    let a = rgb565(pixels[low[axis]]);
    let b = rgb565(pixels[high[axis]]);
    let mut endpoints = [a.max(b), a.min(b)];
    if endpoints[0] == endpoints[1] {
        if endpoints[0] == 0 {
            endpoints[0] = 1;
        } else {
            endpoints[1] -= 1;
        }
    }
    let palette = color_palette(endpoints, true, false);
    let mut indices = 0;
    for (i, pixel) in pixels.iter().enumerate() {
        let index = palette
            .iter()
            .enumerate()
            .min_by_key(|(_, c)| {
                (0..3)
                    .map(|i| (i32::from(pixel[i]) - i32::from(c[i])).pow(2))
                    .sum::<i32>()
            })
            .map_or(0, |(index, _)| index);
        indices |= (index as u32) << (2 * i);
    }
    let mut bytes = [0; 8];
    bytes[..2].copy_from_slice(&endpoints[0].to_le_bytes());
    bytes[2..4].copy_from_slice(&endpoints[1].to_le_bytes());
    bytes[4..].copy_from_slice(&indices.to_le_bytes());
    bytes
}

fn rgb565([r, g, b, _]: [u8; 4]) -> u16 {
    let quantize = |v, max| (u16::from(v) * max + 127) / 255;
    (quantize(r, 31) << 11) | (quantize(g, 63) << 5) | quantize(b, 31)
}

fn unpack565(word: u16) -> [u8; 4] {
    let expand5 = |v: u16| ((v << 3) | (v >> 2)) as u8;
    let g = (word >> 5) & 63;
    [
        expand5(word >> 11),
        ((g << 2) | (g >> 4)) as u8,
        expand5(word & 31),
        255,
    ]
}

fn color_palette([a, b]: [u16; 2], four: bool, alpha: bool) -> [[u8; 4]; 4] {
    let (a, b) = (unpack565(a), unpack565(b));
    let blend = |wa, wb, scale| {
        std::array::from_fn(|i| ((wa * u16::from(a[i]) + wb * u16::from(b[i])) / scale) as u8)
    };
    if four {
        [a, b, blend(2, 1, 3), blend(1, 2, 3)]
    } else {
        [a, b, blend(1, 1, 2), [0, 0, 0, if alpha { 0 } else { 255 }]]
    }
}

fn alpha_range(values: &[u8; 16]) -> [u8; 2] {
    values
        .iter()
        .fold([0, 255], |[hi, lo], &v| [hi.max(v), lo.min(v)])
}

struct ChannelFit {
    bytes: [u8; 8],
    error: u32,
}

fn fit_channel(values: &[u8; 16], [a, b]: [u8; 2]) -> ChannelFit {
    let palette = channel_palette(a, b);
    let mut bits = u64::from(a) | (u64::from(b) << 8);
    let mut error = 0;
    for (i, &value) in values.iter().enumerate() {
        let mut best = (u8::MAX, 0);
        for (index, &entry) in palette.iter().enumerate() {
            let distance = entry.abs_diff(value);
            if distance < best.0 {
                best = (distance, index);
            }
        }
        error += u32::from(best.0).pow(2);
        bits |= (best.1 as u64) << (16 + 3 * i);
    }
    ChannelFit {
        bytes: bits.to_le_bytes(),
        error,
    }
}

fn encode_channel(values: [u8; 16]) -> [u8; 8] {
    let [hi, lo] = alpha_range(&values);
    let mut best = fit_channel(&values, [hi, lo]);
    if best.error == 0 {
        return best.bytes;
    }
    // The six-entry ramp gets exact 0 and 255 entries. Fit it to the interior values.
    let [inner_hi, inner_lo] = values
        .iter()
        .filter(|&&v| v != 0 && v != 255)
        .fold([0, 255], |[hi, lo], &v| [hi.max(v), lo.min(v)]);
    for (eight, initial) in [(true, [hi, lo]), (false, [inner_lo, inner_hi])] {
        let mut fit = fit_channel(&values, initial);
        for _ in 0..3 {
            let divisor = if eight { 7.0 } else { 5.0 };
            let mut aa = 0.0;
            let mut ab = 0.0;
            let mut bb = 0.0;
            let mut ax = 0.0;
            let mut bx = 0.0;
            let bits = u64::from_le_bytes(fit.bytes);
            for (i, &value) in values.iter().enumerate() {
                let index = ((bits >> (16 + 3 * i)) & 7) as u32;
                if !eight && index >= 6 {
                    continue;
                }
                let b = match index {
                    0 => 0.0,
                    1 => 1.0,
                    _ => (index - 1) as f32 / divisor,
                };
                let a = 1.0 - b;
                aa += a * a;
                ab += a * b;
                bb += b * b;
                ax += a * f32::from(value);
                bx += b * f32::from(value);
            }
            let determinant = aa * bb - ab * ab;
            if determinant <= 0.0 {
                break;
            }
            let endpoints = [
                (bb * ax - ab * bx) / determinant,
                (aa * bx - ab * ax) / determinant,
            ]
            .map(|v| v.round().clamp(0.0, 255.0) as u8);
            let previous = fit.error;
            for da in -1..=1 {
                for db in -1..=1 {
                    let a = (i32::from(endpoints[0]) + da).clamp(0, 255) as u8;
                    let b = (i32::from(endpoints[1]) + db).clamp(0, 255) as u8;
                    if (a > b) == eight {
                        let candidate = fit_channel(&values, [a, b]);
                        if candidate.error < fit.error {
                            fit = candidate;
                        }
                    }
                }
            }
            if fit.error == 0 || fit.error == previous {
                break;
            }
        }
        if fit.error < best.error {
            best = fit;
        }
    }
    best.bytes
}

fn channel_palette(a: u8, b: u8) -> [u8; 8] {
    let mut palette = [a, b, 0, 0, 0, 0, 0, 255];
    let factor = if a > b { 7 } else { 5 };
    for i in 1..factor {
        palette[i + 1] =
            (((factor - i) as u16 * u16::from(a) + i as u16 * u16::from(b)) / factor as u16) as u8;
    }
    palette
}

fn decode_channel(bytes: &[u8]) -> [u8; 16] {
    let bits = u64::from_le_bytes(bytes.try_into().expect("BC channel block is 8 bytes"));
    let palette = channel_palette(bytes[0], bytes[1]);
    std::array::from_fn(|i| palette[((bits >> (16 + 3 * i)) & 7) as usize])
}

/// The Z byte of a unit normal whose X and Y bytes are stored.
pub(super) fn normal_z(x: u8, y: u8) -> u8 {
    let [x, y] = [x, y].map(|v| f32::from(v) * (2.0 / 255.0) - 1.0);
    ((1.0 - x * x - y * y).max(0.0).sqrt() * 127.5 + 127.5).round() as u8
}

pub(super) fn decode(format: TextureFormat, usage: TextureUsage, mip: &Mip) -> Result<Mip, Error> {
    if format.byte_len(mip.width, mip.height)? != mip.bytes.len() {
        return Err("invalid compressed mip size".into());
    }
    if format.is_astc() {
        return super::astc::decode(format, usage, mip);
    }
    let wide = mip.width.div_ceil(4) as usize;
    let mut bytes = vec![0; TextureFormat::Rgba8.byte_len(mip.width, mip.height)?];
    for (i, block) in mip.bytes.chunks_exact(format.block_size()).enumerate() {
        let pixels = match format {
            TextureFormat::Bc7 | TextureFormat::Bc7Srgb => bc7::decode(block),
            TextureFormat::Bc4 => {
                let r = decode_channel(block);
                std::array::from_fn(|i| [r[i], 0, 0, 255])
            }
            TextureFormat::Bc5 => {
                let r = decode_channel(&block[..8]);
                let g = decode_channel(&block[8..]);
                std::array::from_fn(|i| {
                    let z = if usage == TextureUsage::Normal {
                        normal_z(r[i], g[i])
                    } else {
                        0
                    };
                    [r[i], g[i], z, 255]
                })
            }
            _ => {
                let bc3 = matches!(format, TextureFormat::Bc3 | TextureFormat::Bc3Srgb);
                let alpha = matches!(
                    format,
                    TextureFormat::Bc1Alpha | TextureFormat::Bc1AlphaSrgb
                );
                let colors = if bc3 { &block[8..] } else { block };
                let a = u16::from_le_bytes([colors[0], colors[1]]);
                let b = u16::from_le_bytes([colors[2], colors[3]]);
                let palette = color_palette([a, b], a > b || bc3, alpha);
                let indices =
                    u32::from_le_bytes(colors[4..].try_into().expect("BC1 indices are 4 bytes"));
                let mut pixels =
                    std::array::from_fn(|i| palette[((indices >> (2 * i)) & 3) as usize]);
                if bc3 {
                    for (pixel, alpha) in pixels.iter_mut().zip(decode_channel(&block[..8])) {
                        pixel[3] = alpha;
                    }
                }
                pixels
            }
        };
        for (j, pixel) in pixels.into_iter().enumerate() {
            let x = i % wide * 4 + j % 4;
            let y = i / wide * 4 + j / 4;
            if x < mip.width as usize && y < mip.height as usize {
                let offset = (y * mip.width as usize + x) * 4;
                bytes[offset..offset + 4].copy_from_slice(&pixel);
            }
        }
    }
    Ok(Mip {
        width: mip.width,
        height: mip.height,
        bytes,
    })
}
