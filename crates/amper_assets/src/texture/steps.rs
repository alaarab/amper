//! Decoding one texture in steps short enough to run between frames.
use std::{collections::VecDeque, io::Cursor, sync::Arc};

use amper_client_core::Error;

use super::{Mip, Texture, TextureUsage, ktx, png_reader, push_rgba, rgba8};

/// Pixels one step reads, of the image or of the level a smaller one is built from.
const PIXELS: u32 = 64 * 1024;

type Then = Box<dyn FnOnce(Texture) -> Result<Texture, Error> + Send>;

/// One texture on its way from packed bytes to a full mip chain, a slice at a time.
///
/// Call [`step`](Self::step) until it returns true, or [`finish`](Self::finish) for all of it at
/// once. The texture is byte for byte the one [`Texture::from_bytes`] and
/// [`Texture::generate_mips`] give.
///
/// PNG rows and the rows of each smaller level decode in slices of about 65,000 pixels. A KTX2, an
/// interlaced PNG and an animated PNG decode whole, in one step.
pub struct TextureDecoder {
    name: String,
    stage: Stage,
    /// The callbacks still to run, the next first.
    then: VecDeque<Then>,
}

enum Stage {
    Packed {
        usage: TextureUsage,
        bytes: Arc<[u8]>,
    },
    Rows(Box<Rows>),
    /// The levels so far, and the finished rows of the next one.
    Mips {
        texture: Texture,
        next: Vec<u8>,
    },
    /// Only the callbacks of [`TextureDecoder::then`] are left.
    Last(Texture),
    Done(Texture),
    Failed,
}

impl TextureDecoder {
    /// A PNG or KTX2 image of `usage`, with the missing levels of an uncompressed one. Nothing
    /// is read before the first step. Errors start with `name`.
    pub fn new(name: impl Into<String>, usage: TextureUsage, bytes: impl Into<Arc<[u8]>>) -> Self {
        Self {
            name: name.into(),
            stage: Stage::Packed {
                usage,
                bytes: bytes.into(),
            },
            then: VecDeque::new(),
        }
    }

    /// A decoded texture whose missing levels are still to be built. This is for a format that
    /// only the game can decode: the decoding was one step, the levels are not.
    pub fn with_mips(texture: Texture) -> Self {
        Self {
            name: texture.name.clone(),
            stage: Stage::Mips {
                texture,
                next: Vec::new(),
            },
            then: VecDeque::new(),
        }
    }

    /// A texture that is complete as it is.
    pub fn decoded(texture: Texture) -> Self {
        Self {
            name: texture.name.clone(),
            stage: Stage::Last(texture),
            then: VecDeque::new(),
        }
    }

    /// Changes the finished texture, such as dropping its largest level. The callback is one
    /// step, however long it takes. A second one runs on the result of the first, in a step of
    /// its own. One added to a texture that is already complete runs in the next step.
    #[must_use]
    pub fn then(
        mut self,
        change: impl FnOnce(Texture) -> Result<Texture, Error> + Send + 'static,
    ) -> Self {
        self.then.push_back(Box::new(change));
        if let Stage::Done(texture) = self.stage {
            self.stage = Stage::Last(texture);
        }
        self
    }

    /// Does the next slice of the work. True once the texture is complete.
    ///
    /// # Errors
    /// Returns what [`Texture::from_bytes`] or the callback of [`then`](Self::then) reports. The
    /// decoder is of no use after an error.
    pub fn step(&mut self) -> Result<bool, Error> {
        amper_client_core::heap_scope!(Assets);
        let stage = std::mem::replace(&mut self.stage, Stage::Failed);
        self.stage = self
            .advance(stage)
            .map_err(|error| format!("{}: {error}", self.name))?;
        Ok(matches!(self.stage, Stage::Done(_)))
    }

    /// Does all the steps that are left.
    ///
    /// # Errors
    /// Returns the errors of [`step`](Self::step).
    pub fn finish(mut self) -> Result<Texture, Error> {
        while !self.step()? {}
        match self.stage {
            Stage::Done(texture) => Ok(texture),
            _ => Err("the texture is not complete".into()),
        }
    }

    fn advance(&mut self, stage: Stage) -> Result<Stage, Error> {
        Ok(match stage {
            Stage::Packed { usage, bytes } => self.open(usage, bytes)?,
            Stage::Rows(mut rows) => {
                if rows.slice()? {
                    Stage::Mips {
                        texture: rows.into_texture(self.name.clone()),
                        next: Vec::new(),
                    }
                } else {
                    Stage::Rows(rows)
                }
            }
            Stage::Mips { mut texture, next } => match build_mips(&mut texture, next)? {
                Some(next) => Stage::Mips { texture, next },
                None => Stage::Last(texture),
            },
            Stage::Last(mut texture) => {
                if let Some(change) = self.then.pop_front() {
                    texture = change(texture)?;
                }
                if self.then.is_empty() {
                    Stage::Done(texture)
                } else {
                    Stage::Last(texture)
                }
            }
            Stage::Done(texture) => Stage::Done(texture),
            Stage::Failed => return Err("decoding has already failed".into()),
        })
    }

    fn open(&self, usage: TextureUsage, bytes: Arc<[u8]>) -> Result<Stage, Error> {
        if !bytes.starts_with(&ktx2::MAGIC) {
            let input = Cursor::new(Arc::clone(&bytes));
            let (reader, decoded) = png_reader(input, crate::pack::MAX_DECODED_SIZE)?;
            let info = reader.info();
            if !info.interlaced && info.animation_control.is_none() {
                let (width, height) = info.size();
                let line = reader.output_line_size(width).ok_or("PNG is too large")?;
                return Ok(Stage::Rows(Box::new(Rows {
                    reader,
                    usage,
                    width,
                    height,
                    line: vec![0; line],
                    decoded,
                    pixels: Vec::with_capacity(decoded),
                })));
            }
        }
        Ok(Stage::Mips {
            texture: Texture::from_bytes(self.name.clone(), usage, &bytes)?,
            next: Vec::new(),
        })
    }
}

/// A PNG read row by row.
struct Rows {
    reader: png::Reader<Cursor<Arc<[u8]>>>,
    usage: TextureUsage,
    width: u32,
    height: u32,
    line: Vec<u8>,
    /// Bytes in `pixels` once every row is there.
    decoded: usize,
    pixels: Vec<u8>,
}

impl Rows {
    /// Reads the next rows. True once the image data has ended.
    fn slice(&mut self) -> Result<bool, Error> {
        let (color, _) = self.reader.output_color_type();
        for _ in 0..(PIXELS / self.width).max(1) {
            // The call after the last row reads the image data to its end, as a whole decode does.
            if self.reader.read_row(&mut self.line)?.is_none() {
                if self.pixels.len() != self.decoded {
                    return Err("unexpected decoded PNG size".into());
                }
                return Ok(true);
            }
            push_rgba(&mut self.pixels, color, &self.line)?;
        }
        Ok(false)
    }

    fn into_texture(self, name: String) -> Texture {
        Texture {
            name,
            usage: self.usage,
            format: rgba8(self.usage),
            mips: vec![Mip {
                width: self.width,
                height: self.height,
                bytes: self.pixels,
            }],
        }
    }
}

/// Adds rows to `next`, the level below the last one of `texture`, and the level to the texture
/// once it has all of them. Returns the rows so far, or `None` when no level is missing.
fn build_mips(texture: &mut Texture, mut next: Vec<u8>) -> Result<Option<Vec<u8>>, Error> {
    if texture.format.is_block_compressed() {
        return Ok(None);
    }
    let Some(mip) = (texture.mips.last()).filter(|mip| mip.width > 1 || mip.height > 1) else {
        return Ok(None);
    };
    mip.validate_rgba()?;
    let [width, height] = ktx::next_size(mip);
    let row_bytes = width as usize * 4;
    if next.is_empty() {
        next.reserve_exact(row_bytes * height as usize);
    }
    let start = (next.len() / row_bytes) as u32;
    // A row averages two of the level above.
    let end = height.min(start + (PIXELS / 2 / mip.width).max(1));
    ktx::downsample_rows(mip, texture.usage, start..end, &mut next);
    if end == height {
        texture.mips.push(Mip {
            width,
            height,
            bytes: std::mem::take(&mut next),
        });
    }
    Ok(Some(next))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(bytes: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_u32;
        (0..bytes)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 24) as u8
            })
            .collect()
    }

    fn png(color: png::ColorType, depth: png::BitDepth, [width, height]: [u32; 2]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(color);
        encoder.set_depth(depth);
        let mut palette = noise(256 * 4);
        if color == png::ColorType::Indexed {
            encoder.set_trns(palette.split_off(256 * 3));
            encoder.set_palette(palette);
        }
        let line = color.samples() * depth as usize * width as usize / 8;
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&noise(line * height as usize))
            .unwrap();
        out
    }

    fn whole(usage: TextureUsage, bytes: &[u8]) -> Result<Texture, Error> {
        let mut texture = Texture::from_bytes("map".into(), usage, bytes)?;
        texture.generate_mips();
        Ok(texture)
    }

    /// The stepped texture and how many steps it took.
    fn stepped(mut decoder: TextureDecoder) -> Result<(Texture, usize), Error> {
        let mut steps = 1;
        while !decoder.step()? {
            steps += 1;
        }
        Ok((decoder.finish()?, steps))
    }

    #[test]
    fn steps_give_the_same_bytes_as_a_whole_decode() -> Result<(), Error> {
        use png::{BitDepth::*, ColorType::*};
        let layouts = [
            (Rgba, Eight),
            (Rgb, Eight),
            (GrayscaleAlpha, Eight),
            (Grayscale, Eight),
            (Indexed, Eight),
            (Rgba, Sixteen),
        ];
        for (color, depth) in layouts {
            for size in [[1, 1], [1, 7], [5, 3], [517, 301]] {
                let bytes = png(color, depth, size);
                for usage in [
                    TextureUsage::Color,
                    TextureUsage::Normal,
                    TextureUsage::Data,
                    TextureUsage::Scalar,
                ] {
                    let expected = whole(usage, &bytes)?;
                    let decoder = TextureDecoder::new("map", usage, bytes.clone());
                    let (texture, steps) = stepped(decoder)?;
                    // Not assert_eq, which would print every pixel.
                    assert!(
                        texture == expected,
                        "{color:?} {depth:?} {size:?} {usage:?}"
                    );
                    assert!(steps >= expected.mips.len());
                    if size == [517, 301] {
                        assert!(steps > expected.mips.len() + 5, "{steps} steps");
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn an_interlaced_png_decodes_whole_to_the_same_bytes() -> Result<(), Error> {
        // 3 x 3 RGBA. Pixel n is 10n + 1, 10n + 2, 10n + 3, 200 + n.
        const INTERLACED: [u8; 108] = [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 3, 0, 0, 0, 3,
            8, 6, 0, 0, 1, 33, 47, 133, 41, 0, 0, 0, 51, 73, 68, 65, 84, 120, 218, 99, 96, 100, 98,
            62, 193, 32, 42, 38, 126, 138, 193, 214, 206, 254, 92, 96, 80, 240, 5, 6, 110, 30, 222,
            147, 12, 238, 30, 158, 231, 25, 228, 21, 20, 79, 107, 106, 105, 159, 49, 54, 49, 61,
            11, 0, 218, 155, 11, 155, 211, 206, 68, 125, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
            130,
        ];
        let decoder = TextureDecoder::new("map", TextureUsage::Data, &INTERLACED[..]);
        let (texture, _) = stepped(decoder)?;
        let pixels: Vec<u8> = (0..9)
            .flat_map(|n| [10 * n + 1, 10 * n + 2, 10 * n + 3, 200 + n])
            .collect();
        assert_eq!(texture.mips[0].bytes, pixels);
        assert_eq!(texture, whole(TextureUsage::Data, &INTERLACED)?);
        Ok(())
    }

    #[test]
    fn a_damaged_png_gives_the_error_of_a_whole_decode() {
        let bytes = png(png::ColorType::Rgba, png::BitDepth::Eight, [517, 301]);
        let mut flipped = bytes.clone();
        flipped[bytes.len() / 2] ^= 0x10;
        for damaged in [&flipped[..], &bytes[..bytes.len() / 2], b"no picture"] {
            let expected = whole(TextureUsage::Data, damaged).unwrap_err().to_string();
            let mut decoder = TextureDecoder::new("map", TextureUsage::Data, damaged);
            let error = loop {
                match decoder.step() {
                    Ok(done) => assert!(!done, "a damaged file decoded"),
                    Err(error) => break error.to_string(),
                }
            };
            assert_eq!(error, format!("map: {expected}"));
            assert!(decoder.step().is_err(), "it stays failed");
        }
    }

    #[test]
    fn synchronous_downsampling_preserves_released_or_truncated_levels() {
        for bytes in [0, 255] {
            let mut texture = Texture {
                name: "map".into(),
                usage: TextureUsage::Color,
                format: rgba8(TextureUsage::Color),
                mips: vec![Mip {
                    width: 8,
                    height: 8,
                    bytes: vec![0; bytes],
                }],
            };
            let before = texture.clone();
            texture.generate_mips();
            assert_eq!(texture, before);
            assert!(texture.try_generate_mips().is_err());
            assert!(texture.cap_size(4).is_err());
            assert_eq!(texture, before);
        }
    }

    #[test]
    fn a_level_without_its_pixels_is_an_error() {
        for (width, height, bytes) in [(2, 2, 0), (2, 2, 15), (0, 2, 0), (2, 0, 0)] {
            let texture = Texture {
                name: "map".into(),
                usage: TextureUsage::Data,
                format: rgba8(TextureUsage::Data),
                mips: vec![Mip {
                    width,
                    height,
                    bytes: vec![0; bytes],
                }],
            };
            let error = TextureDecoder::with_mips(texture).finish().unwrap_err();
            assert!(error.to_string().starts_with("map: a level of"), "{error}");
        }
    }

    #[test]
    fn a_game_can_decode_the_pixels_itself_and_change_the_result() -> Result<(), Error> {
        let bytes = png(png::ColorType::Rgba, png::BitDepth::Eight, [40, 24]);
        let pixels = Texture::from_png("map".into(), TextureUsage::Color, &bytes)?;
        assert!(TextureDecoder::decoded(pixels.clone()).finish()? == pixels);
        let mut expected = whole(TextureUsage::Color, &bytes)?;
        assert!(TextureDecoder::with_mips(pixels.clone()).finish()? == expected);
        expected.mips.remove(0);
        expected.name = "half".into();
        let halved = TextureDecoder::with_mips(pixels)
            .then(|mut texture| {
                texture.mips.remove(0);
                Ok(texture)
            })
            .then(|mut texture| {
                texture.name = "half".into();
                Ok(texture)
            });
        assert!(halved.finish()? == expected);

        // Each callback has its step, also one that comes after the last.
        let rename = |name: &'static str| {
            move |mut texture: Texture| {
                texture.name.push_str(name);
                Ok::<_, Error>(texture)
            }
        };
        let mut decoder = TextureDecoder::decoded(expected)
            .then(rename(" a"))
            .then(rename(" b"));
        assert_eq!([decoder.step()?, decoder.step()?], [false, true]);
        let mut decoder = decoder.then(rename(" c"));
        assert!(decoder.step()?);
        assert_eq!(decoder.finish()?.name, "half a b c");
        Ok(())
    }
}
