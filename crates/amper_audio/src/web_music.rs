//! Packet decoding runs on the game thread. Kira consumes the bounded PCM queue.

use std::{convert::Infallible, io::Cursor};

use amper_client_core::Error;

use crate::{
    ClipBytes,
    opus::{OpusTrack, is_opus},
};
use kira::{
    Frame,
    info::Info,
    sound::{Sound, SoundData},
};
use rtrb::{Consumer, Producer, RingBuffer};
use symphonia::core::{
    codecs::{CodecParameters, audio::AudioDecoder},
    formats::{FormatReader, TrackType, probe::Hint},
    io::MediaSourceStream,
};

/// Decoded frames a lane can hold ahead of playback: 1.37 s at 48 kHz, 512 KiB. The feed is topped up by a
/// browser timer as well as by frames, and browsers run the timers of a hidden tab about once a second.
const BUFFER_FRAMES: usize = 65_536;
/// Frames decoded before a track starts, so starting one costs what it did with the smaller buffer.
const START_FRAMES: usize = 16_384;
const MAX_PACKET_FRAMES: usize = 16_384;
/// Bounds one refill when packets carry few frames or belong to other tracks. Enough to fill the whole buffer
/// from Vorbis short blocks (128 frames), which a refill a second apart needs.
const PACKETS_PER_REFILL: usize = 512;
/// Output frames over which the music fades out as its buffer runs dry and back in once it is fed: 5 ms at 48 kHz.
const UNDERRUN_FADE_FRAMES: usize = 256;

/// The decoders of the two music lanes. The frame loop and a browser timer both top them up, so music does not
/// stop when frames do (a hidden tab, a long frame); either way decoding runs on the main thread.
#[derive(Default)]
pub(crate) struct MusicFeed {
    lanes: [Option<MusicDecoder>; 2],
    failed: [bool; 2],
}

impl MusicFeed {
    /// Replaces or clears a decoder and resets its failure flag.
    ///
    /// # Panics
    /// The lane must be 0 or 1.
    pub fn set(&mut self, lane: usize, decoder: Option<MusicDecoder>) {
        self.lanes[lane] = decoder;
        self.failed[lane] = false;
    }

    /// Tops up every lane, dropping one whose sound is gone. A lane that fails to decode is dropped and reported
    /// by the next [Self::take_failed].
    pub fn refill(&mut self) {
        for (slot, failed) in self.lanes.iter_mut().zip(&mut self.failed) {
            let Some(decoder) = slot else { continue };
            match decoder.refill() {
                Ok(true) => {}
                Ok(false) => *slot = None,
                Err(error) => {
                    log::error!("streaming browser music: {error}");
                    *failed = true;
                    *slot = None;
                }
            }
        }
    }

    /// Drains the two lane failure flags since the previous check or replacement.
    pub fn take_failed(&mut self) -> [bool; 2] {
        std::mem::take(&mut self.failed)
    }
}

pub(crate) struct MusicDecoder {
    bytes: ClipBytes,
    reader: Reader,
    producer: Producer<Frame>,
    packet: Vec<f32>,
    channels: usize,
    cursor: usize,
    played_frames: bool,
    #[cfg(test)]
    packets: usize,
}

impl MusicDecoder {
    /// Opens encoded music and primes the queue for its paired playback source.
    ///
    /// # Errors
    /// Reports stream opening or initial decode failures.
    pub fn start(bytes: ClipBytes) -> Result<(Self, BufferedMusic), Error> {
        let reader = Reader::open(bytes.clone())?;
        let sample_rate = f64::from(reader.sample_rate);
        let (producer, consumer) = RingBuffer::new(BUFFER_FRAMES);
        let mut decoder = Self {
            bytes,
            reader,
            producer,
            packet: Vec::new(),
            channels: 0,
            cursor: 0,
            played_frames: false,
            #[cfg(test)]
            packets: 0,
        };
        decoder.fill(START_FRAMES)?;
        Ok((
            decoder,
            BufferedMusic {
                consumer,
                sample_rate,
                phase: 1.0,
                previous: Frame::ZERO,
                next: None,
                gain: 1.0,
            },
        ))
    }

    /// Decodes into the free part of the buffer. Returns whether the sound still exists to play it.
    pub fn refill(&mut self) -> Result<bool, Error> {
        self.fill(BUFFER_FRAMES)
    }

    fn fill(&mut self, frames: usize) -> Result<bool, Error> {
        if self.producer.is_abandoned() {
            return Ok(false);
        }
        let mut free = self.producer.slots().min(frames);
        let mut packets = 0;
        while free > 0 {
            if self.cursor == self.packet.len() {
                if packets == PACKETS_PER_REFILL {
                    break;
                }
                packets += 1;
                self.read_packet()?;
                continue;
            }
            let count = free.min((self.packet.len() - self.cursor) / self.channels);
            let end = self.cursor + count * self.channels;
            for samples in self.packet[self.cursor..end].chunks_exact(self.channels) {
                let right = samples.get(1).copied().unwrap_or(samples[0]);
                self.producer
                    .push(Frame::new(samples[0], right))
                    .expect("reserved music buffer space");
            }
            self.cursor = end;
            free -= count;
        }
        Ok(true)
    }

    fn read_packet(&mut self) -> Result<(), Error> {
        self.packet.clear();
        self.cursor = 0;
        let Some(packet) = self.reader.format.next_packet()? else {
            if !self.played_frames {
                return Err("music track contains no samples".into());
            }
            self.reader = Reader::open(self.bytes.clone())?;
            self.played_frames = false;
            return Ok(());
        };
        if packet.track_id == self.reader.track {
            #[cfg(test)]
            {
                self.packets += 1;
            }
            let decoder = match &mut self.reader.decoder {
                Decoder::Opus(track) => {
                    // Always one or two channels, and never more than 120 ms in a packet.
                    self.channels = track.channels();
                    self.packet.extend_from_slice(track.decode(&packet)?);
                    self.played_frames |= !self.packet.is_empty();
                    return Ok(());
                }
                Decoder::Symphonia(decoder) => decoder,
            };
            let decoded = decoder.decode(&packet)?;
            self.channels = decoded.num_planes();
            if !(1..=2).contains(&self.channels)
                || decoded.frames() > MAX_PACKET_FRAMES
                || decoded.spec().rate() != self.reader.sample_rate
            {
                return Err("unsupported music packet layout or size".into());
            }
            decoded.copy_to_vec_interleaved(&mut self.packet);
            self.played_frames |= !self.packet.is_empty();
        }
        Ok(())
    }
}

enum Decoder {
    Symphonia(Box<dyn AudioDecoder>),
    Opus(Box<OpusTrack>),
}

struct Reader {
    format: Box<dyn FormatReader>,
    decoder: Decoder,
    track: u32,
    sample_rate: u32,
}

impl Reader {
    fn open(bytes: ClipBytes) -> Result<Self, Error> {
        let stream = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
        let format = symphonia::default::get_probe().probe(
            &Hint::default(),
            stream,
            Default::default(),
            Default::default(),
        )?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or("music has no audio track")?;
        let Some(CodecParameters::Audio(params)) = track.codec_params.as_ref() else {
            return Err("music has no audio codec parameters".into());
        };
        let sample_rate = params
            .sample_rate
            .filter(|&rate| (1..=384_000).contains(&rate))
            .ok_or("unsupported music sample rate")?;
        let decoder = if is_opus(params) {
            Decoder::Opus(Box::new(OpusTrack::new(params)?))
        } else {
            Decoder::Symphonia(
                symphonia::default::get_codecs().make_audio_decoder(params, &Default::default())?,
            )
        };
        Ok(Self {
            track: track.id,
            format,
            decoder,
            sample_rate,
        })
    }
}

pub(crate) struct BufferedMusic {
    consumer: Consumer<Frame>,
    sample_rate: f64,
    phase: f64,
    previous: Frame,
    next: Option<Frame>,
    /// Follows the buffer's fill level over its last frames, so an underrun fades instead of cutting.
    gain: f32,
}

impl SoundData for BufferedMusic {
    type Error = Infallible;
    type Handle = ();

    fn into_sound(self) -> Result<(Box<dyn Sound>, ()), Infallible> {
        Ok((Box::new(self), ()))
    }
}

impl Sound for BufferedMusic {
    fn process(&mut self, output: &mut [Frame], dt: f64, _: &Info) {
        output.fill(Frame::ZERO);
        let step = dt * self.sample_rate;
        let fade = UNDERRUN_FADE_FRAMES as f32;
        for frame in output {
            if self.next.is_none() {
                self.next = self.consumer.pop().ok();
            }
            while self.phase >= 1.0 {
                let Some(next) = self.next else { break };
                self.previous = next;
                self.next = self.consumer.pop().ok();
                self.phase -= 1.0;
            }
            // The decoder falling behind shows as the buffer draining: ride the gain down over its last frames
            // and back up when frames return, instead of cutting to silence and back.
            let buffered = self.consumer.slots() + usize::from(self.next.is_some());
            let target = (buffered as f32 / fade).min(1.0);
            self.gain += (target - self.gain).clamp(-1.0 / fade, 1.0 / fade);
            let Some(next) = self.next else { continue };
            let amount = self.phase as f32;
            *frame = (self.previous * (1.0 - amount) + next * amount) * self.gain;
            self.phase += step;
        }
    }

    fn finished(&self) -> bool {
        self.consumer.is_abandoned() && self.consumer.slots() == 0 && self.next.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bank::Decoders;
    use std::sync::Arc;

    const STEREO: &[u8] = include_bytes!("../tests/fixtures/tone-stereo.opus");

    /// A long Opus track once decoded whole in the frame that started it. Streamed, a start decodes
    /// only its first frames, and what plays is what the whole decode gives, over the loop too.
    #[test]
    fn opus_music_streams_the_whole_decode_and_loops() {
        let clip = Decoders::default().decode(STEREO.into()).unwrap();
        let (mut decoder, mut music) =
            MusicDecoder::start(ClipBytes::from(Arc::<[u8]>::from(STEREO))).unwrap();
        assert_eq!(music.consumer.slots(), START_FRAMES);
        // 20 ms packets: the start decodes what it queues, and none of the rest.
        assert!(decoder.packets <= START_FRAMES.div_ceil(960) + 1);
        assert!(decoder.packets < clip.len() / 960);
        let mut played = Vec::new();
        while played.len() < clip.len() * 2 {
            assert!(decoder.refill().unwrap());
            while let Ok(frame) = music.consumer.pop() {
                played.push(frame);
            }
        }
        for (index, &frame) in played.iter().enumerate() {
            assert!(frame == clip.frame(index % clip.len()), "frame {index}");
        }
    }
}
