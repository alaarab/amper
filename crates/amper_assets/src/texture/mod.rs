//! Texture formats, mip generation and PNG and KTX2 decoding.
mod bc;
mod bc7;
mod ktx;

pub use bc::{BlockEncoder, RustBlockEncoder, TexturePacking};
pub use ktx::{Ktx2, encode_texture};
pub(crate) use ktx::{MipHeader, MipIndex, validate_dfd};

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
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info()?;
        let (width, height) = (reader.info().width, reader.info().height);
        let decoded = TextureFormat::Rgba8.byte_len(width, height)?;
        if decoded > budget {
            return Err("PNG exceeds the decoded size limit".into());
        }
        let mut bytes = vec![0; reader.output_buffer_size().ok_or("PNG is too large")?];
        let info = reader.next_frame(&mut bytes)?;
        bytes.truncate(info.buffer_size());
        let bytes = match info.color_type {
            png::ColorType::Rgba => bytes,
            png::ColorType::Rgb => bytes
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|c| [c[0], c[1], c[2], 255])
                .collect(),
            png::ColorType::GrayscaleAlpha => bytes
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|c| [c[0], c[0], c[0], c[1]])
                .collect(),
            png::ColorType::Grayscale => bytes.into_iter().flat_map(|v| [v, v, v, 255]).collect(),
            png::ColorType::Indexed => return Err("PNG palette was not expanded".into()),
        };
        if bytes.len() != decoded {
            return Err("unexpected decoded PNG size".into());
        }
        let format = if usage == TextureUsage::Color {
            TextureFormat::Rgba8Srgb
        } else {
            TextureFormat::Rgba8
        };
        Ok(Self {
            name,
            usage,
            format,
            mips: vec![Mip {
                width,
                height,
                bytes,
            }],
        })
    }

    /// Builds missing smaller levels for an uncompressed image.
    pub fn generate_mips(&mut self) {
        amper_client_core::heap_scope!(Assets);
        if self.format.is_block_compressed() {
            return;
        }
        while let Some(mip) = self
            .mips
            .last()
            .filter(|mip| mip.width > 1 || mip.height > 1)
        {
            self.mips.push(ktx::downsample(mip, self.usage));
        }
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
            let mut mip = self.mips.pop().ok_or("texture has no mips")?;
            while mip.width.max(mip.height) > max {
                mip = ktx::downsample(&mip, self.usage);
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
        let format = if self.format.is_srgb() {
            TextureFormat::Rgba8Srgb
        } else {
            TextureFormat::Rgba8
        };
        Ok(Self {
            name: self.name.clone(),
            usage: self.usage,
            format,
            mips,
        })
    }

    /// CPU fallback for adapters that lack BC support. Prefer the authored half-resolution mip.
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
            mips[0] = ktx::downsample(&mips[0], self.usage);
        }
        let format = if self.format.is_srgb() {
            TextureFormat::Rgba8Srgb
        } else {
            TextureFormat::Rgba8
        };
        Ok(Self {
            name: self.name.clone(),
            usage: self.usage,
            format,
            mips,
        })
    }
}

impl TextureFormat {
    /// Returns whether the colour channels use the sRGB transfer function.
    pub fn is_srgb(self) -> bool {
        matches!(
            self,
            Self::Rgba8Srgb | Self::Bc1Srgb | Self::Bc1AlphaSrgb | Self::Bc3Srgb | Self::Bc7Srgb
        )
    }

    /// Returns whether the format stores texels in compressed 4 × 4 blocks.
    pub fn is_block_compressed(self) -> bool {
        !matches!(self, Self::Rgba8 | Self::Rgba8Srgb)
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
        let block = if self.is_block_compressed() { 4 } else { 1 };
        Ok(width.div_ceil(block) as usize * height.div_ceil(block) as usize * self.block_size())
    }
}
