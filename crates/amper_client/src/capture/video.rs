//! Stream captured RGBA frames to an external video encoder.
use crate::Error;

use super::Image;
use std::{
    io::{self, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    time::{Duration, Instant},
};

/// Streams ordered sRGB RGBA captures to an ffmpeg executable on PATH.
pub struct VideoPipe {
    child: Option<Child>,
    input: Option<SyncSender<Vec<u8>>>,
    written: Receiver<io::Result<()>>,
    size: [u32; 2],
    frame_bytes: usize,
    /// Frames sent so far.
    sent: u32,
}

const DEADLINE: Duration = Duration::from_secs(10);
/// Extra time at the end for each frame that the encoder still holds.
const FRAME_DEADLINE: Duration = Duration::from_secs(1);
/// About the most frames that the encoder holds back to look ahead.
const HELD_FRAMES: u32 = 60;

fn wait(child: &mut Child, limit: Duration) -> io::Result<std::process::ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if start.elapsed() >= limit {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "encoder shutdown timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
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
            // Without these the encoder uses the matrix of standard definition, while players take
            // a file without tags for BT.709. The stored values keep the captured sRGB curve.
            // FFmpeg 9 takes the curve and the primaries from the frames, not from the options below.
            .args(["-vf", "scale=out_color_matrix=bt709:out_range=tv,setparams=color_primaries=bt709:color_trc=iec61966-2-1"])
            .args(["-colorspace", "bt709", "-color_primaries", "bt709"])
            .args(["-color_trc", "iec61966-2-1", "-color_range", "tv"])
            .arg(output)
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|err| io::Error::new(err.kind(), format!("starting ffmpeg: {err}")))?;
        Self::connect(child, [width, height], frame_bytes)
    }

    fn connect(mut child: Child, size: [u32; 2], frame_bytes: usize) -> Result<Self, Error> {
        let mut stdin = child.stdin.take().expect("piped ffmpeg input");
        let (input, frames) = mpsc::sync_channel::<Vec<u8>>(1);
        let (ack, written) = mpsc::sync_channel(1);
        // The owner retains the kill handle even when the OS pipe is full.
        let pipe = Self {
            child: Some(child),
            input: Some(input),
            written,
            size,
            frame_bytes,
            sent: 0,
        };
        std::thread::Builder::new()
            .name("video-input".into())
            .spawn(move || {
                for bytes in frames {
                    let result = stdin.write_all(&bytes);
                    let failed = result.is_err();
                    if ack.send(result).is_err() || failed {
                        break;
                    }
                }
            })?;
        Ok(pipe)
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
        self.send(image.rgba.clone(), DEADLINE)
    }

    fn send(&mut self, bytes: Vec<u8>, deadline: Duration) -> Result<(), Error> {
        self.input
            .as_ref()
            .ok_or("encoder stopped")?
            .try_send(bytes)
            .map_err(|_| "encoder unavailable")?;
        if let Err(error) = self
            .written
            .recv_timeout(deadline)
            .map_err(io::Error::other)
            .and_then(|r| r)
        {
            self.input.take();
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill();
            }
            return Err(error.into());
        }
        self.sent = self.sent.saturating_add(1);
        Ok(())
    }

    /// Closes FFmpeg's input, flushes the encoder, and checks its exit status. Waits up to ten
    /// seconds, and one more for each frame that the encoder can still hold, at most 60.
    ///
    /// # Errors
    ///
    /// Reports a failed encoder, or one stopped at that limit. The file is then incomplete.
    pub fn finish(self) -> Result<(), Error> {
        self.close(DEADLINE, FRAME_DEADLINE)
    }

    fn close(mut self, base: Duration, per_frame: Duration) -> Result<(), Error> {
        self.input.take().ok_or("encoder stopped")?;
        let held = self.sent.min(HELD_FRAMES);
        let limit = base + per_frame * held;
        let child = self.child.as_mut().expect("active video pipe");
        let status = wait(child, limit).map_err(|error| {
            if error.kind() != io::ErrorKind::TimedOut {
                return error;
            }
            // Dropping the pipe stops the encoder.
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "stopped the encoder after {:.1} s with up to {held} frames left; the video is incomplete",
                    limit.as_secs_f64()
                ),
            )
        })?;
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
            let _ = wait(&mut child, Duration::from_millis(100));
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

    #[cfg(unix)]
    #[test]
    fn encoder_stall_and_bad_exit_are_errors() -> Result<(), Error> {
        let pipe = |cmd: &str| {
            VideoPipe::connect(
                Command::new("sh")
                    .args(["-c", cmd])
                    .stdin(Stdio::piped())
                    .spawn()?,
                [1, 1],
                4,
            )
        };
        assert!(pipe("exit 7")?.finish().is_err());
        let mut blocked = pipe("exec sleep 3")?;
        assert!(
            blocked
                .send(vec![0; 4 * 1024 * 1024], Duration::from_millis(50))
                .is_err()
        );
        assert!(blocked.finish().is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_slow_encoder_gets_time_for_the_frames_it_holds() -> Result<(), Error> {
        let slow = |frames: u32| -> Result<VideoPipe, Error> {
            let mut pipe = VideoPipe::connect(
                Command::new("sh")
                    .args(["-c", "cat > /dev/null; exec sleep 0.5"])
                    .stdin(Stdio::piped())
                    .spawn()?,
                [1, 1],
                4,
            )?;
            for _ in 0..frames {
                pipe.send(vec![0; 4], DEADLINE)?;
            }
            Ok(pipe)
        };
        let base = Duration::from_millis(20);
        slow(2)?.close(base, DEADLINE)?;
        // Without frames only the base is left, and the count has an upper bound.
        for (frames, message) in [(0, "up to 0 frames"), (100, "up to 60 frames")] {
            let error = slow(frames)?
                .close(base, Duration::from_millis(1))
                .unwrap_err()
                .to_string();
            assert!(error.contains("stopped the encoder"), "{error}");
            assert!(error.contains(message), "{error}");
        }
        Ok(())
    }

    #[test]
    fn recorded_colors_use_the_matrix_that_the_file_names() -> Result<(), Error> {
        let path =
            std::env::temp_dir().join(format!("amper-recorded-colors-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let pixels = 1280 * 720;
        let mut pipe = VideoPipe::new(&path, [1280, 720], 30)?;
        pipe.send([255, 0, 0, 255].repeat(pixels), DEADLINE)?;
        pipe.finish()?;

        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-of", "json", "-show_entries"])
            .arg("stream=color_range,color_space,color_transfer,color_primaries")
            .arg(&path)
            .output()?;
        let info: serde_json::Value = serde_json::from_slice(&probe.stdout)?;
        let stream = &info["streams"][0];
        assert_eq!(stream["color_range"], "tv", "{stream}");
        assert_eq!(stream["color_space"], "bt709", "{stream}");
        assert_eq!(stream["color_transfer"], "iec61966-2-1", "{stream}");
        assert_eq!(stream["color_primaries"], "bt709", "{stream}");

        // The stored planes themselves, without a conversion back.
        let stored = Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&path)
            .args(["-pix_fmt", "yuv420p", "-f", "rawvideo", "pipe:1"])
            .output()?
            .stdout;
        assert_eq!(stored.len(), pixels * 3 / 2);
        let red = [stored[0], stored[pixels], stored[pixels * 5 / 4]];
        for (value, expected) in red.into_iter().zip([63, 102, 240]) {
            assert!(value.abs_diff(expected) <= 3, "{red:?}");
        }
        let _ = std::fs::remove_file(&path);
        Ok(())
    }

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
