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
    sync::{Arc, Mutex},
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
    frame: u32,
    limit: u32,
}

/// The clock and encoder move together across the presentation handoff.
#[derive(Clone)]
pub(crate) struct Recording(Arc<Mutex<State>>);

pub(crate) fn enabled() -> bool {
    std::env::var_os("AMPER_RECORD_STARTUP").is_some()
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
        Ok(Some(Self(Arc::new(Mutex::new(State {
            pipe: Some(pipe),
            _audio: audio.map(|(file, _)| file),
            staging,
            size,
            frame: 0,
            limit: (seconds * 60.).round() as u32,
        })))))
    }

    pub(crate) fn time(&self) -> f32 {
        self.0.lock().expect("recording clock").frame as f32 / 60.
    }

    pub(crate) fn done(&self) -> bool {
        self.0.lock().expect("recording state").pipe.is_none()
    }

    pub(crate) fn write(&self, gpu: &GpuDevice, texture: &Texture) -> Result<(), Error> {
        let mut state = self.0.lock().map_err(|_| "startup recording interrupted")?;
        if state.pipe.is_none() {
            return Ok(());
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
        state.frame += 1;
        if state.frame == state.limit
            && let Some(pipe) = state.pipe.take()
        {
            pipe.finish()?;
        }
        Ok(())
    }
}
