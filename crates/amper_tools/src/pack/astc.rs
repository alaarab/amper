//! ASTC textures for phones, encoded by Arm's `astcenc` (Apache-2.0). It runs as a program of its
//! own and only here: no game links or ships it.
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use amper_assets::{BlockEncoder, Mip, Texture, TextureFormat, TexturePacking, TextureUsage};
use amper_client_core::Error;

/// Names the encoder has in Arm's releases and in package managers. All give the same blocks.
const PROGRAMS: [&str; 6] = [
    "astcenc",
    "astcenc-native",
    "astcenc-avx2",
    "astcenc-sse4.1",
    "astcenc-sse2",
    "astcenc-neon",
];

/// What `--color-encoding` selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColorEncoding {
    /// One of the built-in encoders.
    BuiltIn(TexturePacking),
    /// ASTC 5 × 5 blocks, with 4 × 4 for normal maps.
    Astc,
    /// ASTC 4 × 4 blocks for every texture, where 5 × 5 shows.
    Astc4x4,
}

impl ColorEncoding {
    /// The values `--color-encoding` and `pack.color_encoding` take.
    pub const NAMES: &str = "bc7, legacy, rgba8, astc or astc4x4";

    /// # Errors
    ///
    /// Rejects a name outside [`Self::NAMES`].
    pub fn from_name(name: &str) -> Result<Self, Error> {
        Ok(match name {
            "bc7" => Self::BuiltIn(TexturePacking::Bc7),
            "legacy" => Self::BuiltIn(TexturePacking::LegacyBc),
            "rgba8" => Self::BuiltIn(TexturePacking::UncompressedColor),
            "astc" => Self::Astc,
            "astc4x4" => Self::Astc4x4,
            _ => {
                return Err(format!("unknown color encoding (expected {})", Self::NAMES).into());
            }
        })
    }

    /// The encoder for this machine. ASTC without `astcenc` falls back to BC7 with a warning.
    pub fn encoder(self) -> Encoder {
        let small = match self {
            Self::BuiltIn(packing) => return Encoder::BuiltIn(packing),
            Self::Astc => false,
            Self::Astc4x4 => true,
        };
        let named = std::env::var_os("AMPER_ASTCENC").map(PathBuf::from);
        let program = match named {
            Some(program) => Some(program).filter(|program| answers(program)),
            None => PROGRAMS.map(PathBuf::from).into_iter().find(|p| answers(p)),
        };
        let Some(program) = program else {
            eprintln!(
                "warning: astcenc not found, so textures are packed as BC7. Phones without BC \
                 show them at half resolution. Put Arm's astcenc on PATH or name it in \
                 AMPER_ASTCENC."
            );
            return Encoder::BuiltIn(TexturePacking::Bc7);
        };
        Encoder::Astc { program, small }
    }
}

/// The texture encoder of one pack run.
pub(crate) enum Encoder {
    BuiltIn(TexturePacking),
    Astc {
        program: PathBuf,
        /// 4 × 4 blocks for every texture.
        small: bool,
    },
}

impl BlockEncoder for Encoder {
    fn format(&self, texture: &Texture) -> TextureFormat {
        let small = match self {
            Self::BuiltIn(packing) => return packing.format(texture),
            Self::Astc { small, .. } => *small,
        };
        match (texture.usage, small) {
            (TextureUsage::Color, false) => TextureFormat::Astc5x5Srgb,
            (TextureUsage::Color, true) => TextureFormat::Astc4x4Srgb,
            // 5 × 5 bends normals further than BC5 does, 4 × 4 less.
            (TextureUsage::Normal, _) | (_, true) => TextureFormat::Astc4x4,
            (TextureUsage::Data | TextureUsage::Scalar, false) => TextureFormat::Astc5x5,
        }
    }

    fn encode_level(&self, format: TextureFormat, mip: &Mip) -> Result<Vec<u8>, Error> {
        match self {
            Self::BuiltIn(packing) => packing.encode_level(format, mip),
            Self::Astc { program, .. } => encode(program, format, mip),
        }
    }

    fn reencode_compressed(&self, texture: &Texture) -> bool {
        match self {
            Self::BuiltIn(packing) => packing.reencode_compressed(texture),
            Self::Astc { small, .. } => {
                !texture.format.is_astc() || (*small && texture.format.block_edge() > 4)
            }
        }
    }
}

fn answers(program: &Path) -> bool {
    Command::new(program)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn encode(program: &Path, format: TextureFormat, mip: &Mip) -> Result<Vec<u8>, Error> {
    let folder = tempfile::tempdir()?;
    let [input, output] = ["mip.tga", "mip.astc"].map(|name| folder.path().join(name));
    fs::write(&input, tga(mip)?)?;
    let mode = if format.is_srgb() { "-cs" } else { "-cl" };
    let edge = format.block_edge();
    let block = format!("{edge}x{edge}");
    let result = Command::new(program)
        .args([OsStr::new(mode), input.as_os_str(), output.as_os_str()])
        .args([block.as_str(), "-thorough", "-silent"])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("{}: {error}", program.display()))?;
    if !result.status.success() {
        return Err(format!(
            "{} failed ({}): {}",
            program.display(),
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        )
        .into());
    }
    blocks(&fs::read(&output)?, format, mip)
}

/// The mip as an uncompressed TGA file. The PNG reader of the macOS `astcenc` 5.7.1 refuses files
/// that the Linux one takes.
fn tga(mip: &Mip) -> Result<Vec<u8>, Error> {
    let mut file = vec![0; 12];
    file[2] = 2; // Uncompressed colour.
    for side in [mip.width, mip.height] {
        file.extend(u16::try_from(side)?.to_le_bytes());
    }
    // 32 bits a texel, 8 of them alpha, and the top row first.
    file.extend([32, 0x28]);
    let texels = mip.bytes.as_chunks::<4>().0;
    file.extend(texels.iter().flat_map(|&[r, g, b, a]| [b, g, r, a]));
    Ok(file)
}

/// The blocks of an `.astc` file, once its header agrees with what was asked for.
fn blocks(file: &[u8], format: TextureFormat, mip: &Mip) -> Result<Vec<u8>, Error> {
    let edge = format.block_edge() as u8;
    let size = |side: u32| {
        let [a, b, c, _] = side.to_le_bytes();
        [a, b, c]
    };
    let mut header = vec![0x13, 0xAB, 0xA1, 0x5C, edge, edge, 1];
    header.extend([mip.width, mip.height, 1].map(size).as_flattened());
    match file.strip_prefix(header.as_slice()) {
        Some(blocks) if blocks.len() == format.byte_len(mip.width, mip.height)? => {
            Ok(blocks.to_vec())
        }
        _ => Err("astcenc wrote a file of another size or block".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texture(usage: TextureUsage) -> Texture {
        let color = usage == TextureUsage::Color;
        Texture {
            name: "map".into(),
            usage,
            format: if color {
                TextureFormat::Rgba8Srgb
            } else {
                TextureFormat::Rgba8
            },
            mips: vec![Mip {
                width: 1,
                height: 1,
                bytes: vec![255; 4],
            }],
        }
    }

    #[test]
    fn normal_maps_keep_the_small_blocks() {
        let formats = |small| {
            let encoder = Encoder::Astc {
                program: PathBuf::new(),
                small,
            };
            [
                TextureUsage::Color,
                TextureUsage::Normal,
                TextureUsage::Data,
            ]
            .map(|usage| encoder.format(&texture(usage)))
        };
        use TextureFormat::{Astc4x4, Astc4x4Srgb, Astc5x5, Astc5x5Srgb};
        assert_eq!(formats(false), [Astc5x5Srgb, Astc4x4, Astc5x5]);
        assert_eq!(formats(true), [Astc4x4Srgb, Astc4x4, Astc4x4]);
    }

    #[test]
    fn a_pack_with_large_blocks_is_repacked_only_for_small_ones() {
        let mut packed = texture(TextureUsage::Color);
        let again = |texture: &Texture| {
            [false, true].map(|small| {
                let program = PathBuf::new();
                Encoder::Astc { program, small }.reencode_compressed(texture)
            })
        };
        packed.format = TextureFormat::Astc5x5Srgb;
        assert_eq!(again(&packed), [false, true]);
        packed.format = TextureFormat::Astc4x4Srgb;
        assert_eq!(again(&packed), [false, false]);
        packed.format = TextureFormat::Bc7Srgb;
        assert_eq!(again(&packed), [true, true]);
    }

    #[test]
    fn only_blocks_of_the_requested_layout_are_taken() {
        let mip = Mip {
            width: 10,
            height: 5,
            bytes: Vec::new(),
        };
        let mut file = vec![0x13, 0xAB, 0xA1, 0x5C, 5, 5, 1, 10, 0, 0, 5, 0, 0, 1, 0, 0];
        file.extend(0..32);
        let taken = blocks(&file, TextureFormat::Astc5x5, &mip).unwrap();
        assert_eq!(taken, (0..32).collect::<Vec<u8>>());
        assert!(blocks(&file, TextureFormat::Astc4x4, &mip).is_err());
        assert!(blocks(&file[..47], TextureFormat::Astc5x5, &mip).is_err());
    }

    #[test]
    fn the_encoder_gets_the_top_row_first_in_blue_green_red_alpha() {
        let mip = Mip {
            width: 1,
            height: 2,
            bytes: vec![1, 2, 3, 4, 5, 6, 7, 8],
        };
        let file = tga(&mip).unwrap();
        assert_eq!(file[..12], [0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(file[12..18], [1, 0, 2, 0, 32, 0x28]);
        assert_eq!(file[18..], [3, 2, 1, 4, 7, 6, 5, 8]);
    }
}
