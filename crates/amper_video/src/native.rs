//! Local WebM decoding and audio synchronization.
use super::*;
use kira::{
    Frame, Tween,
    sound::{
        PlaybackState,
        streaming::{Decoder, StreamingSoundData, StreamingSoundHandle},
    },
};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, TryRecvError, sync_channel},
};

struct Pipe(Child);
impl Drop for Pipe {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
/// Makes every command of this crate. Windows would open a console window for each one that a game
/// without a console starts.
fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.args(["-v", "error", "-protocol_whitelist", "file"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}
fn decode(path: &Path, start: f64, args: &[&str]) -> io::Result<Pipe> {
    let mut cmd = command("ffmpeg");
    cmd.args(["-nostdin", "-threads", "2", "-filter_threads", "1"]);
    // Seeking to zero can discard the first Opus packet with negative preroll.
    if start > 0. {
        cmd.args(["-ss", &start.to_string()]);
    }
    cmd.args(["-f", "matroska", "-i"])
        .arg(path)
        .args(args)
        .args(["-threads", "1", "pipe:1"])
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map(Pipe)
}

const HZ: u32 = 48000;
/// Seconds of ticks for which decoded sound may lie untouched before the clip goes on without it.
const STALL: f64 = 0.5;
/// The most that one tick counts towards `STALL`, so that a long frame alone does not reach it.
const STALL_STEP: f64 = 0.1;
struct Sound {
    path: PathBuf,
    frames: usize,
    pipe: Option<Pipe>,
    start: usize,
    /// Index after the last decoded sample frame, read by `Source::sound_waits`.
    decoded: Arc<AtomicU64>,
}
impl Decoder for Sound {
    type Error = io::Error;
    fn sample_rate(&self) -> u32 {
        HZ
    }
    fn num_frames(&self) -> usize {
        self.frames
    }
    fn seek(&mut self, index: usize) -> io::Result<usize> {
        self.start = index;
        self.pipe = None;
        self.decoded.store(index as u64, Ordering::Relaxed);
        Ok(index)
    }
    fn decode(&mut self) -> io::Result<Vec<Frame>> {
        if self.pipe.is_none() {
            self.pipe = Some(decode(
                &self.path,
                self.start as f64 / HZ as f64,
                &[
                    "-map",
                    "0:a:0",
                    "-af",
                    "aresample=48000:async=1:first_pts=0,apad",
                    "-ac",
                    "2",
                    "-f",
                    "f32le",
                ],
            )?);
        }
        let mut bytes = [0; 8192];
        self.pipe
            .as_mut()
            .unwrap()
            .0
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut bytes)?;
        self.decoded
            .fetch_add(bytes.len() as u64 / 8, Ordering::Relaxed);
        Ok(bytes
            .as_chunks::<8>()
            .0
            .iter()
            .map(|v| {
                Frame::new(
                    f32::from_le_bytes(v[..4].try_into().unwrap()),
                    f32::from_le_bytes(v[4..].try_into().unwrap()),
                )
            })
            .collect())
    }
}

// Each seek replaces the receiver. Only the worker owns the process, so spawning,
// cancelling and reaping decoders never waits on the render thread.
struct Frames {
    recycle: std::sync::mpsc::SyncSender<Vec<u8>>,
    rx: Receiver<io::Result<(u64, Vec<u8>)>>,
    next: u64,
    wanted: Arc<AtomicU64>,
    ready: bool,
    restarting: bool,
}
impl Frames {
    fn spawn(
        path: &Path,
        [w, h]: [u32; 2],
        fps: f64,
        next: u64,
        duration: f64,
    ) -> io::Result<Self> {
        let path = path.to_owned();
        let (tx, rx) = sync_channel(2);
        let (recycle, pool) = sync_channel::<Vec<u8>>(4);
        let wanted = Arc::new(AtomicU64::new(next));
        let target = wanted.clone();
        std::thread::Builder::new()
            .name("video frames".into())
            .spawn(move || {
                // Seek slightly early to cover codec delay and padded audio tails.
                let first = next.saturating_sub(3);
                let filter = format!(
                    "fps={fps}:start_time=0:round=near,scale={w}:{h},tpad=stop=-1:stop_mode=clone"
                );
                let pictures = |start: u64| {
                    decode(
                        &path,
                        start as f64 / fps,
                        &[
                            "-map", "0:v:0", "-vf", &filter, "-pix_fmt", "rgba", "-f", "rawvideo",
                        ],
                    )
                };
                let run = || -> io::Result<()> {
                    let mut pipe = pictures(first)?;
                    let len = w as usize * h as usize * 4;
                    // Two prefetched frames, one on screen, one being filled.
                    let mut allocated = 0;
                    let mut spare = None;
                    for index in first..=last_index(duration, fps) {
                        if Arc::strong_count(&target) == 1 {
                            break;
                        }
                        let mut pixels = match spare.take().or_else(|| pool.try_recv().ok()) {
                            Some(v) => v,
                            None if allocated < 4 => {
                                allocated += 1;
                                vec![0; len]
                            }
                            None => pool
                                .recv_timeout(Duration::from_secs(5))
                                .map_err(|_| io::Error::other("timed out recycling a frame"))?,
                        };
                        if let Err(error) = pipe.0.stdout.as_mut().unwrap().read_exact(&mut pixels)
                        {
                            if index != first || error.kind() != io::ErrorKind::UnexpectedEof {
                                return Err(error);
                            }
                            // Nothing at all to repeat: the sound goes on after the last picture, and
                            // decoding started there. Start just before that picture instead. The
                            // early frames are skipped below, and every later one repeats it.
                            let start = last_picture(&path, fps)?.saturating_sub(3);
                            if start >= first {
                                return Err(error);
                            }
                            pipe = pictures(start)?;
                            pipe.0.stdout.as_mut().unwrap().read_exact(&mut pixels)?;
                        }
                        if index < target.load(Ordering::Relaxed) {
                            spare = Some(pixels);
                        } else if tx.send(Ok((index, pixels))).is_err() {
                            break;
                        }
                    }
                    Ok(())
                };
                if let Err(e) = run() {
                    let _ = tx.send(Err(e));
                }
            })?;
        Ok(Self {
            recycle,
            rx,
            next,
            wanted,
            ready: false,
            restarting: false,
        })
    }
}
/// The index of the last picture in the track, which can end long before the sound does.
fn last_picture(path: &Path, fps: f64) -> io::Result<u64> {
    // No clip is that long, so this reads from the last keyframe to the end.
    let probe = command("ffprobe")
        .args([
            "-f",
            "matroska",
            "-select_streams",
            "v:0",
            "-read_intervals",
            "99999%",
            "-show_entries",
            "packet=pts_time",
            "-of",
            "json",
        ])
        .arg(path)
        .output()?;
    let info: serde_json::Value = serde_json::from_slice(&probe.stdout)?;
    info["packets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|packet| packet["pts_time"].as_str()?.parse::<f64>().ok())
        .reduce(f64::max)
        .map(|seconds| (seconds * fps + 0.5) as u64)
        .ok_or_else(|| io::Error::other("no picture near the end of the clip"))
}
fn last_index(duration: f64, fps: f64) -> u64 {
    ((duration * fps + 0.5) as u64).saturating_sub(1)
}

pub(super) struct Source {
    path: PathBuf,
    duration: f64,
    fps: f64,
    size: [u32; 2],
    frames: Frames,
    audible: bool,
    volume: f32,
    handle: Option<StreamingSoundHandle<io::Error>>,
    /// The decoder's progress for `handle`, see `Sound::decoded`.
    decoded: Arc<AtomicU64>,
    /// The position of `handle` at the last tick.
    heard: f64,
    /// Seconds of ticks since the output last took decoded sound. From `STALL` on the clip runs by
    /// its own clock, and `handle` stays only to show when the output works again.
    stalled: f64,
}

impl VideoPlayer {
    /// Probe a local VP9 WebM file. Set audio=false for muted surfaces.
    pub fn open(path: impl AsRef<Path>, preset: Preset, audio: bool) -> Result<Self, Error> {
        let path = path.as_ref().canonicalize()?;
        if !path.is_file() {
            return Err("expected a local WebM file".into());
        }
        let probe = command("ffprobe")
            .args([
                "-f",
                "matroska",
                "-show_entries",
                "stream=codec_name,codec_type,width,height,avg_frame_rate:format=duration",
                "-of",
                "json",
            ])
            .arg(&path)
            .output()?;
        if !probe.status.success() {
            return Err(String::from_utf8_lossy(&probe.stderr).into_owned().into());
        }
        let info: serde_json::Value = serde_json::from_slice(&probe.stdout)?;
        let tracks = info["streams"].as_array().ok_or("missing streams")?;
        let v = tracks
            .iter()
            .find(|v| v["codec_type"] == "video")
            .ok_or("missing video")?;
        if v["codec_name"] != "vp9" {
            return Err("expected VP9 video".into());
        }
        let audible = audio && tracks.iter().any(|v| v["codec_type"] == "audio");
        let duration: f64 = info["format"]["duration"]
            .as_str()
            .ok_or("missing duration")?
            .parse()?;
        let (a, b) = v["avg_frame_rate"]
            .as_str()
            .and_then(|s| s.split_once('/'))
            .ok_or("missing frame rate")?;
        let fps = a.parse::<f64>()? / b.parse::<f64>()?;
        let dim = |k: &str| {
            v[k].as_u64()
                .filter(|v| (1..=16384).contains(v))
                .ok_or("invalid dimensions")
                .map(|v| v as u32)
        };
        let size = fit([dim("width")?, dim("height")?], preset);
        if !(0.01..=240.).contains(&fps) || !(0.001..=86400.).contains(&duration) {
            return Err("invalid duration or frame rate".into());
        }
        let frames = Frames::spawn(&path, size, fps, 0, duration)?;
        Ok(Self::new(
            Source {
                path,
                duration,
                fps,
                size,
                frames,
                audible,
                volume: 0.,
                handle: None,
                decoded: Arc::default(),
                heard: 0.,
                stalled: 0.,
            },
            size,
        ))
    }
}
fn instant() -> Tween {
    Tween {
        duration: Duration::ZERO,
        ..Tween::default()
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        self.stop_audio();
    }
}
impl Source {
    /// Clip length in seconds established by probing the local file.
    pub fn duration(&self) -> Option<f64> {
        Some(self.duration)
    }
    pub(super) fn abort(&mut self) {
        self.stop_audio();
        // Release any queued pictures and wake a blocked producer even if
        // the failure came from the audio backend. Retry starts a new seek.
        self.restart_picture(0);
    }
    fn stop_audio(&mut self) {
        if let Some(mut h) = self.handle.take() {
            h.stop(instant());
        }
        self.stalled = 0.;
    }
    /// Starts missing audio at the requested second and rate for an audible clip before its end.
    /// Without an output the clip plays silently, and its sound joins in once there is one.
    ///
    /// # Errors
    /// Fails if the music bus is unavailable or playback cannot start.
    /// Decoder errors can surface later through `clock`.
    pub fn start_audio(
        &mut self,
        audio: &mut amper_audio::Audio,
        pos: f64,
        speed: f64,
    ) -> Result<(), Error> {
        if self.audible && self.handle.is_none() && pos < self.duration && audio.has_output() {
            self.decoded = Arc::default();
            let sound = Sound {
                path: self.path.clone(),
                frames: self.sound_frames(),
                pipe: None,
                start: 0,
                decoded: self.decoded.clone(),
            };
            let handle = audio.play_stream(
                StreamingSoundData::from_decoder(sound)
                    .volume(self.volume)
                    .start_position(pos)
                    .playback_rate(speed),
            )?;
            self.heard = handle.position();
            self.handle = Some(handle);
        }
        Ok(())
    }
    fn sound_frames(&self) -> usize {
        (self.duration * HZ as f64).ceil() as usize
    }
    /// Whether decoded sound lies ready after this second. A working output takes it at once, so
    /// this is false while the decoder starts or falls behind.
    fn sound_waits(&self, second: f64) -> bool {
        let decoded = self.decoded.load(Ordering::Relaxed);
        decoded >= self.sound_frames() as u64 || decoded > (second * HZ as f64) as u64 + 2048
    }
    /// Resumes an existing audio stream. A new stream is started separately during playback.
    pub fn play(&mut self, _pos: f64, _speed: f64) -> Result<(), Error> {
        if let Some(h) = &mut self.handle {
            h.resume(instant());
        }
        Ok(())
    }
    /// Pauses the current audio stream immediately if one exists.
    pub fn pause(&mut self) {
        if let Some(h) = &mut self.handle {
            h.pause(instant());
        }
    }
    /// Stores per-player decibel gain and transitions an active stream over five milliseconds.
    pub fn volume(&mut self, db: f32) {
        self.volume = db;
        if let Some(h) = &mut self.handle {
            h.set_volume(
                db,
                Tween {
                    duration: Duration::from_millis(5),
                    ..instant()
                },
            );
        }
    }
    /// Applies a playback rate multiplier to the current audio stream.
    pub fn speed(&mut self, speed: f64) {
        if let Some(h) = &mut self.handle {
            h.set_playback_rate(speed, instant());
        }
    }
    /// Schedules picture decoding from the requested second and stops audio for
    /// resynchronization. While the output stands still, the stream stays to show when it works again.
    pub fn seek(&mut self, pos: f64, _playing: bool, _speed: f64) -> Result<(), Error> {
        self.restart_picture(self.index(pos));
        if self.stalled < STALL {
            self.stop_audio();
        }
        Ok(())
    }
    fn restart_picture(&mut self, next: u64) {
        // Scrubbing coalesces into one restart. Dropping the receiver releases a
        // blocked producer. Its Arc is held until the worker has reaped FFmpeg.
        self.frames.rx = sync_channel(0).1;
        self.frames.next = next;
        self.frames.ready = false;
        self.frames.restarting = true;
    }
    fn index(&self, pos: f64) -> u64 {
        ((pos * self.fps) as u64).min(last_index(self.duration, self.fps))
    }
    /// Follows audio time without moving backward and returns the clip duration if audio stops.
    /// Without a stream, adds the elapsed seconds times the speed up to the clip duration. The same
    /// happens once the output has left decoded sound untouched for `STALL`, as when the last sound
    /// device is gone. When the output takes sound again, that late stream is stopped, and the next
    /// tick starts a new one at the clip's position.
    ///
    /// # Errors
    /// Propagates errors queued by the audio stream.
    pub fn clock(&mut self, pos: f64, elapsed: f64, speed: f64) -> Result<f64, Error> {
        let silent = (pos + elapsed * speed).min(self.duration);
        let Some(h) = &mut self.handle else {
            return Ok(silent);
        };
        if let Some(err) = h.pop_error() {
            return Err(err.into());
        }
        let stopped = h.state() == PlaybackState::Stopped;
        let heard = h.position();
        let moved = heard != self.heard;
        self.heard = heard;
        if self.stalled >= STALL {
            if moved || stopped {
                self.stop_audio();
            }
            return Ok(silent);
        }
        if stopped {
            return Ok(self.duration);
        }
        self.stalled = if moved || !self.sound_waits(heard) {
            0.
        } else {
            self.stalled + elapsed.min(STALL_STEP)
        };
        Ok(pos.max(heard))
    }
    /// Whether the decoder has delivered a picture covering the requested second.
    pub fn ready(&self, pos: f64) -> bool {
        self.frames.ready && self.frames.next > self.index(pos)
    }
    /// Consumes decoded pictures toward the requested second and indicates whether pixels
    /// changed.
    ///
    /// # Errors
    /// Reports decoder or frame transfer failures.
    pub fn frame(&mut self, pos: f64, texture: &mut VideoTexture) -> Result<bool, Error> {
        let target = self.index(pos);
        // After a long hitch seek from a keyframe rather than paying to convert
        // every obsolete frame. Audio continues on the existing sample clock.
        if self.frames.ready && target.saturating_sub(self.frames.next) > (self.fps as u64).max(4) {
            self.restart_picture(target);
        }
        if self.frames.restarting {
            if Arc::strong_count(&self.frames.wanted) > 1 {
                return Ok(false);
            }
            self.frames = Frames::spawn(
                &self.path,
                self.size,
                self.fps,
                self.frames.next,
                self.duration,
            )?;
        }
        let frames = &mut self.frames;
        frames.wanted.store(target, Ordering::Relaxed);
        let mut changed = false;
        // Consume up to the two prefetched frames and one in flight. The
        // worker discards obsolete intermediate frames before queuing more.
        for _ in 0..3 {
            if frames.next > target {
                break;
            }
            match frames.rx.try_recv() {
                Ok(Ok((index, pixels))) => {
                    let old = std::mem::replace(&mut texture.rgba, pixels);
                    if frames.ready && !old.is_empty() {
                        let _ = frames.recycle.try_send(old);
                    }
                    frames.next = index + 1;
                    frames.ready = true;
                    changed = true;
                }
                Ok(Err(err)) => return Err(err.into()),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Err("video worker stopped".into()),
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_audio::Audio;
    const SAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/colors.webm");
    fn player() -> VideoPlayer {
        VideoPlayer::open(SAMPLE, Preset::High, false).unwrap()
    }

    fn await_frame(p: &mut VideoPlayer, clock: f64) {
        for _ in 0..500 {
            if p.source.frame(clock, &mut p.texture).unwrap()
                && p.source.frames.next > p.source.index(clock)
            {
                return;
            }
            // wall-clock: poll backoff for the external decoder under the iteration limit
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timeout decoding at {clock}");
    }

    #[test]
    fn every_command_is_made_without_a_console_window() {
        let source = include_str!("native.rs");
        assert_eq!(source.matches(concat!("Command", "::new(")).count(), 1);
    }

    #[test]
    fn vp9_goldens_and_paused_seek() {
        let mut p = player();
        await_frame(&mut p, 0.);
        assert_eq!(p.texture.size, [32, 16]);
        assert!(
            p.texture
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|c| c[0] >= 250 && c[1] <= 3 && c[2] <= 3 && c[3] == 255)
        );
        let before = p.texture.rgba.clone();
        p.seek(1.4).unwrap();
        assert_eq!(p.texture.rgba, before);
        await_frame(&mut p, 1.4);
        assert!(
            p.texture
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|c| c[2] >= 250 && c[1] <= 3 && c[0] <= 3 && c[3] == 255)
        );
    }
    #[test]
    fn pcm_sample_clock_bounds_video_drift() {
        let mut p = player();
        let mut audio = Sound {
            path: SAMPLE.into(),
            frames: 96000,
            pipe: None,
            start: 0,
            decoded: Arc::default(),
        };
        audio.seek(0).unwrap();
        let mut consumed = 0;
        for _ in 0..90 {
            let samples = audio.decode().unwrap();
            assert!(samples.iter().any(|f| f.left.abs() > 0.01));
            consumed += samples.len();
            let clock = consumed as f64 / HZ as f64;
            if p.source.frames.next <= p.source.index(clock) {
                await_frame(&mut p, clock);
            }
            let pts = (p.source.frames.next - 1) as f64 / p.source.fps;
            assert!((0.0..1. / p.source.fps).contains(&(clock - pts)));
        }
    }
    #[test]
    fn budget_and_idle_update_cost() {
        assert_eq!(fit([3840, 2160], Preset::Mobile), [640, 360]);
        assert_eq!(fit([3840, 2160], Preset::Medium), [1280, 720]);
        assert_eq!(fit([3840, 2160], Preset::High), [1920, 1080]);
        let mut p = player();
        await_frame(&mut p, 0.);
        let mut audio = Audio::null(1, 0);
        for _ in 0..10000 {
            p.tick(Duration::ZERO, &mut audio).unwrap();
        }
        assert_eq!(p.texture.revision(), 0);
        assert_eq!(p.texture.rgba.capacity(), 32 * 16 * 4);
        assert_eq!(p.source.frames.next, 1);
    }
    #[test]
    fn transport_and_captions() {
        let mut p = player();
        let mut a = Audio::null(1, 0);
        p.set_subtitles("\u{feff}WEBVTT\r\n\r\nNOTE test\r\n\r\nintro\n00:00.000 --> 00:00.500\nHi\n\n00:00:00.250 --> 00:01.000 align:start\n<b>A &amp; B</b>").unwrap();
        assert!(p.set_speed(f64::NAN).is_err());
        assert!(p.seek(-1.).is_err());
        await_frame(&mut p, 0.);
        p.set_speed(2.).unwrap();
        p.play().unwrap();
        assert_eq!(
            p.tick(Duration::from_secs(3), &mut a).unwrap(),
            [Event::Cue(0)]
        );
        assert_eq!(p.position(), 0.);
        assert_eq!(
            p.tick(Duration::from_millis(150), &mut a).unwrap(),
            [Event::Cue(1)]
        );
        assert_eq!(p.caption(), "Hi\nA & B");
        p.pause();
        p.tick(Duration::from_secs(1), &mut a).unwrap();
        assert_eq!(p.position(), 0.3);
        p.texture.revision = 1;
        p.seek(0.6).unwrap();
        assert_eq!(p.caption(), "Hi\nA & B");
        for _ in 0..500 {
            p.tick(Duration::ZERO, &mut a).unwrap();
            if !p.buffering() {
                break;
            }
            // wall-clock: poll backoff while waiting for a paused seek
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!p.buffering(), "timeout waiting for seek");
        assert_eq!(p.caption(), "A & B");
        p.play().unwrap();
        await_frame(&mut p, 2.);
        p.tick(Duration::ZERO, &mut a).unwrap();
        assert_eq!(
            p.tick(Duration::from_secs(2), &mut a).unwrap(),
            [Event::Finished]
        );
        assert!(p.tick(Duration::ZERO, &mut a).unwrap().is_empty());
        p.looping = true;
        p.play().unwrap();
        await_frame(&mut p, 2.);
        p.tick(Duration::ZERO, &mut a).unwrap();
        assert_eq!(
            p.tick(Duration::from_secs(2), &mut a).unwrap(),
            [Event::Cue(1), Event::Looped, Event::Cue(0)]
        );
        assert!(p.playing());
        assert_eq!(p.position(), 0.);
        p.stop().unwrap();
        assert!(!p.playing());
    }
    #[test]
    fn invalid_vtt_is_rejected() {
        for bad in [
            "",
            "WEBVTT\n\n00:61.000 --> 00:62.000",
            "WEBVTT\n\n00:02.000 --> 00:01.000",
        ] {
            assert!(webvtt(bad).is_err());
        }
    }
    #[test]
    fn mixer_clock_tracks_playback_and_presentation() {
        use kira::{
            AudioManager, AudioManagerSettings,
            backend::mock::{MockBackend, MockBackendSettings},
        };
        let mut mixer = AudioManager::<MockBackend>::new(AudioManagerSettings {
            internal_buffer_size: 480,
            backend_settings: MockBackendSettings { sample_rate: HZ },
            ..Default::default()
        })
        .unwrap();
        let mut p = player();
        let mut a = Audio::null(1, 0);
        let mut ui = Ui::default();
        let slot = ui.model().declare("subtitle", amper_ui::Kind::Text);
        p.set_subtitles("WEBVTT\n\n00:00.000 --> 00:01.800\nMusic")
            .unwrap();
        p.play().unwrap();
        p.source.handle = Some(
            mixer
                .play(StreamingSoundData::from_decoder(Sound {
                    path: SAMPLE.into(),
                    frames: 96000,
                    pipe: None,
                    start: 0,
                    decoded: Arc::default(),
                }))
                .unwrap(),
        );
        let mut previous = 0.;
        let mut updates = 0;
        for _ in 0..1000 {
            mixer.backend_mut().on_start_processing();
            mixer.backend_mut().process();
            p.tick(Duration::from_millis(37), &mut a).unwrap();
            assert!(p.position() >= previous);
            previous = p.position();
            if p.texture.revision() > 0 && p.position() > 0.2 {
                let displayed = (p.source.frames.next - 1) as f64 / p.source.fps;
                assert!((0.0..1.0 / p.source.fps).contains(&(p.position() - displayed)));
                updates += 1;
            }
            if p.position() > 1.5 {
                break;
            }
            // wall-clock: poll backoff while Kira fills its streaming ring on another thread
            std::thread::sleep(Duration::from_millis(4));
        }
        assert!(updates > 100, "timeout waiting for mixer and frames");
        p.present(&mut ui, "movie", Some(slot)).unwrap();
        assert_eq!(ui.values().text(slot), Some("Music"));
        assert!(ui.unregister_image("movie"));
        assert!(p.texture.rgba[2] > 250);
        let material = VideoTexture::material("movie", [3840, 2160], Preset::Medium).unwrap();
        assert_eq!(material.texture.mips[0].bytes.len(), 1280 * 720 * 4);
    }

    #[test]
    fn scrub_to_end_and_suspend() {
        let mut p = player();
        let mut a = Audio::null(1, 0);
        p.play().unwrap();
        p.set_suspended(true).unwrap();
        a.set_suspended(true);
        p.tick(Duration::ZERO, &mut a).unwrap();
        a.set_suspended(false);
        p.tick(Duration::ZERO, &mut a).unwrap();
        assert!(!p.playing());
        p.tick(Duration::from_secs(20), &mut a).unwrap();
        assert_eq!(p.position(), 0.);
        p.set_suspended(false).unwrap();
        assert!(p.playing());
        p.pause();
        for n in 0..1000 {
            p.seek(n as f64 / 500.).unwrap();
        }
        p.seek(p.duration().unwrap()).unwrap();
        assert!(p.buffering());
        await_frame(&mut p, 2.008);
        assert!(!p.buffering());
        assert!(p.texture.rgba[2] > 250);
    }

    #[test]
    fn seeking_into_a_sound_tail_shows_the_last_picture() {
        let path =
            std::env::temp_dir().join(format!("amper-video-tail-{}.webm", std::process::id()));
        // Copy one and a half seconds of the pictures and all two seconds of the sound.
        let made = command("ffmpeg")
            .args(["-nostdin", "-y", "-t", "1.5", "-i", SAMPLE, "-i", SAMPLE])
            .args(["-map", "0:v:0", "-map", "1:a:0", "-c", "copy"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let mut p = VideoPlayer::open(&path, Preset::High, false).unwrap();
        let end = p.duration().unwrap();
        let last = last_picture(&path, p.source.fps).unwrap();
        assert!(last + 3 < last_index(end, p.source.fps), "{last}");
        for seconds in [end, end - 0.1] {
            p.texture.rgba.clear();
            p.seek(seconds).unwrap();
            await_frame(&mut p, seconds);
            assert!(!p.buffering());
            assert!(p.texture.rgba[2] >= 250 && p.texture.rgba[0] <= 3);
        }
        drop(p);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn frame_storage_is_reused_across_a_long_stream() {
        let mut p = player();
        // Extend the test picture with the same tail padding used for longer audio.
        p.source.duration = 3600.;
        p.seek(0.).unwrap();
        let mut buffers = std::collections::BTreeSet::new();
        for i in 0..100 {
            await_frame(&mut p, (i as f64 + 0.1) / 10.);
            buffers.insert(p.texture.rgba.as_ptr());
            assert_eq!(p.texture.rgba.capacity(), 2048);
        }
        assert!(buffers.len() <= 4);
    }

    #[test]
    fn failed_decoder_stops_once_and_can_retry() {
        let mut p = player();
        let mut audio = Audio::null(1, 0);
        p.play().unwrap();
        p.source.frames.rx = sync_channel(0).1;
        assert!(p.tick(Duration::ZERO, &mut audio).is_err());
        assert!(!p.playing() && !p.buffering());
        assert!(p.tick(Duration::ZERO, &mut audio).unwrap().is_empty());
        p.play().unwrap();
        await_frame(&mut p, 0.);
        assert!(p.playing());
    }

    #[test]
    fn a_clip_with_sound_plays_to_its_end_without_an_output() {
        let mut p = VideoPlayer::open(SAMPLE, Preset::Medium, true).unwrap();
        assert!(p.source.audible);
        let mut a = Audio::null(1, 0);
        await_frame(&mut p, 0.);
        p.play().unwrap();
        p.tick(Duration::ZERO, &mut a).unwrap();
        p.tick(Duration::from_millis(150), &mut a).unwrap();
        assert_eq!(p.position(), 0.15);
        let end = p.duration().unwrap();
        await_frame(&mut p, end);
        assert_eq!(
            p.tick(Duration::from_secs(3), &mut a).unwrap(),
            [Event::Finished]
        );
        assert_eq!(p.position(), end);
    }

    #[test]
    fn a_dead_output_leaves_the_clip_running_until_sound_returns() {
        const TICK: Duration = Duration::from_millis(50);
        let mut p = VideoPlayer::open(SAMPLE, Preset::Medium, true).unwrap();
        // Takes sound only when the test renders, like a device that has gone away.
        let mut a = Audio::offline(1).unwrap();
        await_frame(&mut p, 0.);
        p.play().unwrap();
        p.tick(Duration::ZERO, &mut a).unwrap();
        for _ in 0..500 {
            if p.source.sound_waits(0.) {
                break;
            }
            // wall-clock: poll backoff while the sound decoder fills its buffer
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(p.source.sound_waits(0.), "timeout decoding sound");

        // A decoder that has delivered nothing yet, a pause and a high speed are no reason to go on.
        let decoded = std::mem::take(&mut p.source.decoded);
        for _ in 0..40 {
            p.tick(TICK, &mut a).unwrap();
        }
        p.source.decoded = decoded;
        p.pause();
        for _ in 0..40 {
            p.tick(TICK, &mut a).unwrap();
        }
        p.set_speed(4.).unwrap();
        p.play().unwrap();
        for _ in 0..5 {
            p.tick(TICK, &mut a).unwrap();
        }
        assert_eq!(p.position(), 0.);
        p.set_speed(1.).unwrap();
        for _ in 0..15 {
            p.tick(TICK, &mut a).unwrap();
        }
        assert!((0.3..0.6).contains(&p.position()), "{}", p.position());

        // Neither a seek nor the loop's return to the start waits for the output again.
        p.seek(0.2).unwrap();
        await_frame(&mut p, 0.2);
        p.tick(Duration::ZERO, &mut a).unwrap();
        p.tick(TICK, &mut a).unwrap();
        assert_eq!(p.position(), 0.25);

        // The first block that the output takes ends the late sound, and a new one starts in time.
        let mut block = [[0.; 2]; 480];
        for _ in 0..3 {
            assert!(a.render_offline(&mut block));
        }
        p.tick(Duration::ZERO, &mut a).unwrap();
        assert!(p.source.handle.is_none());
        p.tick(Duration::ZERO, &mut a).unwrap();
        assert!(p.source.handle.is_some());
        assert!((p.source.heard - 0.25).abs() < 0.001);
        for _ in 0..500 {
            assert!(a.render_offline(&mut block));
            p.tick(Duration::ZERO, &mut a).unwrap();
            if p.position() > 0.5 {
                return;
            }
            // wall-clock: poll backoff while the new sound decoder starts
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timeout waiting for the returned sound");
    }

    #[test]
    fn unavailable_audio_releases_picture_worker() {
        let mut p = VideoPlayer::open(SAMPLE, Preset::Medium, true).unwrap();
        let mut a = Audio::offline(1).unwrap();
        await_frame(&mut p, 0.);
        p.source.path = "missing.webm".into();
        p.play().unwrap();
        for _ in 0..500 {
            if p.tick(Duration::ZERO, &mut a).is_err() {
                break;
            }
            // wall-clock: poll backoff while the sound decoder fails on its own thread
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!p.playing(), "timeout waiting for the audio error");
        assert!(p.texture.rgba[0] > 250);
        for _ in 0..500 {
            if Arc::strong_count(&p.source.frames.wanted) == 1 {
                return;
            }
            // wall-clock: poll backoff while the worker reaps its child process
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timeout releasing decoder after audio error");
    }
}
