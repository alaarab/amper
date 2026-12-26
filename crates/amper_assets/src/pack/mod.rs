//! APAK. An 8-byte identifier (`APAK`, the layout version, three zero bytes) and the packed and decoded sizes of the
//! zstd model frame are followed by that frame and by length-prefixed KTX2 textures.
//! All numeric fields are little-endian. Textures have independent zstd frames for each mip.

mod binary;
mod budget;
mod stream;
#[cfg(test)]
mod version_tests;
pub use budget::{
    STREAM_MIP_BYTES, STREAM_PACK_SOURCE_BYTES, StreamBudget, StreamLease, StreamTurn,
};
pub use stream::{PackStep, ZpakStream};

use std::io::Read;

use amper_client_core::Error;
use serde::{Deserialize, Serialize};

use crate::compression::compress;
use crate::{BlockEncoder, Model, TextureUsage, encode_texture};

pub(crate) const HEADER_SIZE: usize = 16;
pub(crate) const MAX_PACK_SIZE: usize = 512 * 1024 * 1024;
pub(crate) const MAX_DECODED_SIZE: usize = 256 * 1024 * 1024;
const MAX_TEXTURES: usize = 256;
const MAGIC: &[u8; 4] = b"APAK";

/// The serialized layout this build writes and reads. Any change to what `write_zpak` emits for the same model
/// (a field added, removed, reordered or resized, in the JSON sections or the raw vertex, index and track arrays)
/// must bump it, so an older pack fails with both versions named instead of being misread. The
/// `version_tests` pin the layout to this number.
pub const PACK_VERSION: u8 = 3;
const LEGACY_MAGIC: &[u8; 4] = b"ZPAK";
const LEGACY_VERSION: u8 = 1;

fn identifier() -> [u8; 8] {
    let mut bytes = [0; 8];
    bytes[..4].copy_from_slice(MAGIC);
    bytes[4] = PACK_VERSION;
    bytes
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TextureEntry {
    pub(crate) name: String,
    pub(crate) usage: TextureUsage,
}

/// Encodes a model as an APAK pack, capping each texture dimension in pixels.
///
/// # Errors
///
/// Returns an error if model or texture encoding fails, a texture has a zero
/// dimension cap, or the pack exceeds texture count or size limits.
pub fn write_zpak(
    model: &Model,
    max_texture_dimension: u32,
    encoder: &impl BlockEncoder,
) -> Result<Vec<u8>, Error> {
    check_texture_count(model.textures.len())?;
    let payload = binary::write_model(model)?;
    let mut decoded = payload.len();
    if decoded > MAX_DECODED_SIZE {
        return Err("APAK exceeds the decoded size limit".into());
    }
    let packed = compress(&payload);
    let mut bytes = identifier().to_vec();
    bytes.extend(u32::try_from(packed.len())?.to_le_bytes());
    bytes.extend(u32::try_from(payload.len())?.to_le_bytes());
    bytes.extend(packed);
    for texture in &model.textures {
        let ktx = encode_texture(texture, max_texture_dimension, encoder)?;
        let index = crate::texture::MipIndex::from_prefix(&ktx, ktx.len())?
            .ok_or("truncated generated KTX2")?;
        validate_transfer(index.layout().format, texture.usage)?;
        decoded = decoded
            .checked_add(index.decoded_size()?)
            .filter(|&size| size <= MAX_DECODED_SIZE)
            .ok_or("APAK exceeds the decoded size limit")?;
        bytes.extend(u32::try_from(ktx.len())?.to_le_bytes());
        bytes.extend(ktx);
        if bytes.len() > MAX_PACK_SIZE {
            return Err("APAK exceeds the size limit".into());
        }
    }
    Ok(bytes)
}

/// Emit only one authored LOD and the textures its materials reference.
/// Each result is an independent ordinary APAK. Missing levels are errors,
/// so an accidental fallback cannot put distant geometry in the initial pack.
pub fn write_zpak_lod(
    model: &Model,
    level: u8,
    max_texture_dimension: u32,
    encoder: &impl BlockEncoder,
) -> Result<Vec<u8>, Error> {
    let mut selected = model.clone();
    selected.meshes.retain(|mesh| mesh.lod == level);
    if selected.meshes.is_empty() {
        return Err(format!("model has no LOD {level}").into());
    }
    // Primitive order is unchanged, but the retained meshes have new ordinals.
    let mut lods = std::mem::take(&mut selected.lods);
    for (new, (old, mesh)) in model
        .meshes
        .iter()
        .enumerate()
        .filter(|(_, mesh)| mesh.lod == level)
        .enumerate()
    {
        for primitive in 0..mesh.primitives.len() {
            if let Some(levels) = lods.remove(&(old, primitive)) {
                selected.lods.insert((new, primitive), levels);
            }
        }
    }
    selected.prune_textures();
    write_zpak(&selected, max_texture_dimension, encoder)
}

/// Decodes one complete APAK pack, including all texture mip levels.
///
/// # Errors
///
/// Returns an error for invalid, unsupported or truncated data, trailing bytes,
/// or sizes over 512 MiB packed or 256 MiB decoded.
pub fn read_zpak(bytes: &[u8]) -> Result<Model, Error> {
    amper_client_core::heap_scope!(Assets);
    if bytes.len() > MAX_PACK_SIZE {
        return Err("APAK exceeds the size limit".into());
    }
    read_zpak_from(bytes, bytes.len(), None, &|| false)
}

/// Reads a pack of exactly `len` bytes, so sizes it declares are checked against the bytes present.
/// `superseded` is asked before every decode step and ends the read when it answers yes.
/// With `support`, the model comes as a device of that kind takes it.
pub(crate) fn read_zpak_from(
    mut source: impl Read,
    len: usize,
    support: Option<crate::TextureSupport>,
    superseded: &dyn Fn() -> bool,
) -> Result<Model, Error> {
    if len > MAX_PACK_SIZE {
        return Err("APAK exceeds the size limit".into());
    }
    let mut pack = ZpakStream::with_source_len(len);
    pack.set_support(support);
    let mut remaining = len;
    loop {
        if superseded() {
            return Err(crate::io::SUPERSEDED.into());
        }
        match pack.advance()? {
            PackStep::NeedBytes => {
                let needed = pack.input_needed();
                if needed > remaining {
                    return Err("truncated APAK data".into());
                }
                remaining -= needed;
                pack.push_with(needed, |out| {
                    source.read_exact(out)?;
                    Ok(())
                })?;
            }
            PackStep::Complete => {
                if source.read(&mut [0])? != 0 {
                    return Err("trailing bytes in APAK".into());
                }
                return pack.finish();
            }
            _ => {}
        }
    }
}

pub(crate) fn check_texture_count(count: usize) -> Result<(), Error> {
    if count > MAX_TEXTURES {
        return Err("asset exceeds the texture count limit".into());
    }
    Ok(())
}

pub(crate) fn payload_bounds(bytes: &[u8]) -> Result<(usize, usize), Error> {
    let (found, sizes) = bytes
        .split_first_chunk::<8>()
        .ok_or("truncated APAK data")?;
    // The v1 payload is identical. Match each magic to its own version before
    // either the streaming or the whole-file decoder sees the section sizes.
    let (name, version) = if found.starts_with(MAGIC) {
        ("APAK", PACK_VERSION)
    } else if found.starts_with(LEGACY_MAGIC) {
        ("ZPAK", LEGACY_VERSION)
    } else {
        return Err("not an APAK file: the identifier is missing".into());
    };
    if found[4] != version && !(found.starts_with(MAGIC) && found[4] == 2) {
        return Err(format!(
            "{name} version {} is not supported: this build reads version {version}. \
             Repack the asset with this build's tools",
            found[4]
        )
        .into());
    }
    if found[5..] != [0; 3] {
        return Err("invalid APAK header".into());
    }
    let mut reader = binary::Reader::new(sizes);
    let len = reader.count()?;
    let unpacked = reader.count()?;
    if len > MAX_PACK_SIZE - HEADER_SIZE || unpacked > MAX_DECODED_SIZE {
        return Err("APAK model section exceeds the size limit".into());
    }
    Ok((HEADER_SIZE + len, unpacked))
}

pub(crate) fn validate_transfer(
    format: crate::TextureFormat,
    usage: TextureUsage,
) -> Result<(), Error> {
    if format.is_srgb() != (usage == TextureUsage::Color) {
        return Err("APAK texture transfer function disagrees with its usage".into());
    }
    Ok(())
}
