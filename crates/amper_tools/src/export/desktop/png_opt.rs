//! Run after texture conversion and gap stripping so savings count only PNG work.
use rayon::prelude::*;
use std::{fs, io, path::PathBuf};

pub(super) fn process(paths: &[PathBuf]) -> io::Result<(u64, u64)> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(std::thread::available_parallelism()?.get().min(4))
        .build()
        .map_err(io::Error::other)?;
    pool.install(|| {
        paths
            .par_iter()
            .map(|path| {
                let ext = path.extension().unwrap_or_default();
                let loose = ext.eq_ignore_ascii_case("png");
                if !loose && !ext.eq_ignore_ascii_case("glb") {
                    return Ok((0, 0));
                }
                let input = fs::read(path)?;
                let output = if loose {
                    smaller(&input)
                } else {
                    super::textures::optimize_glb(&input).ok()
                };
                let Some(bytes) = output.filter(|b| b.len() < input.len()) else {
                    return Ok((0, 0));
                };
                fs::write(path, &bytes)?;
                let saved = (input.len() - bytes.len()) as u64;
                Ok(if loose { (saved, 0) } else { (0, saved) })
            })
            .try_reduce(|| (0, 0), |(a, b), (c, d)| Ok((a + c, b + d)))
    })
}

pub(super) fn smaller(input: &[u8]) -> Option<Vec<u8>> {
    // Bound work by image size and fixed search effort. A wall-clock cutoff
    // would select different candidates under load.
    const MAX_PIXELS: u64 = 4096 * 4096;
    // Skip animation and high bit depths that the runtime RGBA8 decoder cannot verify.
    let reader = png::Decoder::new(io::Cursor::new(input)).read_info().ok()?;
    if u64::from(reader.info().width) * u64::from(reader.info().height) > MAX_PIXELS
        || reader.info().animation_control.is_some()
        || reader.info().bit_depth == png::BitDepth::Sixteen
    {
        return None;
    }
    drop(reader);
    let output = oxipng::optimize_from_memory(input, &oxipng::Options::from_preset(1)).ok()?;
    verify(input, output)
}

fn verify(input: &[u8], output: Vec<u8>) -> Option<Vec<u8>> {
    use amper_assets::{Texture, TextureUsage};
    if output.len() >= input.len() {
        return None;
    }
    let decode = |bytes: &[u8]| Texture::from_png(String::new(), TextureUsage::Color, bytes).ok();
    (decode(input)? == decode(&output)?).then_some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::desktop::{assets::Options, textures::glb};

    const MODEL: &[u8] = include_bytes!("../../../../../tests/art/bobbin/export/bobbin.glb");

    fn solid(value: u8, compression: png::Compression) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 32, 32);
        encoder.set_compression(compression);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[value; 4096])
            .unwrap();
        bytes
    }

    #[test]
    fn keep_original() {
        let input = solid(255, png::Compression::NoCompression);
        assert!(verify(&input, input.clone()).is_none());
        let changed = solid(0, png::Compression::Fast);
        assert!(changed.len() < input.len());
        assert!(verify(&input, changed).is_none());
        assert!(smaller(b"broken PNG").is_none());
    }

    #[test]
    fn opt_in_only() {
        let dir = tempfile::tempdir().unwrap();
        let loose = dir.path().join("texture.PNG");
        let model = dir.path().join("model.glb");
        let input = solid(255, png::Compression::NoCompression);
        fs::write(&loose, &input).unwrap();
        fs::write(&model, MODEL).unwrap();
        Options::default().process(dir.path()).unwrap();
        assert_eq!(fs::read(&loose).unwrap(), input);
        assert_eq!(fs::read(&model).unwrap(), MODEL);
        let mut options = Options::default();
        options.optimize_png = true;
        options.process(dir.path()).unwrap();
        assert_eq!(fs::read(loose).unwrap(), smaller(&input).unwrap());
    }

    #[test]
    fn embedded_png_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model.glb");
        fs::write(&path, MODEL).unwrap();
        let saved = process(std::slice::from_ref(&path)).unwrap();
        let bytes = fs::read(path).unwrap();
        assert!(bytes.len() < MODEL.len());
        assert_eq!(saved, (0, (MODEL.len() - bytes.len()) as u64));
        let import =
            |bytes: &[u8]| amper_assets::import(bytes, None, |_| Err("external".into())).unwrap();
        assert_eq!(import(MODEL).textures, import(&bytes).textures);
        let end = 20 + u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let doc: serde_json::Value = serde_json::from_slice(&bytes[20..end]).unwrap();
        for view in doc["bufferViews"].as_array().unwrap() {
            assert_eq!(view["byteOffset"].as_u64().unwrap() % 4, 0);
        }
        let ktx = glb(MODEL, true, true, false).unwrap();
        assert_eq!(super::super::textures::optimize_glb(&ktx).unwrap(), ktx);
    }
}
