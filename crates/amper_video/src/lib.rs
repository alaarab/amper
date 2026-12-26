//! Streaming video. Call tick once per update, then present the same frame to UI or materials.
use amper_client_core::Error;
pub use amper_render::Preset;
use amper_ui::{SlotId, Ui};
use std::time::Duration;

#[cfg_attr(target_arch = "wasm32", path = "browser.rs")]
#[cfg_attr(not(target_arch = "wasm32"), path = "native.rs")]
mod backend;
mod subtitles;
pub use subtitles::{Cue, webvtt};

#[derive(Debug, PartialEq)]
/// Notification produced during a single [`VideoPlayer::tick`] update.
pub enum Event {
    /// Index into VideoPlayer::cues, including short cues crossed between updates.
    Cue(
        /// Zero-based index of the cue whose start time was reached.
        usize,
    ),
    /// Playback crossed the end and sought back to zero.
    Looped,
    /// Nonlooping playback reached the end and paused.
    Finished,
}

fn fit([w, h]: [u32; 2], preset: Preset) -> [u32; 2] {
    let limit = match preset {
        Preset::High => 1920,
        Preset::Medium => 1280,
        _ => 640,
    };
    let longest = w.max(h);
    if longest <= limit {
        [w, h]
    } else {
        [w, h].map(|v| ((v as u64 * limit as u64 / longest as u64) as u32).max(1))
    }
}

/// RGBA8 pixels in sRGB order, top row first.
pub struct VideoTexture {
    /// Output width and height in pixels after fitting to the quality preset.
    pub size: [u32; 2],
    /// Tightly packed RGBA8 pixels in top-to-bottom row order, empty before decoding.
    pub rgba: Vec<u8>,
    revision: u64,
}

impl VideoTexture {
    /// Increments once per texture update, even if several pictures were decoded.
    /// Zero means no picture has been published yet.
    pub fn revision(&self) -> u64 {
        self.revision
    }
    /// Add this placeholder to MaterialModule::textures before building the renderer.
    pub fn material(
        name: &str,
        source_size: [u32; 2],
        preset: Preset,
    ) -> Result<amper_render::ModuleTexture, Error> {
        use amper_assets::{Mip, Texture, TextureFormat, TextureUsage};
        let [width, height] = fit(source_size, preset);
        if width == 0 || height == 0 {
            return Err("empty video texture".into());
        }
        let name = name.to_owned();
        let make = move || {
            Ok(Texture {
                name: name.clone(),
                usage: TextureUsage::Color,
                format: TextureFormat::Rgba8Srgb,
                mips: vec![Mip {
                    width,
                    height,
                    bytes: vec![0; width as usize * height as usize * 4],
                }],
            })
        };
        Ok(amper_render::ModuleTexture::with_source(
            make()?,
            amper_render::TextureSource::new(make),
        ))
    }
    /// Update a single-level module texture returned by RenderSetup::material_texture.
    pub fn upload(&self, queue: &wgpu::Queue, view: &wgpu::TextureView) -> Result<(), Error> {
        use wgpu::*;
        let tex = view.texture();
        let [w, h] = self.size;
        if self.revision == 0
            || [tex.width(), tex.height()] != self.size
            || tex.mip_level_count() != 1
            || tex.depth_or_array_layers() != 1
            || tex.sample_count() != 1
            || !tex.usage().contains(TextureUsages::COPY_DST)
            || !matches!(tex.format(), TextureFormat::Rgba8UnormSrgb)
            || self.rgba.len() != w as usize * h as usize * 4
        {
            return Err("expected a decoded frame and matching writable RGBA8 texture".into());
        }
        queue.write_texture(
            tex.as_image_copy(),
            &self.rgba,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            tex.size(),
        );
        Ok(())
    }
}

/// Playback clock, decoder and captions for one clip. Tick once per update and share its texture
/// between consumers.
pub struct VideoPlayer {
    source: backend::Source,
    texture: VideoTexture,
    position: f64,
    playing: bool,
    speed: f64,
    /// Seek back to the beginning at the end of playback and emit [`Event::Looped`].
    pub looping: bool,
    cues: Vec<Cue>,
    /// The latest end among each cue and those before it.
    ends: Vec<f64>,
    next: usize,
    caption: String,
    held_caption: Option<String>,
    /// Enables caption text for display without affecting cue events.
    pub captions_enabled: bool,
    events: Vec<Event>,
    failed: bool,
    preroll: bool,
    app_suspended: bool,
    audio_suspended: bool,
    resume_on_wake: bool,
    refresh_at: f64,
    presented: Option<(String, u64)>,
}
impl VideoPlayer {
    fn new(source: backend::Source, size: [u32; 2]) -> Self {
        Self {
            source,
            texture: VideoTexture {
                size,
                rgba: Vec::new(),
                revision: 0,
            },
            position: 0.,
            playing: false,
            speed: 1.,
            looping: false,
            cues: Vec::new(),
            ends: Vec::new(),
            next: 0,
            caption: String::new(),
            held_caption: None,
            captions_enabled: true,
            events: Vec::new(),
            failed: false,
            preroll: true,
            app_suspended: false,
            audio_suspended: false,
            resume_on_wake: false,
            refresh_at: f64::INFINITY,
            presented: None,
        }
    }
    /// Latest complete picture, retained across seeks until a replacement arrives.
    pub fn texture(&self) -> &VideoTexture {
        &self.texture
    }
    /// Current media time in seconds from the beginning of the clip.
    pub fn position(&self) -> f64 {
        self.position
    }
    /// Clip length in seconds, or `None` while the source has no usable duration.
    pub fn duration(&self) -> Option<f64> {
        self.source.duration()
    }
    /// Whether playback is active, including time spent waiting for frames.
    pub fn playing(&self) -> bool {
        self.playing
    }
    /// Starts or resumes playback, rewinding a finished clip and deferring playback while
    /// suspended.
    ///
    /// # Errors
    /// Propagates seek or startup errors. A browser rejection may surface on a later tick.
    pub fn play(&mut self) -> Result<(), Error> {
        if self.app_suspended || self.audio_suspended {
            self.resume_on_wake = true;
            return Ok(());
        }
        if self.duration().is_some_and(|d| self.position >= d) {
            self.seek(0.)?;
        }
        if self.failed {
            #[cfg(not(target_arch = "wasm32"))]
            self.seek(self.position)?;
            self.failed = false;
        }
        if !self.playing {
            self.source.play(self.position, self.speed)?;
            self.playing = true;
        }
        Ok(())
    }
    /// Pauses at the current position and cancels any scheduled resume on wake.
    pub fn pause(&mut self) {
        self.resume_on_wake = false;
        self.source.pause();
        self.playing = false;
    }
    /// Pauses playback and seeks to the start.
    ///
    /// # Errors
    /// Fails if metadata is unavailable or the source cannot seek.
    pub fn stop(&mut self) -> Result<(), Error> {
        self.pause();
        self.seek(0.)
    }
    /// Per-player gain in decibels. -60 mutes the stream.
    pub fn set_volume_db(&mut self, db: f32) -> Result<(), Error> {
        if !(-60.0..=0.0).contains(&db) {
            return Err("volume outside -60 to 0 dB".into());
        }
        self.source.volume(db);
        Ok(())
    }
    /// Call after replacing a UI instance or clearing its image registry.
    pub fn invalidate_ui(&mut self) {
        self.presented = None;
    }
    /// Sets the playback multiplier, with 1.0 for normal speed.
    ///
    /// # Errors
    /// Rejects values outside the inclusive range 0.25 to 4.0, including NaN.
    pub fn set_speed(&mut self, speed: f64) -> Result<(), Error> {
        if !(0.25..=4.).contains(&speed) {
            return Err("speed must be 0.25 through 4".into());
        }
        self.source.speed(speed);
        self.speed = speed;
        Ok(())
    }
    /// Seek in seconds. Skipped cues do not fire.
    pub fn seek(&mut self, seconds: f64) -> Result<(), Error> {
        let duration = self.duration().ok_or("waiting for metadata")?;
        if !(0.0..=duration).contains(&seconds) {
            return Err("seek outside video".into());
        }
        self.source.seek(seconds, self.playing, self.speed)?;
        self.preroll = true;
        // Keep the last complete picture until the new decoder has a replacement.
        self.failed = false;
        if self.texture.revision > 0 && self.held_caption.is_none() {
            self.held_caption = Some(self.caption.clone());
        }
        self.position = seconds;
        self.reset_cues();
        Ok(())
    }
    /// Replaces the WebVTT track and recomputes active captions at the current time.
    ///
    /// # Errors
    /// Invalid WebVTT leaves the previous track in place.
    pub fn set_subtitles(&mut self, text: &str) -> Result<(), Error> {
        self.cues = webvtt(text)?;
        self.ends = subtitles::latest_ends(&self.cues);
        self.reset_cues();
        Ok(())
    }
    /// Parsed subtitle entries indexed by [`Event::Cue`].
    pub fn cues(&self) -> &[Cue] {
        &self.cues
    }
    /// Plain text for the accessibility caption region.
    pub fn caption(&self) -> &str {
        if self.captions_enabled {
            self.held_caption.as_deref().unwrap_or(&self.caption)
        } else {
            ""
        }
    }
    fn reset_cues(&mut self) {
        self.next = self.cues.partition_point(|c| c.start < self.position);
        self.refresh();
    }
    fn refresh(&mut self) {
        self.caption.clear();
        self.refresh_at = f64::INFINITY;
        for cue in subtitles::active(&self.cues, &self.ends, self.position) {
            if cue.end < self.refresh_at {
                self.refresh_at = cue.end;
            }
            if !self.caption.is_empty() {
                self.caption.push('\n')
            }
            self.caption.push_str(&cue.text);
        }
    }
    /// Pause on application suspension. A manual pause cancels automatic resume.
    pub fn set_suspended(&mut self, value: bool) -> Result<(), Error> {
        self.app_suspended = value;
        self.sync_suspension()
    }
    fn sync_suspension(&mut self) -> Result<(), Error> {
        let value = self.app_suspended || self.audio_suspended;
        if value && self.playing {
            self.pause();
            self.resume_on_wake = true;
        } else if !value && self.resume_on_wake {
            self.play()?;
            self.resume_on_wake = false;
        }
        Ok(())
    }
    /// Whether the source is still preparing the current position. A failed source stops
    /// reporting buffering.
    pub fn buffering(&self) -> bool {
        !self.failed && !self.source.ready(self.position)
    }
    fn receive(&mut self) -> Result<(), Error> {
        if self.source.frame(self.position, &mut self.texture)? {
            self.held_caption = None;
            self.texture.revision += 1;
        }
        Ok(())
    }
    fn dispatch(&mut self) {
        while self.next < self.cues.len() && self.cues[self.next].start <= self.position {
            self.events.push(Event::Cue(self.next));
            self.next += 1;
        }
        if !self.events.is_empty() || self.position >= self.refresh_at {
            self.refresh();
        }
    }
    /// Returns events for this update only. Use a monotonic delta: native clips without sound, or
    /// without an output to play it on, run by it.
    pub fn tick(
        &mut self,
        delta: Duration,
        audio: &mut amper_audio::Audio,
    ) -> Result<&[Event], Error> {
        self.events.clear();
        if !self.failed
            && let Err(error) = self.advance(delta, audio)
        {
            self.pause();
            #[cfg(not(target_arch = "wasm32"))]
            self.source.abort();
            self.failed = true;
            return Err(error);
        }
        Ok(&self.events)
    }
    fn advance(&mut self, delta: Duration, audio: &mut amper_audio::Audio) -> Result<(), Error> {
        #[cfg(target_arch = "wasm32")]
        self.source.mix(audio);
        self.audio_suspended = audio.is_suspended();
        self.sync_suspension()?;
        if self.app_suspended || self.audio_suspended {
            return Ok(());
        }
        let opening = self.preroll;
        if !self.playing || self.preroll {
            self.receive()?;
            if !self.playing || self.buffering() {
                return Ok(());
            }
            self.preroll = false;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.source.start_audio(audio, self.position, self.speed)?;
        let elapsed = if opening { 0. } else { delta.as_secs_f64() };
        self.position = self.source.clock(self.position, elapsed, self.speed)?;
        self.dispatch();
        self.receive()?;
        if let Some(end) = self.duration().filter(|d| self.position >= *d)
            && !self.buffering()
        {
            if self.looping {
                self.seek(0.)?;
                self.events.push(Event::Looped);
                self.dispatch();
            } else {
                self.pause();
                self.position = end;
                self.caption.clear();
                self.events.push(Event::Finished);
            }
        }
        Ok(())
    }
    /// Bind an image node by name and an optional accessible text slot. Call after tick.
    pub fn present(
        &mut self,
        ui: &mut Ui,
        image: &str,
        caption: Option<SlotId>,
    ) -> Result<(), Error> {
        let t = &self.texture;
        if t.revision != 0
            && !self
                .presented
                .as_ref()
                .is_some_and(|(name, r)| name == image && *r == t.revision)
        {
            ui.register_image(image, t.size, &t.rgba)?;
            self.presented = Some((image.into(), t.revision));
        }
        if let Some(slot) = caption {
            ui.model().set_text(slot, self.caption());
        }
        Ok(())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn material_upload_preserves_rgba_and_row_order() -> Result<(), amper_client_core::Error> {
    use wgpu::*;
    let Ok(selected) = amper_render::instance::offscreen() else {
        eprintln!("no GPU adapter for video texture readback");
        return Ok(());
    };
    let (device, queue) = pollster::block_on(
        selected
            .adapter
            .request_device(&DeviceDescriptor::default()),
    )?;
    let texture = device.create_texture(&TextureDescriptor {
        label: Some("movie"),
        size: Extent3d {
            width: 2,
            height: 2,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8UnormSrgb,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let frame = VideoTexture {
        size: [2, 2],
        rgba: vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 128, 128, 128, 255,
        ],
        revision: 1,
    };
    frame.upload(&queue, &view)?;
    let buffer = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 512,
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &buffer,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(2),
            },
        },
        texture.size(),
    );
    let index = queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer.slice(..).map_async(MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device.poll(PollType::Wait {
        submission_index: Some(index),
        timeout: Some(Duration::from_secs(5)),
    })?;
    rx.recv_timeout(Duration::from_secs(2))??;
    let bytes = buffer.slice(..).get_mapped_range()?;
    assert_eq!(bytes[..8], frame.rgba[..8]);
    assert_eq!(bytes[256..264], frame.rgba[8..]);
    Ok(())
}

#[cfg(any(test, target_arch = "wasm32"))]
fn media_gain(audio: &amper_audio::Audio) -> f64 {
    f64::from(audio.effective_gain(amper_audio::Bus::Music))
}

#[test]
fn browser_media_obeys_music_master_and_suspension() {
    use amper_audio::{Audio, Bus};
    let mut audio = Audio::default();
    audio.set_bus_volume(Bus::Music, 0.5);
    audio.set_bus_volume(Bus::Master, 0.5);
    assert_eq!(media_gain(&audio), 0.25);
    audio.set_muted(true);
    assert_eq!(media_gain(&audio), 0.);
    audio.set_muted(false);
    audio.set_suspended(true);
    assert_eq!(media_gain(&audio), 0.);
    audio.set_suspended(false);
    assert_eq!(media_gain(&audio), 0.25);
}

#[test]
fn browser_media_follows_authored_faders_mutes_and_solos() {
    let mut audio = amper_audio::Audio::default();
    let mut layout = amper_audio::BusLayout::default();
    layout.0[0].db = -8.;
    layout.0[1].db = -12.;
    audio.apply_layout(&layout).unwrap();
    assert!((media_gain(&audio) - 0.1).abs() < 1e-6);
    for i in [0, 1] {
        layout.0[i].mute = true;
        audio.apply_layout(&layout).unwrap();
        assert_eq!(media_gain(&audio), 0.);
        layout.0[i].mute = false;
    }
    layout.0[2].solo = true;
    audio.apply_layout(&layout).unwrap();
    assert_eq!(media_gain(&audio), 0.);
    layout.0[1].solo = true;
    audio.apply_layout(&layout).unwrap();
    assert!((media_gain(&audio) - 0.1).abs() < 1e-6);
}
