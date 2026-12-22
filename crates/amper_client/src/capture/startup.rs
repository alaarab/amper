//! Native fixed-step launch recording. Only the current surface owner writes.
use super::{VideoPipe, readback::Staging};
use crate::{
    Error,
    render::wgpu::{Texture, TextureFormat},
    shell::gpu::GpuDevice,
};
use std::{
    io::Write,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU32, Ordering},
    },
};

struct AudioFile(PathBuf);
impl Drop for AudioFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct State {
    pipe: Option<VideoPipe>,
    _audio: Option<AudioFile>,
    staging: Staging,
    size: [u32; 2],

    limit: u32,
}

/// The clock and encoder move together across the presentation handoff.
#[derive(Clone)]
pub(crate) struct Recording {
    state: Arc<Mutex<State>>,
    clock: Arc<AtomicU32>,
    completion: Arc<Completion>,
    /// Earliest simulated game readiness for reviewing the loading transition.
    pub(crate) ready_at: f32,
}

pub(crate) fn enabled() -> bool {
    std::env::var_os("AMPER_RECORD_STARTUP").is_some()
}

#[derive(Default)]
struct Completion(OnceLock<Result<(), String>>);
impl Completion {
    fn poll(&self) -> Result<bool, Error> {
        match self.0.get() {
            None => Ok(false),
            Some(Ok(())) => Ok(true),
            Some(Err(e)) => Err(e.clone().into()),
        }
    }
    fn publish(&self, result: Result<bool, Error>) -> Result<(), Error> {
        match result {
            Ok(false) => (),
            Ok(true) => {
                let _ = self.0.set(Ok(()));
            }
            Err(e) => {
                let _ = self.0.set(Err(e.to_string()));
                return Err(e);
            }
        }
        Ok(())
    }
}
impl Recording {
    pub(crate) fn start(
        gpu: &GpuDevice,
        size: [u32; 2],
        gain: Option<f32>,
    ) -> Result<Option<Self>, Error> {
        let Some(path) = std::env::var_os("AMPER_RECORD_STARTUP") else {
            return Ok(None);
        };
        let path = PathBuf::from(path);
        let seconds =
            std::env::var("AMPER_RECORD_STARTUP_SECONDS").map_or(Ok(6.), |s| s.parse::<f64>())?;
        if !(1. / 60. ..=3600.).contains(&seconds) || size.contains(&0) {
            return Err("invalid startup recording duration or size".into());
        }
        let ready_at =
            std::env::var("AMPER_RECORD_STARTUP_READY_AT").map_or(Ok(0.), |s| s.parse::<f32>())?;
        if !(0. ..seconds as f32).contains(&ready_at) {
            return Err("startup readiness must be within the recording".into());
        }
        // ffmpeg reads the embedded clip beside the destination. Never replace
        // a user's file, and keep it alive through encoder shutdown.
        let audio = if let Some(gain) = gain {
            let name = path.with_extension(format!("{}.wav", std::process::id()));
            let mut file = std::fs::File::create_new(&name)?;
            let guard = AudioFile(name);
            file.write_all(crate::intro::STING)?;
            Some((guard, gain))
        } else {
            None
        };
        let staging = Staging::new(&gpu.device, size)?;
        let pipe = VideoPipe::encode(
            &path,
            size,
            60,
            audio.as_ref().map(|(file, gain)| (file.0.as_path(), *gain)),
        )?;
        Ok(Some(Self {
            ready_at,
            clock: Default::default(),
            completion: Default::default(),
            state: Arc::new(Mutex::new(State {
                pipe: Some(pipe),
                _audio: audio.map(|(file, _)| file),
                staging,
                size,
                limit: (seconds * 60.).round() as u32,
            })),
        }))
    }

    pub(crate) fn time(&self) -> f32 {
        self.clock.load(Ordering::Acquire) as f32 / 60.
    }

    pub(crate) fn done(&self) -> Result<bool, Error> {
        self.completion.poll()
    }

    pub(crate) fn write(&self, gpu: &GpuDevice, texture: &Texture) -> Result<(), Error> {
        if self.done()? {
            return Ok(());
        }
        self.completion.publish(self.write_frame(gpu, texture))
    }
    fn write_frame(&self, gpu: &GpuDevice, texture: &Texture) -> Result<bool, Error> {
        let mut state = self
            .state
            .try_lock()
            .map_err(|_| "startup recording interrupted")?;
        if state.pipe.is_none() {
            return Err("encoder unavailable".into());
        }
        if state.size != [texture.width(), texture.height()] {
            return Err("window resized during startup recording".into());
        }
        state.staging.submit(gpu, texture);
        let mut image = state.staging.read(&gpu.device)?;
        match texture.format().remove_srgb_suffix() {
            TextureFormat::Bgra8Unorm => {
                for pixel in image.rgba.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                }
            }
            TextureFormat::Rgba8Unorm => (),
            _ => return Err("startup recording needs an RGBA8 or BGRA8 surface".into()),
        }
        if let Some(pipe) = &mut state.pipe {
            pipe.write_frame(&image)?;
        }
        let frame = self.clock.fetch_add(1, Ordering::Release) + 1;
        if frame == state.limit
            && let Some(pipe) = state.pipe.take()
        {
            pipe.finish()?;
            return Ok(true);
        }
        Ok(false)
    }
}

#[test]
fn completion_requires_successful_finalization() {
    let c = Completion::default();
    c.publish(Ok(false)).unwrap();
    assert!(!c.poll().unwrap());
    assert!(c.publish(Err("encoder failed".into())).is_err());
    assert!(c.poll().is_err());
    let success = Completion::default();
    success.publish(Ok(true)).unwrap();
    assert!(success.poll().unwrap());
}
