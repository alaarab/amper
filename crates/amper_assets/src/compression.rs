use std::io::Read;

use amper_client_core::Error;
use ruzstd::{
    decoding::{FrameDecoder, StreamingDecoder},
    encoding::{CompressionLevel, compress_to_vec},
};

const WINDOW_LIMIT: u64 = 32 * 1024 * 1024;

/// Output bytes per input byte that a frame may claim and have reserved before it is decoded. A frame that claims
/// more is first decoded into a small scratch buffer, which proves its length, so a few corrupt bytes can never
/// reserve the 256 MiB a header is allowed to declare.
pub(crate) const UNPROVEN_RATIO: usize = 16;

/// Bytes decoded per step, so the browser can yield between decompression steps.
pub(crate) const STEP: usize = 64 * 1024;

fn plausible(packed: usize, expected: usize) -> bool {
    expected <= packed.saturating_mul(UNPROVEN_RATIO)
}

/// Compares the checksum at the end of a frame with that of the decoded bytes, once all of them are read. The
/// decoder keeps both but leaves the comparison to its caller. A frame without a checksum passes.
fn verify(decoder: &FrameDecoder) -> Result<(), Error> {
    match decoder.get_checksum_from_data() {
        Some(stored) if decoder.get_calculated_checksum() != Some(stored) => Err(
            "the file is damaged: a checksum does not match. Load it again, or reinstall the game"
                .into(),
        ),
        _ => Ok(()),
    }
}

pub(crate) fn compress(bytes: &[u8]) -> Vec<u8> {
    compress_to_vec(bytes, CompressionLevel::Fastest)
}

pub(crate) fn decompress(bytes: &[u8], len: usize) -> Result<Vec<u8>, Error> {
    #[cfg(all(target_arch = "wasm32", feature = "load-profile"))]
    let _timer = crate::load_profile::Stage::Decompress.time();
    if !plausible(bytes.len(), len) {
        let mut decoder = StreamingDecoder::new_with_max_window_size(bytes, WINDOW_LIMIT)?;
        let mut counted = 0;
        while let Some(count) = count_step(&mut decoder, len - counted)? {
            counted += count;
        }
    }
    let mut decoder = StreamingDecoder::new_with_max_window_size(bytes, WINDOW_LIMIT)?;
    let mut decoded = vec![0; len];
    decoder.read_exact(&mut decoded)?;
    if decoder.read(&mut [0])? != 0 || !decoder.get_ref().is_empty() {
        return Err("invalid zstd frame length".into());
    }
    verify(&decoder.decoder)?;
    Ok(decoded)
}

/// Decodes and discards up to one step and returns the bytes it counted. Returns `None` at the end of a frame
/// with nothing `remaining`, and fails as soon as the frame is longer or shorter than that.
fn count_step(decoder: &mut impl Read, remaining: usize) -> Result<Option<usize>, Error> {
    let mut scratch = [0; 4096];
    let mut counted = 0;
    while counted < STEP {
        let count = decoder.read(&mut scratch)?;
        if count == 0 {
            // Bytes counted in this step are reported first; the next step then sees the end with nothing left.
            return match (counted, remaining) {
                (0, 0) => Ok(None),
                (0, _) => Err("invalid zstd frame length".into()),
                _ => Ok(Some(counted)),
            };
        }
        counted += count;
        if counted > remaining {
            return Err("invalid zstd frame length".into());
        }
    }
    Ok(Some(counted))
}

type Decoder = StreamingDecoder<std::io::Cursor<Vec<u8>>, FrameDecoder>;

pub(crate) struct FrameDecode {
    decoder: Option<Decoder>,
    expected: usize,
    /// Bytes counted so far while proving an implausible declared length. `None` once the output exists.
    counted: Option<usize>,
    output: Vec<u8>,
    written: usize,
}

impl FrameDecode {
    pub(crate) fn new(bytes: Vec<u8>, expected: usize) -> Result<Self, Error> {
        let prove = !plausible(bytes.len(), expected);
        Ok(Self {
            decoder: Some(Self::decoder(bytes)?),
            expected,
            counted: prove.then_some(0),
            output: if prove { Vec::new() } else { vec![0; expected] },
            written: 0,
        })
    }

    fn decoder(bytes: Vec<u8>) -> Result<Decoder, Error> {
        Ok(StreamingDecoder::new_with_max_window_size(
            std::io::Cursor::new(bytes),
            WINDOW_LIMIT,
        )?)
    }

    pub(crate) fn source_capacity(&self) -> usize {
        self.decoder
            .as_ref()
            .map_or(0, |decoder| decoder.get_ref().get_ref().capacity())
    }

    /// Limits work to one chunk so the browser can yield between decompression steps.
    pub(crate) fn advance(&mut self) -> Result<Option<Vec<u8>>, Error> {
        #[cfg(all(target_arch = "wasm32", feature = "load-profile"))]
        let _timer = crate::load_profile::Stage::Decompress.time();
        let decoder = self.decoder.as_mut().ok_or("finished zstd frame")?;
        if let Some(counted) = &mut self.counted {
            if let Some(count) = count_step(decoder, self.expected - *counted)? {
                *counted += count;
                return Ok(None);
            }
            // The frame really is this long: decode it again into its exact allocation.
            let source = self.decoder.take().expect("probing decoder").into_inner();
            self.decoder = Some(Self::decoder(source.into_inner())?);
            self.output = vec![0; self.expected];
            self.counted = None;
            return Ok(None);
        }
        if self.written < self.output.len() {
            let end = (self.written + STEP).min(self.output.len());
            let count = decoder.read(&mut self.output[self.written..end])?;
            if count == 0 {
                return Err("invalid zstd frame length".into());
            }
            self.written += count;
            return Ok(None);
        }
        let extra = decoder.read(&mut [0])?;
        let source = decoder.get_ref();
        if extra != 0 || source.position() != source.get_ref().len() as u64 {
            return Err("invalid zstd frame length".into());
        }
        verify(&decoder.decoder)?;
        self.decoder = None;
        Ok(Some(std::mem::take(&mut self.output)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(mut frame: FrameDecode) -> Result<Vec<u8>, Error> {
        loop {
            if let Some(bytes) = frame.advance()? {
                return Ok(bytes);
            }
        }
    }

    #[test]
    fn a_frame_far_larger_than_its_input_is_proven_before_it_is_allocated() {
        let zeros = vec![0; 3 * STEP + 17];
        let packed = compress(&zeros);
        assert!(!plausible(packed.len(), zeros.len()), "{}", packed.len());

        assert_eq!(decompress(&packed, zeros.len()).unwrap(), zeros);
        assert_eq!(
            drive(FrameDecode::new(packed.clone(), zeros.len()).unwrap()).unwrap(),
            zeros
        );
        for wrong in [zeros.len() - 1, zeros.len() + 1, 256 << 20] {
            assert!(decompress(&packed, wrong).is_err());
            let frame = FrameDecode::new(packed.clone(), wrong).unwrap();
            assert_eq!(frame.output.capacity(), 0, "nothing reserved for a claim");
            assert!(drive(frame).is_err());
        }
    }

    #[test]
    fn plausible_frames_decode_into_one_exact_allocation() {
        let bytes: Vec<u8> = (0..5000_u32)
            .flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes())
            .collect();
        let packed = compress(&bytes);
        assert!(plausible(packed.len(), bytes.len()));
        let frame = FrameDecode::new(packed.clone(), bytes.len()).unwrap();
        assert_eq!(frame.output.capacity(), bytes.len());
        assert_eq!(drive(frame).unwrap(), bytes);
        assert_eq!(decompress(&packed, bytes.len()).unwrap(), bytes);
        assert!(decompress(&packed, bytes.len() - 1).is_err());
        assert!(drive(FrameDecode::new(packed, bytes.len() + 1).unwrap()).is_err());
    }

    #[test]
    fn a_changed_byte_is_an_error_and_a_frame_without_a_checksum_still_decodes() {
        let plain: Vec<u8> = (0..5000_u32)
            .flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes())
            .collect();
        // The second is proven before it is allocated, so it is decoded twice.
        for bytes in [plain, vec![7; 3 * STEP]] {
            let packed = compress(&bytes);
            assert_eq!(packed[4] & 4, 4, "the encoder writes a checksum");
            let mut damaged = packed.clone();
            *damaged.last_mut().unwrap() ^= 1;
            let whole = decompress(&damaged, bytes.len()).unwrap_err();
            let steps = drive(FrameDecode::new(damaged, bytes.len()).unwrap()).unwrap_err();
            for error in [whole, steps] {
                assert!(error.to_string().contains("checksum"), "{error}");
            }

            let mut without = packed;
            without[4] &= !4;
            without.truncate(without.len() - 4);
            assert_eq!(decompress(&without, bytes.len()).unwrap(), bytes);
            let steps = drive(FrameDecode::new(without, bytes.len()).unwrap());
            assert_eq!(steps.unwrap(), bytes);
        }
    }
}
