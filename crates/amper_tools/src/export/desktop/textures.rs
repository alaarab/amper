use amper_assets::{
    Mip, Texture, TextureFormat, TexturePacking, TextureUsage as Usage, encode_texture,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::{self, Error},
};

pub(super) fn encode(bytes: &[u8], usage: Usage, dense: bool) -> io::Result<Vec<u8>> {
    let texture = if bytes.starts_with(&[255, 216]) {
        use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(
            ZCursor::new(bytes),
            DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA),
        );
        let bytes = decoder.decode().map_err(Error::other)?;
        let info = decoder.info().ok_or_else(invalid)?;
        Texture {
            name: String::new(),
            usage,
            format: if usage == Usage::Color {
                TextureFormat::Rgba8Srgb
            } else {
                TextureFormat::Rgba8
            },
            mips: vec![Mip {
                width: info.width.into(),
                height: info.height.into(),
                bytes,
            }],
        }
    } else {
        Texture::from_png(String::new(), usage, bytes).map_err(Error::other)?
    };
    // The pack encoder already writes scheme 2. An optional second pass
    // trades extra runtime entropy decoding for smaller downloads.
    let ktx = encode_texture(&texture, u32::MAX, &TexturePacking::Bc7).map_err(Error::other)?;
    if dense {
        super::packs::texture(&ktx)
    } else {
        Ok(ktx)
    }
}

fn invalid() -> Error {
    Error::other("invalid GLB image layout")
}
fn number(v: &Value) -> io::Result<usize> {
    v.as_u64()
        .and_then(|n| n.try_into().ok())
        .ok_or_else(invalid)
}
fn word(n: usize) -> io::Result<[u8; 4]> {
    Ok(u32::try_from(n).map_err(Error::other)?.to_le_bytes())
}
fn pad(bytes: &mut Vec<u8>, value: u8) {
    bytes.resize(bytes.len().next_multiple_of(4), value)
}

// Keep the model and sidecar contract. Replace only embedded image views,
// preserving the alignment of subsequent views even when stripping gaps.
pub(super) fn glb(input: &[u8], compress: bool, strip: bool, dense: bool) -> io::Result<Vec<u8>> {
    repack(
        input,
        Mode::Textures {
            compress,
            strip,
            dense,
        },
    )
}

pub(super) fn optimize_glb(input: &[u8]) -> io::Result<Vec<u8>> {
    repack(input, Mode::Png)
}

enum Mode {
    Textures {
        compress: bool,
        strip: bool,
        dense: bool,
    },
    Png,
}

fn repack(input: &[u8], mode: Mode) -> io::Result<Vec<u8>> {
    let (compress, strip, dense) = match mode {
        Mode::Textures {
            compress,
            strip,
            dense,
        } => (compress, strip, dense),
        Mode::Png => (false, false, false),
    };
    let header = input.get(..20).ok_or_else(invalid)?;
    let end = 20 + u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize;
    if &header[..8] != b"glTF\x02\0\0\0"
        || header[8..12] != word(input.len())?
        || &header[16..] != b"JSON"
    {
        return Err(invalid());
    }
    let mut doc: Value = serde_json::from_slice(input.get(20..end).ok_or_else(invalid)?)?;
    // Meshopt extensions can refer directly to offsets outside the view table.
    if doc["extensionsUsed"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|ext| {
            matches!(
                ext.as_str(),
                Some("EXT_meshopt_compression" | "KHR_meshopt_compression")
            )
        })
    {
        return Ok(input.to_vec());
    }
    let mut uses = BTreeMap::new();
    if compress {
        for m in doc["materials"].as_array().into_iter().flatten() {
            let p = &m["pbrMetallicRoughness"];
            for (slot, usage) in [
                (&p["baseColorTexture"], Usage::Color),
                (&m["emissiveTexture"], Usage::Color),
                (&m["normalTexture"], Usage::Normal),
                (&m["occlusionTexture"], Usage::Data),
                (&p["metallicRoughnessTexture"], Usage::Data),
            ] {
                if slot.is_null() {
                    continue;
                }
                let image = number(&doc["textures"][number(&slot["index"])?]["source"])?;
                let source = &doc["images"][image];
                if source["bufferView"].is_null()
                    || !matches!(
                        source["mimeType"].as_str(),
                        Some("image/png" | "image/jpeg")
                    )
                {
                    continue;
                }
                let view = number(&source["bufferView"])?;
                uses.entry(view)
                    .and_modify(|old| {
                        if *old != Some(usage) {
                            *old = None
                        }
                    })
                    .or_insert(Some(usage));
            }
        }
    }
    let mut png_views = std::collections::BTreeSet::new();
    if matches!(mode, Mode::Png) {
        for image in doc["images"].as_array().into_iter().flatten() {
            if image["mimeType"] == "image/png"
                && let Some(view) = image.get("bufferView")
            {
                png_views.insert(number(view)?);
            }
        }
    }
    // Extensions can address data outside buffer views. Never strip those files.
    let strip = strip && doc["extensionsUsed"].is_null() && !doc["bufferViews"].is_null();
    if uses.is_empty() && png_views.is_empty() && !strip {
        return Ok(input.to_vec());
    }
    let bin = input.get(end + 8..).ok_or_else(invalid)?;
    if input[end..end + 4] != word(bin.len())? || &input[end + 4..end + 8] != b"BIN\0" {
        return Err(invalid());
    }
    let views = doc["bufferViews"].as_array_mut().ok_or_else(invalid)?;
    let mut ranges = Vec::new();
    for (i, v) in views.iter().enumerate() {
        if v["buffer"] != 0 {
            continue;
        }
        let start = v.get("byteOffset").map(number).transpose()?.unwrap_or(0);
        let stop = start
            .checked_add(number(&v["byteLength"])?)
            .filter(|n| *n <= bin.len())
            .ok_or_else(invalid)?;
        ranges.push((start, stop, i));
    }
    ranges.sort_unstable();
    use rayon::prelude::*;
    let mut optimized: BTreeMap<_, _> = if png_views.is_empty() {
        BTreeMap::new()
    } else {
        ranges
            .par_iter()
            .filter(|(_, _, i)| png_views.contains(i))
            .filter_map(|&(start, stop, i)| {
                super::png_opt::smaller(&bin[start..stop]).map(|bytes| (i, bytes))
            })
            .collect()
    };
    if matches!(mode, Mode::Png) && optimized.is_empty() {
        return Ok(input.to_vec());
    }
    let mut data = Vec::new();
    let mut cursor = 0;
    let mut replaced = Vec::new();
    for (start, stop, i) in ranges {
        if start < cursor {
            return Err(invalid());
        }
        let gap = if strip {
            (start - cursor) % 4
        } else {
            start - cursor
        };
        data.extend(&bin[cursor..cursor + gap]);
        views[i]["byteOffset"] = data.len().into();
        let encoded = if let Some(Some(usage)) = uses.get(&i) {
            replaced.push(i);
            Some(encode(&bin[start..stop], *usage, dense)?)
        } else {
            optimized.remove(&i)
        };
        if let Some(encoded) = encoded {
            views[i]["byteLength"] = encoded.len().into();
            data.extend(encoded);
            data.resize(data.len() + (stop + 4 - data.len() % 4) % 4, 0);
        } else {
            data.extend(&bin[start..stop])
        }
        cursor = stop;
    }
    if strip {
        pad(&mut data, 0)
    } else {
        data.extend(&bin[cursor..]);
    }
    if replaced.is_empty() && data.len() >= bin.len() {
        return Ok(input.to_vec());
    }
    for image in doc
        .get_mut("images")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(view) = image.get("bufferView")
            && replaced.contains(&number(view)?)
        {
            image["mimeType"] = "image/ktx2".into()
        }
    }
    doc["buffers"][0]["byteLength"] = data.len().into();
    let mut json = serde_json::to_vec(&doc)?;
    pad(&mut json, b' ');
    let mut out = header[..8].to_vec();
    out.extend(word(28 + json.len() + data.len())?);
    out.extend(word(json.len())?);
    out.extend(b"JSON");
    out.extend(json);
    out.extend(word(data.len())?);
    out.extend(b"BIN\0");
    out.extend(data);
    if replaced.is_empty() && out.len() >= input.len() {
        return Ok(input.to_vec());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remove_only_unaddressed_data() {
        let mut json=br#"{"buffers":[{"byteLength":72}],"bufferViews":[{"buffer":0,"byteOffset":32,"byteLength":4},{"buffer":0,"byteOffset":64,"byteLength":4}]}"#.to_vec();
        pad(&mut json, b' ');
        let mut input = b"glTF\x02\0\0\0".to_vec();
        input.extend(word(28 + json.len() + 72).unwrap());
        input.extend(word(json.len()).unwrap());
        input.extend(b"JSON");
        input.extend(json);
        input.extend(word(72).unwrap());
        input.extend(b"BIN\0");
        input.extend(0u8..72);
        let out = glb(&input, false, true, false).unwrap();
        assert!(out.ends_with(&[32, 33, 34, 35, 64, 65, 66, 67]));
        assert_eq!(glb(&out, false, true, false).unwrap(), out);
    }
    #[test]
    fn texture_repacking_preserves_mesh_compression_offsets() {
        let mut bin = Vec::new();
        let mut png = png::Encoder::new(&mut bin, 1, 1);
        png.set_color(png::ColorType::Rgba);
        png.write_header()
            .unwrap()
            .write_image_data(&[255; 4])
            .unwrap();
        let length = bin.len();
        pad(&mut bin, 0);
        let offset = bin.len();
        bin.extend(b"mesh");
        for extension in ["EXT_meshopt_compression", "KHR_meshopt_compression"] {
            let mut json = serde_json::json!({
                "asset": {"version": "2.0"},
                "extensionsUsed": [extension],
                "buffers": [{"byteLength": bin.len()}, {"byteLength": 12}],
                "bufferViews": [
                    {"buffer": 0, "byteLength": length},
                    {"buffer": 1, "byteLength": 12, "extensions": {(extension): {
                        "buffer": 0, "byteOffset": offset, "byteLength": 4,
                        "byteStride": 12, "count": 1, "mode": "ATTRIBUTES"
                    }}}
                ],
                "images": [{"bufferView": 0, "mimeType": "image/png"}],
                "textures": [{"source": 0}],
                "materials": [{"emissiveTexture": {"index": 0}}]
            })
            .to_string()
            .into_bytes();
            pad(&mut json, b' ');
            let mut input = b"glTF\x02\0\0\0".to_vec();
            input.extend(word(28 + json.len() + bin.len()).unwrap());
            input.extend(word(json.len()).unwrap());
            input.extend(b"JSON");
            input.extend(json);
            input.extend(word(bin.len()).unwrap());
            input.extend(b"BIN\0");
            input.extend(&bin);
            assert_eq!(glb(&input, true, false, false).unwrap(), input);
            assert_eq!(glb(&input, true, true, true).unwrap(), input);
            assert_eq!(optimize_glb(&input).unwrap(), input);
        }
    }

    #[test]
    fn embedded_roundtrip() {
        let input = include_bytes!("../../../../../tests/art/bobbin/export/bobbin.glb");
        let encoded = glb(input, true, false, false).unwrap();
        let model = amper_assets::import(&encoded, None, |_| Err("external".into())).unwrap();
        let smaller = glb(input, true, false, true).unwrap();
        let decoded = amper_assets::import(&smaller, None, |_| Err("external".into())).unwrap();
        assert_eq!(model.textures, decoded.textures);
        assert_eq!(model.textures.len(), 4);
        for texture in model.textures {
            assert!(texture.format.is_block_compressed());
            assert_eq!(texture.mips.len(), 6);
            assert_eq!(texture.to_rgba8_half().unwrap().mips[0].width, 16);
        }
    }
}
