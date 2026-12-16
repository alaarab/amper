//! A browser player exposing decoded pixels for a canvas or custom renderer.
#![cfg(target_arch = "wasm32")]
use amper_video::{Preset, VideoPlayer};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub struct Movie(VideoPlayer, amper_audio::Audio);

#[wasm_bindgen]
impl Movie {
    #[wasm_bindgen(constructor)]
    pub fn new(url: &str) -> Result<Self, JsError> {
        let mut movie = VideoPlayer::open(url, Preset::Mobile, false)
            .map_err(|e| JsError::new(&e.to_string()))?;
        movie.play().map_err(|e| JsError::new(&e.to_string()))?;
        Ok(Self(movie, Default::default()))
    }
    pub fn play(&mut self) -> Result<(), JsError> {
        self.0.play().map_err(|e| JsError::new(&e.to_string()))
    }
    pub fn pause(&mut self) {
        self.0.pause();
    }
    pub fn seek(&mut self, seconds: f64) -> Result<(), JsError> {
        self.0
            .seek(seconds)
            .map_err(|e| JsError::new(&e.to_string()))?;
        Ok(())
    }
    pub fn width(&self) -> u32 {
        self.0.texture().size[0]
    }
    pub fn height(&self) -> u32 {
        self.0.texture().size[1]
    }
    pub fn playing(&self) -> bool {
        self.0.playing()
    }
    pub fn revision(&self) -> u64 {
        self.0.texture().revision()
    }
    pub fn frame(&mut self) -> Result<Vec<u8>, JsError> {
        let before = self.revision();
        self.0
            .tick(std::time::Duration::ZERO, &mut self.1)
            .map_err(|e| JsError::new(&e.to_string()))?;
        if before == self.revision() {
            return Ok(Vec::new());
        }
        Ok(self.0.texture().rgba.clone())
    }
}
