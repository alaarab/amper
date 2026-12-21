//! Stream captured RGBA frames to an external video encoder.
use crate::Error;

use super::Image;
use std::{
    io::{self, Write},
    path::Path,
    process::{Child, Command, Stdio},
};

/// Streams ordered sRGB RGBA captures to an ffmpeg executable on PATH.
pub struct VideoPipe {
    child: Option<Child>,
    size: [u32; 2],
    frame_bytes: usize,
}

impl VideoPipe {
    /// Start an ffmpeg pipe for packed RGBA frames of a fixed pixel size and frame rate.
    ///
    /// # Errors
    ///
    /// Rejects zero dimensions or rate and frame size overflow, and reports path resolution or
    /// process startup failures. Encoder and output errors may surface on write or at `finish`.
    pub fn new(path: impl AsRef<Path>, [width, height]: [u32; 2], fps: u32) -> Result<Self, Error> {
        Self::encode(path.as_ref(), [width, height], fps, None)
    }

    pub(crate) fn encode(
        path: &Path,
        [width, height]: [u32; 2],
        fps: u32,
        sting: Option<(&Path, f32)>,
    ) -> Result<Self, Error> {
        if width == 0 || height == 0 || fps == 0 {
            return Err("video dimensions and frame rate must be positive".into());
        }
        let frame_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or("video dimensions are too large")?;
        let pixel_format = if width.is_multiple_of(2) && height.is_multiple_of(2) {
            "yuv420p"
        } else {
            "yuv444p"
        };
        let output = output_path(path)?;
        let mut command = Command::new("ffmpeg");
        command.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-n",
            "-f",
            "rawvideo",
            "-pixel_format",
            "rgba",
            "-video_size",
            &format!("{width}x{height}"),
            "-framerate",
            &fps.to_string(),
            "-i",
            "pipe:0",
        ]);
        if let Some((audio, gain)) = sting {
            command.arg("-i").arg(output_path(audio)?).args([
                "-af",
                &format!("volume={gain},apad"),
                "-shortest",
                "-c:a",
                "aac",
                "-b:a",
                "160k",
            ]);
        } else {
            command.arg("-an");
        }
        let child = command
            .args(["-threads", "5", "-c:v", "libx264", "-pix_fmt", pixel_format])
            .arg(output)
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|err| io::Error::new(err.kind(), format!("starting ffmpeg: {err}")))?;
        Ok(Self {
            child: Some(child),
            size: [width, height],
            frame_bytes,
        })
    }

    /// Send one complete RGBA frame to the encoder.
    ///
    /// # Errors
    ///
    /// Rejects mismatched dimensions or byte counts and propagates pipe write failures.
    pub fn write_frame(&mut self, image: &Image) -> Result<(), Error> {
        if [image.width, image.height] != self.size || image.rgba.len() != self.frame_bytes {
            return Err("image dimensions or RGBA length do not match the video".into());
        }
        let child = self.child.as_mut().expect("active video pipe");
        child
            .stdin
            .as_mut()
            .expect("piped ffmpeg input")
            .write_all(&image.rgba)?;
        Ok(())
    }

    /// Closes FFmpeg's input, flushes the encoder, and checks its exit status.
    pub fn finish(mut self) -> Result<(), Error> {
        let status = self.child.as_mut().expect("active video pipe").wait()?;
        self.child = None;
        if !status.success() {
            return Err(format!("ffmpeg exited with {status}").into());
        }
        Ok(())
    }
}

impl Drop for VideoPipe {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn output_path(path: &Path) -> std::io::Result<std::ffi::OsString> {
    let mut output = std::ffi::OsString::from("file:");
    output.push(std::path::absolute(path)?);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_paths_are_literal_absolute_files() -> Result<(), Error> {
        for name in ["-capture.mp4", "pipe:1.mp4", "tcp://server/out.mp4"] {
            let argument = output_path(Path::new(name))?;
            let argument = argument.to_string_lossy();
            let path = argument.strip_prefix("file:").expect("file protocol");
            assert!(Path::new(path).is_absolute());
            assert_eq!(Path::new(path), std::path::absolute(name)?);
        }
        Ok(())
    }
}
