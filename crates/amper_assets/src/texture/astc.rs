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

/// Decodes a mip whose byte count the caller has checked.
pub(super) fn decode(format: TextureFormat, usage: TextureUsage, mip: &Mip) -> Result<Mip, Error> {
    let [width, height] = [mip.width as usize, mip.height as usize];
    let edge = format.block_edge() as usize;
    let mut texels = vec![0; width * height];
    texture2ddecoder::decode_astc(&mip.bytes, width, height, edge, edge, &mut texels)?;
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
