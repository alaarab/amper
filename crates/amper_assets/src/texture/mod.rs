//! Texture formats, mip generation and PNG and KTX2 decoding.
mod astc;
mod bc;
mod bc7;
mod ktx;
mod steps;

pub use bc::{BlockEncoder, RustBlockEncoder, TexturePacking};
pub use ktx::{Ktx2, encode_texture};
pub(crate) use ktx::{MipHeader, MipIndex, validate_dfd};
pub use steps::TextureDecoder;

use amper_client_core::Error;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
/// How to interpret texels when filtering and packing the texture.
pub enum TextureUsage {
    /// sRGB colour with linear alpha.
    Color,
    /// Tangent-space normals with X and Y in red and green.
    Normal,
    /// Linear channels such as packed material properties.
    Data,
    /// A single linear value in the red channel.
    Scalar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Texel or block layout and colour transfer function for GPU upload.
pub enum TextureFormat {
    /// Linear RGBA with eight bits per channel.
    Rgba8,
    /// Eight-bit sRGB channels with eight-bit linear alpha.
    Rgba8Srgb,
    /// BC1 blocks of opaque linear RGB.
    Bc1,
    /// BC1 blocks of opaque sRGB.
    Bc1Srgb,
    /// BC1 blocks of linear RGB with one-bit alpha.
    Bc1Alpha,
    /// BC1 blocks of sRGB with one-bit alpha.
    Bc1AlphaSrgb,
    /// BC3 blocks of linear RGB with interpolated alpha.
    Bc3,
    /// BC3 blocks of sRGB with interpolated linear alpha.
    Bc3Srgb,
    /// BC4 blocks of one unsigned normalized channel.
    Bc4,
    /// BC5 blocks of two unsigned normalized channels.
    Bc5,
    /// BC7 blocks of linear RGBA.
    Bc7,
    /// BC7 blocks of sRGB with linear alpha.
    Bc7Srgb,
    /// ASTC 4 × 4 blocks of linear RGBA.
    Astc4x4,
    /// ASTC 4 × 4 blocks of sRGB with linear alpha.
    Astc4x4Srgb,
    /// ASTC 5 × 5 blocks of linear RGBA.
    Astc5x5,
    /// ASTC 5 × 5 blocks of sRGB with linear alpha.
    Astc5x5Srgb,
}

/// What a graphics device takes of a texture. See [`Assets::set_texture_support`](crate::Assets::set_texture_support).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureSupport {
    /// Whether it takes the BC formats.
    pub bc: bool,
    /// Whether it takes the ASTC formats.
    pub astc: bool,
    /// The largest width and height of a texture, in texels.
    pub max_edge: u32,
}

impl TextureSupport {
    /// Returns whether a texture of this format needs no conversion.
    pub fn takes(self, format: TextureFormat) -> bool {
        !format.is_block_compressed() || if format.is_astc() { self.astc } else { self.bc }
    }

    /// The first level such a device uses. What it cannot take starts at the second.
    pub(crate) fn first_level(self, layout: TextureLayout) -> usize {
        let converts = !self.takes(layout.format) && layout.levels > 1;
        (u32::from(converts)..layout.levels)
            .find(|level| (layout.width.max(layout.height) >> level) <= self.max_edge)
            // None fits, which the upload reports.
            .unwrap_or(0) as usize
    }
}

/// Full texture dimensions and level count, available before its first streamed mip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureLayout {
    /// Upload format shared by all mip levels.
    pub format: TextureFormat,
    /// Full-resolution width in texels.
    pub width: u32,
    /// Full-resolution height in texels.
    pub height: u32,
    /// Total mip count including the full-resolution level.
    pub levels: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// A named texture whose mip dimensions survive the release of CPU pixels.
pub struct Texture {
    /// Asset name identifying this texture.
    pub name: String,
    /// How filtering and encoding interpret the channels.
    pub usage: TextureUsage,
    /// Storage format shared by all mips.
    pub format: TextureFormat,
    /// Levels in descending size order. Streamed levels may lack CPU pixels.
    pub mips: Vec<Mip>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// One resolution level in a texture.
pub struct Mip {
    /// Width in texels before any block padding.
    pub width: u32,
    /// Height in texels before any block padding.
    pub height: u32,
    /// Tightly packed texel or block rows, empty when pixels have been streamed out or released.
    pub bytes: Vec<u8>,
}

impl Mip {
    fn validate_rgba(&self) -> Result<(), Error> {
        // The game may have made this one, or let go of its pixels.
        let pixels = u64::from(self.width) * u64::from(self.height);
        if pixels == 0 || pixels.checked_mul(4) != Some(self.bytes.len() as u64) {
            return Err(format!(
                "a level of {} by {} pixels has {} bytes",
                self.width,
                self.height,
                self.bytes.len()
            )
            .into());
        }
        Ok(())
    }
}

impl Texture {
    /// Heap payload reserved for the texture's name, mip descriptors and CPU pixels.
    pub fn heap_bytes(&self) -> usize {
        self.name.capacity()
            + amper_client_core::vec_bytes(&self.mips)
            + self
                .mips
                .iter()
                .map(|mip| mip.bytes.capacity())
                .sum::<usize>()
    }

    /// Decodes a PNG or KTX2 texture, requiring sRGB KTX2 data exactly for colour usage.
    ///
    /// # Errors
    /// Returns an error for invalid or unsupported input, a transfer mismatch or more than 256 MiB of decoded data.
    pub fn from_bytes(name: String, usage: TextureUsage, bytes: &[u8]) -> Result<Self, Error> {
        amper_client_core::heap_scope!(Assets);
        let mut remaining = crate::pack::MAX_DECODED_SIZE;
        Self::from_bytes_with_budget(name, usage, bytes, &mut remaining)
    }

    pub(crate) fn from_bytes_with_budget(
        name: String,
        usage: TextureUsage,
        bytes: &[u8],
        remaining: &mut usize,
    ) -> Result<Self, Error> {
        let texture = if bytes.starts_with(&ktx2::MAGIC) {
            let ktx = Ktx2::new(bytes)?;
            if ktx.decoded_size()? > *remaining {
                return Err("KTX2 exceeds the decoded size limit".into());
            }
            if ktx.format().is_srgb() != (usage == TextureUsage::Color) {
                return Err(
                    format!("{name}: KTX2 transfer function disagrees with its usage").into(),
                );
            }
            ktx.decode(name, usage)?
        } else {
            Self::decode_png(name, usage, bytes, *remaining)?
        };
        *remaining -= texture
            .mips
            .iter()
            .map(|mip| mip.bytes.len())
            .sum::<usize>();
        Ok(texture)
    }

    /// Decodes a PNG into one RGBA8 level, marking colour textures as sRGB.
    ///
    /// # Errors
    /// Returns an error for invalid PNG data, dimensions outside 1 to 8192 texels or an unexpected decoded size.
    pub fn from_png(name: String, usage: TextureUsage, bytes: &[u8]) -> Result<Self, Error> {
        amper_client_core::heap_scope!(Assets);
        Self::decode_png(name, usage, bytes, crate::pack::MAX_DECODED_SIZE)
    }

    fn decode_png(
        name: String,
        usage: TextureUsage,
        bytes: &[u8],
        budget: usize,
    ) -> Result<Self, Error> {
        let (mut reader, decoded) = png_reader(std::io::Cursor::new(bytes), budget)?;
        let (width, height) = reader.info().size();
        let mut bytes = vec![0; reader.output_buffer_size().ok_or("PNG is too large")?];
        let info = reader.next_frame(&mut bytes)?;
        bytes.truncate(info.buffer_size());
        if info.color_type != png::ColorType::Rgba {
            let mut rgba = Vec::with_capacity(decoded);
            push_rgba(&mut rgba, info.color_type, &bytes)?;
            bytes = rgba;
        }
        if bytes.len() != decoded {
            return Err("unexpected decoded PNG size".into());
        }
        Ok(Self {
            name,
            usage,
            format: rgba8(usage),
            mips: vec![Mip {
                width,
                height,
                bytes,
            }],
        })
    }

    /// Builds missing smaller levels for an uncompressed image.
    /// Leaves a texture with missing source pixels unchanged. Use
    /// [Self::try_generate_mips] to handle that error.
    pub fn generate_mips(&mut self) {
        let _ = self.try_generate_mips();
    }

    /// Builds missing smaller levels for an uncompressed image.
    ///
    /// # Errors
    /// Returns an error if a level needed for downsampling lacks complete RGBA pixels.
    pub fn try_generate_mips(&mut self) -> Result<(), Error> {
        amper_client_core::heap_scope!(Assets);
        if self.format.is_block_compressed() {
            return Ok(());
        }
        while let Some(mip) = self
            .mips
            .last()
            .filter(|mip| mip.width > 1 || mip.height > 1)
        {
            self.mips.push(ktx::downsample(mip, self.usage)?);
        }
        Ok(())
    }

    /// Limits the top level, keeping authored smaller levels when present.
    pub fn cap_size(&mut self, max: u32) -> Result<(), Error> {
        amper_client_core::heap_scope!(Assets);
        if max == 0 {
            return Err("texture cap must be positive".into());
        }
        if let Some(level) = self
            .mips
            .iter()
            .position(|mip| mip.width.max(mip.height) <= max)
        {
            self.mips.drain(..level);
        } else if self.format.is_block_compressed() {
            return Err(format!("{} has no mip within the requested cap", self.name).into());
        } else {
            let source = self.mips.last().ok_or("texture has no mips")?;
            let mut mip = ktx::downsample(source, self.usage)?;
            while mip.width.max(mip.height) > max {
                mip = ktx::downsample(&mip, self.usage)?;
            }
            self.mips.clear();
            self.mips.push(mip);
        }
        Ok(())
    }

    /// Reads one mip as RGBA for CPU consumers such as channel packing.
    pub fn rgba8_mip(&self, level: usize) -> Result<std::borrow::Cow<'_, Mip>, Error> {
        amper_client_core::heap_scope!(Assets);
        let mip = self.mips.get(level).ok_or("texture mip does not exist")?;
        if self.format.is_block_compressed() {
            Ok(std::borrow::Cow::Owned(bc::decode(
                self.format,
                self.usage,
                mip,
            )?))
        } else {
            Ok(std::borrow::Cow::Borrowed(mip))
        }
    }

    /// Decodes every authored mip without dropping the top level.
    pub fn to_rgba8_full(&self) -> Result<Self, Error> {
        amper_client_core::heap_scope!(TextureStream);
        if !self.format.is_block_compressed() {
            return Ok(self.clone());
        }
        let mips = self
            .mips
            .iter()
            .map(|mip| bc::decode(self.format, self.usage, mip))
            .collect::<Result<_, _>>()?;
        Ok(self.decoded(mips))
    }

    /// This texture with uncompressed mips in its own colour space.
    fn decoded(&self, mips: Vec<Mip>) -> Self {
        Self {
            name: self.name.clone(),
            usage: self.usage,
            format: if self.format.is_srgb() {
                TextureFormat::Rgba8Srgb
            } else {
                TextureFormat::Rgba8
            },
            mips,
        }
    }

    /// CPU fallback for adapters that lack the texture's block format. Prefer the authored half-resolution mip.
    pub fn to_rgba8_half(&self) -> Result<Self, Error> {
        amper_client_core::heap_scope!(TextureStream);
        let base = self.mips.first().ok_or("texture has no mips")?;
        if !self.format.is_block_compressed() {
            return Ok(self.clone());
        }
        let mut mips = self
            .mips
            .iter()
            .skip(usize::from(self.mips.len() > 1))
            .map(|mip| bc::decode(self.format, self.usage, mip))
            .collect::<Result<Vec<_>, _>>()?;
        if self.mips.len() == 1 && (base.width > 1 || base.height > 1) {
            mips[0] = ktx::downsample(&mips[0], self.usage)?;
        }
        Ok(self.decoded(mips))
    }
}

impl Texture {
    /// Every so many pixels of the first level, at most 32 by 32. `None` for a compressed texture
    /// and for one without pixels.
    pub(crate) fn samples(&self) -> Option<Self> {
        const SIDE: u32 = 32;
        let top = self.mips.first()?;
        if self.format.is_block_compressed() || top.validate_rgba().is_err() {
            return None;
        }
        let (width, height) = (top.width.min(SIDE), top.height.min(SIDE));
        let middle = |i: u32, of: u32, from: u32| {
            ((2 * u64::from(i) + 1) * u64::from(from) / (2 * u64::from(of))) as usize
        };
        let mut bytes = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            let row = middle(y, height, top.height) * top.width as usize;
            for x in 0..width {
                let at = (row + middle(x, width, top.width)) * 4;
                bytes.extend_from_slice(&top.bytes[at..at + 4]);
            }
        }
        Some(Self {
            name: String::new(),
            usage: self.usage,
            format: self.format,
            mips: vec![Mip {
                width,
                height,
                bytes,
            }],
        })
    }
}

/// The format decoded pixels of `usage` have.
fn rgba8(usage: TextureUsage) -> TextureFormat {
    if usage == TextureUsage::Color {
        TextureFormat::Rgba8Srgb
    } else {
        TextureFormat::Rgba8
    }
}

/// A PNG up to its first row, and the size of its pixels as RGBA8, which `budget` bounds.
fn png_reader<R: std::io::BufRead + std::io::Seek>(
    input: R,
    budget: usize,
) -> Result<(png::Reader<R>, usize), Error> {
    let mut decoder = png::Decoder::new(input);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let reader = decoder.read_info()?;
    let (width, height) = reader.info().size();
    let decoded = TextureFormat::Rgba8.byte_len(width, height)?;
    if decoded > budget {
        return Err("PNG exceeds the decoded size limit".into());
    }
    Ok((reader, decoded))
}

/// Appends decoded PNG pixels of `color` to `out` as RGBA8.
fn push_rgba(out: &mut Vec<u8>, color: png::ColorType, pixels: &[u8]) -> Result<(), Error> {
    match color {
        png::ColorType::Rgba => out.extend_from_slice(pixels),
        png::ColorType::Rgb => out.extend(
            pixels
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|c| [c[0], c[1], c[2], 255]),
        ),
        png::ColorType::GrayscaleAlpha => out.extend(
            pixels
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|c| [c[0], c[0], c[0], c[1]]),
        ),
        png::ColorType::Grayscale => out.extend(pixels.iter().flat_map(|&v| [v, v, v, 255])),
        png::ColorType::Indexed => return Err("PNG palette was not expanded".into()),
    }
    Ok(())
}

impl TextureFormat {
    /// Returns whether the colour channels use the sRGB transfer function.
    pub fn is_srgb(self) -> bool {
        matches!(
            self,
            Self::Rgba8Srgb
                | Self::Bc1Srgb
                | Self::Bc1AlphaSrgb
                | Self::Bc3Srgb
                | Self::Bc7Srgb
                | Self::Astc4x4Srgb
                | Self::Astc5x5Srgb
        )
    }

    /// Returns whether the format stores texels in compressed blocks.
    pub fn is_block_compressed(self) -> bool {
        self.block_edge() > 1
    }

    /// Returns whether the format is one of the ASTC formats.
    pub fn is_astc(self) -> bool {
        matches!(
            self,
            Self::Astc4x4 | Self::Astc4x4Srgb | Self::Astc5x5 | Self::Astc5x5Srgb
        )
    }

    /// Returns the texels along one side of a block, which is 1 for uncompressed formats.
    pub fn block_edge(self) -> u32 {
        match self {
            Self::Rgba8 | Self::Rgba8Srgb => 1,
            Self::Astc5x5 | Self::Astc5x5Srgb => 5,
            _ => 4,
        }
    }

    fn block_size(self) -> usize {
        match self {
            Self::Rgba8 | Self::Rgba8Srgb => 4,
            Self::Bc1 | Self::Bc1Srgb | Self::Bc1Alpha | Self::Bc1AlphaSrgb | Self::Bc4 => 8,
            _ => 16,
        }
    }

    /// Returns the packed byte count for a mip, rounding partial blocks up to whole blocks.
    ///
    /// # Errors
    /// Returns an error if either dimension is outside 1 to 8192 texels inclusive.
    pub fn byte_len(self, width: u32, height: u32) -> Result<usize, Error> {
        if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) {
            return Err("invalid or oversized texture dimensions".into());
        }
        let block = self.block_edge();
        Ok(width.div_ceil(block) as usize * height.div_ceil(block) as usize * self.block_size())
    }
}
