//! ASTC block sizes and the CPU decoder for devices without ASTC. The encoder is a separate
//! program that only the pack tool calls.
use amper_client_core::Error;

use super::{Mip, TextureFormat, TextureUsage, bc::normal_z};

/// Shorter textures keep their size and use 4 × 4 blocks.
const LARGE: u32 = 64;

/// The ASTC format a top level of this size is stored in.
pub(super) fn for_size(format: TextureFormat, width: u32, height: u32) -> TextureFormat {
    match format {
        TextureFormat::Astc5x5 if width.min(height) < LARGE => TextureFormat::Astc4x4,
        TextureFormat::Astc5x5Srgb if width.min(height) < LARGE => TextureFormat::Astc4x4Srgb,
        _ => format,
    }
}

/// The size of the top level in whole blocks, which WebGPU asks for. Small textures keep theirs.
/// A device then decodes the ones that do not fit, as it does with BC.
pub(super) fn whole_blocks(format: TextureFormat, width: u32, height: u32) -> [u32; 2] {
    let edge = format.block_edge();
    [width, height].map(|side| {
        if side < LARGE {
            side
        } else {
            side / edge * edge
        }
    })
}

/// The texels to encode. As with BC5 and BC4, a normal keeps X and Y and a scalar keeps red, so
/// the blocks spend their bits on the channels a shader reads.
pub(super) fn stored_channels(mip: &Mip, usage: TextureUsage) -> std::borrow::Cow<'_, Mip> {
    let kept = match usage {
        TextureUsage::Normal => 2,
        TextureUsage::Scalar => 1,
        _ => return std::borrow::Cow::Borrowed(mip),
    };
    let mut mip = mip.clone();
    for pixel in mip.bytes.as_chunks_mut::<4>().0 {
        pixel[kept..3].fill(0);
        pixel[3] = 255;
    }
    std::borrow::Cow::Owned(mip)
}

/// A block of one colour, the magenta the format asks for where a block has no meaning.
const ERROR: [u8; 16] = [
    0xFC, 0xFD, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF,
];

/// Whether the parts of a block fit its 128 bits. The decoder takes that for granted and goes
/// out of bounds when they do not. The names are those of the ASTC specification.
fn is_legal(block: &[u8; 16], edge: usize) -> bool {
    let bits = u128::from_le_bytes(*block);
    let field = |at: u32, count: u32| (bits >> at) as usize & ((1 << count) - 1);
    // One colour for the whole block, or a reserved mode. The decoder handles both.
    if field(0, 9) == 0x1FC || field(0, 4) == 0 || (field(0, 2) == 0 && field(6, 3) == 7) {
        return true;
    }
    let (a, b) = (field(5, 2), field(7, 2));
    let (mut dual_plane, mut high_precision) = (field(10, 1) == 1, field(9, 1));
    let (range, [width, height]) = if field(0, 2) != 0 {
        let size = match field(2, 2) {
            0 => [b + 4, a + 2],
            1 => [b + 8, a + 2],
            2 => [a + 2, b + 8],
            _ if field(8, 1) == 0 => [a + 2, (b & 1) + 6],
            _ => [(b & 1) + 2, a + 2],
        };
        (field(0, 2) * 2 + field(4, 1), size)
    } else {
        let size = match b {
            0 => [12, a + 2],
            1 => [a + 2, 12],
            2 => {
                (dual_plane, high_precision) = (false, 0);
                [a + 6, field(9, 2) + 6]
            }
            _ => [[6, 10], [10, 6]][a & 1],
        };
        (field(2, 2) * 2 + field(4, 1), size)
    };
    let weights = width * height * (1 + usize::from(dual_plane));
    // Whole bits of a weight, then the bits that a group of trits or quints adds.
    let (whole, extra) = match (high_precision, range) {
        (0, 2) => (1, 0),
        (0, 3) => (0, (weights * 8).div_ceil(5)),
        (0, 4) => (2, 0),
        (0, 5) => (0, (weights * 7).div_ceil(3)),
        (0, 6) => (1, (weights * 8).div_ceil(5)),
        (0, 7) => (3, 0),
        (1, 2) => (1, (weights * 7).div_ceil(3)),
        (1, 3) => (2, (weights * 8).div_ceil(5)),
        (1, 4) => (4, 0),
        (1, 5) => (2, (weights * 7).div_ceil(3)),
        (1, 6) => (3, (weights * 8).div_ceil(5)),
        (1, 7) => (5, 0),
        _ => return false,
    };
    let weight_bits = weights * whole + extra;
    let partitions = field(11, 2) + 1;
    if width > edge
        || height > edge
        || weights > 64
        || !(24..=96).contains(&weight_bits)
        || (dual_plane && partitions == 4)
    {
        return false;
    }
    // The endpoints: two values for each class of colour mode above its number.
    let (mut config_bits, values) = if partitions == 1 {
        (17, field(15, 2) * 2 + 2)
    } else {
        match field(23, 2) {
            0 => (29, (field(27, 2) * 2 + 2) * partitions),
            base => {
                let classes: usize = (0..partitions as u32)
                    .map(|i| base - 1 + field(25 + i, 1))
                    .sum();
                (25 + 3 * partitions, classes * 2 + 2 * partitions)
            }
        }
    };
    config_bits += 2 * usize::from(dual_plane);
    let left = 128_usize.saturating_sub(config_bits + weight_bits);
    values <= 18 && left >= (values * 13).div_ceil(5)
}

/// Decodes a mip whose byte count the caller has checked.
pub(super) fn decode(format: TextureFormat, usage: TextureUsage, mip: &Mip) -> Result<Mip, Error> {
    let [width, height] = [mip.width as usize, mip.height as usize];
    let edge = format.block_edge() as usize;
    let mut texels = vec![0; width * height];
    let mut blocks = mip.bytes.clone();
    for block in blocks.as_chunks_mut::<16>().0 {
        if !is_legal(block, edge) {
            *block = ERROR;
        }
    }
    texture2ddecoder::decode_astc(&blocks, width, height, edge, edge, &mut texels)?;
    let bytes = (texels.into_iter())
        .flat_map(|texel: u32| {
            let [b, g, r, a] = texel.to_le_bytes();
            match usage {
                TextureUsage::Normal => [r, g, normal_z(r, g), 255],
                TextureUsage::Scalar => [r, 0, 0, 255],
                _ => [r, g, b, a],
            }
        })
        .collect();
    Ok(Mip {
        width: mip.width,
        height: mip.height,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mip(edge: u32, hex: &str) -> Mip {
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        Mip {
            width: edge,
            height: edge,
            bytes,
        }
    }

    /// Blocks written by astcenc 5.7.1, and texels its own decoder gives for them.
    #[test]
    fn decodes_what_the_reference_encoder_wrote() {
        let five = mip(
            10,
            "fd51490b3833340f08c0b5a223974ac97eb148d01dee9417ce3211ae10e91705\
             fd5149106eb7120e9110cefd14974ac9fd5149107f571b1f1119df7d1f974ac9",
        );
        let four = mip(
            8,
            "42044135004d08447f3b5d196e2a4c084204f70200cd48447f3b5d196e2a4c08\
             42044135fb0008447f3b5d196e2a4c084204f702fb8048447f3b5d196e2a4c08",
        );
        let cases = [
            (
                TextureFormat::Astc5x5,
                five,
                vec![
                    (0, 0, [0, 0, 0]),
                    (4, 0, [107, 0, 54]),
                    (5, 2, [145, 59, 110]),
                    (9, 0, [238, 0, 119]),
                    (0, 9, [0, 238, 119]),
                    (3, 4, [80, 94, 94]),
                    (9, 9, [255, 238, 255]),
                ],
            ),
            (
                TextureFormat::Astc4x4,
                four,
                vec![
                    (0, 0, [0, 0, 64]),
                    (4, 0, [147, 0, 191]),
                    (5, 2, [183, 74, 191]),
                    (7, 0, [255, 0, 191]),
                    (0, 7, [0, 255, 64]),
                    (3, 4, [110, 147, 64]),
                    (7, 7, [255, 255, 191]),
                ],
            ),
        ];
        for (format, source, texels) in cases {
            let decoded = decode(format, TextureUsage::Data, &source).unwrap();
            for (x, y, expected) in texels {
                let at = (y * source.width as usize + x) * 4;
                let texel = &decoded.bytes[at..at + 4];
                assert!(
                    texel[..3]
                        .iter()
                        .zip(expected)
                        .all(|(&a, b)| a.abs_diff(b) <= 1)
                        && texel[3] == 255,
                    "{format:?} at {x},{y}: {texel:?} instead of {expected:?}"
                );
            }
        }
    }

    /// A damaged pack must not take the game down.
    #[test]
    fn damaged_blocks_decode_without_a_panic() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let bytes: Vec<u8> = (0..4096 * 16)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect();
        for format in [TextureFormat::Astc4x4, TextureFormat::Astc5x5] {
            let edge = 64 * format.block_edge();
            let mip = Mip {
                width: edge,
                height: edge,
                bytes: bytes.clone(),
            };
            let decoded = decode(format, TextureUsage::Data, &mip).unwrap();
            assert_eq!(decoded.bytes.len(), (edge * edge * 4) as usize);
        }
    }
}
