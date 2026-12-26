//! Browser media playback and canvas frame extraction.
use super::*;
use std::{cell::Cell, rc::Rc};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, HtmlVideoElement};

fn js(e: JsValue) -> Error {
    format!("browser video: {e:?}").into()
}
pub(super) struct Source {
    video: HtmlVideoElement,
    canvas: HtmlCanvasElement,
    ctx: CanvasRenderingContext2d,
    preset: Preset,
    rejected: Rc<Cell<bool>>,
    last: Option<u32>,
    gain: f64,
    mix: f64,
}
impl VideoPlayer {
    /// Cross-origin servers must allow canvas access. Play unmuted video from a user gesture.
    pub fn open(url: &str, preset: Preset, audio: bool) -> Result<Self, Error> {
        let doc = web_sys::window()
            .and_then(|w| w.document())
            .ok_or("missing document")?;
        let video = doc
            .create_element("video")
            .map_err(js)?
            .unchecked_into::<HtmlVideoElement>();
        let canvas = doc
            .create_element("canvas")
            .map_err(js)?
            .unchecked_into::<HtmlCanvasElement>();
        let ctx = canvas
            .get_context("2d")
            .map_err(js)?
            .ok_or("missing 2D canvas")?
            .unchecked_into();
        video.set_cross_origin(Some("anonymous"));
        video.set_attribute("playsinline", "").map_err(js)?;
        video.set_muted(!audio);
        video.set_volume(0.);
        video.set_preload("auto");
        video.set_src(url);
        Ok(Self::new(
            Source {
                video,
                canvas,
                ctx,
                preset,
                rejected: Default::default(),
                last: None,
                gain: 1.,
                mix: 0.,
            },
            [0; 2],
        ))
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        self.pause();
        let _ = self.video.remove_attribute("src");
        self.video.load();
    }
}
impl Source {
    /// Finite positive browser duration in seconds, absent before metadata is ready.
    pub fn duration(&self) -> Option<f64> {
        let d = self.video.duration();
        (d.is_finite() && d > 0.).then_some(d)
    }
    /// Requests browser playback at the supplied rate multiplier.
    ///
    /// # Errors
    /// Reports synchronous start failures. Later promise rejection is checked when reading time
    /// or pixels.
    pub fn play(&mut self, _pos: f64, speed: f64) -> Result<(), Error> {
        self.speed(speed);
        let promise = self.video.play().map_err(js)?;
        self.rejected = Default::default();
        let rejected = self.rejected.clone();
        wasm_bindgen_futures::spawn_local(async move {
            rejected.set(wasm_bindgen_futures::JsFuture::from(promise).await.is_err());
        });
        Ok(())
    }
    /// Pauses the media element and clears any pending rejection state.
    pub fn pause(&mut self) {
        let _ = self.video.pause();
        self.rejected = Default::default();
    }
    /// Converts decibels to linear gain before mixing, muting at or below −60 dB.
    pub fn volume(&mut self, db: f32) {
        self.gain = if db <= -60. {
            0.
        } else {
            10_f64.powf(f64::from(db) / 20.)
        };
        self.apply_gain();
    }
    /// Combines the engine's media gain with per-player volume and clamps output to zero through
    /// one.
    pub fn mix(&mut self, audio: &amper_audio::Audio) {
        self.mix = super::media_gain(audio);
        self.apply_gain();
    }
    fn apply_gain(&self) {
        let gain = (self.gain * self.mix).clamp(0., 1.);
        if self.video.volume() != gain {
            self.video.set_volume(gain);
        }
    }
    /// Sets the media element's rate multiplier, where one is normal speed.
    pub fn speed(&mut self, speed: f64) {
        self.video.set_playback_rate(speed);
    }
    /// Seeks to the requested second and clears the cached video frame count.
    ///
    /// # Errors
    /// Propagates errors restarting a paused element when playback was requested.
    pub fn seek(&mut self, pos: f64, playing: bool, speed: f64) -> Result<(), Error> {
        self.video.set_current_time(pos);
        self.last = None;
        if playing && self.video.paused() {
            self.play(pos, speed)?;
        }
        Ok(())
    }
    /// Reads media time in seconds from the browser, using duration at the end.
    ///
    /// # Errors
    /// Reports a rejected playback promise.
    pub fn clock(&self, _pos: f64, _elapsed: f64, _speed: f64) -> Result<f64, Error> {
        if self.rejected.get() {
            return Err("video play rejected; pause and retry from a user gesture".into());
        }
        Ok(if self.video.ended() {
            self.video.duration()
        } else {
            self.video.current_time()
        })
    }
    /// Whether a picture has been received and seeking or buffering no longer blocks playback.
    pub fn ready(&self, _pos: f64) -> bool {
        self.last.is_some()
            && !self.video.seeking()
            && (self.video.ready_state() >= 3 || self.video.ended() || self.video.paused())
    }
    /// Copies a fresh browser picture into the texture and indicates whether it changed.
    ///
    /// # Errors
    /// Reports playback, media or canvas readback failures.
    pub fn frame(&mut self, _pos: f64, t: &mut VideoTexture) -> Result<bool, Error> {
        if self.rejected.get() {
            return Err("video play rejected; retry from a user gesture".into());
        }
        let v = &self.video;
        if let Some(error) = v.error() {
            return Err(format!("browser video error {} {}", error.code(), error.message()).into());
        }
        let now = v.get_video_playback_quality().total_video_frames();
        if v.ready_state() < 2 || v.seeking() || self.last == Some(now) {
            return Ok(false);
        }
        let [w, h] = fit([v.video_width(), v.video_height()], self.preset);
        if w == 0 || h == 0 {
            return Ok(false);
        }
        if t.size != [w, h] {
            self.canvas.set_width(w);
            self.canvas.set_height(h);
        }
        self.ctx
            .draw_image_with_html_video_element_and_dw_and_dh(v, 0., 0., w.into(), h.into())
            .map_err(js)?;
        t.rgba = self
            .ctx
            .get_image_data(0, 0, w as i32, h as i32)
            .map_err(js)?
            .data()
            .0;
        t.size = [w, h];
        self.last = Some(now);
        Ok(true)
    }
}
