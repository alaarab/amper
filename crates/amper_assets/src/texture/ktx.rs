//! KTX2 validation, mip decoding and texture packing.
use std::ops::Range;

use amper_client_core::Error;
use amper_client_core::glam::Vec3;
use ktx2::{Format, Header, LevelIndex, Reader, SupercompressionScheme};

use super::{BlockEncoder, Mip, Texture, TextureFormat, TextureLayout, TextureUsage, astc};
use crate::compression::{compress, decompress};

/// A borrowed KTX2 reader that can unpack mip levels independently.
pub struct Ktx2<'a> {
    reader: Reader<&'a [u8]>,
    format: TextureFormat,
}

impl<'a> Ktx2<'a> {
    /// Opens a single 2D KTX2 texture and checks its metadata before reading mip payloads.
    ///
    /// # Errors
    /// Rejects malformed metadata and unsupported dimensions, formats, layouts or supercompression.
    /// Corrupt mip data can still fail when read or decoded.
    pub fn new(bytes: &'a [u8]) -> Result<Self, Error> {
        let header = Header::from_bytes(bytes.first_chunk().ok_or("truncated KTX2 header")?)?;
        let format = parse_header(header)?;
        validate_metadata(bytes, header, bytes.len())?
            .then_some(())
            .ok_or("truncated KTX2 metadata")?;
        let reader = Reader::new(bytes)?;
        Ok(Self { reader, format })
    }

    /// Returns the GPU format retained after removing any supercompression.
    pub fn format(&self) -> TextureFormat {
        self.format
    }

    /// Returns the number of stored levels, counting a zero header value as one level.
    pub fn level_count(&self) -> u32 {
        self.reader.header().level_count.max(1)
    }

    /// Reads a zero-based mip level, starting at full resolution and preserving GPU block compression.
    ///
    /// # Errors
    /// Returns an error if the level is missing, has the wrong size or fails to decompress.
    pub fn read_mip(&self, level: u32) -> Result<Mip, Error> {
        amper_client_core::heap_scope!(Assets);
        let entry = self
            .reader
            .levels()
            .nth(level as usize)
            .ok_or("KTX2 level is missing")?;
        decode_level(
            self.reader.header(),
            self.format,
            level,
            entry.uncompressed_byte_length,
            entry.data,
        )
    }

    pub(super) fn decoded_size(&self) -> Result<usize, Error> {
        decoded_size(self.reader.header(), self.format)
    }

    /// Unpacks every level with the supplied name and usage without checking the usage against the transfer function.
    ///
    /// # Errors
    /// Returns an error if the levels exceed 256 MiB in total or any mip fails to decode.
    pub fn decode(&self, name: String, usage: TextureUsage) -> Result<Texture, Error> {
        amper_client_core::heap_scope!(Assets);
        self.decoded_size()?;
        let mips = (0..self.level_count())
            .map(|level| self.read_mip(level))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Texture {
            name,
            usage,
            format: self.format,
            mips,
        })
    }
}

pub(super) fn parse_header(h: Header) -> Result<TextureFormat, Error> {
    let format = match h.format {
        Some(Format::R8G8B8A8_UNORM) => TextureFormat::Rgba8,
        Some(Format::R8G8B8A8_SRGB) => TextureFormat::Rgba8Srgb,
        Some(Format::BC1_RGB_UNORM_BLOCK) => TextureFormat::Bc1,
        Some(Format::BC1_RGB_SRGB_BLOCK) => TextureFormat::Bc1Srgb,
        Some(Format::BC1_RGBA_UNORM_BLOCK) => TextureFormat::Bc1Alpha,
        Some(Format::BC1_RGBA_SRGB_BLOCK) => TextureFormat::Bc1AlphaSrgb,
        Some(Format::BC3_UNORM_BLOCK) => TextureFormat::Bc3,
        Some(Format::BC3_SRGB_BLOCK) => TextureFormat::Bc3Srgb,
        Some(Format::BC4_UNORM_BLOCK) => TextureFormat::Bc4,
        Some(Format::BC5_UNORM_BLOCK) => TextureFormat::Bc5,
        Some(Format::BC7_UNORM_BLOCK) => TextureFormat::Bc7,
        Some(Format::BC7_SRGB_BLOCK) => TextureFormat::Bc7Srgb,
        Some(Format::ASTC_4x4_UNORM_BLOCK) => TextureFormat::Astc4x4,
        Some(Format::ASTC_4x4_SRGB_BLOCK) => TextureFormat::Astc4x4Srgb,
        Some(Format::ASTC_5x5_UNORM_BLOCK) => TextureFormat::Astc5x5,
        Some(Format::ASTC_5x5_SRGB_BLOCK) => TextureFormat::Astc5x5Srgb,
        _ => return Err("unsupported KTX2 pixel format".into()),
    };
    format.byte_len(h.pixel_width, h.pixel_height)?;
    if h.pixel_depth != 0
        || h.layer_count != 0
        || h.face_count != 1
        || h.type_size != 1
        || h.level_count > h.pixel_width.max(h.pixel_height).ilog2() + 1
    {
        return Err("unsupported KTX2 dimensions or mip layout".into());
    }
    if !matches!(
        h.supercompression_scheme,
        None | Some(SupercompressionScheme::Zstandard)
    ) {
        return Err("unsupported KTX2 supercompression".into());
    }
    Ok(format)
}

fn decoded_size(header: Header, format: TextureFormat) -> Result<usize, Error> {
    (0..header.level_count.max(1)).try_fold(0_usize, |sum, level| {
        let width = (header.pixel_width >> level).max(1);
        let height = (header.pixel_height >> level).max(1);
        sum.checked_add(format.byte_len(width, height)?)
            .filter(|&size| size <= crate::pack::MAX_DECODED_SIZE)
            .ok_or_else(|| "KTX2 exceeds the decoded size limit".into())
    })
}

/// Check metadata independently of the mip payload so streaming can safely publish levels.
fn validate_metadata(bytes: &[u8], header: Header, file_size: usize) -> Result<bool, Error> {
    let range = dfd_range(header, file_size)?;
    let Some(dfd) = bytes.get(range) else {
        return Ok(false);
    };
    validate_dfd(dfd)?;
    Ok(true)
}

fn dfd_range(header: Header, file_size: usize) -> Result<Range<usize>, Error> {
    let index_end = Header::LENGTH + header.level_count.max(1) as usize * LevelIndex::LENGTH;
    let dfd_start = header.index.dfd_byte_offset as usize;
    let dfd_length = header.index.dfd_byte_length as usize;
    let dfd_end = dfd_start
        .checked_add(dfd_length)
        .ok_or("invalid KTX2 DFD bounds")?;
    let kvd_end = u64::from(header.index.kvd_byte_offset) + u64::from(header.index.kvd_byte_length);
    let sgd_end = header
        .index
        .sgd_byte_offset
        .checked_add(header.index.sgd_byte_length)
        .ok_or("invalid KTX2 SGD bounds")?;
    if dfd_start < index_end
        || !(4..=64 * 1024).contains(&dfd_length)
        || dfd_end >= file_size
        || kvd_end >= file_size as u64
        || sgd_end >= file_size as u64
    {
        return Err("invalid KTX2 metadata bounds".into());
    }
    Ok(dfd_start..dfd_end)
}

pub(crate) fn validate_dfd(dfd: &[u8]) -> Result<(), Error> {
    let dfd_length = dfd.len();
    let mut blocks = &dfd[4..];
    if u32::from_le_bytes(dfd[..4].try_into()?) as usize != dfd_length || blocks.is_empty() {
        return Err("invalid KTX2 DFD length".into());
    }
    let basic = ktx2::dfd::BlockHeader::BASIC.as_bytes(0);
    while !blocks.is_empty() {
        let block_header = blocks
            .first_chunk::<8>()
            .ok_or("truncated KTX2 DFD block")?;
        let len = usize::from(u16::from_le_bytes(block_header[6..8].try_into()?));
        if len < 8 || len > blocks.len() {
            return Err("invalid KTX2 DFD block length".into());
        }
        if block_header[..6] == basic[..6] {
            let body = &blocks[8..len];
            let dimensions = body.get(4..8).ok_or("truncated KTX2 DFD dimensions")?;
            if dimensions.contains(&0xff) {
                return Err("invalid KTX2 DFD texel dimension".into());
            }
            ktx2::dfd::Basic::parse(body)?;
        }
        blocks = &blocks[len..];
    }
    Ok(())
}

pub(super) fn decode_level(
    header: Header,
    format: TextureFormat,
    level: u32,
    unpacked: u64,
    bytes: &[u8],
) -> Result<Mip, Error> {
    let width = (header.pixel_width >> level).max(1);
    let height = (header.pixel_height >> level).max(1);
    let len = format.byte_len(width, height)?;
    if unpacked != len as u64 {
        return Err("KTX2 mip has an invalid uncompressed size".into());
    }
    let bytes = if header.supercompression_scheme.is_some() {
        decompress(bytes, len)?
    } else if bytes.len() == len {
        bytes.to_vec()
    } else {
        return Err("KTX2 mip has an invalid size".into());
    };
    Ok(Mip {
        width,
        height,
        bytes,
    })
}

/// Writes KTX2 bytes with each axis capped at `max_dimension` texels.
/// RGBA8 inputs get a new mip chain while compressed inputs retain the levels that fit.
/// An encoder that chooses ASTC gets a top level of whole blocks: sides of 64 texels and more
/// shrink to the next multiple of the block, and smaller textures use 4 × 4 blocks.
///
/// # Errors
/// Returns an error for a zero cap, invalid mips, no fitting compressed level or an encoding failure.
///
/// # Panics
/// Panics if the encoder panics, including when a built-in native worker cannot start.
pub fn encode_texture(
    texture: &Texture,
    max_dimension: u32,
    encoder: &impl BlockEncoder,
) -> Result<Vec<u8>, Error> {
    let base = texture.mips.first().ok_or("texture has no mips")?;
    if max_dimension == 0 {
        return Err("texture cap must be positive".into());
    }
    validate_mips(texture)?;
    if texture.format.is_block_compressed() {
        let first = texture
            .mips
            .iter()
            .position(|m| m.width.max(m.height) <= max_dimension)
            .ok_or("compressed texture has no mip within the requested cap")?;
        if encoder.reencode_compressed(texture) {
            let format = encoder_format(texture, encoder)?;
            if format.is_astc() {
                // ASTC levels need sides the source levels do not have, so they are built anew.
                let rgba = super::bc::decode(texture.format, texture.usage, &texture.mips[first])?;
                let source = texture.decoded(vec![rgba]);
                return encode_texture(&source, max_dimension, encoder);
            }
            return write_ktx(
                format,
                texture.mips[first..].iter().map(|mip| {
                    let rgba = super::bc::decode(texture.format, texture.usage, mip)?;
                    let bytes = encoder.encode_level(format, &rgba)?;
                    if bytes.len() != format.byte_len(mip.width, mip.height)? {
                        return Err("texture encoder returned an invalid mip size".into());
                    }
                    Ok((mip.width, mip.height, bytes.len(), compress(&bytes)))
                }),
            );
        }
        return write_ktx(
            texture.format,
            texture.mips[first..]
                .iter()
                .map(|m| Ok((m.width, m.height, m.bytes.len(), compress(&m.bytes)))),
        );
    }
    let mut format = encoder_format(texture, encoder)?;
    let mut mip = base.clone();
    while mip.width.max(mip.height) > max_dimension {
        mip = downsample(&mip, texture.usage)?;
    }
    if format.is_astc() {
        format = astc::for_size(format, mip.width, mip.height);
        let size = astc::whole_blocks(format, mip.width, mip.height);
        if size != [mip.width, mip.height] {
            mip = resize(&mip, texture.usage, size)?;
        }
    }
    let levels = mip.width.max(mip.height).ilog2() + 1;
    write_ktx(
        format,
        (0..levels).map(|level| {
            let (width, height) = (mip.width, mip.height);
            let blocks = if format.is_astc() {
                encoder.encode_level(format, &astc::stored_channels(&mip, texture.usage))?
            } else {
                encoder.encode_level(format, &mip)?
            };
            if blocks.len() != format.byte_len(width, height)? {
                return Err("texture encoder returned an invalid mip size".into());
            }
            if level + 1 != levels {
                mip = downsample(&mip, texture.usage)?;
            }
            Ok((width, height, blocks.len(), compress(&blocks)))
        }),
    )
}

fn encoder_format(texture: &Texture, encoder: &impl BlockEncoder) -> Result<TextureFormat, Error> {
    let format = encoder.format(texture);
    if format.is_srgb() != texture.format.is_srgb() {
        return Err("texture encoder changed the transfer function".into());
    }
    Ok(format)
}

fn validate_mips(texture: &Texture) -> Result<(), Error> {
    let base = texture.mips.first().ok_or("texture has no mips")?;
    let longest = base.width.max(base.height);
    if longest == 0 || texture.mips.len() > longest.ilog2() as usize + 1 {
        return Err("invalid texture mip count".into());
    }
    for (level, mip) in texture.mips.iter().enumerate() {
        if mip.width != (base.width >> level).max(1)
            || mip.height != (base.height >> level).max(1)
            || texture.format.byte_len(mip.width, mip.height)? != mip.bytes.len()
        {
            return Err("invalid texture mip dimensions or data length".into());
        }
    }
    Ok(())
}

fn write_ktx(
    format: TextureFormat,
    levels: impl Iterator<Item = Result<(u32, u32, usize, Vec<u8>), Error>>,
) -> Result<Vec<u8>, Error> {
    let levels = levels.collect::<Result<Vec<_>, _>>()?;
    let vk = match format {
        TextureFormat::Rgba8 => Format::R8G8B8A8_UNORM,
        TextureFormat::Rgba8Srgb => Format::R8G8B8A8_SRGB,
        TextureFormat::Bc1 => Format::BC1_RGB_UNORM_BLOCK,
        TextureFormat::Bc1Srgb => Format::BC1_RGB_SRGB_BLOCK,
        TextureFormat::Bc1Alpha => Format::BC1_RGBA_UNORM_BLOCK,
        TextureFormat::Bc1AlphaSrgb => Format::BC1_RGBA_SRGB_BLOCK,
        TextureFormat::Bc3 => Format::BC3_UNORM_BLOCK,
        TextureFormat::Bc3Srgb => Format::BC3_SRGB_BLOCK,
        TextureFormat::Bc4 => Format::BC4_UNORM_BLOCK,
        TextureFormat::Bc5 => Format::BC5_UNORM_BLOCK,
        TextureFormat::Bc7 => Format::BC7_UNORM_BLOCK,
        TextureFormat::Bc7Srgb => Format::BC7_SRGB_BLOCK,
        TextureFormat::Astc4x4 => Format::ASTC_4x4_UNORM_BLOCK,
        TextureFormat::Astc4x4Srgb => Format::ASTC_4x4_SRGB_BLOCK,
        TextureFormat::Astc5x5 => Format::ASTC_5x5_UNORM_BLOCK,
        TextureFormat::Astc5x5Srgb => Format::ASTC_5x5_SRGB_BLOCK,
    };
    let (dfd, type_size) = ktx2::dfd::Basic::from_format(vk)?;
    let dfd = ktx2::dfd::Block::Basic(dfd);
    let dfd_len = dfd.serialized_length() + 4;
    let dfd_offset = Header::LENGTH + LevelIndex::LENGTH * levels.len();
    let header = Header {
        format: Some(vk),
        type_size,
        pixel_width: levels[0].0,
        pixel_height: levels[0].1,
        pixel_depth: 0,
        layer_count: 0,
        face_count: 1,
        level_count: levels.len() as u32,
        supercompression_scheme: Some(SupercompressionScheme::Zstandard),
        index: ktx2::Index {
            dfd_byte_offset: dfd_offset as u32,
            dfd_byte_length: dfd_len as u32,
            kvd_byte_offset: 0,
            kvd_byte_length: 0,
            sgd_byte_offset: 0,
            sgd_byte_length: 0,
        },
    };
    let mut out = header.as_bytes().to_vec();
    out.resize(dfd_offset, 0);
    out.extend_from_slice(&(dfd_len as u32).to_le_bytes());
    out.extend_from_slice(&dfd.to_vec());
    // The index is largest-first. Physical data follows in smallest-first order.
    for (level, (_, _, unpacked, bytes)) in levels.iter().enumerate().rev() {
        let entry = LevelIndex {
            byte_offset: out.len() as u64,
            byte_length: bytes.len() as u64,
            uncompressed_byte_length: *unpacked as u64,
        };
        let start = Header::LENGTH + level * LevelIndex::LENGTH;
        out[start..start + LevelIndex::LENGTH].copy_from_slice(&entry.as_bytes());
        out.extend_from_slice(bytes);
    }
    Ok(out)
}

pub(super) fn downsample(mip: &Mip, usage: TextureUsage) -> Result<Mip, Error> {
    mip.validate_rgba()?;
    let [width, height] = next_size(mip);
    let mut bytes = Vec::with_capacity(width as usize * height as usize * 4);
    downsample_rows(mip, usage, 0..height, &mut bytes);
    Ok(Mip {
        width,
        height,
        bytes,
    })
}

/// `mip` at a slightly different size, filtered with a three-lobe Lanczos window in linear light.
fn resize(mip: &Mip, usage: TextureUsage, size: [u32; 2]) -> Result<Mip, Error> {
    mip.validate_rgba()?;
    let [from_x, from_y] = [mip.width as usize, mip.height as usize];
    let [to_x, to_y] = size.map(|side| side as usize);
    let color = usage == TextureUsage::Color;
    let (to_linear, to_srgb) = (&*LINEAR, &*SRGB);
    let source: Vec<[f32; 4]> = (mip.bytes.as_chunks::<4>().0.iter())
        .map(|&[r, g, b, a]| {
            let alpha = f32::from(a) / 255.0;
            let rgb = [r, g, b].map(|v| {
                if color {
                    to_linear[usize::from(v)] * alpha
                } else {
                    f32::from(v) / 255.0
                }
            });
            [rgb[0], rgb[1], rgb[2], alpha]
        })
        .collect();
    let sum = |taps: &[(usize, f32)], at: &dyn Fn(usize) -> [f32; 4]| {
        let mut total = [0.0; 4];
        for &(i, weight) in taps {
            for (total, value) in total.iter_mut().zip(at(i)) {
                *total += value * weight;
            }
        }
        total
    };
    let columns = lanczos(from_x, to_x);
    let mut wide = Vec::with_capacity(to_x * from_y);
    for row in source.chunks_exact(from_x) {
        wide.extend(columns.iter().map(|taps| sum(taps, &|i| row[i])));
    }
    let mut bytes = Vec::with_capacity(to_x * to_y * 4);
    for taps in lanczos(from_y, to_y) {
        for x in 0..to_x {
            let texel = sum(&taps, &|y| wide[y * to_x + x]);
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            let rgb = [texel[0], texel[1], texel[2]];
            let [r, g, b] = match usage {
                TextureUsage::Color => {
                    let alpha = texel[3].max(f32::EPSILON);
                    rgb.map(|v| to_srgb.sample((v / alpha).clamp(0.0, 1.0)))
                }
                TextureUsage::Normal => {
                    let n = Vec3::from_array(rgb) * 2.0 - Vec3::ONE;
                    let n = n.try_normalize().unwrap_or(Vec3::Z) * 0.5 + Vec3::splat(0.5);
                    n.to_array().map(byte)
                }
                _ => rgb.map(byte),
            };
            bytes.extend([r, g, b, byte(texel[3])]);
        }
    }
    Ok(Mip {
        width: size[0],
        height: size[1],
        bytes,
    })
}

/// For each of `to` texels, the source texels it reads and their weights, which sum to one.
fn lanczos(from: usize, to: usize) -> Vec<Vec<(usize, f32)>> {
    let scale = from as f32 / to as f32;
    // A smaller result reads more texels, so detail it cannot hold does not alias.
    let stretch = scale.max(1.0);
    let sinc = |x: f32| {
        let x = x * std::f32::consts::PI;
        if x.abs() < 1e-4 { 1.0 } else { x.sin() / x }
    };
    (0..to)
        .map(|i| {
            let center = (i as f32 + 0.5) * scale - 0.5;
            let first = (center - 3.0 * stretch).ceil() as i64;
            let last = (center + 3.0 * stretch).floor() as i64;
            let mut taps: Vec<_> = (first..=last)
                .map(|at| {
                    let x = (at as f32 - center) / stretch;
                    let index = at.clamp(0, from as i64 - 1) as usize;
                    (index, sinc(x) * sinc(x / 3.0))
                })
                .collect();
            let total: f32 = taps.iter().map(|tap| tap.1).sum();
            taps.iter_mut().for_each(|tap| tap.1 /= total);
            taps
        })
        .collect()
}

/// The size of the level below `mip`.
pub(super) fn next_size(mip: &Mip) -> [u32; 2] {
    [mip.width, mip.height].map(|side| (side / 2).max(1))
}

/// Appends `rows` of the level below `mip` to `bytes`. No row depends on another.
pub(super) fn downsample_rows(
    mip: &Mip,
    usage: TextureUsage,
    rows: Range<u32>,
    bytes: &mut Vec<u8>,
) {
    let [width, height] = next_size(mip);
    let (to_linear, to_srgb) = (&*LINEAR, &*SRGB);
    let stride = mip.width as usize * 4;
    let columns: Vec<_> = (0..width)
        .map(|x| {
            let edge = |x: u32| (x * mip.width / width) as usize * 4;
            edge(x)..edge(x + 1)
        })
        .collect();
    for y in rows {
        let rows = (y * mip.height / height) as usize..((y + 1) * mip.height / height) as usize;
        let rows = &mip.bytes[rows.start * stride..rows.end * stride];
        for column in &columns {
            let mut sum = [0.0; 4];
            let mut count = 0.0;
            for row in rows.chunks_exact(stride) {
                for pixel in row[column.clone()].as_chunks::<4>().0 {
                    let alpha = f32::from(pixel[3]) / 255.0;
                    for (c, &v) in pixel.iter().enumerate() {
                        sum[c] += if usage == TextureUsage::Color && c < 3 {
                            to_linear[usize::from(v)] * alpha
                        } else {
                            f32::from(v) / 255.0
                        };
                    }
                    count += 1.0;
                }
            }
            let pixel = match usage {
                TextureUsage::Color => {
                    let [r, g, b] = [sum[0], sum[1], sum[2]]
                        .map(|v| to_srgb.sample(v / sum[3].max(f32::EPSILON)));
                    bytes.extend([r, g, b, (sum[3] / count * 255.0).round() as u8]);
                    continue;
                }
                TextureUsage::Normal => {
                    let n = Vec3::from_slice(&sum) * (2.0 / count) - Vec3::ONE;
                    let [r, g, b] =
                        (n.try_normalize().unwrap_or(Vec3::Z) * 0.5 + Vec3::splat(0.5)).to_array();
                    [r, g, b, sum[3] / count]
                }
                _ => sum.map(|v| v / count),
            };
            bytes.extend(pixel.map(|v| (v * 255.0).round() as u8));
        }
    }
}

/// `linear(v / 255)` for each 8-bit sample. The table holds the same values the per-sample
/// conversion computed, so mips are bit-identical, without a `powf` per channel of every source
/// pixel. On wasm `powf` is a software libm call: capping a menu's loose prop textures spent most
/// of a 150 s synchronous startup task in it, long enough that the page stopped answering.
static LINEAR: std::sync::LazyLock<[f32; 256]> =
    std::sync::LazyLock::new(|| std::array::from_fn(|i| linear(i as f32 / 255.0)));

/// `srgb(linear)` as a rounded 8-bit sample, without its `powf`.
struct SrgbTable {
    /// The smallest input that gives each sample above zero.
    smallest: [f32; 255],
    /// The sample each 4096th of the input range starts with.
    starts: [u8; 4097],
}

impl SrgbTable {
    fn new() -> Self {
        let smallest = std::array::from_fn(|i| {
            let (mut below, mut reaches) = (0, 1.0f32.to_bits());
            while reaches - below > 1 {
                let middle = below + (reaches - below) / 2;
                if srgb_sample(f32::from_bits(middle)) > i as u8 {
                    reaches = middle;
                } else {
                    below = middle;
                }
            }
            f32::from_bits(reaches)
        });
        let starts = std::array::from_fn(|i| {
            smallest.partition_point(|&smallest| smallest <= i as f32 / 4096.0) as u8
        });
        Self { smallest, starts }
    }

    fn sample(&self, linear: f32) -> u8 {
        let mut sample = self.starts[((linear * 4096.0) as usize).min(4096)];
        while sample < u8::MAX && self.smallest[usize::from(sample)] <= linear {
            sample += 1;
        }
        sample
    }
}

static SRGB: std::sync::LazyLock<SrgbTable> = std::sync::LazyLock::new(SrgbTable::new);

fn srgb_sample(linear: f32) -> u8 {
    (srgb(linear) * 255.0).round() as u8
}

fn linear(srgb: f32) -> f32 {
    if srgb <= 0.04045 {
        srgb / 12.92
    } else {
        ((srgb + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb(linear: f32) -> f32 {
    if linear <= 0.0031308 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

/// Validated mip metadata. Pack levels are stored smallest first for incremental delivery.
pub(crate) struct MipIndex {
    header: Header,
    levels: Vec<LevelIndex>,
    format: TextureFormat,
}

pub(crate) struct MipHeader {
    header: Header,
    format: TextureFormat,
    pub(crate) index_end: usize,
    pub(crate) dfd: Range<usize>,
}

impl MipHeader {
    pub(crate) fn from_bytes(bytes: &[u8], file_size: usize) -> Result<Self, Error> {
        let header = Header::from_bytes(bytes.first_chunk().ok_or("truncated KTX2 header")?)?;
        let format = parse_header(header)?;
        let dfd = dfd_range(header, file_size)?;
        let index_end = Header::LENGTH + header.level_count.max(1) as usize * LevelIndex::LENGTH;
        Ok(Self {
            header,
            format,
            index_end,
            dfd,
        })
    }

    pub(crate) fn read_index(&self, index: &[u8], file_size: usize) -> Result<MipIndex, Error> {
        let header = self.header;
        let format = self.format;
        let levels: Vec<_> = index
            .as_chunks::<{ LevelIndex::LENGTH }>()
            .0
            .iter()
            .map(LevelIndex::from_bytes)
            .collect();
        let mut previous = (self.dfd.end as u64)
            .max(u64::from(header.index.kvd_byte_offset) + u64::from(header.index.kvd_byte_length))
            .max(header.index.sgd_byte_offset + header.index.sgd_byte_length);
        for (level, entry) in levels.iter().enumerate().rev() {
            let width = (header.pixel_width >> level).max(1);
            let height = (header.pixel_height >> level).max(1);
            let expected = format.byte_len(width, height)? as u64;
            if entry.uncompressed_byte_length != expected
                || (header.supercompression_scheme.is_none() && entry.byte_length != expected)
            {
                return Err("KTX2 mip has an invalid decoded size".into());
            }
            if entry.byte_offset < previous || entry.byte_length == 0 {
                return Err("APAK KTX2 levels must be stored smallest first".into());
            }
            previous = entry
                .byte_offset
                .checked_add(entry.byte_length)
                .filter(|&end| end <= file_size as u64)
                .ok_or("invalid KTX2 mip offset")?;
        }
        Ok(MipIndex {
            header,
            levels,
            format,
        })
    }
}

impl MipIndex {
    pub(crate) fn from_prefix(bytes: &[u8], file_size: usize) -> Result<Option<Self>, Error> {
        if bytes.len() < Header::LENGTH {
            return Ok(None);
        }
        let header = MipHeader::from_bytes(bytes, file_size)?;
        let Some(dfd) = bytes.get(header.dfd.clone()) else {
            return Ok(None);
        };
        validate_dfd(dfd)?;
        Ok(Some(header.read_index(
            &bytes[Header::LENGTH..header.index_end],
            file_size,
        )?))
    }

    pub(crate) fn decoded_size(&self) -> Result<usize, Error> {
        decoded_size(self.header, self.format)
    }

    pub(crate) fn layout(&self) -> TextureLayout {
        TextureLayout {
            format: self.format,
            width: self.header.pixel_width,
            height: self.header.pixel_height,
            levels: self.levels.len() as u32,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.levels.len()
    }

    pub(crate) fn level_range(&self, level: usize) -> (Range<usize>, usize) {
        let entry = self.levels[level];
        let start = entry.byte_offset as usize;
        let end = start + entry.byte_length as usize;
        (start..end, entry.uncompressed_byte_length as usize)
    }

    pub(crate) fn is_supercompressed(&self) -> bool {
        self.header.supercompression_scheme.is_some()
    }

    pub(crate) fn read_level(&self, level: usize, bytes: &[u8]) -> Result<Mip, Error> {
        let entry = self.levels[level];
        decode_level(
            self.header,
            self.format,
            level as u32,
            entry.uncompressed_byte_length,
            bytes,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srgb_thresholds_match_powf() {
        let steps = (0..=400_000).map(|i| i as f32 / 400_000.0);
        let near_edges = (0..=u8::MAX).flat_map(|v| {
            let edge = linear((f32::from(v) + 0.5) / 255.0).to_bits();
            (edge - 40..edge + 40).map(f32::from_bits)
        });
        for value in steps.chain(near_edges) {
            assert_eq!(SRGB.sample(value), srgb_sample(value), "linear {value}");
        }
    }

    #[test]
    fn srgb_table_matches_powf_for_every_byte() {
        for v in 0..=u8::MAX {
            assert_eq!(
                LINEAR[usize::from(v)].to_bits(),
                linear(f32::from(v) / 255.0).to_bits(),
                "sample {v}"
            );
        }
    }

    /// Stands in for the external encoder: blocks of zeros in the layout asked for.
    struct Phone;

    impl BlockEncoder for Phone {
        fn format(&self, _: &Texture) -> TextureFormat {
            TextureFormat::Astc5x5Srgb
        }

        fn encode_level(&self, format: TextureFormat, mip: &Mip) -> Result<Vec<u8>, Error> {
            Ok(vec![0; format.byte_len(mip.width, mip.height)?])
        }

        fn reencode_compressed(&self, texture: &Texture) -> bool {
            !texture.format.is_astc()
        }
    }

    fn painted(width: u32, height: u32) -> Texture {
        Texture {
            name: "paint".into(),
            usage: TextureUsage::Color,
            format: TextureFormat::Rgba8Srgb,
            mips: vec![Mip {
                width,
                height,
                bytes: [200, 100, 50, 255].repeat((width * height) as usize),
            }],
        }
    }

    #[test]
    fn astc_levels_start_at_whole_blocks() {
        let layout = |texture: &Texture, max| {
            let ktx = encode_texture(texture, max, &Phone).unwrap();
            let ktx = Ktx2::new(&ktx).unwrap();
            let top = ktx.read_mip(0).unwrap();
            (ktx.format(), top.width, top.height, ktx.level_count())
        };
        let large = TextureFormat::Astc5x5Srgb;
        assert_eq!(layout(&painted(128, 64), 1024), (large, 125, 60, 7));
        assert_eq!(layout(&painted(256, 256), 128), (large, 125, 125, 7));
        // Too small to lose a texel.
        let small = TextureFormat::Astc4x4Srgb;
        assert_eq!(layout(&painted(32, 32), 1024), (small, 32, 32, 6));
        // A source with BC blocks is of no use to a phone without BC.
        let bc = encode_texture(&painted(128, 128), 128, &crate::TexturePacking::Bc7).unwrap();
        let bc = Texture::from_bytes("paint".into(), TextureUsage::Color, &bc).unwrap();
        assert_eq!(layout(&bc, 1024), (large, 125, 125, 7));
    }

    #[test]
    fn a_resize_keeps_flat_colour_and_the_place_of_an_edge() {
        let flat = painted(64, 64);
        let resized = resize(&flat.mips[0], TextureUsage::Color, [60, 60]).unwrap();
        assert!(
            (resized.bytes.as_chunks::<4>().0.iter()).all(|texel| {
                (texel.iter().zip([200, 100, 50, 255])).all(|(&a, b)| a.abs_diff(b) <= 1)
            }),
            "a flat colour changed"
        );
        let mut half = flat.mips[0].clone();
        for (i, texel) in half.bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *texel = if i % 64 < 32 {
                [0, 0, 0, 255]
            } else {
                [255; 4]
            };
        }
        let resized = resize(&half, TextureUsage::Data, [60, 60]).unwrap();
        let row = &resized.bytes.as_chunks::<4>().0[..60];
        assert!(row[..29].iter().all(|texel| texel[0] < 32), "{row:?}");
        assert!(row[31..].iter().all(|texel| texel[0] > 223), "{row:?}");
    }
}
