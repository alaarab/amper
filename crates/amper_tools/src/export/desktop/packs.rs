//! Rebuild only the independent zstd frames in an engine pack. Keep the
//! original model serialization, version, texture descriptors and mip order.
use std::io::{self, Error};

fn invalid() -> Error {
    Error::other("unsupported pack layout")
}
fn field<const N: usize>(bytes: &[u8], offset: usize) -> io::Result<[u8; N]> {
    bytes
        .get(offset..)
        .and_then(|s| s.first_chunk())
        .copied()
        .ok_or_else(invalid)
}
fn length(bytes: &[u8], offset: usize) -> io::Result<usize> {
    Ok(u32::from_le_bytes(field(bytes, offset)?) as usize)
}
/// The level of the desktop export's second pass.
const EXPORT_LEVEL: i32 = 10;
/// The level of `amper pack --dense`: slow to write, for files many players download.
const DENSE_LEVEL: i32 = 19;

fn frame(input: &[u8], size: usize, level: i32) -> io::Result<Vec<u8>> {
    if size > 256 * 1024 * 1024 {
        return Err(invalid());
    }
    let plain = zstd::bulk::decompress(input, size)?;
    if plain.len() != size {
        return Err(invalid());
    }
    // Match the engine writer's 128 KiB history. Never enlarge a smaller
    // input window or introduce a dictionary, even for a large mip.
    use zstd::zstd_safe::CParameter;
    let flags = *input.get(4).ok_or_else(invalid)?;
    if flags & 3 != 0 {
        return Ok(input.to_vec());
    }
    let window = if flags & 32 != 0 {
        size.max(1024).ilog2()
    } else {
        10 + u32::from(*input.get(5).ok_or_else(invalid)? >> 3)
    };
    let mut encoder = zstd::bulk::Compressor::new(level)?;
    for parameter in [
        CParameter::WindowLog(window.min(17)),
        CParameter::EnableLongDistanceMatching(false),
        CParameter::ChecksumFlag(flags & 4 != 0),
        CParameter::DictIdFlag(false),
        CParameter::ContentSizeFlag(flags & 32 != 0 || flags >> 6 != 0),
    ] {
        encoder.set_parameter(parameter)?;
    }
    let compressed = encoder.compress(&plain)?;
    if compressed.len() < input.len() && zstd::bulk::decompress(&compressed, size)? == plain {
        return Ok(compressed);
    }
    Ok(input.to_vec())
}

pub(super) fn texture(bytes: &[u8]) -> io::Result<Vec<u8>> {
    texture_at(bytes, EXPORT_LEVEL)
}

fn texture_at(bytes: &[u8], level: i32) -> io::Result<Vec<u8>> {
    if length(bytes, 44)? != 2 {
        return Ok(bytes.to_vec());
    }
    let count = length(bytes, 40)?;
    if !(1..=32).contains(&count) {
        return Err(invalid());
    }
    let mut cursor = usize::try_from(u64::from_le_bytes(field(bytes, 80 + (count - 1) * 24)?))
        .map_err(Error::other)?;
    if cursor < 80 + count * 24 {
        return Err(invalid());
    }
    let mut out = bytes.get(..cursor).ok_or_else(invalid)?.to_vec();
    for mip in (0..count).rev() {
        let index = 80 + mip * 24;
        let read = |pos| -> io::Result<usize> {
            usize::try_from(u64::from_le_bytes(field(bytes, pos)?)).map_err(Error::other)
        };
        if read(index)? != cursor {
            return Err(invalid());
        }
        let end = cursor.checked_add(read(index + 8)?).ok_or_else(invalid)?;
        let packed = frame(
            bytes.get(cursor..end).ok_or_else(invalid)?,
            read(index + 16)?,
            level,
        )?;
        let offset = out.len() as u64;
        out[index..index + 8].copy_from_slice(&offset.to_le_bytes());
        out[index + 8..index + 16].copy_from_slice(&(packed.len() as u64).to_le_bytes());
        out.extend(packed);
        cursor = end;
    }
    if cursor != bytes.len() {
        return Err(invalid());
    }
    Ok(out)
}

pub(super) fn smaller(bytes: &[u8]) -> io::Result<Vec<u8>> {
    smaller_at(bytes, EXPORT_LEVEL)
}

/// The same pack with every frame as small as zstd makes it in the engine's window. It decodes to
/// the same bytes.
pub(crate) fn dense(bytes: &[u8]) -> io::Result<Vec<u8>> {
    smaller_at(bytes, DENSE_LEVEL)
}

fn smaller_at(bytes: &[u8], level: i32) -> io::Result<Vec<u8>> {
    // Validate the complete layout and decoded budget before allocating.
    drop(amper_assets::read_zpak(bytes).map_err(Error::other)?);
    let mut cursor = 16 + length(bytes, 8)?;
    let model = frame(
        bytes.get(16..cursor).ok_or_else(invalid)?,
        length(bytes, 12)?,
        level,
    )?;
    let mut out = bytes[..16].to_vec();
    out[8..12].copy_from_slice(&(model.len() as u32).to_le_bytes());
    out.extend(model);
    while cursor < bytes.len() {
        let end = cursor + 4 + length(bytes, cursor)?;
        let ktx = texture_at(bytes.get(cursor + 4..end).ok_or_else(invalid)?, level)?;
        out.extend((ktx.len() as u32).to_le_bytes());
        out.extend(ktx);
        cursor = end;
    }
    // Enforce runtime decoder window and stream restrictions on the new frames.
    amper_assets::read_zpak(&out).map_err(Error::other)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let model = amper_assets::import(
            include_bytes!("../../../../../tests/art/bobbin/export/bobbin.glb"),
            None,
            |_| Err("external".into()),
        )
        .unwrap();
        let input =
            amper_assets::write_zpak(&model, 1024, &amper_assets::TexturePacking::Bc7).unwrap();
        let output = smaller(&input).unwrap();
        assert!(output.len() <= input.len());
        assert_eq!(
            amper_assets::read_zpak(&input).unwrap().textures,
            amper_assets::read_zpak(&output).unwrap().textures
        );
    }

    #[test]
    fn a_dense_pack_is_smaller_and_holds_the_same_bytes() {
        let model = amper_assets::import(
            include_bytes!("../../../../../tests/art/bobbin/export/bobbin.glb"),
            None,
            |_| Err("external".into()),
        )
        .unwrap();
        let input =
            amper_assets::write_zpak(&model, 1024, &amper_assets::TexturePacking::Bc7).unwrap();
        let output = dense(&input).unwrap();
        assert!(output.len() < input.len());
        assert_eq!(
            output,
            dense(&input).unwrap(),
            "the file name is a hash of the bytes"
        );
        // Packed again by the engine's own writer, both give one file: nothing in the model changed.
        let again = |bytes: &[u8]| {
            let model = amper_assets::read_zpak(bytes).unwrap();
            amper_assets::write_zpak(&model, 1024, &amper_assets::TexturePacking::Bc7).unwrap()
        };
        assert!(again(&input) == again(&output));
    }
}
