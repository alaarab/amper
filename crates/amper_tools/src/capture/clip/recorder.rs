//! Schedule frames, hash raw pixels and publish the completed clip.

use super::{Camera, Clip, palette::Gif};
use crate::{capture, parity};
use serde::Serialize;
use std::{
    io::{self, Write},
    process::{Child, Command, Stdio},
};
use tempfile::NamedTempFile;

/// Evidence tying a sampled simulation tick to its uncompressed frame.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct FrameDigest {
    /// Simulation tick represented by this frame, which can repeat at high output rates.
    pub tick: u32,
    /// SHA-256 of top-to-bottom RGBA8 before encoding.
    pub sha256: String,
}

/// Sample rate of a clip's sound track in stereo frames per second.
pub const AUDIO_RATE: u32 = 48_000;

/// Holds a capture slot until finished or dropped. Start before setting up
/// the renderer. Call from outside any other capture slot.
pub struct Recorder {
    provenance: capture::Provenance,
    encoder: Encoder,
    temp: NamedTempFile,
    clip: Clip,
    count: u32,
    frames: Vec<FrameDigest>,
    audio: Option<Audio>,
    _slot: capture::Slot,
}

/// Raw interleaved little-endian f32 stereo, muxed into the MP4 when the clip finishes.
struct Audio {
    raw: io::BufWriter<NamedTempFile>,
    written: u64,
}

enum Encoder {
    Gif(Gif),
    Mp4(Ffmpeg),
}

struct Ffmpeg(Child);

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

impl Ffmpeg {
    fn start(clip: &Clip, temp: &NamedTempFile) -> io::Result<Self> {
        let [w, h] = clip.size;
        let pixel_format = if w.is_multiple_of(2) && h.is_multiple_of(2) {
            "yuv420p"
        } else {
            "yuv444p"
        };
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-s",
                &format!("{w}x{h}"),
                "-framerate",
                &clip.fps.to_string(),
                "-i",
                "pipe:0",
                "-an",
                "-c:v",
                "libx264",
                "-threads",
                "2",
                "-pix_fmt",
                pixel_format,
            ])
            // The same colours as the client's `VideoPipe`: the BT.709 matrix, tags that name it,
            // and the sRGB curve that the captured values already have.
            // FFmpeg 9 takes the curve and the primaries from the frames, not from the options below.
            .args(["-vf", "scale=out_color_matrix=bt709:out_range=tv,setparams=color_primaries=bt709:color_trc=iec61966-2-1"])
            .args(["-colorspace", "bt709", "-color_primaries", "bt709"])
            .args(["-color_trc", "iec61966-2-1", "-color_range", "tv"])
            .args(["-f", "mp4"])
            .arg(temp.path())
            .stdin(Stdio::piped())
            .spawn()
            .map(Self)
            .map_err(|e| io::Error::new(e.kind(), format!("starting ffmpeg for MP4: {e}")))
    }
}

impl Recorder {
    /// Validate a clip, acquire a capture slot and prepare temporary output beside the
    /// destination.
    ///
    /// # Errors
    ///
    /// Fails on invalid settings, provenance or slot errors, temporary file failures or MP4
    /// encoder startup failure.
    pub fn start(clip: &Clip) -> io::Result<Self> {
        let count = clip.frame_count()?;
        let provenance = capture::Provenance::capture(None, None, clip)?;
        let slot = capture::acquire(&format!("clip {}", clip.output.display()))?;
        let temp = NamedTempFile::new_in(clip.output.parent().unwrap())?;
        let encoder = if clip.output.extension().unwrap() == "gif" {
            Encoder::Gif(Gif::new()?)
        } else {
            Encoder::Mp4(Ffmpeg::start(clip, &temp)?)
        };
        Ok(Self {
            provenance,
            encoder,
            temp,
            clip: clip.clone(),
            count,
            frames: Vec::with_capacity(count as usize),
            audio: None,
            _slot: slot,
        })
    }

    /// Build identity for adapter receipts.
    pub fn provenance(&self) -> &capture::Provenance {
        &self.provenance
    }

    /// A live client can skip readback until this tick.
    pub fn next_tick(&self) -> Option<u32> {
        let i = self.frames.len() as u32;
        (i < self.count).then(|| self.clip.tick(i))
    }

    /// Supply one tightly packed RGBA8 image. Repeated samples at this
    /// tick reuse the image without advancing the world or camera.
    pub fn push(&mut self, tick: u32, rgba: &[u8]) -> io::Result<()> {
        let [w, h] = self.clip.size;
        if self.next_tick() != Some(tick) || rgba.len() != (w * h * 4) as usize {
            return Err(io::Error::other(format!(
                "expected tick {:?} and {w}x{h} RGBA8",
                self.next_tick()
            )));
        }
        let sha256 = parity::sha256(rgba)?;
        while self.next_tick() == Some(tick) {
            match &mut self.encoder {
                Encoder::Gif(gif) => gif.push(rgba)?,
                Encoder::Mp4(child) => child.0.stdin.as_mut().unwrap().write_all(rgba)?,
            }
            self.frames.push(FrameDigest {
                tick,
                sha256: sha256.clone(),
            });
        }
        Ok(())
    }

    /// Stereo samples at [`AUDIO_RATE`] still owed for the frames pushed so far: frame `i`
    /// covers output time `i / fps` to `(i + 1) / fps`, and the track holds exactly
    /// `floor(frames * AUDIO_RATE / fps)` samples once they are all pushed. A driver that
    /// renders this many samples after each [`Self::push`] keeps sound on its frames.
    pub fn audio_due(&self) -> usize {
        let written = self.audio.as_ref().map_or(0, |audio| audio.written);
        (self.audio_samples(self.frames.len() as u32) - written) as usize
    }

    fn audio_samples(&self, frames: u32) -> u64 {
        u64::from(frames) * u64::from(AUDIO_RATE) / u64::from(self.clip.fps)
    }

    /// Append interleaved stereo samples at [`AUDIO_RATE`], in the range -1 to 1, to the
    /// clip's sound track. The first call gives an MP4 an AAC track; samples missing at the
    /// end are silence.
    ///
    /// # Errors
    ///
    /// Fails for a GIF, for samples past the clip's end and on temporary file errors.
    pub fn push_audio(&mut self, samples: &[[f32; 2]]) -> io::Result<()> {
        if matches!(self.encoder, Encoder::Gif(_)) {
            return Err(io::Error::other("a GIF clip has no sound track"));
        }
        let total = self.audio_samples(self.count);
        let audio = match &mut self.audio {
            Some(audio) => audio,
            None => self.audio.insert(Audio {
                raw: io::BufWriter::new(NamedTempFile::new_in(self.clip.output.parent().unwrap())?),
                written: 0,
            }),
        };
        if audio.written + samples.len() as u64 > total {
            return Err(io::Error::other(format!(
                "sound runs past the clip's {total} samples"
            )));
        }
        for sample in samples.as_flattened() {
            audio.raw.write_all(&sample.to_le_bytes())?;
        }
        audio.written += samples.len() as u64;
        Ok(())
    }

    /// Replace the destination only after every frame and the trailer succeeded.
    pub fn finish(self) -> io::Result<Vec<FrameDigest>> {
        if self.next_tick().is_some() {
            return Err(io::Error::other("incomplete clip"));
        }
        let total = self.audio_samples(self.count);
        let mut temp = self.temp;
        match self.encoder {
            Encoder::Gif(gif) => gif.finish(
                temp.as_file_mut(),
                self.clip.size,
                self.clip.fps,
                self.count,
            )?,
            Encoder::Mp4(mut child) => {
                drop(child.0.stdin.take());
                let status = child.0.wait()?;
                if !status.success() || temp.as_file().metadata()?.len() == 0 {
                    return Err(io::Error::other(format!(
                        "ffmpeg produced no usable MP4 ({status})"
                    )));
                }
            }
        }
        if let Some(mut audio) = self.audio {
            let silence = [0u8; 8];
            for _ in audio.written..total {
                audio.raw.write_all(&silence)?;
            }
            let raw = audio
                .raw
                .into_inner()
                .map_err(io::IntoInnerError::into_error)?;
            let muxed = NamedTempFile::new_in(self.clip.output.parent().unwrap())?;
            mux(temp.path(), raw.path(), muxed.path())?;
            temp = muxed;
        }
        temp.persist(&self.clip.output)?;
        self.provenance.write(self.clip.output.parent().unwrap())?;
        Ok(self.frames)
    }
}

/// Copies the video stream and encodes the raw stereo track as AAC beside it.
fn mux(video: &std::path::Path, raw: &std::path::Path, out: &std::path::Path) -> io::Result<()> {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(video)
        .args([
            "-f",
            "f32le",
            "-ar",
            &AUDIO_RATE.to_string(),
            "-ac",
            "2",
            "-i",
        ])
        .arg(raw)
        .args([
            "-map", "0:v", "-map", "1:a", "-c:v", "copy", "-c:a", "aac", "-b:a", "160k", "-f",
            "mp4",
        ])
        .arg(out)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| io::Error::new(e.kind(), format!("starting ffmpeg to add sound: {e}")))?;
    if !output.status.success() || out.metadata()?.len() == 0 {
        return Err(io::Error::other(format!(
            "ffmpeg could not add the sound track ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Visit each distinct sample tick in order. The driver advances through
/// intervening ticks and returns one tightly packed RGBA8 image.
pub fn record(
    clip: &Clip,
    mut render: impl FnMut(u32, Camera) -> io::Result<Vec<u8>>,
) -> io::Result<Vec<FrameDigest>> {
    let mut recorder = Recorder::start(clip)?;
    while let Some(tick) = recorder.next_tick() {
        recorder.push(tick, &render(tick, clip.camera)?)?;
    }
    recorder.finish()
}
