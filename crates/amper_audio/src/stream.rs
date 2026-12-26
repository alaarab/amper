//! Streams clips other than Opus for Kira, decoding one packet at a time on Kira's stream thread.
//!
//! A seek opens the clip again. A decoder that keeps its state over a seek overlaps the last block it saw with
//! the first one after it, so a loop of a lapped codec such as Vorbis would start late and with a gap.

use crate::bank::{ClipBytes, finite, probe};
use amper_client_core::Error;
use kira::Frame;
use symphonia::core::{
    codecs::{CodecParameters, audio::AudioDecoder},
    formats::{FormatReader, TrackType},
};

/// The most frames of silence one call adds to a clip that ends before its stated length.
const PADDING_FRAMES: usize = 4_096;

struct Opened {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track: u32,
    sample_rate: u32,
    frames: usize,
}

impl Opened {
    fn new(bytes: ClipBytes) -> Result<Self, Error> {
        let reader = probe(bytes)?;
        let track = reader
            .default_track(TrackType::Audio)
            .ok_or("audio clip has no default track")?;
        let Some(CodecParameters::Audio(params)) = track.codec_params.as_ref() else {
            return Err("audio clip has no default track".into());
        };
        let sample_rate = params.sample_rate.ok_or("audio clip has no sample rate")?;
        let frames = track
            .num_frames
            .and_then(|frames| usize::try_from(frames).ok())
            .ok_or("a streamed clip needs its length in its header")?;
        let decoder =
            symphonia::default::get_codecs().make_audio_decoder(params, &Default::default())?;
        Ok(Self {
            decoder,
            track: track.id,
            sample_rate,
            frames,
            reader,
        })
    }
}

pub(crate) struct ClipStream {
    bytes: ClipBytes,
    clip: Opened,
    samples: Vec<f32>,
    /// Frames decoded so far, including `pending`.
    position: usize,
    /// A packet a seek landed in, returned by the next decode.
    pending: Option<Vec<Frame>>,
    failed: bool,
}

impl ClipStream {
    pub(crate) fn new(bytes: ClipBytes) -> Result<Self, Error> {
        Ok(Self {
            clip: Opened::new(bytes.clone())?,
            bytes,
            samples: Vec::new(),
            position: 0,
            pending: None,
            failed: false,
        })
    }

    pub(crate) fn duration(&self) -> f64 {
        self.clip.frames as f64 / f64::from(self.clip.sample_rate)
    }

    fn next_frames(&mut self) -> Result<Vec<Frame>, Error> {
        while let Some(packet) = self.clip.reader.next_packet()? {
            if packet.track_id != self.clip.track {
                continue;
            }
            let decoded = self.clip.decoder.decode(&packet)?;
            let channels = decoded.num_planes();
            if !(1..=2).contains(&channels) {
                return Err("only mono and stereo audio is supported".into());
            }
            decoded.copy_to_vec_interleaved(&mut self.samples);
            // The first packet of a lapped codec gives no frames.
            if !self.samples.is_empty() {
                let frames: Vec<Frame> = self
                    .samples
                    .chunks_exact(channels)
                    .map(|frame| Frame::new(finite(frame[0]), finite(frame[channels - 1])))
                    .collect();
                self.position += frames.len();
                return Ok(frames);
            }
        }
        // Kira keeps decoding until it reaches the length it was given, so an early end is padded with silence.
        let missing = self
            .clip
            .frames
            .saturating_sub(self.position)
            .min(PADDING_FRAMES);
        self.position += missing;
        Ok(vec![Frame::ZERO; missing])
    }
}

/// Logs the first error of a stream. It ends the sound, but Kira can ask again until it has stopped.
pub(crate) fn report(failed: &mut bool, error: Error) -> std::io::Error {
    if !std::mem::replace(failed, true) {
        log::warn!("streamed audio stopped: {error}");
    }
    io_error(error)
}

fn io_error(error: Error) -> std::io::Error {
    std::io::Error::other(error.to_string())
}

impl kira::sound::streaming::Decoder for ClipStream {
    type Error = std::io::Error;

    fn sample_rate(&self) -> u32 {
        self.clip.sample_rate
    }

    fn num_frames(&self) -> usize {
        self.clip.frames
    }

    fn decode(&mut self) -> Result<Vec<Frame>, Self::Error> {
        if let Some(chunk) = self.pending.take() {
            return Ok(chunk);
        }
        self.next_frames()
            .map_err(|error| report(&mut self.failed, error))
    }

    /// Opens the clip again and decodes up to `index`. Music seeks are rare: a loop returns to the start.
    fn seek(&mut self, index: usize) -> Result<usize, Self::Error> {
        self.pending = None;
        if self.position > 0 {
            self.clip = Opened::new(self.bytes.clone()).map_err(io_error)?;
            self.position = 0;
        }
        let target = index.min(self.clip.frames);
        let mut skipped = 0;
        while skipped < target {
            let chunk = self.next_frames().map_err(io_error)?;
            if chunk.is_empty() {
                break;
            }
            if skipped + chunk.len() > target {
                // Hand back the start of this packet; Kira skips forward within it.
                self.pending = Some(chunk);
                return Ok(skipped);
            }
            skipped += chunk.len();
        }
        Ok(skipped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bank::Decoders;
    use kira::sound::streaming::Decoder;
    use std::sync::Arc;

    const VORBIS: &[u8] = include_bytes!("../tests/fixtures/tone.ogg");

    #[test]
    fn streamed_vorbis_plays_the_decoded_clip_over_every_loop() {
        let clip = Decoders::default().decode(VORBIS.into()).unwrap();
        let mut stream = ClipStream::new(ClipBytes::from(Arc::<[u8]>::from(VORBIS))).unwrap();
        assert_eq!(stream.num_frames(), clip.len());
        assert_eq!(stream.sample_rate(), clip.sample_rate);
        for pass in 0..3 {
            // Kira seeks before it starts and at every loop.
            assert_eq!(stream.seek(0).unwrap(), 0);
            let mut frames = Vec::new();
            while frames.len() < stream.num_frames() {
                frames.extend(stream.decode().unwrap());
            }
            assert_eq!(frames.len(), clip.len());
            for (index, &frame) in frames.iter().enumerate() {
                assert!(frame == clip.frame(index), "pass {pass}, frame {index}");
            }
        }
        assert!(stream.decode().unwrap().is_empty());

        let middle = clip.len() / 2;
        let start = stream.seek(middle).unwrap();
        let chunk = stream.decode().unwrap();
        assert!(start <= middle && start + chunk.len() > middle);
        assert!(chunk[middle - start] == clip.frame(middle));
    }
}
