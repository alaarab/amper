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

/// Holds a capture slot until finished or dropped. Start before setting up
/// the renderer. Call from outside any other capture slot.
pub struct Recorder {
    provenance: capture::Provenance,
    encoder: Encoder,
    temp: NamedTempFile,
    clip: Clip,
    count: u32,
    frames: Vec<FrameDigest>,
    _slot: capture::Slot,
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
                "-f",
                "mp4",
            ])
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

    /// Replace the destination only after every frame and the trailer succeeded.
    pub fn finish(self) -> io::Result<Vec<FrameDigest>> {
        if self.next_tick().is_some() {
            return Err(io::Error::other("incomplete clip"));
        }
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
        temp.persist(&self.clip.output)?;
        self.provenance.write(self.clip.output.parent().unwrap())?;
        Ok(self.frames)
    }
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
