//! Bank declarations, media decoding and seeded cue selection.

use std::{
    borrow::Cow,
    io::Cursor,
    mem::size_of_val,
    ops::Range,
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use amper_client_core::{DataPath, Error, IdMap};
use kira::Frame;
use serde::Deserialize;
use symphonia::core::{
    audio::{
        Audio, AudioBuffer, Channels, GenericAudioBufferRef,
        conv::{FromSample, IntoSample},
        sample::Sample,
    },
    codecs::{CodecParameters, audio::AudioCodecId, audio::AudioDecoder},
    formats::{FormatReader, TrackType},
    io::MediaSourceStream,
};

use crate::{Bus, BusId, BusSpec, Buses, RegisteredBus, SoundId, spatial::Attenuation};

#[derive(Deserialize, Default, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Class {
    Ambient,
    #[default]
    Normal,
    Important,
    Critical,
}

impl Class {
    pub(crate) fn event(self) -> &'static str {
        match self {
            Self::Ambient => "class:ambient",
            Self::Normal => "class:normal",
            Self::Important => "class:important",
            Self::Critical => "class:critical",
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Cue {
    pub steal: Option<crate::Steal>,
    #[serde(default)]
    pub no_repeat: bool,
    #[serde(skip)]
    pub last_variant: Option<usize>,
    #[serde(skip)]
    pub sequence: u32,
    #[serde(alias = "variants")]
    files: Vec<String>,
    #[serde(default = "one")]
    pub volume: f32,
    #[serde(default = "unity_range")]
    pub volume_range: [f32; 2],
    #[serde(default = "unity_range")]
    pub pitch: [f32; 2],
    #[serde(rename = "bus")]
    bus_name: String,
    #[serde(skip, default = "master")]
    pub bus: BusId,
    #[serde(default = "one", alias = "max_instances")]
    limit: f32,
    #[serde(default, alias = "cooldown")]
    pub retrigger: f32,
    #[serde(default)]
    pub class: Class,
    priority: Option<i32>,
    #[serde(default = "one")]
    pub duration: f32,
    #[serde(default, rename = "loop")]
    pub looped: bool,
    pub attenuation: Option<Attenuation>,
    stream: Option<bool>,
    #[serde(skip)]
    pub media: Vec<Media>,
    #[serde(skip)]
    pub last_played: Option<f64>,
}

impl Cue {
    fn valid(&self) -> bool {
        !self.files.is_empty()
            && self.files.iter().all(|file| !file.is_empty())
            && (0.0..=1.0).contains(&self.volume)
            && valid_range(self.volume_range, 0.0, 4.0)
            && valid_range(self.pitch, f32::EPSILON, 16.0)
            && self.limit >= 1.0
            && self.limit.fract() == 0.0
            && nonnegative(self.retrigger)
            && self.duration.is_finite()
            && self.duration > 0.0
            && self.attenuation.is_none_or(Attenuation::valid)
            && (self.stream != Some(true) || self.bus == Bus::Music.into())
    }

    /// Maximum concurrent voices authored for this cue.
    pub fn limit(&self) -> usize {
        self.limit as usize
    }

    /// Candidate file paths in selection order, including weighted duplicates.
    pub fn files(&self) -> &[String] {
        &self.files
    }

    /// Explicit stealing priority or the numeric priority of the cue class.
    pub fn priority(&self) -> i32 {
        self.priority.unwrap_or(self.class as i32)
    }

    /// Selects media, pitch multiplier, gain and file index using the seed and repeat history.
    ///
    /// # Panics
    /// Requires at least one file and a valid previous variant index.
    pub fn variation(&self, id: SoundId, seed: u32) -> (Option<&Media>, f32, f32, usize) {
        // Separate draws keep variant, pitch and gain independent.
        let mut state = seed ^ id.0.rotate_left(16);
        let draw_index = draw(&mut state);
        let mut variant = draw_index as usize % self.files.len();
        if let Some(last) = self.last_variant {
            let mut random = draw_index ^ self.sequence.wrapping_mul(0x9e3779b9);
            // Draw uniformly among slots with a different file, including weighted duplicates.
            let mut choices = self
                .files
                .iter()
                .enumerate()
                .filter(|(_, file)| **file != self.files[last]);
            let count = choices.clone().count();
            if count > 0 {
                variant = choices.nth(draw(&mut random) as usize % count).unwrap().0;
            }
        }
        let pitch = between(self.pitch, draw(&mut state));
        let gain = self.volume * between(self.volume_range, draw(&mut state));
        (self.media.get(variant), pitch, gain, variant)
    }
}

/// A clip's encoded bytes: a whole buffer, or a range of a buffer that several clips share. A game that keeps its
/// effects in one file hands each clip out as a range of it, so loading a bank copies none of them.
///
/// Bytes built into the program with `include_bytes!` convert with `ClipBytes::from` and are read in place, while an
/// `Arc<[u8]>` made from them is a second copy in memory.
#[derive(Clone, Debug)]
pub struct ClipBytes {
    bytes: Buffer,
    start: usize,
    end: usize,
}

#[derive(Clone, Debug)]
enum Buffer {
    Shared(Arc<[u8]>),
    Static(&'static [u8]),
}

impl ClipBytes {
    /// The bytes of `bytes` in `range`, or `None` when the range does not lie inside the buffer.
    pub fn slice(bytes: Arc<[u8]>, range: Range<usize>) -> Option<Self> {
        (range.start <= range.end && range.end <= bytes.len()).then_some(Self {
            bytes: Buffer::Shared(bytes),
            start: range.start,
            end: range.end,
        })
    }

    /// Whether this clip reads from `buffer` itself, not from a copy of it.
    pub fn shares(&self, buffer: &Arc<[u8]>) -> bool {
        matches!(&self.bytes, Buffer::Shared(bytes) if Arc::ptr_eq(bytes, buffer))
    }
}

impl From<Arc<[u8]>> for ClipBytes {
    fn from(bytes: Arc<[u8]>) -> Self {
        let end = bytes.len();
        Self {
            bytes: Buffer::Shared(bytes),
            start: 0,
            end,
        }
    }
}

impl From<&'static [u8]> for ClipBytes {
    fn from(bytes: &'static [u8]) -> Self {
        Self {
            bytes: Buffer::Static(bytes),
            start: 0,
            end: bytes.len(),
        }
    }
}

impl AsRef<[u8]> for ClipBytes {
    fn as_ref(&self) -> &[u8] {
        let bytes = match &self.bytes {
            Buffer::Shared(bytes) => bytes,
            Buffer::Static(bytes) => *bytes,
        };
        &bytes[self.start..self.end]
    }
}

/// The samples of browser Opus music that was played as a voice, shared by every cue using the clip. `None` inside
/// once the decode has failed.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) type VoiceClip = Arc<OnceLock<Option<Arc<Clip>>>>;

#[derive(Clone)]
pub(crate) enum Media {
    Samples(Arc<Clip>),
    #[cfg(not(target_arch = "wasm32"))]
    Stream {
        bytes: ClipBytes,
        duration: f64,
    },
    #[cfg(any(target_arch = "wasm32", test))]
    WebStream(ClipBytes, VoiceClip),
}

/// A share of some decoded bytes: the first owner charges them, and dropping the last owner refunds them.
pub(crate) struct ByteCharge {
    bytes: usize,
    counter: Arc<AtomicUsize>,
}

impl ByteCharge {
    fn new(bytes: usize, counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(bytes, Ordering::Relaxed);
        Self { bytes, counter }
    }

    fn counter(&self) -> &Arc<AtomicUsize> {
        &self.counter
    }
}

impl Drop for ByteCharge {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// The stereo frames a non-streamed music sound plays, with the charge that keeps their memory counted until
/// Kira drops the sound.
#[derive(Clone)]
pub(crate) struct MusicFrames {
    pub frames: Arc<[Frame]>,
    pub charge: Arc<ByteCharge>,
}

/// Decoded audio at its source sample rate.
pub(crate) struct Clip {
    pub sample_rate: u32,
    pub samples: ClipSamples,
    /// A mono or compact clip expanded for Kira's static music resampler, filled on first music use.
    stereo: OnceLock<MusicFrames>,
    /// The charge for this clip's own sample buffer.
    samples_charge: Arc<ByteCharge>,
}

/// Mono stores one value per frame. Stereo stores a pair in playback order.
pub(crate) enum ClipSamples {
    Mono(Arc<[f32]>),
    Stereo(Arc<[Frame]>),
    /// Either layout in half the memory ([`Packing`]): `scale` times each value, stereo pairs interleaved.
    Compact {
        samples: Vec<i16>,
        stereo: bool,
        scale: f32,
    },
}

impl ClipSamples {
    fn bytes(&self) -> usize {
        match self {
            Self::Mono(samples) => size_of_val(samples.as_ref()),
            Self::Stereo(frames) => size_of_val(frames.as_ref()),
            Self::Compact { samples, .. } => size_of_val(samples.as_slice()),
        }
    }
}

impl Clip {
    /// The size of the clip's own sample buffer.
    pub fn buffer_bytes(&self) -> usize {
        self.samples.bytes()
    }

    /// The same clip as [`Compacting`] makes it. `None` for a clip that is compact already or has samples that are
    /// not finite.
    #[cfg(test)]
    pub fn compact(&self) -> Option<Self> {
        let pcm = match &self.samples {
            ClipSamples::Mono(samples) => Pcm::Mono(samples),
            ClipSamples::Stereo(frames) => Pcm::Stereo(frames),
            ClipSamples::Compact { .. } => return None,
        };
        let mut packing = Packing::default();
        packing.run(pcm, &mut || false);
        let samples = packing.finish(pcm)?;
        let charge = ByteCharge::new(samples.bytes(), Arc::clone(self.samples_charge.counter()));
        Some(Self::new_charged(self.sample_rate, samples, charge))
    }

    #[cfg(test)]
    /// Wraps PCM at the given sample rate in Hz and charges its storage to the shared byte counter.
    pub fn new(sample_rate: u32, samples: ClipSamples, byte_counter: Arc<AtomicUsize>) -> Self {
        let bytes = samples.bytes();
        Self::new_charged(sample_rate, samples, ByteCharge::new(bytes, byte_counter))
    }

    /// Builds a clip that takes over a charge already made for its sample buffer.
    fn new_charged(sample_rate: u32, samples: ClipSamples, charge: ByteCharge) -> Self {
        Self {
            sample_rate,
            samples,
            stereo: OnceLock::new(),
            samples_charge: Arc::new(charge),
        }
    }

    /// Returns the number of frames.
    pub fn len(&self) -> usize {
        match &self.samples {
            ClipSamples::Mono(samples) => samples.len(),
            ClipSamples::Stereo(frames) => frames.len(),
            ClipSamples::Compact {
                samples, stereo, ..
            } => samples.len() / if *stereo { 2 } else { 1 },
        }
    }

    /// Returns a stereo frame for the mixer, duplicating a mono value into both channels.
    pub fn frame(&self, index: usize) -> Frame {
        match &self.samples {
            ClipSamples::Mono(samples) => Frame::from_mono(samples[index]),
            ClipSamples::Stereo(frames) => frames[index],
            ClipSamples::Compact {
                samples,
                stereo: false,
                scale,
            } => Frame::from_mono(f32::from(samples[index]) * scale),
            ClipSamples::Compact {
                samples,
                stereo: true,
                scale,
            } => Frame::new(
                f32::from(samples[2 * index]) * scale,
                f32::from(samples[2 * index + 1]) * scale,
            ),
        }
    }

    /// Returns the stereo frames Kira's static music resampler needs, expanding a mono or compact clip at most once.
    /// Non-streamed mono music therefore costs stereo memory after it first plays, and so does a compact stereo clip
    /// of a cue on another bus. Streamed music keeps its bounded buffer and is unaffected. The frames keep the charge that counts their memory.
    pub fn music_frames(&self) -> MusicFrames {
        match &self.samples {
            ClipSamples::Stereo(frames) => MusicFrames {
                frames: Arc::clone(frames),
                charge: Arc::clone(&self.samples_charge),
            },
            ClipSamples::Mono(_) | ClipSamples::Compact { .. } => self
                .stereo
                .get_or_init(|| {
                    let frames: Arc<[Frame]> =
                        (0..self.len()).map(|index| self.frame(index)).collect();
                    MusicFrames {
                        charge: Arc::new(ByteCharge::new(
                            size_of_val(frames.as_ref()),
                            Arc::clone(self.samples_charge.counter()),
                        )),
                        frames,
                    }
                })
                .clone(),
        }
    }

    /// Returns the size of the decoded PCM buffers this clip holds, including an expanded mono music copy.
    #[cfg(test)]
    pub fn sample_bytes(&self) -> usize {
        self.samples.bytes()
            + self
                .stereo
                .get()
                .map_or(0, |music| size_of_val(music.frames.as_ref()))
    }
}

/// Decoded samples, mono or stereo.
#[derive(Clone, Copy)]
enum Pcm<'a> {
    Mono(&'a [f32]),
    Stereo(&'a [Frame]),
}

impl Pcm<'_> {
    /// The number of frames.
    fn len(self) -> usize {
        match self {
            Self::Mono(samples) => samples.len(),
            Self::Stereo(frames) => frames.len(),
        }
    }

    /// The number of values: two for a stereo frame.
    fn values(self) -> usize {
        match self {
            Self::Mono(samples) => samples.len(),
            Self::Stereo(frames) => 2 * frames.len(),
        }
    }

    /// Visits the values of a range of frames, stereo pairs interleaved.
    fn each(self, range: Range<usize>, mut visit: impl FnMut(f32)) {
        match self {
            Self::Mono(samples) => samples[range].iter().copied().for_each(visit),
            Self::Stereo(frames) => {
                for frame in &frames[range] {
                    visit(frame.left);
                    visit(frame.right);
                }
            }
        }
    }
}

/// The making of [`ClipSamples::Compact`], 16 bits a sample, straight from the decoded samples and a block at a time.
/// Audio from a source of 16 bits or fewer keeps its exact values. Other audio is rounded, and a clip above full scale
/// is scaled down to fit, so its peaks are not cut off.
#[derive(Default)]
struct Packing {
    /// Frames whose peaks are known.
    scanned: usize,
    low: f32,
    high: f32,
    /// Found a value that is not finite: the clip stays as it is.
    refused: bool,
    /// Frames in `samples`.
    packed: usize,
    samples: Vec<i16>,
}

impl Packing {
    /// Frames between two looks at `pause`.
    const BLOCK: usize = 8192;
    const STEPS: f32 = 32_768.0;

    /// Goes on with `pcm`, the same one every time, until it is done or `pause` says so, at least one block. Returns
    /// whether it is done.
    fn run(&mut self, pcm: Pcm<'_>, pause: &mut impl FnMut() -> bool) -> bool {
        let len = pcm.len();
        while self.scanned < len {
            let end = len.min(self.scanned + Self::BLOCK);
            let (mut low, mut high, mut finite) = (self.low, self.high, true);
            pcm.each(self.scanned..end, |value| {
                finite &= value.is_finite();
                low = low.min(value);
                high = high.max(value);
            });
            if !finite {
                self.refused = true;
                return true;
            }
            (self.low, self.high, self.scanned) = (low, high, end);
            if pause() {
                return false;
            }
        }
        let scale = self.scale();
        if self.packed == 0 {
            self.samples.reserve_exact(pcm.values());
        }
        while self.packed < len {
            let end = len.min(self.packed + Self::BLOCK);
            let samples = &mut self.samples;
            pcm.each(self.packed..end, |value| {
                samples.push((value / scale).round() as i16);
            });
            self.packed = end;
            if end < len && pause() {
                return false;
            }
        }
        true
    }

    fn scale(&self) -> f32 {
        if self.low >= -1.0 && self.high <= (Self::STEPS - 1.0) / Self::STEPS {
            1.0 / Self::STEPS
        } else {
            self.high.max(-self.low) / (Self::STEPS - 1.0)
        }
    }

    /// The samples made from `pcm`, once `run` is done. `None` when they cannot be kept in 16 bits.
    fn finish(self, pcm: Pcm<'_>) -> Option<ClipSamples> {
        if self.refused {
            return None;
        }
        Some(ClipSamples::Compact {
            scale: self.scale(),
            samples: self.samples,
            stereo: matches!(pcm, Pcm::Stereo(_)),
        })
    }
}

/// A decoded clip on its way to 16 bits a sample. The decoded samples go as soon as the new ones are complete.
struct Compacting {
    sample_rate: u32,
    frames: DecodedFrames,
    charge: ByteCharge,
    packing: Packing,
    packed_charge: ByteCharge,
}

impl Compacting {
    fn new(sample_rate: u32, frames: DecodedFrames, charge: ByteCharge) -> Self {
        let bytes = frames.pcm().values() * size_of::<i16>();
        Self {
            sample_rate,
            packed_charge: ByteCharge::new(bytes, Arc::clone(charge.counter())),
            frames,
            charge,
            packing: Packing::default(),
        }
    }

    /// Goes on until it is done or `pause` says so. Returns whether it is done.
    fn run(&mut self, pause: &mut impl FnMut() -> bool) -> bool {
        self.packing.run(self.frames.pcm(), pause)
    }

    fn finish(self) -> Result<Clip, &'static str> {
        let pcm = self.frames.pcm();
        // `into_clip` has the errors for a clip without samples.
        let samples = if self.sample_rate == 0 || pcm.len() == 0 {
            None
        } else {
            self.packing.finish(pcm)
        };
        match samples {
            Some(samples) => Ok(Clip::new_charged(
                self.sample_rate,
                samples,
                self.packed_charge,
            )),
            None => self.frames.into_clip(self.sample_rate, self.charge),
        }
    }
}

/// A decoded clip before it becomes [`Media`]: decode threads return frames, and the loading thread builds the
/// shared sample buffers the bank keeps. A clip in 16 bits a sample is finished on the thread.
enum Decoded {
    Media(Media),
    /// Frames already charged to the owning `Audio`, so a finished decode stays counted until a clip takes over.
    Frames(u32, DecodedFrames, ByteCharge),
}

enum DecodedFrames {
    Mono(Vec<f32>),
    Stereo(Vec<Frame>),
}

impl DecodedFrames {
    fn sample_bytes(&self) -> usize {
        match self {
            Self::Mono(samples) => size_of_val(samples.as_slice()),
            Self::Stereo(frames) => size_of_val(frames.as_slice()),
        }
    }

    /// Whether 16 bits a sample save memory, for [`ClipJob::music`] or another clip.
    fn packs(&self, music: bool) -> bool {
        !music || matches!(self, Self::Mono(_))
    }

    fn pcm(&self) -> Pcm<'_> {
        match self {
            Self::Mono(samples) => Pcm::Mono(samples),
            Self::Stereo(frames) => Pcm::Stereo(frames),
        }
    }

    fn into_clip(self, sample_rate: u32, charge: ByteCharge) -> Result<Clip, &'static str> {
        if sample_rate == 0 {
            return Err("audio clip contains no samples");
        }
        let samples = match self {
            Self::Mono(samples) if !samples.is_empty() => ClipSamples::Mono(samples.into()),
            Self::Stereo(frames) if !frames.is_empty() => ClipSamples::Stereo(frames.into()),
            _ => return Err("audio clip contains no samples"),
        };
        Ok(Clip::new_charged(sample_rate, samples, charge))
    }

    fn stereo(&mut self) -> &mut Vec<Frame> {
        if let Self::Mono(samples) = self {
            // A layout change keeps earlier mono frames centered, as with the old decode path.
            let mut frames = Vec::with_capacity(samples.capacity());
            frames.extend(samples.iter().copied().map(Frame::from_mono));
            *self = Self::Stereo(frames);
        }
        let Self::Stereo(frames) = self else {
            unreachable!()
        };
        frames
    }
}

impl Decoded {
    /// Keeps the samples of a clip in half the memory, unless `music` would then need more ([`ClipJob::music`]).
    /// Streams are left as they are.
    fn compact(self, music: bool) -> Result<Self, &'static str> {
        match self {
            Self::Frames(sample_rate, frames, charge) if frames.packs(music) => {
                let mut clip = Compacting::new(sample_rate, frames, charge);
                clip.run(&mut || false);
                Ok(Self::Media(Media::Samples(Arc::new(clip.finish()?))))
            }
            media => Ok(media),
        }
    }

    fn into_media(self) -> Result<Media, String> {
        match self {
            Self::Media(media) => Ok(media),
            Self::Frames(sample_rate, frames, charge) => Ok(Media::Samples(Arc::new(
                frames.into_clip(sample_rate, charge)?,
            ))),
        }
    }
}

impl Media {
    fn decode(
        bytes: ClipBytes,
        stream: bool,
        web: bool,
        decoders: &mut Decoders,
        byte_counter: &Arc<AtomicUsize>,
    ) -> Result<Decoded, Error> {
        #[cfg(any(target_arch = "wasm32", test))]
        if stream && web {
            return Self::web_stream(bytes).map(Decoded::Media);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if stream {
            if crate::opus::is_ogg_opus(bytes.as_ref()) {
                let duration = crate::opus::OpusStream::new(bytes.clone())?.duration();
                return Ok(Decoded::Media(Self::Stream { bytes, duration }));
            }
            let duration = crate::stream::ClipStream::new(bytes.clone())?.duration();
            return Ok(Decoded::Media(Self::Stream { bytes, duration }));
        }
        let _ = (stream, web);
        let (sample_rate, frames) = decoders.decode_frames(bytes)?;
        // Charge the finished decode now, so it stays counted while the rest of the batch runs.
        let charge = ByteCharge::new(frames.sample_bytes(), Arc::clone(byte_counter));
        Ok(Decoded::Frames(sample_rate, frames, charge))
    }

    /// Keeps browser music encoded, to be decoded as it plays.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn web_stream(bytes: ClipBytes) -> Result<Self, Error> {
        crate::opus::check_header(bytes.as_ref())?;
        Ok(Self::WebStream(bytes, VoiceClip::default()))
    }

    /// Decodes browser Opus music whole for a voice, once for every cue that uses the clip: only the music track plays
    /// from a stream. An error is the clip's first failure; later calls yield `Ok(false)`.
    /// `Ok(true)` means the clip did not fail, which includes media that needs no such decode.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn decode_voice(&self, byte_counter: &Arc<AtomicUsize>) -> Result<bool, String> {
        let Self::WebStream(bytes, voice) = self else {
            return Ok(true);
        };
        if !crate::opus::is_ogg_opus(bytes.as_ref()) {
            return Ok(true);
        }
        if let Some(clip) = voice.get() {
            return Ok(clip.is_some());
        }
        let decoded = Self::decode(
            bytes.clone(),
            false,
            true,
            &mut Decoders::default(),
            byte_counter,
        )
        .map_err(|error| error.to_string())
        .and_then(Decoded::into_media);
        let clip = decoded.as_ref().ok().and_then(Self::samples).cloned();
        let _ = voice.set(clip);
        decoded.map(|_| true)
    }

    /// Playback length in seconds, unknown for browser streams not decoded for a voice.
    ///
    /// # Panics
    /// A decoded clip must have a nonzero sample rate and a representable duration.
    pub fn duration(&self) -> Option<f64> {
        // Preserve Kira's rounding to whole nanoseconds.
        let seconds = |clip: &Arc<Clip>| {
            Duration::from_secs_f64(clip.len() as f64 / f64::from(clip.sample_rate)).as_secs_f64()
        };
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Stream { duration, .. } => Some(*duration),
            #[cfg(any(target_arch = "wasm32", test))]
            Self::WebStream(..) => self.samples().map(seconds),
            Self::Samples(clip) => Some(seconds(clip)),
        }
    }

    /// Borrows resident PCM, yielding `None` for streamed music. Browser Opus music has it once decoded for a voice.
    pub fn samples(&self) -> Option<&Arc<Clip>> {
        match self {
            Self::Samples(samples) => Some(samples),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Stream { .. } => None,
            #[cfg(any(target_arch = "wasm32", test))]
            Self::WebStream(_, voice) => voice.get()?.as_ref(),
        }
    }
}

/// Decoders reused across the clips of one bank load. Building a Vorbis decoder (its codebooks, floors and
/// residues) costs about as much as decoding a short clip, and every clip from one encoder setting carries the
/// same setup: one shipped game's 394 effects use 3. A decoder is reused only for a byte-identical codec setup, after
/// `reset`, which returns it to a new decoder's state, so the samples are those kira's own loader decodes.
#[derive(Default)]
pub(crate) struct Decoders(
    Vec<(DecoderKey, Box<dyn AudioDecoder>)>,
    Vec<crate::opus::OpusTrack>,
);

#[derive(PartialEq)]
struct DecoderKey {
    codec: AudioCodecId,
    sample_rate: Option<u32>,
    channels: Option<Channels>,
    bits_per_sample: Option<u32>,
    max_frames_per_packet: Option<u64>,
    extra_data: Option<Box<[u8]>>,
}

/// Opens a clip's container.
pub(crate) fn probe(bytes: ClipBytes) -> Result<Box<dyn FormatReader>, Error> {
    let stream = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    Ok(symphonia::default::get_probe().probe(
        &Default::default(),
        stream,
        Default::default(),
        Default::default(),
    )?)
}

impl Decoders {
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.len() + self.1.len()
    }

    /// `StaticSoundData::from_cursor`, with the decoder taken from the cache.
    pub(crate) fn decode(&mut self, bytes: Arc<[u8]>) -> Result<Clip, Error> {
        let (sample_rate, frames) = self.decode_frames(bytes.into())?;
        let charge = ByteCharge::new(frames.sample_bytes(), Arc::new(AtomicUsize::new(0)));
        Ok(frames.into_clip(sample_rate, charge)?)
    }

    /// The sample rate and frames `StaticSoundData::from_cursor` decodes, with the decoder taken from the cache.
    fn decode_frames(&mut self, bytes: ClipBytes) -> Result<(u32, DecodedFrames), Error> {
        let mut clip = self.open(bytes)?;
        while clip.step()? {}
        Ok(self.finish(clip))
    }

    /// Starts decoding a clip, a packet at a time. It takes its decoder out of the cache, so other clips can decode
    /// before it is finished; [`Decoders::finish`] puts it back.
    fn open(&mut self, bytes: ClipBytes) -> Result<ClipDecode, Error> {
        let reader = probe(bytes)?;
        let track = reader
            .default_track(TrackType::Audio)
            .ok_or("audio clip has no default track")?;
        let track_id = track.id;
        // The container's frame count, when it has one, sizes the buffer once (decoders may trim a few frames).
        let capacity = track
            .num_frames
            .map_or(0, |frames| frames.min(1 << 22) as usize);
        let Some(CodecParameters::Audio(params)) = track.codec_params.as_ref() else {
            return Err("audio clip has no default track".into());
        };
        let sample_rate = params.sample_rate.ok_or("audio clip has no sample rate")?;
        let (decoder, frames) = if crate::opus::is_opus(params) {
            let track = match self.1.iter().position(|track| track.fits(params)) {
                Some(index) => {
                    let mut track = self.1.swap_remove(index);
                    track.start(params)?;
                    track
                }
                None => crate::opus::OpusTrack::new(params)?,
            };
            let frames = if track.channels() == 1 {
                DecodedFrames::Mono(Vec::with_capacity(capacity))
            } else {
                DecodedFrames::Stereo(Vec::with_capacity(capacity))
            };
            (ClipDecoder::Opus(Box::new(track)), Some(frames))
        } else {
            let key = DecoderKey {
                codec: params.codec,
                sample_rate: params.sample_rate,
                channels: params.channels.clone(),
                bits_per_sample: params.bits_per_sample,
                max_frames_per_packet: params.max_frames_per_packet,
                extra_data: params.extra_data.clone(),
            };
            let decoder = match self.0.iter().position(|(cached, _)| *cached == key) {
                Some(index) => {
                    let (_, mut decoder) = self.0.swap_remove(index);
                    decoder.reset();
                    decoder
                }
                None => symphonia::default::get_codecs()
                    .make_audio_decoder(params, &Default::default())?,
            };
            (ClipDecoder::Symphonia(key, decoder), None)
        };
        Ok(ClipDecode {
            reader,
            track_id,
            sample_rate,
            capacity,
            decoder,
            frames,
        })
    }

    /// Returns a decoded clip's sample rate and frames, and its decoder to the cache.
    fn finish(&mut self, clip: ClipDecode) -> (u32, DecodedFrames) {
        match clip.decoder {
            ClipDecoder::Opus(track) => self.1.push(*track),
            ClipDecoder::Symphonia(key, decoder) => self.0.push((key, decoder)),
        }
        (
            clip.sample_rate,
            clip.frames.unwrap_or(DecodedFrames::Mono(Vec::new())),
        )
    }
}

enum ClipDecoder {
    Symphonia(DecoderKey, Box<dyn AudioDecoder>),
    Opus(Box<crate::opus::OpusTrack>),
}

/// A clip part way through decoding ([`Decoders::open`]).
struct ClipDecode {
    reader: Box<dyn FormatReader>,
    track_id: u32,
    sample_rate: u32,
    capacity: usize,
    decoder: ClipDecoder,
    frames: Option<DecodedFrames>,
}

impl ClipDecode {
    /// Decodes the next packet. Returns false once there is none left.
    fn step(&mut self) -> Result<bool, Error> {
        let Some(packet) = self.reader.next_packet()? else {
            return Ok(false);
        };
        if packet.track_id != self.track_id {
            return Ok(true);
        }
        match &mut self.decoder {
            ClipDecoder::Opus(track) => {
                let samples = track.decode(&packet)?;
                match self.frames.as_mut().expect("Opus knows its channels") {
                    DecodedFrames::Mono(mono) => mono.extend_from_slice(samples),
                    DecodedFrames::Stereo(stereo) => {
                        stereo.extend(crate::opus::stereo_frames(samples));
                    }
                }
            }
            ClipDecoder::Symphonia(_, decoder) => {
                let buffer = decoder.decode(&packet)?;
                let capacity = self.capacity;
                let frames = self.frames.get_or_insert_with(|| {
                    if buffer.num_planes() == 1 {
                        DecodedFrames::Mono(Vec::with_capacity(capacity))
                    } else {
                        DecodedFrames::Stereo(Vec::with_capacity(capacity))
                    }
                });
                append_frames(&buffer, frames)?;
            }
        }
        Ok(true)
    }
}

/// A browser clip decoded over several frames, so a long one does not hold up the frame its turn comes in.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) struct PartialClip(Stage);

#[cfg(any(target_arch = "wasm32", test))]
enum Stage {
    Decoding {
        clip: Box<ClipDecode>,
        /// Counts the samples decoded so far while the clip is paused.
        charge: Option<ByteCharge>,
        compact: bool,
        music: bool,
    },
    Packing(Compacting),
}

#[cfg(any(target_arch = "wasm32", test))]
impl PartialClip {
    /// Opens `job`. Clips that stream, or that cannot be read, are done at once.
    pub(crate) fn start(
        job: ClipJob,
        decoders: &mut Decoders,
    ) -> Result<Self, Result<Media, String>> {
        let ClipJob {
            bytes,
            stream,
            compact,
            music,
        } = job;
        match bytes {
            Ok(bytes) if stream => Err(Media::web_stream(bytes).map_err(|error| error.to_string())),
            Ok(bytes) => decoders
                .open(bytes)
                .map(|clip| {
                    Self(Stage::Decoding {
                        clip: Box::new(clip),
                        charge: None,
                        compact,
                        music,
                    })
                })
                .map_err(|error| Err(error.to_string())),
            Err(error) => Err(Err(error.to_string())),
        }
    }

    /// Decodes packets, and then packs blocks of samples for a compact clip, until the clip is done or `pause` says
    /// so, at least one. Returns the clip when it is done, or itself to go on with later.
    // The unfinished clip is moved back once a frame. A box would allocate every time.
    #[allow(clippy::result_large_err)]
    pub(crate) fn run(
        self,
        mut pause: impl FnMut() -> bool,
        decoders: &mut Decoders,
        byte_counter: &Arc<AtomicUsize>,
    ) -> Result<Result<Media, String>, Self> {
        let mut packing = match self.0 {
            Stage::Packing(clip) => clip,
            Stage::Decoding {
                mut clip,
                charge,
                compact,
                music,
            } => {
                loop {
                    match clip.step() {
                        Ok(true) if pause() => {
                            // Out of the old charge first: the new one covers those samples too.
                            drop(charge);
                            let bytes = clip.frames.as_ref().map_or(0, DecodedFrames::sample_bytes);
                            let charge = Some(ByteCharge::new(bytes, Arc::clone(byte_counter)));
                            return Err(Self(Stage::Decoding {
                                clip,
                                charge,
                                compact,
                                music,
                            }));
                        }
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(error) => return Ok(Err(error.to_string())),
                    }
                }
                let (sample_rate, frames) = decoders.finish(*clip);
                let charge = ByteCharge::new(frames.sample_bytes(), Arc::clone(byte_counter));
                if !compact || !frames.packs(music) {
                    return Ok(Decoded::Frames(sample_rate, frames, charge).into_media());
                }
                Compacting::new(sample_rate, frames, charge)
            }
        };
        if !packing.run(&mut pause) {
            return Err(Self(Stage::Packing(packing)));
        }
        Ok(packing
            .finish()
            .map(|clip| Media::Samples(Arc::new(clip)))
            .map_err(Into::into))
    }
}

/// A clip to decode.
pub(crate) struct ClipJob {
    /// The bytes read, or the read error.
    pub bytes: Result<ClipBytes, Error>,
    pub stream: bool,
    /// Whether to keep its samples in 16 bits ([`crate::Audio::set_compact_samples`]).
    pub compact: bool,
    /// Whether a cue on the music bus uses it. The mixer plays music from whole stereo frames, so a stereo clip would
    /// need those beside its 16-bit samples: it stays as it is.
    pub music: bool,
}

impl ClipJob {
    /// A clip kept in 32-bit samples that no music cue uses.
    pub fn new(bytes: Result<ClipBytes, Error>, stream: bool) -> Self {
        Self {
            bytes,
            stream,
            compact: false,
            music: false,
        }
    }
}

/// Decodes each read clip with its own decoder cache per thread: up to 4 threads natively, one in the browser.
pub(crate) fn decode_all(
    jobs: Vec<ClipJob>,
    web: bool,
    byte_counter: Arc<AtomicUsize>,
) -> Vec<Result<Media, String>> {
    decode_jobs(jobs, web, &byte_counter)
        .into_iter()
        .map(|decoded| decoded.and_then(Decoded::into_media))
        .collect()
}

fn decode_jobs(
    jobs: Vec<ClipJob>,
    web: bool,
    byte_counter: &Arc<AtomicUsize>,
) -> Vec<Result<Decoded, String>> {
    amper_client_core::heap_scope!(Audio);
    let decode = |jobs: Vec<ClipJob>| {
        let mut decoders = Decoders::default();
        jobs.into_iter()
            .map(|job| {
                job.bytes
                    .and_then(|bytes| {
                        let clip =
                            Media::decode(bytes, job.stream, web, &mut decoders, byte_counter)?;
                        // Before the next clip, so only this one is held twice.
                        Ok(if job.compact {
                            clip.compact(job.music)?
                        } else {
                            clip
                        })
                    })
                    .map_err(|error| error.to_string())
            })
            .collect::<Vec<_>>()
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Enough clips per thread that a thread's decoder setups stay a small share of its work. More than 4 threads
        // gained little and kept about 25 MB in glibc's per-thread arenas (a game with 394 effects).
        let threads = std::thread::available_parallelism()
            .map_or(1, std::num::NonZero::get)
            .min(4)
            .min(jobs.len().div_ceil(32))
            .max(1);
        if threads > 1 {
            let chunk = jobs.len().div_ceil(threads);
            let mut jobs = jobs.into_iter();
            let chunks: Vec<Vec<_>> = (0..threads)
                .map(|_| jobs.by_ref().take(chunk).collect())
                .collect();
            return std::thread::scope(|scope| {
                let handles: Vec<_> = chunks
                    .into_iter()
                    .map(|chunk| scope.spawn(|| decode(chunk)))
                    .collect();
                handles
                    .into_iter()
                    .flat_map(|handle| handle.join().expect("audio decode thread"))
                    .collect()
            });
        }
    }
    decode(jobs)
}

/// Silence for a value that is not a number or is infinite, as a damaged or badly exported clip can have. A filter or a
/// reverb would keep it for good and silence its bus.
pub(crate) fn finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

/// Converts mono and stereo packets to PCM. Other layouts are rejected as in Kira.
fn append_frames(
    buffer: &GenericAudioBufferRef<'_>,
    frames: &mut DecodedFrames,
) -> Result<(), Error> {
    fn append<S: Sample>(buffer: &AudioBuffer<S>, frames: &mut DecodedFrames) -> Result<(), Error>
    where
        f32: FromSample<S>,
    {
        match buffer.num_planes() {
            1 => {
                let mono = buffer
                    .plane(0)
                    .ok_or("missing audio plane")?
                    .iter()
                    .map(|&sample| finite(sample.into_sample()));
                match frames {
                    DecodedFrames::Mono(samples) => samples.extend(mono),
                    DecodedFrames::Stereo(frames) => frames.extend(mono.map(Frame::from_mono)),
                }
            }
            2 => frames.stereo().extend(
                buffer
                    .plane(0)
                    .ok_or("missing audio plane")?
                    .iter()
                    .zip(buffer.plane(1).ok_or("missing audio plane")?)
                    .map(|(&left, &right)| {
                        Frame::new(finite(left.into_sample()), finite(right.into_sample()))
                    }),
            ),
            _ => return Err("unsupported audio channel configuration".into()),
        }
        Ok(())
    }
    match buffer {
        GenericAudioBufferRef::U8(buffer) => append(buffer, frames),
        GenericAudioBufferRef::U16(buffer) => append(buffer, frames),
        GenericAudioBufferRef::U24(buffer) => append(buffer, frames),
        GenericAudioBufferRef::U32(buffer) => append(buffer, frames),
        GenericAudioBufferRef::S8(buffer) => append(buffer, frames),
        GenericAudioBufferRef::S16(buffer) => append(buffer, frames),
        GenericAudioBufferRef::S24(buffer) => append(buffer, frames),
        GenericAudioBufferRef::S32(buffer) => append(buffer, frames),
        GenericAudioBufferRef::F32(buffer) => append(buffer, frames),
        GenericAudioBufferRef::F64(buffer) => append(buffer, frames),
    }
}

fn master() -> BusId {
    BusId::MASTER
}

#[derive(Deserialize)]
struct BusDeclaration {
    name: String,
    parent: Option<String>,
    voice_limit: Option<usize>,
    #[serde(default = "one")]
    gain: f32,
    #[serde(default = "one")]
    volume: f32,
    low_pass_hz: Option<f32>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Document {
    Bank {
        sounds: IdMap<String, Cue>,
        ducking: Option<Vec<DuckRule>>,
        #[serde(default)]
        buses: Vec<BusDeclaration>,
    },
    Map(IdMap<String, Cue>),
}

pub(crate) struct Bank {
    pub(super) buses: Vec<RegisteredBus>,
    pub sounds: IdMap<String, Cue>,
    /// The bank's `ducking` section, or `None` for a bank without one, which leaves the installed rules alone.
    pub ducking: Option<Vec<DuckRule>>,
}

/// A bank's clips before decoding: one job per distinct file and stream mode, and per cue (bank order) its files' jobs.
pub(crate) struct Clips {
    pub jobs: Vec<ClipJob>,
    pub uses: Vec<Vec<usize>>,
}

impl Bank {
    /// Reads and validates the bank. With a media reader, it also decodes resident clips
    /// and attaches encoded streams for playback.
    ///
    /// # Errors
    /// Reports invalid declarations, unresolved routing or media read and decode failures.
    pub fn load(
        path: &DataPath,
        read: Option<impl FnMut(&Path) -> Result<ClipBytes, Error>>,
        web: bool,
        byte_counter: Arc<AtomicUsize>,
        buses: &Buses,
        compact: bool,
    ) -> Result<Self, Error> {
        amper_client_core::heap_scope!(Audio);
        let (mut bank, mut clips) = Self::read(path, read, buses)?;
        for job in &mut clips.jobs {
            job.compact = compact;
        }
        let decoded = decode_all(clips.jobs, web, byte_counter);
        bank.attach(path, &clips.uses, &decoded)?;
        Ok(bank)
    }

    /// Parses the bank and, if given a reader, reads distinct clips without decoding them.
    pub fn read(
        path: &DataPath,
        mut read: Option<impl FnMut(&Path) -> Result<ClipBytes, Error>>,
        buses: &Buses,
    ) -> Result<(Self, Clips), Error> {
        amper_client_core::heap_scope!(Audio);
        let (mut sounds, mut ducking, declarations) = match path.json()? {
            Document::Bank {
                sounds,
                ducking,
                buses,
            } => (sounds, ducking, buses),
            Document::Map(sounds) => (sounds, None, Vec::new()),
        };
        // Stage declarations so a failed eager load leaves the registry intact.
        let installed = buses.0.len();
        let mut buses = Cow::Borrowed(buses);
        let resolve = |buses: &Buses, name: &str| {
            buses
                .find(name)
                .ok_or_else(|| path.error(format!("unknown audio bus {name:?}")))
        };
        let mut declared = [false; crate::MAX_BUSES];
        for spec in declarations {
            let parent = spec
                .parent
                .as_deref()
                .map(|name| resolve(&buses, name))
                .transpose()?;
            let spec = BusSpec {
                name: spec.name,
                parent,
                voice_limit: spec.voice_limit,
                gain: spec.gain,
                volume: spec.volume,
                low_pass_hz: spec.low_pass_hz,
            };
            // Reuse across loads, never twice in the same document.
            if let Some(existing) = buses.find(&spec.name) {
                if declared[existing.index()] {
                    return Err(path.error(format!("duplicate audio bus {:?}", spec.name)));
                }
                spec.validate()
                    .map_err(|error| path.error(error.to_string()))?;
                let registered = &buses.0[existing.index()].spec;
                if registered.parent != Some(parent.unwrap_or(BusId::MASTER)) {
                    return Err(path.error(format!(
                        "audio bus {:?} is already registered under another parent",
                        spec.name
                    )));
                }
                declared[existing.index()] = true;
            } else {
                buses
                    .to_mut()
                    .push(spec)
                    .map_err(|error| path.error(error.to_string()))?;
                declared[buses.0.len() - 1] = true;
            }
        }
        for (_, cue) in sounds.iter_mut() {
            cue.bus = resolve(&buses, &std::mem::take(&mut cue.bus_name))?;
        }
        for rule in ducking.iter_mut().flatten() {
            rule.duck = resolve(&buses, &std::mem::take(&mut rule.duck_name))?;
        }
        if ducking.iter().flatten().any(|rule| !rule.valid()) {
            return Err(path.error("invalid ducking rule"));
        }
        // Share decoded clips within a bank. Publish the bank only after every file succeeds.
        // Read every distinct clip in bank order, decode them (on several threads natively), then attach them in the
        // same order, so the first failure reported is the one a cue-by-cue load would hit.
        let parent = path.as_path().parent().unwrap_or_else(|| Path::new(""));
        let mut clips = IdMap::new();
        let mut jobs: Vec<ClipJob> = Vec::new();
        let mut uses = Vec::new();
        for (name, cue) in &sounds {
            if name.is_empty() || !cue.valid() {
                break;
            }
            let stream = cue.stream.unwrap_or(cue.bus == Bus::Music.into());
            let mut used = Vec::with_capacity(cue.files.len());
            for file in &cue.files {
                let job = match clips.get(&(file.as_str(), stream)) {
                    Some(&job) => job,
                    None => {
                        #[cfg(not(target_arch = "wasm32"))]
                        let relative = amper_client_core::asset_path::relative_uri(file);
                        #[cfg(target_arch = "wasm32")]
                        let relative = amper_client_core::asset_path::dependency_url_path(file)
                            .map(|url| std::path::PathBuf::from(url.trim_start_matches("./")));
                        let relative = relative
                            .map_err(|error| path.error(format!("{name} ({file}): {error}")))?;
                        let Some(read) = &mut read else { continue };
                        let job = jobs.len();
                        clips.insert((file.as_str(), stream), job);
                        jobs.push(ClipJob::new(read(&parent.join(relative)), stream));
                        job
                    }
                };
                jobs[job].music |= cue.bus == Bus::Music.into();
                used.push(job);
            }
            uses.push(used);
        }
        let buses = match buses {
            Cow::Borrowed(_) => Vec::new(),
            Cow::Owned(mut buses) => buses.0.split_off(installed),
        };
        Ok((
            Self {
                sounds,
                ducking,
                buses,
            },
            Clips { jobs, uses },
        ))
    }

    /// Checks every cue in bank order and attaches its decoded clips, so the first failure reported is the one a
    /// cue-by-cue load would hit. Cues without `uses` (a bank read without files) get no media.
    pub fn attach(
        &mut self,
        path: &DataPath,
        uses: &[Vec<usize>],
        decoded: &[Result<Media, String>],
    ) -> Result<(), Error> {
        amper_client_core::heap_scope!(Audio);
        let mut media = Vec::with_capacity(self.sounds.len());
        for (index, (name, cue)) in self.sounds.iter().enumerate() {
            if name.is_empty() || !cue.valid() {
                return Err(path.error(format!("invalid sound {name}")));
            }
            let mut files = Vec::new();
            for (file, &job) in cue.files.iter().zip(uses.get(index).into_iter().flatten()) {
                match &decoded[job] {
                    Ok(clip) => files.push(clip.clone()),
                    Err(error) => {
                        return Err(path.error(format!("{name} ({file}): {error}")));
                    }
                }
            }
            media.push(files);
        }
        for ((_, cue), files) in self.sounds.iter_mut().zip(media) {
            cue.media = files;
        }
        Ok(())
    }

    /// Checks every cue without attaching media.
    pub fn validate(&self, path: &DataPath) -> Result<(), Error> {
        match self
            .sounds
            .iter()
            .find(|(name, cue)| name.is_empty() || !cue.valid())
        {
            Some((name, _)) => Err(path.error(format!("invalid sound {name}"))),
            None => Ok(()),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct DuckRule {
    when: String,
    #[serde(rename = "duck")]
    duck_name: String,
    #[serde(skip, default = "master")]
    pub duck: BusId,
    db: f32,
    #[serde(default)]
    attack: f32,
    #[serde(default)]
    release: f32,
    #[serde(default = "default_hold")]
    hold: f32,
    #[serde(skip)]
    fade: Option<DuckFade>,
}

struct DuckFade {
    from: f32,
    start: f64,
    release_at: f64,
}

impl DuckRule {
    fn valid(&self) -> bool {
        !self.when.is_empty()
            && (-60.0..=0.0).contains(&self.db)
            && [self.attack, self.release, self.hold]
                .into_iter()
                .all(nonnegative)
    }

    /// Continues the duck in progress of the installed rule this one replaces: the first with the same event and
    /// bus that still has one. Each installed duck continues in one rule only.
    pub fn resume(&mut self, installed: &mut [DuckRule]) {
        self.fade = installed
            .iter_mut()
            .filter(|rule| rule.when == self.when && rule.duck == self.duck)
            .find_map(|rule| rule.fade.take());
    }

    /// Applies a matching event to the duck envelope at mixer time in seconds.
    pub fn trigger(&mut self, event: &str, now: f64) {
        if self.when != event {
            return;
        }
        let hold = f64::from(self.hold);
        if let Some(fade) = &mut self.fade
            && now < fade.release_at
        {
            fade.release_at = fade.release_at.max(now + hold);
            return;
        }
        self.fade = Some(DuckFade {
            from: self.gain(now),
            start: now,
            release_at: now + f64::from(self.attack) + hold,
        });
    }

    /// Samples the duck envelope as linear gain at mixer time in seconds.
    pub fn gain(&self, now: f64) -> f32 {
        let Some(fade) = &self.fade else { return 1.0 };
        let target = 10.0_f32.powf(self.db / 20.0);
        if now >= fade.release_at {
            lerp(target, 1.0, progress(now - fade.release_at, self.release))
        } else {
            lerp(fade.from, target, progress(now - fade.start, self.attack))
        }
    }
}

pub(crate) fn progress(elapsed: f64, duration: f32) -> f32 {
    if duration == 0.0 {
        1.0
    } else {
        (elapsed / f64::from(duration)).clamp(0.0, 1.0) as f32
    }
}

pub(crate) fn lerp(a: f32, b: f32, amount: f32) -> f32 {
    a + (b - a) * amount
}

fn draw(state: &mut u32) -> u32 {
    *state = state.wrapping_add(0x9e37_79b9);
    let mut x = *state;
    x = (x ^ (x >> 16)).wrapping_mul(0x85eb_ca6b);
    x = (x ^ (x >> 13)).wrapping_mul(0xc2b2_ae35);
    x ^ (x >> 16)
}

fn between([min, max]: [f32; 2], value: u32) -> f32 {
    lerp(min, max, (value >> 8) as f32 / 16_777_215.0)
}

pub(crate) fn nonnegative(value: f32) -> bool {
    value.is_finite() && value >= 0.0
}

fn valid_range([min, max]: [f32; 2], low: f32, high: f32) -> bool {
    (low..=high).contains(&min) && (min..=high).contains(&max)
}

fn one() -> f32 {
    1.0
}
fn unity_range() -> [f32; 2] {
    [1.0, 1.0]
}
fn default_hold() -> f32 {
    0.1
}
