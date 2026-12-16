//! Kira's cpal backend keeps its stream private. This adapter keeps the same
//! renderer and cpal WebAudio host and exposes the browser's actual state.
use cpal::{
    Device, Stream, StreamConfig,
    platform::StreamInner,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use kira::backend::{Backend, Renderer, cpal::Error};
use std::sync::{Arc, Mutex};
use wasm_bindgen::{JsCast, closure::Closure};
use web_sys::AudioContextState;

use crate::web_music::MusicFeed;

/// How often the timer tops up streamed music. A visible tab also refills every frame; a hidden one gets no
/// frames and has its timers slowed to about one a second, which the feed's buffer covers.
const MUSIC_TICK_MS: i32 = 100;

/// A repeating browser timer that keeps streamed music decoded while no frame runs.
pub(crate) struct MusicTimer {
    id: i32,
    _tick: Closure<dyn FnMut()>,
}

impl MusicTimer {
    /// `None` without a window (a worker); music then depends on frames alone.
    pub fn start(feed: Arc<Mutex<MusicFeed>>) -> Option<Self> {
        let window = web_sys::window()?;
        let tick = Closure::<dyn FnMut()>::new(move || {
            amper_client_core::heap_scope!(Audio);
            if let Ok(mut feed) = feed.lock() {
                feed.refill();
            }
        });
        let id = window
            .set_interval_with_callback_and_timeout_and_arguments_0(
                tick.as_ref().unchecked_ref(),
                MUSIC_TICK_MS,
            )
            .ok()?;
        Some(Self { id, _tick: tick })
    }
}

impl Drop for MusicTimer {
    fn drop(&mut self) {
        if let Some(window) = web_sys::window() {
            window.clear_interval_with_handle(self.id);
        }
    }
}

pub(crate) struct WebAudio {
    pending: Option<(Device, StreamConfig)>,
    stream: Option<Stream>,
}

impl Backend for WebAudio {
    type Settings = ();
    type Error = Error;

    fn setup(_: (), _: usize) -> Result<(Self, u32), Error> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or(Error::NoDefaultOutputDevice)?;
        let config = device.default_output_config()?.config();
        let rate = config.sample_rate;
        Ok((
            Self {
                pending: Some((device, config)),
                stream: None,
            },
            rate,
        ))
    }

    fn start(&mut self, mut renderer: Renderer) -> Result<(), Error> {
        let (device, config) = self.pending.take().expect("initialized once");
        let channels = config.channels;
        let stream = device.build_output_stream(
            config,
            move |data: &mut [f32], _| {
                renderer.on_start_processing();
                renderer.process(data, channels);
            },
            |error| log::error!("WebAudio stream: {error}"),
            None,
        )?;
        stream.play()?;
        self.stream = Some(stream);
        Ok(())
    }
}

impl WebAudio {
    /// Checks whether the browser audio context is running.
    pub fn is_running(&self) -> bool {
        self.stream.as_ref().is_some_and(|stream| {
            let StreamInner::WebAudio(inner) = stream.as_inner();
            inner.audio_context().state() == AudioContextState::Running
        })
    }

    /// Requests playback after a browser user gesture.
    ///
    /// # Errors
    /// Reports failure to request a context resume.
    pub fn resume(&self) -> Result<(), Error> {
        if let Some(stream) = &self.stream {
            stream.play()?;
        }
        Ok(())
    }
}
