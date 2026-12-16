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
fn frame(input: &[u8], size: usize) -> io::Result<Vec<u8>> {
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
    let mut encoder = zstd::bulk::Compressor::new(10)?;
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
    for level in (0..count).rev() {
        let index = 80 + level * 24;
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
    // Validate the complete layout and decoded budget before allocating.
    drop(amper_assets::read_zpak(bytes).map_err(Error::other)?);
    let mut cursor = 16 + length(bytes, 8)?;
    let model = frame(
        bytes.get(16..cursor).ok_or_else(invalid)?,
        length(bytes, 12)?,
    )?;
    let mut out = bytes[..16].to_vec();
    out[8..12].copy_from_slice(&(model.len() as u32).to_le_bytes());
    out.extend(model);
    while cursor < bytes.len() {
        let end = cursor + 4 + length(bytes, cursor)?;
        let ktx = texture(bytes.get(cursor + 4..end).ok_or_else(invalid)?)?;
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
}
