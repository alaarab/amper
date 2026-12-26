//! Ogg Opus clips: symphonia reads the Ogg pages, and a pure-Rust decoder decodes the packets.
//!
//! Opus always decodes at 48 kHz. The decoder drops the header's pre-skip (the encoder's delay) itself, because
//! the Ogg reader leaves it in the first packets, and the end padding the reader trims from the last packet. A
//! clip therefore has exactly the frames that were encoded.

use amper_client_core::Error;
use kira::Frame;
use opus_decoder::OpusDecoder;
use symphonia::core::{
    codecs::{audio::AudioCodecParameters, audio::well_known::CODEC_ID_OPUS},
    packet::Packet,
};
#[cfg(not(target_arch = "wasm32"))]
use {
    crate::bank::{ClipBytes, probe},
    symphonia::core::{
        codecs::CodecParameters,
        formats::{FormatReader, TrackType},
    },
};

/// The rate every Opus stream decodes at.
pub(crate) const OPUS_RATE: u32 = 48_000;
/// The most frames one Opus packet holds: 120 ms at 48 kHz.
const MAX_PACKET_FRAMES: usize = 5_760;

/// Whether `bytes` start an Ogg stream whose first packet is an Opus header.
pub(crate) fn is_ogg_opus(bytes: &[u8]) -> bool {
    ogg_opus_header(bytes).is_some()
}

/// The first packet of an Ogg stream from its `OpusHead` on, when it starts with one.
fn ogg_opus_header(bytes: &[u8]) -> Option<&[u8]> {
    let head = 27 + usize::from(*bytes.get(26)?);
    bytes
        .get(head..)
        .filter(|head| bytes.starts_with(b"OggS") && head.starts_with(b"OpusHead"))
}

/// Refuses an Ogg Opus stream the decoder cannot play, from its header alone. Other formats pass.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn check_header(bytes: &[u8]) -> Result<(), Error> {
    ogg_opus_header(bytes).map_or(Ok(()), |head| Header::parse(head).map(drop))
}

/// Whether symphonia's reader marked this track as Opus.
pub(crate) fn is_opus(params: &AudioCodecParameters) -> bool {
    params.codec == CODEC_ID_OPUS
}

/// What decoding needs from an Opus identification header.
#[derive(Clone, Copy, PartialEq)]
struct Header {
    channels: usize,
    /// Output gain in Q7.8 dB.
    gain_q8: i16,
    /// Frames the encoder put before the first real one.
    pre_skip: usize,
}

impl Header {
    fn read(params: &AudioCodecParameters) -> Result<Self, Error> {
        Self::parse(params.extra_data.as_deref().unwrap_or_default())
    }

    fn parse(head: &[u8]) -> Result<Self, Error> {
        if head.len() < 19 || !head.starts_with(b"OpusHead") {
            return Err("Opus clip has no identification header".into());
        }
        let channels = usize::from(head[9]);
        // Mapping family 0 is one mono or stereo stream; other families carry several streams.
        if !(1..=2).contains(&channels) || head[18] != 0 {
            return Err("Opus clips must be one mono or stereo stream".into());
        }
        Ok(Self {
            channels,
            gain_q8: i16::from_le_bytes([head[16], head[17]]),
            pre_skip: usize::from(u16::from_le_bytes([head[10], head[11]])),
        })
    }
}

/// One Opus decoder, reused across clips with the same channel count and gain ([`OpusTrack::start`]).
pub(crate) struct OpusTrack {
    decoder: OpusDecoder,
    header: Header,
    /// Pre-skip frames still to drop.
    skip: usize,
    pcm: Vec<f32>,
}

impl OpusTrack {
    pub(crate) fn new(params: &AudioCodecParameters) -> Result<Self, Error> {
        let header = Header::read(params)?;
        let decoder =
            OpusDecoder::new(OPUS_RATE, header.channels).map_err(|error| error.to_string())?;
        Ok(Self {
            decoder,
            header,
            skip: header.pre_skip,
            pcm: vec![0.0; MAX_PACKET_FRAMES * header.channels],
        })
    }

    /// Whether this decoder can decode the track `params` describes after [`OpusTrack::start`].
    pub(crate) fn fits(&self, params: &AudioCodecParameters) -> bool {
        Header::read(params).is_ok_and(|header| {
            (header.channels, header.gain_q8) == (self.header.channels, self.header.gain_q8)
        })
    }

    /// Returns the decoder to a new decoder's state for the track `params` describes.
    pub(crate) fn start(&mut self, params: &AudioCodecParameters) -> Result<(), Error> {
        self.header = Header::read(params)?;
        self.restart();
        Ok(())
    }

    /// Returns the decoder to a new decoder's state for the same track, to decode it again from the start.
    pub(crate) fn restart(&mut self) {
        self.decoder.reset();
        self.skip = self.header.pre_skip;
    }

    pub(crate) fn channels(&self) -> usize {
        self.header.channels
    }

    /// Decodes one packet and returns its kept samples, interleaved when stereo.
    pub(crate) fn decode(&mut self, packet: &Packet) -> Result<&[f32], Error> {
        let frames = self
            .decoder
            .decode_float(&packet.data, &mut self.pcm, false)
            .map_err(|error| format!("Opus packet: {error}"))?;
        let skipped = self.skip.min(frames);
        self.skip -= skipped;
        let trim_start = usize::try_from(packet.trim_start.get()).unwrap_or(frames);
        let start = skipped.max(trim_start).min(frames);
        let trim_end = usize::try_from(packet.trim_end.get()).unwrap_or(frames);
        let end = frames.saturating_sub(trim_end).max(start);
        let channels = self.header.channels;
        let kept = &mut self.pcm[start * channels..end * channels];
        if self.header.gain_q8 != 0 {
            let gain = 10f32.powf(f32::from(self.header.gain_q8) / (20.0 * 256.0));
            kept.iter_mut().for_each(|sample| *sample *= gain);
        }
        Ok(kept)
    }
}

/// Interleaved stereo samples as frames.
pub(crate) fn stereo_frames(samples: &[f32]) -> impl Iterator<Item = Frame> + '_ {
    samples
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[left, right]| Frame::new(left, right))
}

#[cfg(not(target_arch = "wasm32"))]
/// Streams an Ogg Opus clip for Kira, decoding one packet at a time on Kira's stream thread.
pub(crate) struct OpusStream {
    bytes: ClipBytes,
    reader: Box<dyn FormatReader>,
    track_id: u32,
    track: OpusTrack,
    frames: usize,
    /// Frames decoded so far, including `pending`.
    position: usize,
    /// A packet a seek landed in, returned by the next decode.
    pending: Option<Vec<Frame>>,
    failed: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl OpusStream {
    pub(crate) fn new(bytes: ClipBytes) -> Result<Self, Error> {
        let opened = Opened::new(bytes.clone())?;
        let track = OpusTrack::new(&opened.params)?;
        // The reader counts the pre-skip frames as part of the track.
        let frames = opened
            .frames
            .ok_or("streamed Opus needs the clip's length from its last Ogg page")?
            .saturating_sub(track.header.pre_skip);
        Ok(Self {
            bytes,
            reader: opened.reader,
            track_id: opened.track_id,
            track,
            frames,
            position: 0,
            pending: None,
            failed: false,
        })
    }

    pub(crate) fn duration(&self) -> f64 {
        self.frames as f64 / f64::from(OPUS_RATE)
    }

    fn next_frames(&mut self) -> Result<Vec<Frame>, Error> {
        while let Some(packet) = self.reader.next_packet()? {
            if packet.track_id != self.track_id {
                continue;
            }
            let mono = self.track.channels() == 1;
            let samples = self.track.decode(&packet)?;
            let frames: Vec<Frame> = if mono {
                samples.iter().copied().map(Frame::from_mono).collect()
            } else {
                stereo_frames(samples).collect()
            };
            if !frames.is_empty() {
                self.position += frames.len();
                return Ok(frames);
            }
        }
        // Kira keeps decoding until it reaches the length it was given, so an early end is padded with silence.
        let missing = self
            .frames
            .saturating_sub(self.position)
            .min(MAX_PACKET_FRAMES);
        self.position += missing;
        Ok(vec![Frame::ZERO; missing])
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl kira::sound::streaming::Decoder for OpusStream {
    type Error = std::io::Error;

    fn sample_rate(&self) -> u32 {
        OPUS_RATE
    }

    fn num_frames(&self) -> usize {
        self.frames
    }

    fn decode(&mut self) -> Result<Vec<Frame>, Self::Error> {
        if let Some(chunk) = self.pending.take() {
            return Ok(chunk);
        }
        self.next_frames()
            .map_err(|error| crate::stream::report(&mut self.failed, error))
    }

    /// Restarts from the beginning and decodes up to `index`: Opus needs the packets before a point to decode it
    /// cleanly, and music seeks are rare (a loop returns to the start).
    fn seek(&mut self, index: usize) -> Result<usize, Self::Error> {
        self.reader = Opened::new(self.bytes.clone()).map_err(io_error)?.reader;
        self.track.restart();
        self.position = 0;
        self.pending = None;
        let target = index.min(self.frames);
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

#[cfg(not(target_arch = "wasm32"))]
/// An Ogg Opus clip opened for reading.
struct Opened {
    reader: Box<dyn FormatReader>,
    track_id: u32,
    params: AudioCodecParameters,
    /// The reader's frame count, which includes the pre-skip.
    frames: Option<usize>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Opened {
    fn new(bytes: ClipBytes) -> Result<Self, Error> {
        let reader = probe(bytes)?;
        let track = reader
            .default_track(TrackType::Audio)
            .ok_or("audio clip has no default track")?;
        let Some(CodecParameters::Audio(params)) = track.codec_params.as_ref() else {
            return Err("audio clip has no default track".into());
        };
        if !is_opus(params) {
            return Err("not an Opus clip".into());
        }
        let frames = track
            .num_frames
            .and_then(|frames| usize::try_from(frames).ok());
        let (track_id, params) = (track.id, params.clone());
        Ok(Self {
            reader,
            track_id,
            params,
            frames,
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn io_error(error: Error) -> std::io::Error {
    std::io::Error::other(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bank::{ClipBytes, ClipJob, Decoders, Media, PartialClip, decode_all};
    use kira::sound::streaming::Decoder;
    use std::sync::{Arc, atomic::AtomicUsize};

    /// 0.5 s of a 440 Hz sine at half scale, mono.
    const MONO: &[u8] = include_bytes!("../tests/fixtures/tone-mono.opus");
    /// 0.5 s: 440 Hz at half scale on the left, 660 Hz at quarter scale on the right.
    const STEREO: &[u8] = include_bytes!("../tests/fixtures/tone-stereo.opus");
    const VORBIS: &[u8] = include_bytes!("../tests/fixtures/tone.ogg");

    /// Signal-to-error ratio in dB against a sine, past the codec's first 10 ms.
    fn snr(samples: impl Iterator<Item = f32>, amplitude: f32, hz: f32) -> f32 {
        let (mut signal, mut error) = (0.0f64, 0.0f64);
        for (index, sample) in samples.enumerate().skip(480) {
            let expected = amplitude
                * (2.0 * std::f32::consts::PI * hz * index as f32 / OPUS_RATE as f32).sin();
            signal += f64::from(expected).powi(2);
            error += f64::from(sample - expected).powi(2);
        }
        (10.0 * (signal / error).log10()) as f32
    }

    #[test]
    fn ogg_opus_is_told_from_other_clips() {
        assert!(is_ogg_opus(MONO) && is_ogg_opus(STEREO));
        assert!(!is_ogg_opus(VORBIS));
        assert!(!is_ogg_opus(b"OggS"));
        // Browser music is not decoded when its bank loads, but a stream that cannot play is still refused then.
        assert!(check_header(STEREO).is_ok() && check_header(VORBIS).is_ok());
        let mut surround = STEREO.to_vec();
        surround[27 + usize::from(STEREO[26]) + 9] = 6;
        assert!(Media::web_stream(ClipBytes::from(Arc::<[u8]>::from(surround))).is_err());
    }

    #[test]
    fn opus_clips_decode_to_their_encoded_frames() {
        let mut decoders = Decoders::default();
        let mono = decoders.decode(MONO.into()).unwrap();
        assert_eq!((mono.sample_rate, mono.len()), (OPUS_RATE, 24_000));
        let left = (0..mono.len()).map(|index| mono.frame(index).left);
        assert!(snr(left, 0.5, 440.0) > 20.0);

        let stereo = decoders.decode(STEREO.into()).unwrap();
        assert_eq!(stereo.len(), 24_000);
        let left = (0..stereo.len()).map(|index| stereo.frame(index).left);
        let right = (0..stereo.len()).map(|index| stereo.frame(index).right);
        assert!(snr(left, 0.5, 440.0) > 20.0);
        assert!(snr(right, 0.25, 660.0) > 20.0);

        // A reused decoder decodes as a new one did.
        let again = decoders.decode(MONO.into()).unwrap();
        assert!((0..mono.len()).all(|index| mono.frame(index) == again.frame(index)));
        assert_eq!(decoders.len(), 2, "one decoder per channel count");
    }

    #[test]
    fn a_browser_clip_decodes_over_several_frames_with_others_between() {
        let bytes = Arc::new(AtomicUsize::new(0));
        let mut decoders = Decoders::default();
        let job = |clip: &'static [u8], stream| {
            ClipJob::new(Ok(ClipBytes::from(Arc::<[u8]>::from(clip))), stream)
        };
        let start = |clip, decoders: &mut Decoders| {
            PartialClip::start(job(clip, false), decoders).unwrap_or_else(|_| panic!("not a clip"))
        };
        for clip in [MONO, STEREO, VORBIS] {
            let whole = Decoders::default().decode(clip.into()).unwrap();
            let mut part = start(clip, &mut decoders);
            let mut frames = 1;
            let media = loop {
                match part.run(|| true, &mut decoders, &bytes) {
                    Ok(media) => break media.unwrap(),
                    Err(rest) => part = rest,
                }
                let paused_bytes = bytes.load(std::sync::atomic::Ordering::Relaxed);
                // A cue played before its turn decodes at once with a like decoder in the middle of this clip.
                assert!(
                    start(clip, &mut decoders)
                        .run(|| false, &mut decoders, &bytes)
                        .is_ok()
                );
                frames += 1;
                // The first packets can be all pre-skip.
                assert!(
                    frames < 4 || paused_bytes > 0,
                    "a paused clip's samples are counted"
                );
            };
            assert!(frames > 3, "{frames} frames");
            let media = media.samples().unwrap();
            assert_eq!(media.len(), whole.len());
            assert!((0..whole.len()).all(|index| media.frame(index) == whole.frame(index)));
        }
        // Music that streams, and a clip that cannot be read, have nothing to decode.
        assert!(matches!(
            PartialClip::start(job(MONO, true), &mut decoders),
            Err(Ok(Media::WebStream(..)))
        ));
        assert!(matches!(
            PartialClip::start(ClipJob::new(Err("missing".into()), false), &mut decoders),
            Err(Err(_))
        ));
    }

    #[test]
    fn opus_decodes_on_the_bank_decode_threads_and_streams() {
        let jobs = (0..40)
            .map(|index| ClipJob::new(Ok(ClipBytes::from(Arc::<[u8]>::from(MONO))), index == 0))
            .collect();
        let media = decode_all(jobs, false, Arc::new(AtomicUsize::new(0)));
        assert!(matches!(&media[0], Ok(Media::Stream { duration, .. }) if *duration == 0.5));
        for clip in &media[1..] {
            assert_eq!(clip.as_ref().unwrap().samples().unwrap().len(), 24_000);
        }
        // Browser music stays encoded, to be decoded a little at a time as it plays.
        let web = decode_all(
            vec![ClipJob::new(
                Ok(ClipBytes::from(Arc::<[u8]>::from(MONO))),
                true,
            )],
            true,
            Arc::new(AtomicUsize::new(0)),
        );
        assert!(matches!(&web[0], Ok(Media::WebStream(..))));
    }

    #[test]
    fn streamed_opus_matches_the_decoded_clip_and_seeks() {
        let clip = Decoders::default().decode(STEREO.into()).unwrap();
        let mut stream = OpusStream::new(ClipBytes::from(Arc::<[u8]>::from(STEREO))).unwrap();
        assert_eq!(
            (stream.sample_rate(), stream.num_frames()),
            (OPUS_RATE, 24_000)
        );
        let mut frames = Vec::new();
        while frames.len() < stream.num_frames() {
            frames.extend(stream.decode().unwrap());
        }
        assert_eq!(frames.len(), clip.len());
        assert!(
            frames
                .iter()
                .enumerate()
                .all(|(index, &frame)| frame == clip.frame(index))
        );
        assert!(
            stream.decode().unwrap().is_empty(),
            "nothing after the last frame"
        );

        let start = stream.seek(10_000).unwrap();
        assert!(start <= 10_000);
        let chunk = stream.decode().unwrap();
        assert!(start + chunk.len() > 10_000);
        assert_eq!(chunk[10_000 - start], clip.frame(10_000));
    }

    /// Rewrites each Ogg page's checksum, so damage inside a page reaches the decoder.
    fn seal(bytes: &mut [u8]) {
        let mut at = 0;
        while bytes.get(at..at + 4) == Some(b"OggS") && at + 27 <= bytes.len() {
            let body = at + 27 + usize::from(bytes[at + 26]);
            let Some(table) = bytes.get(at + 27..body) else {
                return;
            };
            let end = body + table.iter().copied().map(usize::from).sum::<usize>();
            let Some(page) = bytes.get_mut(at..end) else {
                return;
            };
            page[22..26].fill(0);
            let sum = page.iter().fold(0_u32, |sum, &byte| {
                (0..8).fold(sum ^ u32::from(byte) << 24, |sum, _| {
                    sum << 1 ^ if sum >> 31 == 1 { 0x04c1_1db7 } else { 0 }
                })
            });
            page[22..26].copy_from_slice(&sum.to_le_bytes());
            at = end;
        }
    }

    #[test]
    fn a_damaged_packet_ends_streamed_music_with_a_report() {
        // The third page holds the sound. Its packets are under 255 bytes, so each has one entry.
        let page = MONO
            .windows(4)
            .enumerate()
            .filter(|(_, tag)| *tag == b"OggS")
            .nth(2)
            .unwrap()
            .0;
        let table = &MONO[page + 27..page + 27 + usize::from(MONO[page + 26])];
        assert!(table.iter().all(|&length| length < 255));
        let packet =
            page + 27 + table.len() + table[..13].iter().copied().map(usize::from).sum::<usize>();
        // A packet that says it holds a stated number of frames, and then that there are none.
        let mut bytes = MONO.to_vec();
        bytes[packet] |= 3;
        bytes[packet + 1] = 0;
        seal(&mut bytes);
        let mut stream = OpusStream::new(ClipBytes::from(Arc::<[u8]>::from(bytes))).unwrap();
        let mut played = 0;
        while let Ok(frames) = stream.decode() {
            assert!(!stream.failed && !frames.is_empty());
            played += frames.len();
        }
        assert!(stream.failed);
        assert!((1..24_000).contains(&played), "{played}");
    }

    #[test]
    fn damaged_and_cut_off_opus_files_never_panic() {
        let mut state = 0x9e37_79b9_u32;
        let mut random = |below: usize| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize % below
        };
        let mut refused = 0;
        for clip in [MONO, STEREO] {
            for round in 0..30 {
                let mut bytes = clip.to_vec();
                if round % 3 == 0 {
                    bytes.truncate(random(clip.len()));
                } else {
                    for _ in 0..=random(12) {
                        let at = random(bytes.len());
                        bytes[at] = random(256) as u8;
                    }
                    seal(&mut bytes);
                }
                let samples = Decoders::default().decode(bytes.clone().into());
                refused += usize::from(samples.is_err());
                if let Ok(mut stream) = OpusStream::new(ClipBytes::from(Arc::<[u8]>::from(bytes))) {
                    for _ in 0..200 {
                        if stream.decode().is_err() {
                            break;
                        }
                    }
                }
            }
        }
        assert!(refused > 0, "no damaged clip was refused");
    }
}
