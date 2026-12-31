//! Device output, persistent bus mixers and two music playback lanes.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use amper_client_core::Error;
use kira::{
    AudioManager, AudioManagerSettings, Decibels, Frame, Tween,
    effect::Effect,
    info::Info,
    sound::{Sound, SoundData, static_sound::StaticSoundData},
    track::{MainTrackBuilder, TrackBuilder, TrackHandle},
};

#[cfg(not(target_arch = "wasm32"))]
use kira::sound::streaming::StreamingSoundData;

#[cfg(target_arch = "wasm32")]
use self::web::WebAudio as DeviceBackend;
// Native unit tests give `Audio` an output they render by hand, so no test opens a device.
#[cfg(not(target_arch = "wasm32"))]
use self::offline::Render as DeviceBackend;

#[cfg(any(target_arch = "wasm32", test))]
use crate::web_music::{MusicDecoder, MusicFeed};
use crate::{
    Bus, BusId, Buses, MAX_BUSES, Mix, RegisteredBus, VoiceHandle,
    bank::{ByteCharge, Media},
    mixer::{CueMixer, CueMixerHandle, Ramp, Sample},
};
#[cfg(any(target_arch = "wasm32", test))]
use std::sync::Mutex;

#[cfg(not(target_arch = "wasm32"))]
impl crate::Audio {
    /// Whether [`Self::play_stream`] has an output to play on. False until output is enabled and its device has
    /// opened, which takes until after the game is made on many systems, and without a sound
    /// device: from the frame after the last one is unplugged until one plays again. Browsers do not have this method, because a page cannot tell
    /// whether there is a device: its audio context exists without one.
    pub fn has_output(&self) -> bool {
        self.output.is_some() && self.ready
    }

    /// Follow a system audio interruption without closing the stream the system will restart.
    #[cfg(any(target_os = "ios", test))]
    pub fn set_interrupted(&mut self, interrupted: bool) {
        if let Some(output) = &mut self.output
            && let offline::Render::Device(speaker) = output.manager.backend_mut()
        {
            speaker.interrupt(interrupted);
            // A call also ends the grace period of an already disconnected device.
            if interrupted && self.cut_at.is_finite() {
                self.cut_one_shots(false);
            }
            self.drop_missed();
        }
    }

    /// Play a streaming decoder on the music bus and expose its sample clock.
    pub fn play_stream(
        &mut self,
        source: StreamingSoundData<std::io::Error>,
    ) -> Result<kira::sound::streaming::StreamingSoundHandle<std::io::Error>, Error> {
        let output = self.output.as_mut().ok_or("enable audio output first")?;
        let track = output.tracks[Bus::Music.index()]
            .as_mut()
            .ok_or("missing music bus")?;
        Ok(track.play(source)?)
    }
}

pub(crate) struct Output<B: kira::backend::Backend = DeviceBackend> {
    pub ports: Arc<crate::layout::Ports>,
    manager: AudioManager<B>,
    tracks: Vec<Option<TrackHandle>>,
    cues: Vec<CueMixerHandle>,
    cutoffs: Vec<Arc<AtomicU32>>,
    music: [Option<MusicFade>; 2],
    #[cfg(any(target_arch = "wasm32", test))]
    web_music: Arc<Mutex<MusicFeed>>,
    /// Feeds `web_music` between frames. Started with the first streamed track.
    #[cfg(target_arch = "wasm32")]
    music_timer: Option<web::MusicTimer>,
    // Last so the device is gone before the opening thread exits.
    #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
    pub(super) _opener: Option<std::sync::mpsc::Sender<()>>,
}

impl<B: kira::backend::Backend> Output<B>
where
    B::Settings: Default,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    /// Opens the backend and installs the registered bus tree with per-bus cue capacity.
    ///
    /// # Errors
    /// Reports device initialization, track allocation or mixer startup failures.
    pub fn new(capacity: usize, volumes: &[f32; MAX_BUSES], buses: &Buses) -> Result<Self, Error> {
        Self::with_backend(capacity, volumes, buses, Default::default())
    }

    fn with_backend(
        capacity: usize,
        volumes: &[f32; MAX_BUSES],
        buses: &Buses,
        backend_settings: B::Settings,
    ) -> Result<Self, Error> {
        let (filter, cutoff) = LowPass::new();
        let ports = crate::layout::Ports::new();
        ports.gain(0, volumes[Bus::Master.index()]);
        let main_track_builder = MainTrackBuilder::new()
            .sound_capacity(1)
            .with_built_effect(Box::new(crate::layout::Master(ports.clone(), None)))
            .volume(decibels(volumes[Bus::Master.index()]))
            .with_built_effect(Box::new(filter))
            .with_built_effect(Box::new(Limiter { gain: 1.0 }));
        let mut manager = AudioManager::<B>::new(AudioManagerSettings {
            internal_buffer_size: crate::layout::BLOCK,
            main_track_builder,
            backend_settings,
            ..Default::default()
        })?;
        let main = manager.play(CueMixer::new(capacity, ports.clone(), 0))?;
        let mut output = Self {
            ports,
            manager,
            tracks: vec![None],
            cues: vec![main],
            cutoffs: vec![cutoff],
            music: [None, None],
            #[cfg(any(target_arch = "wasm32", test))]
            web_music: Arc::default(),
            #[cfg(target_arch = "wasm32")]
            music_timer: None,
            #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
            _opener: None,
        };
        for (bus, &gain) in buses.0.iter().zip(volumes).skip(1) {
            output.add_bus(capacity, bus, gain)?;
        }
        Ok(output)
    }

    /// Adds a filtered child track and its cue mixer.
    ///
    /// # Errors
    /// Reports track or mixer startup failure.
    ///
    /// # Panics
    /// Requires an installed parent and room in the bus table.
    pub fn add_bus(
        &mut self,
        capacity: usize,
        bus: &RegisteredBus,
        gain: f32,
    ) -> Result<(), Error> {
        let (filter, cutoff) = LowPass::new();
        if let Some(hz) = bus.spec.low_pass_hz {
            cutoff.store(hz.to_bits(), Ordering::Relaxed);
        }
        self.ports.gain(self.tracks.len(), gain);
        let builder = TrackBuilder::new()
            .with_built_effect(Box::new(filter))
            .with_built_effect(Box::new(crate::layout::Tap(
                self.ports.clone(),
                self.tracks.len(),
            )))
            .volume(decibels(gain))
            .sound_capacity(if self.tracks.len() == Bus::Music.index() {
                9
            } else {
                1
            })
            .sub_track_capacity(MAX_BUSES);
        let parent = bus.ancestors[0];
        let mut track = if let Some(parent) = &mut self.tracks[parent.index()] {
            parent.add_sub_track(builder)?
        } else {
            self.manager.add_sub_track(builder)?
        };
        self.cues.push(track.play(CueMixer::new(
            capacity,
            self.ports.clone(),
            self.tracks.len(),
        ))?);
        self.tracks.push(Some(track));
        self.cutoffs.push(cutoff);
        Ok(())
    }

    /// Adds buses in parent-first order, rolling back track tables on failure.
    ///
    /// # Errors
    /// Propagates child track or mixer startup failures.
    ///
    /// # Panics
    /// Requires installed parents and enough bus slots.
    pub fn add_buses(&mut self, capacity: usize, buses: &[RegisteredBus]) -> Result<(), Error> {
        let start = self.tracks.len();
        for bus in buses {
            if let Err(error) = self.add_bus(capacity, bus, bus.spec.gain * bus.spec.volume) {
                self.tracks.truncate(start);
                self.cues.truncate(start);
                self.cutoffs.truncate(start);
                return Err(error);
            }
        }
        Ok(())
    }

    /// Updates the bus low-pass cutoff in Hz.
    ///
    /// # Panics
    /// Requires an installed bus.
    pub fn set_cutoff(&self, bus: BusId, hz: f32) {
        self.cutoffs[bus.index()].store(hz.to_bits(), Ordering::Relaxed);
    }
    /// Applies linear gain to the ports and ramps the track over 5 ms.
    ///
    /// # Panics
    /// Requires an installed bus.
    pub fn set_volume(&mut self, bus: impl Into<BusId>, gain: f32) {
        let bus = bus.into();
        let tween = Tween {
            duration: Duration::from_millis(5),
            ..Tween::default()
        };
        self.ports.gain(bus.index(), gain);
        if let Some(track) = &mut self.tracks[bus.index()] {
            track.set_volume(decibels(gain), tween);
        } else {
            self.manager.main_track().set_volume(decibels(gain), tween);
        }
    }

    /// Queues a sample on the selected bus.
    ///
    /// # Panics
    /// Requires a valid bus and slot with an unpoisoned command lock.
    pub fn start(&mut self, bus: impl Into<BusId>, handle: VoiceHandle, sample: Sample) {
        let bus = bus.into();
        self.cues[bus.index()].start(handle, sample);
    }

    /// Updates spatial routing and playback rate on a cue slot.
    ///
    /// # Panics
    /// Requires a valid bus and slot with an unpoisoned command lock.
    pub fn motion(
        &self,
        bus: BusId,
        h: VoiceHandle,
        route: Option<crate::spatial::Route>,
        rate: f32,
    ) {
        self.cues[bus.index()].motion(h, route, rate);
    }

    pub fn start_at(
        &mut self,
        bus: BusId,
        handle: VoiceHandle,
        sample: Sample,
        window: crate::CueWindow,
    ) {
        self.cues[bus.index()].start_at(handle, sample, window);
    }

    /// Updates a cue's linear gain and stereo pan.
    ///
    /// # Panics
    /// Requires a valid bus and slot with an unpoisoned command lock.
    pub fn mix(&mut self, bus: impl Into<BusId>, handle: VoiceHandle, mix: Mix) {
        let bus = bus.into();
        self.cues[bus.index()].mix(handle, mix);
    }

    /// Requests a cue fade-out lasting the given seconds.
    ///
    /// # Panics
    /// Requires a valid bus and slot with an unpoisoned command lock.
    pub fn stop(&self, bus: impl Into<BusId>, handle: VoiceHandle, fade: f32) {
        let bus = bus.into();
        self.cues[bus.index()].stop(handle, fade);
    }

    /// Releases retired clips across all buses off the audio thread.
    ///
    /// # Panics
    /// A poisoned slot command lock prevents collection.
    pub fn collect_retired(&self) {
        for mixer in &self.cues {
            mixer.collect_retired();
        }
    }

    /// Whether the mixer has taken the cue last started in this slot.
    ///
    /// # Panics
    /// Requires a valid bus and slot with an unpoisoned command lock.
    pub fn started(&self, bus: BusId, handle: VoiceHandle) -> bool {
        self.cues[bus.index()].started(handle)
    }

    /// Tests whether the mixer finished this voice generation.
    ///
    /// # Panics
    /// Requires an installed bus and allocated slot.
    pub fn finished(&self, bus: impl Into<BusId>, handle: VoiceHandle) -> bool {
        let bus = bus.into();
        self.cues[bus.index()].finished(handle)
    }

    /// Starts music on one crossfade lane, ramping to linear gain over the given seconds.
    ///
    /// # Errors
    /// Reports decoder or track playback failures.
    ///
    /// # Panics
    /// Requires the music bus and lane 0 or 1.
    pub fn start_music(
        &mut self,
        lane: usize,
        media: &Media,
        gain: f32,
        fade: f32,
    ) -> Result<(), Error> {
        let track = self.tracks[Bus::Music.index()].as_mut().expect("music bus");
        let ramp = Ramp::new(0.0, gain, fade);
        #[cfg(any(target_arch = "wasm32", test))]
        let mut decoder = None;
        let handle = match media {
            Media::Samples(clip) => {
                // Explicitly predecoded music still uses Kira's static resampler. A mono clip's stereo copy is
                // cached on the clip, so restarts and crossfades reuse it instead of copying the whole track again.
                // The sound keeps the frames' byte charge until Kira drops it, even if the cue is reloaded first.
                let music = clip.music_frames();
                let source = StaticSoundData {
                    sample_rate: clip.sample_rate,
                    frames: music.frames,
                    settings: Default::default(),
                    slice: None,
                }
                .loop_region(..);
                track.play(MusicData {
                    source,
                    ramp,
                    charge: Some(music.charge),
                })?
            }
            #[cfg(not(target_arch = "wasm32"))]
            Media::Stream { bytes, .. } if crate::opus::is_ogg_opus(bytes.as_ref()) => {
                let source =
                    StreamingSoundData::from_decoder(crate::opus::OpusStream::new(bytes.clone())?)
                        .loop_region(..);
                track.play(MusicData {
                    source,
                    ramp,
                    charge: None,
                })?
            }
            #[cfg(not(target_arch = "wasm32"))]
            Media::Stream { bytes, .. } => {
                let source = StreamingSoundData::from_decoder(crate::stream::ClipStream::new(
                    bytes.clone(),
                )?)
                .loop_region(..);
                track.play(MusicData {
                    source,
                    ramp,
                    charge: None,
                })?
            }
            #[cfg(any(target_arch = "wasm32", test))]
            Media::WebStream(bytes, _) => {
                let (stream, source) = MusicDecoder::start(bytes.clone())?;
                decoder = Some(stream);
                track.play(MusicData {
                    source,
                    ramp,
                    charge: None,
                })?
            }
        };
        #[cfg(target_arch = "wasm32")]
        if decoder.is_some() && self.music_timer.is_none() {
            self.music_timer = web::MusicTimer::start(Arc::clone(&self.web_music));
        }
        #[cfg(any(target_arch = "wasm32", test))]
        self.music_feed().set(lane, decoder);
        if let Some(previous) = self.music[lane].replace(handle) {
            previous.store(0, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Requests a fade-out in seconds if the lane is occupied.
    ///
    /// # Panics
    /// The lane must be 0 or 1.
    pub fn fade_music(&mut self, lane: usize, fade: f32) {
        if let Some(handle) = &self.music[lane] {
            handle.store(fade.to_bits(), Ordering::Relaxed);
        }
    }

    #[cfg(any(target_arch = "wasm32", test))]
    fn music_feed(&self) -> std::sync::MutexGuard<'_, MusicFeed> {
        // A decoder that panicked mid-refill is dropped with its lane; the other lane is intact.
        self.web_music
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The frame loop's share of feeding streamed music: drops the decoders of lanes that no longer play, tops up
    /// the rest and reports the lanes that failed to decode since the last call, including between frames.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn refill_music(&mut self, active: [bool; 2]) -> [bool; 2] {
        let mut feed = self.music_feed();
        for (lane, active) in active.into_iter().enumerate() {
            if !active {
                feed.set(lane, None);
            }
        }
        feed.refill();
        feed.take_failed()
    }
}

#[cfg(target_arch = "wasm32")]
impl Output {
    /// Whether the output backend reports active playback.
    pub fn is_running(&mut self) -> bool {
        self.manager.backend_mut().is_running()
    }

    /// Requests that the backend resume playback.
    ///
    /// # Errors
    /// Propagates backend resume failures.
    pub fn resume(&mut self) -> Result<(), Error> {
        self.manager.backend_mut().resume().map_err(Into::into)
    }
}

fn decibels(gain: f32) -> Decibels {
    Decibels((20.0 * gain.log10()).max(Decibels::SILENCE.0))
}

// Per-track one-pole low-pass. Bypass leaves every sample bit intact.
struct LowPass {
    hz: Arc<AtomicU32>,
    previous: Frame,
}
impl LowPass {
    fn new() -> (Self, Arc<AtomicU32>) {
        let hz = Arc::new(AtomicU32::new(24000f32.to_bits()));
        (
            Self {
                hz: hz.clone(),
                previous: Frame::ZERO,
            },
            hz,
        )
    }
}
impl Effect for LowPass {
    fn process(&mut self, input: &mut [Frame], dt: f64, _: &Info) {
        let hz = f32::from_bits(self.hz.load(Ordering::Relaxed));
        if hz >= 24000. {
            if let Some(last) = input.last() {
                self.previous = *last;
            }
            return;
        }
        let k = (-std::f64::consts::TAU * dt * f64::from(hz)).exp() as f32;
        for sample in input {
            self.previous = self.previous * k + *sample * (1. - k);
            *sample = self.previous;
        }
    }
}

struct Limiter {
    gain: f32,
}

impl Effect for Limiter {
    fn process(&mut self, input: &mut [Frame], dt: f64, _: &Info) {
        let attack = (-dt / 0.0005).exp() as f32;
        let release = (-dt / 0.120).exp() as f32;
        for frame in input {
            let peak = frame.left.abs().max(frame.right.abs());
            let target = 0.708 / peak.max(0.708);
            let coefficient = if target < self.gain { attack } else { release };
            self.gain = target + coefficient * (self.gain - target);
            *frame *= self.gain.min(0.891 / peak.max(0.891));
        }
    }
}

type MusicFade = Arc<AtomicU32>;
const NO_FADE: u32 = f32::NAN.to_bits();

struct MusicData<D> {
    source: D,
    ramp: Ramp,
    /// Keeps a predecoded clip's stereo bytes counted for as long as Kira owns the sound.
    charge: Option<Arc<ByteCharge>>,
}

impl<D: SoundData> SoundData for MusicData<D> {
    type Error = D::Error;
    type Handle = MusicFade;

    fn into_sound(self) -> Result<(Box<dyn Sound>, Self::Handle), Self::Error> {
        let (source, _) = self.source.into_sound()?;
        let fade = Arc::new(AtomicU32::new(NO_FADE));
        let sound = MusicSound {
            source,
            ramp: self.ramp,
            fade: Arc::clone(&fade),
            ending: false,
            _charge: self.charge,
        };
        Ok((Box::new(sound), fade))
    }
}

struct MusicSound {
    source: Box<dyn Sound>,
    ramp: Ramp,
    fade: MusicFade,
    ending: bool,
    _charge: Option<Arc<ByteCharge>>,
}

impl Sound for MusicSound {
    fn on_start_processing(&mut self) {
        self.source.on_start_processing();
        let command = self.fade.swap(NO_FADE, Ordering::Relaxed);
        if command != NO_FADE {
            self.ramp.retarget(0.0, f32::from_bits(command));
            self.ending = true;
        }
    }

    fn process(&mut self, output: &mut [Frame], dt: f64, info: &Info) {
        self.source.process(output, dt, info);
        for frame in output {
            *frame *= self.ramp.value();
            self.ramp.advance(dt);
        }
    }

    fn finished(&self) -> bool {
        (self.ending && self.ramp.done()) || self.source.finished()
    }
}

#[cfg(target_arch = "wasm32")]
mod web;

/// A backend that renders only when a test asks for a block.
#[cfg(any(test, not(target_arch = "wasm32")))]
pub(crate) mod offline {
    #[cfg(not(target_arch = "wasm32"))]
    use crate::device::Speaker;
    #[cfg(target_arch = "wasm32")]
    use kira::DefaultBackend as Speaker;
    use kira::backend::{Backend, Renderer};

    pub(crate) enum Render {
        #[cfg_attr(all(test, target_arch = "wasm32"), allow(dead_code))]
        Device(Speaker),
        Offline(Option<Box<Renderer>>),
    }

    #[derive(Default)]
    pub(crate) enum Settings {
        #[cfg_attr(not(test), default)]
        #[cfg(not(test))]
        Device,
        /// The device, after a call on the thread that opens it.
        #[cfg(not(test))]
        #[cfg(not(target_arch = "wasm32"))]
        Prepared(Box<dyn FnOnce() + Send>),
        #[cfg_attr(test, default)]
        Offline,
        #[cfg(test)]
        #[cfg(not(target_arch = "wasm32"))]
        Given(Box<dyn crate::device::Driver>),
    }

    impl Render {
        /// Whether a device plays now. Counts as the frame without which no missing device is looked for. `None`
        /// for output that is rendered by hand.
        #[cfg(not(target_arch = "wasm32"))]
        pub(crate) fn running(&self) -> Option<bool> {
            if let Self::Device(speaker) = self {
                return Some(speaker.running());
            }
            None
        }

        /// Whether to leave the device alone, because the app is in the background.
        #[cfg(not(target_arch = "wasm32"))]
        pub(crate) fn rest(&self, resting: bool) {
            if let Self::Device(speaker) = self {
                speaker.rest(resting);
            }
        }
    }

    impl Backend for Render {
        type Settings = Settings;
        type Error = <kira::DefaultBackend as Backend>::Error;

        fn setup(settings: Settings, size: usize) -> Result<(Self, u32), Self::Error> {
            let _ = size;
            match settings {
                Settings::Offline => Ok((Self::Offline(None), 48_000)),
                #[cfg(not(test))]
                #[cfg(not(target_arch = "wasm32"))]
                Settings::Device => {
                    let (speaker, rate) =
                        Speaker::setup(Box::new(crate::device::System::default()));
                    Ok((Self::Device(speaker), rate))
                }
                #[cfg(not(test))]
                #[cfg(not(target_arch = "wasm32"))]
                Settings::Prepared(prepare) => {
                    let (speaker, rate) =
                        Speaker::setup(Box::new(crate::device::System::after(prepare)));
                    Ok((Self::Device(speaker), rate))
                }
                #[cfg(test)]
                #[cfg(not(target_arch = "wasm32"))]
                Settings::Given(driver) => {
                    let (speaker, rate) = Speaker::setup(driver);
                    Ok((Self::Device(speaker), rate))
                }
            }
        }

        fn start(&mut self, renderer: Renderer) -> Result<(), Self::Error> {
            match self {
                Self::Device(device) => device.start(renderer),
                Self::Offline(slot) => {
                    *slot = Some(Box::new(renderer));
                    Ok(())
                }
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl crate::Audio {
        /// Create a native mixer for offline rendering without opening a device.
        pub fn offline(voices: usize) -> Result<Self, amper_client_core::Error> {
            let mut audio = Self::with_capacity(voices);
            audio.enable_offline_output()?;
            Ok(audio)
        }

        /// Mixes into an offline 48 kHz backend instead of a device: nothing plays until
        /// [`Self::render_offline`] asks for the next block of samples. Capture uses it to
        /// render a game's sound in step with its frames. Like [`Self::enable_output`], call
        /// it during initialization, before loading banks or playing cues.
        ///
        /// # Errors
        ///
        /// Fails once banks are loaded or cues have played, or if output is already enabled.
        pub fn enable_offline_output(&mut self) -> Result<(), amper_client_core::Error> {
            if self.wants_output {
                return Err("audio output is already enabled".into());
            }
            if !self.sounds.is_empty() || !self.voices.is_empty() || self.current_music.is_some() {
                return Err(
                    "enable offline audio output before loading banks or playing cues".into(),
                );
            }
            self.output = Some(Box::new(super::Output::with_backend(
                self.capacity,
                &self.applied,
                &self.buses,
                Settings::Offline,
            )?));
            self.ready = true;
            self.unlocked = true;
            self.wants_output = true;
            Ok(())
        }

        /// Render interleaved stereo at 48 kHz. Returns false for non-offline output.
        pub fn render_offline(&mut self, frames: &mut [[f32; 2]]) -> bool {
            let Some(output) = &mut self.output else {
                return false;
            };
            let Render::Offline(Some(renderer)) = output.manager.backend_mut() else {
                return false;
            };
            renderer.on_start_processing();
            renderer.process(frames.as_flattened_mut(), 2);
            true
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl super::Output<Render> {
        /// [`super::Output::new`], with a call on the thread that opens the device before it looks for one.
        pub(crate) fn prepared(
            capacity: usize,
            volumes: &[f32; crate::MAX_BUSES],
            buses: &crate::Buses,
            prepare: impl FnOnce() + Send + 'static,
        ) -> Result<Self, amper_client_core::Error> {
            #[cfg(not(test))]
            let settings = Settings::Prepared(Box::new(prepare));
            #[cfg(test)]
            let settings = {
                prepare();
                Settings::Offline
            };
            Self::with_backend(capacity, volumes, buses, settings)
        }

        /// [`Render::running`] of this output's backend. Call it once a frame.
        pub(crate) fn running(&mut self) -> Option<bool> {
            self.manager.backend_mut().running()
        }

        /// Whether another device can take over soon. During a call none does, and a browser's context, which tests
        /// play with output rendered by hand, has no device to change.
        pub(crate) fn can_change(&mut self) -> bool {
            matches!(self.manager.backend_mut(), Render::Device(speaker) if !speaker.interrupted())
        }

        pub(crate) fn acknowledge(&mut self) {
            if let Render::Device(speaker) = self.manager.backend_mut() {
                speaker.acknowledge(&self.ports);
            }
        }

        /// [`crate::device::Speaker::opening`] of this output's device.
        pub(crate) fn opening(&mut self) -> bool {
            matches!(self.manager.backend_mut(), Render::Device(speaker) if speaker.opening())
        }

        pub(crate) fn expect_first(&mut self) {
            if let Render::Device(speaker) = self.manager.backend_mut() {
                speaker.expect_first(&self.ports);
            }
        }

        pub(crate) fn first_rests(&mut self) -> bool {
            matches!(self.manager.backend_mut(), Render::Device(speaker) if speaker.first_rests())
        }

        pub(crate) fn saw_first(&mut self) {
            if let Render::Device(speaker) = self.manager.backend_mut() {
                speaker.saw_first();
            }
        }

        pub(crate) fn first_missed(&mut self) -> bool {
            matches!(self.manager.backend_mut(), Render::Device(speaker) if speaker.first_missed())
        }

        /// [`Render::rest`] of this output's backend.
        pub(crate) fn rest(&mut self, resting: bool) {
            self.manager.backend_mut().rest(resting);
        }
    }

    #[cfg(test)]
    #[cfg(not(target_arch = "wasm32"))]
    impl crate::Audio {
        /// [`crate::Audio::enable_output`] with a test's sound device.
        pub(crate) fn enable_driver(
            &mut self,
            driver: Box<dyn crate::device::Driver>,
        ) -> Result<(), amper_client_core::Error> {
            self.output = Some(Box::new(super::Output::with_backend(
                self.capacity,
                &self.applied,
                &self.buses,
                Settings::Given(driver),
            )?));
            self.output_enabled();
            Ok(())
        }
    }

    #[cfg(test)]
    #[cfg(not(target_arch = "wasm32"))]
    impl super::Output<Render> {
        /// The end of the first attempt to open the device, now.
        pub(crate) fn open_first(&mut self) {
            let Render::Device(speaker) = self.manager.backend_mut() else {
                unreachable!()
            };
            speaker.open_first();
        }

        /// The look at the device that the keeper's thread takes, now.
        pub(crate) fn check_device(&mut self) -> std::time::Duration {
            let Render::Device(speaker) = self.manager.backend_mut() else {
                unreachable!()
            };
            speaker.check()
        }
    }

    #[cfg(test)]
    impl super::Output<Render> {
        /// Renders the next 128 stereo frames at 48 kHz, interleaved.
        pub(crate) fn render(&mut self) -> [f32; 256] {
            let mut frames = [0.0; 256];
            let Render::Offline(Some(renderer)) = self.manager.backend_mut() else {
                unreachable!()
            };
            renderer.on_start_processing();
            renderer.process(&mut frames, 2);
            frames
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Audio, Emit, PlayParams, SoundId,
        bank::{Clip, ClipSamples},
        drain_pending_cues,
        tests::{allocations, pcm_wave, same_kira_samples},
    };
    use offline::Render;
    use std::sync::atomic::AtomicUsize;

    fn counter() -> Arc<AtomicUsize> {
        Arc::new(AtomicUsize::new(0))
    }

    /// The pre-ER2b mixer, written out: stereo `Frame`s with linear interpolation, wrapping to the first frame at
    /// a loop boundary and holding silence at the end of a one-shot.
    fn old_mixer_frames(
        frames: &[Frame],
        sample_rate: u32,
        rate: f32,
        looped: bool,
        cursor: &mut f64,
    ) -> (Vec<Frame>, bool) {
        // Kira hands a sound one output frame's duration per call.
        let step = f64::from(sample_rate) * f64::from(rate) * (1.0 / 48_000.0);
        let mut out = vec![Frame::ZERO; 128];
        let mut crossed = false;
        for frame in &mut out {
            let index = *cursor as usize;
            if index >= frames.len() {
                break;
            }
            let fraction = (*cursor - index as f64) as f32;
            let next = if index + 1 < frames.len() {
                frames[index + 1]
            } else if looped {
                crossed = true;
                frames[0]
            } else {
                Frame::ZERO
            };
            *frame = frames[index] * (1.0 - fraction) + next * fraction;
            *cursor += step;
            if looped && *cursor >= frames.len() as f64 {
                *cursor %= frames.len() as f64;
            }
        }
        (out, crossed)
    }

    fn render(output: &mut Output<Render>) -> [f32; 256] {
        output.render()
    }

    fn queued_audio() -> Audio {
        let bank = amper_client_core::DataPath::from_bytes(
            "bank.json",
            br#"{"click":{"files":["click.wav"],"bus":"ui","limit":3}}"#.as_slice(),
            0,
        );
        let mut audio = Audio::with_capacity(3);
        audio.wants_output = true;
        audio
            .load_bank_with(&bank, |_| Ok(pcm_wave(240, 1).into()))
            .unwrap();
        audio
    }

    #[test]
    fn suspended_output_skips_one_shots_and_starts_only_live_loops_at_unlock() {
        let mut audio = queued_audio();
        let click = audio.sound("click").unwrap();
        let play_loop = |audio: &mut Audio| {
            audio
                .play_loop(click, Emit::Ui, &PlayParams::default())
                .unwrap()
        };
        for _ in 0..8 {
            assert!(
                audio
                    .play(click, Emit::Ui, &PlayParams::default())
                    .is_none()
            );
        }
        assert_eq!(audio.active_voices(Bus::Master), 0);
        assert_eq!(audio.stats().expired_before_unlock, 8);

        let canceled = play_loop(&mut audio);
        let first = play_loop(&mut audio);
        let second = play_loop(&mut audio);
        audio.stop(canceled, 0.0);

        let mut output = Output::<Render>::new(3, &[1.0; MAX_BUSES], &Buses::default()).unwrap();
        let mut started = Vec::new();
        drain_pending_cues(&mut audio.voices, |voice, sample| {
            started.push(voice.handle);
            output.start(voice.bus, voice.handle, sample);
        });
        assert_eq!(started, [first, second]);
        assert!(render(&mut output).into_iter().any(|sample| sample != 0.0));
    }

    // Only native outputs open ahead of the game.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_output_opened_ahead_follows_the_volumes_set_since() {
        let volumes = |ui| crate::BusVolumes {
            ui,
            ..Default::default()
        };
        let heard = |ahead: bool| {
            let mut audio = Audio::with_capacity(3);
            audio.set_bus_volumes(volumes(1.0));
            let opening = audio.open_output().unwrap();
            audio.set_bus_volumes(volumes(0.5));
            if ahead {
                audio.enable_opened_output(opening).unwrap();
            } else {
                audio.enable_output().unwrap();
            }
            let bank = amper_client_core::DataPath::from_bytes(
                "bank.json",
                br#"{"click":{"files":["click.wav"],"bus":"ui"}}"#.as_slice(),
                0,
            );
            audio
                .load_bank_with(&bank, |_| Ok(pcm_wave(4800, 1).into()))
                .unwrap();
            // Past the 5 ms ramp of a volume change.
            assert!(audio.render_offline(&mut [[0.0; 2]; 1024]));
            let click = audio.sound("click").unwrap();
            audio.play(click, Emit::Ui, &PlayParams::default()).unwrap();
            let mut frames = [[0.0; 2]; 512];
            assert!(audio.render_offline(&mut frames));
            frames
        };
        let ahead = heard(true);
        assert!(ahead.iter().any(|frame| frame[0] != 0.0));
        assert_eq!(ahead, heard(false));

        // An output for fewer voices is replaced instead of losing sounds.
        let opening = Audio::with_capacity(1).open_output().unwrap();
        let mut audio = Audio::with_capacity(3);
        audio.enable_opened_output(opening).unwrap();
        assert!(audio.render_offline(&mut [[0.0; 2]; 128]));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_opener_exits_when_the_output_is_dropped_or_abandoned() {
        let audio = Audio::with_capacity(1);
        let opening = audio.open_output().unwrap();
        let output = opening.ready.recv().unwrap().unwrap();
        assert!(output._opener.is_some() && !opening.worker.is_finished());
        drop(output);
        opening.worker.join().unwrap();

        let opening = audio.open_output().unwrap();
        drop(opening.ready);
        opening.worker.join().unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn different_bus_parents_or_filters_reopen_the_output() {
        let mixer = |parent, hz| {
            let mut audio = Audio::with_capacity(1);
            audio
                .register_bus(crate::BusSpec::new("room").parent(parent).low_pass_hz(hz))
                .unwrap();
            audio
        };
        let source = mixer(Bus::Sfx, 800.);
        for (parent, hz, reuse) in [
            (Bus::Ui, 800., false),
            (Bus::Sfx, 900., false),
            (Bus::Sfx, 800., true),
        ] {
            let mut audio = mixer(parent, hz);
            audio
                .enable_opened_output(source.open_output().unwrap())
                .unwrap();
            let output = audio.output.unwrap();
            assert_eq!(output._opener.is_some(), reuse);
            assert_eq!(
                output.cutoffs.last().unwrap().load(Ordering::Relaxed),
                hz.to_bits()
            );
        }
    }

    fn constant_clip(level: f32) -> Arc<Clip> {
        Arc::new(Clip::new(
            48_000,
            ClipSamples::Mono(Arc::new([level; 256])),
            counter(),
        ))
    }

    #[test]
    fn decoded_clips_keep_their_layout_and_render_like_kira_frames() {
        use amper_client_core::DataPath;
        use std::io::Cursor;

        let bank = DataPath::from_bytes(
            "bank.json",
            br#"{"cue":{"files":["cue.wav"],"bus":"sfx"},"alias":{"files":["cue.wav"],"bus":"ui"}}"#
                .as_slice(),
            0,
        );
        let mut measured_bytes = Vec::new();
        for channels in [1, 2] {
            let mut bytes = pcm_wave(240, channels);
            for (index, frame) in bytes[44..]
                .chunks_exact_mut(usize::from(channels))
                .enumerate()
            {
                frame[0] = 140 + (index % 32) as u8;
                if channels == 2 {
                    frame[1] = 112 - (index % 16) as u8;
                }
            }
            let mut audio = Audio::with_capacity(1);
            audio
                .load_bank_with(&bank, |_| Ok(bytes.as_slice().into()))
                .unwrap();
            let clip = audio.sounds["cue"].media[0].samples().unwrap().clone();
            assert!(matches!(
                (channels, &clip.samples),
                (1, ClipSamples::Mono(_)) | (2, ClipSamples::Stereo(_))
            ));
            measured_bytes.push(audio.sample_bytes());

            let reference = StaticSoundData::from_cursor(Cursor::new(bytes)).unwrap();
            assert!(same_kira_samples(&clip, &reference));
            let baseline = Arc::new(Clip::new(
                reference.sample_rate,
                ClipSamples::Stereo(reference.frames),
                counter(),
            ));
            let handle = audio
                .play(SoundId(0), Emit::Ui, &PlayParams::default())
                .unwrap();
            let output = |clip| {
                let mut output =
                    Output::<Render>::new(1, &[1.0; MAX_BUSES], &Buses::default()).unwrap();
                output.start(
                    Bus::Sfx,
                    handle,
                    Sample {
                        route: None,
                        clip,
                        rate: 0.9,
                        looped: true,
                        spatial: false,
                        mix: Mix {
                            gain: 1.0,
                            pan: 0.0,
                        },
                    },
                );
                output
            };
            let (mut actual, mut expected) = (output(clip), output(baseline));
            for _ in 0..3 {
                let expected = render(&mut expected);
                assert!(expected.iter().any(|sample| *sample != 0.0));
                assert_eq!(
                    render(&mut actual).map(f32::to_bits),
                    expected.map(f32::to_bits)
                );
            }
        }
        assert_eq!(measured_bytes, [960, 1_920]);
    }

    #[test]
    fn mono_loop_interpolation_matches_the_old_mixer_frames() {
        use amper_client_core::DataPath;
        use std::io::Cursor;

        let bank = DataPath::from_bytes(
            "bank.json",
            br#"{"cue":{"files":["cue.wav"],"bus":"sfx"}}"#.as_slice(),
            0,
        );
        let mut bytes = pcm_wave(240, 1);
        for (index, byte) in bytes[44..].iter_mut().enumerate() {
            *byte = 140 + (index % 32) as u8;
        }
        let mut audio = Audio::with_capacity(1);
        audio
            .load_bank_with(&bank, |_| Ok(bytes.as_slice().into()))
            .unwrap();
        let clip = audio.sounds["cue"].media[0].samples().unwrap().clone();
        assert!(matches!(clip.samples, ClipSamples::Mono(_)));
        let reference = StaticSoundData::from_cursor(Cursor::new(bytes)).unwrap();
        assert!(same_kira_samples(&clip, &reference));

        let handle = audio
            .play(SoundId(0), Emit::Ui, &PlayParams::default())
            .unwrap();
        let mut output = Output::<Render>::new(1, &[1.0; MAX_BUSES], &Buses::default()).unwrap();
        output.start(
            Bus::Sfx,
            handle,
            Sample {
                route: None,
                clip,
                rate: 0.9,
                looped: true,
                spatial: false,
                mix: Mix {
                    gain: 1.0,
                    pan: 0.0,
                },
            },
        );

        // Three 128-frame blocks at 0.9 advance past the 240-frame clip's loop boundary.
        let mut cursor = 0.0;
        let mut crossed = false;
        for block in 0..3 {
            let actual = render(&mut output);
            let (expected, boundary) = old_mixer_frames(
                &reference.frames,
                reference.sample_rate,
                0.9,
                true,
                &mut cursor,
            );
            crossed |= boundary;
            for (index, frame) in expected.iter().enumerate() {
                assert_eq!(
                    actual[2 * index].to_bits(),
                    frame.left.to_bits(),
                    "block {block} frame {index} left"
                );
                assert_eq!(
                    actual[2 * index + 1].to_bits(),
                    frame.right.to_bits(),
                    "block {block} frame {index} right"
                );
            }
        }
        assert!(
            crossed,
            "the render must interpolate through the loop boundary"
        );
    }

    #[test]
    fn starting_the_same_mono_music_twice_expands_it_once() {
        let mut output = Output::<Render>::new(0, &[1.0; MAX_BUSES], &Buses::default()).unwrap();
        let clip = constant_clip(0.2);
        let media = Media::Samples(Arc::clone(&clip));
        let mono_bytes = clip.sample_bytes();
        assert_eq!(mono_bytes, 256 * size_of::<f32>());

        output.start_music(0, &media, 1.0, 0.0).unwrap();
        let expanded = clip.sample_bytes();
        assert_eq!(expanded, mono_bytes + 256 * size_of::<Frame>());
        assert!(Arc::ptr_eq(
            &clip.music_frames().frames,
            &clip.music_frames().frames
        ));

        // A restart or crossfade on another lane reuses the cached stereo frames.
        output.start_music(1, &media, 1.0, 0.0).unwrap();
        assert_eq!(clip.sample_bytes(), expanded);
    }

    #[test]
    fn a_rendered_clip_is_reclaimed_on_the_game_thread_after_reload() {
        use amper_client_core::DataPath;

        for replaced in [false, true] {
            let first = DataPath::from_bytes(
                "audio/first.json",
                br#"{"cue":{"files":["first.wav"],"bus":"ui"}}"#.as_slice(),
                0,
            );
            let second = DataPath::from_bytes(
                "audio/second.json",
                br#"{"cue":{"files":["second.wav"],"bus":"ui"}}"#.as_slice(),
                0,
            );
            let mut audio = Audio::with_capacity(1);
            audio
                .load_bank_with(&first, |_| Ok(pcm_wave(240, 1).into()))
                .unwrap();
            assert_eq!(audio.sample_bytes(), 240 * 4);
            let clip = audio.sounds["cue"].media[0].samples().unwrap().clone();
            let handle = audio
                .play(SoundId(0), Emit::Ui, &PlayParams::default())
                .unwrap();
            let mut output =
                Output::<Render>::new(1, &[1.0; MAX_BUSES], &Buses::default()).unwrap();
            output.start(
                Bus::Sfx,
                handle,
                Sample {
                    route: None,
                    clip,
                    rate: 1.0,
                    looped: replaced,
                    spatial: false,
                    mix: Mix {
                        gain: 1.0,
                        pan: 0.0,
                    },
                },
            );
            // The renderer takes ownership of the old clip before the reload.
            render(&mut output);

            audio
                .load_bank_with(&second, |_| Ok(pcm_wave(480, 1).into()))
                .unwrap();
            assert_eq!(audio.sample_bytes(), (240 + 480) * 4);

            if replaced {
                output.start(
                    Bus::Sfx,
                    handle,
                    Sample {
                        route: None,
                        clip: audio.sounds["cue"].media[0].samples().unwrap().clone(),
                        rate: 1.0,
                        looped: true,
                        spatial: false,
                        mix: Mix {
                            gain: 1.0,
                            pan: 0.0,
                        },
                    },
                );
            }
            // The old voice is replaced or finishes its 240 frames during rendering.
            for _ in 0..3 {
                render(&mut output);
            }
            assert_eq!(audio.sample_bytes(), (240 + 480) * 4, "replaced={replaced}");
            output.collect_retired();
            assert_eq!(audio.sample_bytes(), 480 * 4, "replaced={replaced}");
        }
    }

    #[test]
    fn predecoded_music_bytes_stay_counted_until_kira_drops_the_sound() {
        use amper_client_core::DataPath;

        let first = DataPath::from_bytes(
            "audio/first.json",
            br#"{"track":{"files":["first.wav"],"bus":"music","stream":false}}"#.as_slice(),
            0,
        );
        let second = DataPath::from_bytes(
            "audio/second.json",
            br#"{"track":{"files":["second.wav"],"bus":"music","stream":false}}"#.as_slice(),
            0,
        );
        let mut audio = Audio::with_capacity(0);
        audio
            .load_bank_with(&first, |_| Ok(pcm_wave(240, 1).into()))
            .unwrap();
        let media = audio.sounds["track"].media[0].clone();
        let mut output = Output::<Render>::new(0, &[1.0; MAX_BUSES], &Buses::default()).unwrap();
        output.start_music(0, &media, 1.0, 0.0).unwrap();
        drop(media);
        // The mono source (960 B) plus the stereo copy Kira plays (1,920 B).
        assert_eq!(audio.sample_bytes(), 240 * 4 + 240 * 8);
        render(&mut output);

        audio
            .load_bank_with(&second, |_| Ok(pcm_wave(480, 1).into()))
            .unwrap();
        // The new cue's clip plus the old music's stereo copy, still owned by Kira.
        assert_eq!(audio.sample_bytes(), 480 * 4 + 240 * 8);

        output.fade_music(0, 256.0 / 48_000.0);
        for _ in 0..4 {
            render(&mut output);
        }
        // Kira finishes the sound but hands it back to the track on the next play, which is when the
        // stereo copy's charge is released. A throwaway detached track lets the test observe that
        // without adding its own bytes to this Audio's count.
        let extra = Media::Samples(constant_clip(0.1));
        output.start_music(1, &extra, 1.0, 0.0).unwrap();
        render(&mut output);
        assert_eq!(audio.sample_bytes(), 480 * 4);
    }

    #[test]
    fn a_browser_opus_music_cue_still_plays_as_a_voice() {
        use crate::{Emit, PlayParams, bank::Bank};
        use amper_client_core::DataPath;

        let bank = DataPath::from_bytes(
            "bank.json",
            br#"{"theme":{"files":["theme.opus"],"bus":"music"}}"#.as_slice(),
            0,
        );
        let bytes: Arc<[u8]> = Arc::from(&include_bytes!("../tests/fixtures/tone-stereo.opus")[..]);
        let load = || {
            let mut audio = Audio::with_capacity(4);
            let read = Some(|_: &std::path::Path| Ok(bytes.clone().into()));
            let bank = Bank::load(&bank, read, true, counter(), &Buses::default(), false).unwrap();
            audio.install(bank).unwrap();
            let theme = audio.sound("theme").unwrap();
            assert!(matches!(
                audio.sounds["theme"].media[0],
                Media::WebStream(..)
            ));
            (audio, theme)
        };
        let params = PlayParams::default();
        let plays: [fn(&mut Audio, crate::SoundId, &PlayParams) -> bool; 3] = [
            |audio, theme, params| audio.play_one_shot(theme, Emit::Ui, params).is_some(),
            |audio, theme, params| audio.play_loop(theme, Emit::Ui, params).is_some(),
            |audio, theme, _| audio.music_stem(theme, 0.0, 1.0).is_some(),
        ];
        for play in plays {
            let (mut audio, theme) = load();
            assert!(play(&mut audio, theme, &params));
            let clip = audio.sounds["theme"].media[0].samples().expect("decoded");
            assert_eq!(clip.len(), 24_000);
        }
    }

    #[test]
    fn a_browser_opus_voice_decodes_only_what_an_accepted_play_chose() {
        use crate::{Emit, PlayParams, bank::Bank};
        use amper_client_core::DataPath;

        let good: Arc<[u8]> = Arc::from(&include_bytes!("../tests/fixtures/tone-stereo.opus")[..]);
        // The identification header alone passes the check at load, and has nothing to decode.
        let bad: Arc<[u8]> = Arc::from(&good[..27 + usize::from(good[26]) + 19]);
        let bank = DataPath::from_bytes(
            "bank.json",
            br#"{
                "pair":{"files":["a.opus","b.opus"],"bus":"music","retrigger":10},
                "same":{"files":["a.opus","b.opus"],"bus":"music"},
                "shut":{"files":["c.opus"],"bus":"music"},
                "bad":{"files":["bad.opus"],"bus":"music"}
            }"#
            .as_slice(),
            0,
        );
        let mut audio = Audio::with_capacity(4);
        let read = Some(|file: &std::path::Path| {
            let bad_file = file.ends_with("bad.opus");
            let copy: Arc<[u8]> = Arc::from(if bad_file { &bad[..] } else { &good[..] });
            Ok(copy.into())
        });
        let bank = Bank::load(&bank, read, true, counter(), &Buses::default(), false).unwrap();
        audio.install(bank).unwrap();
        let sound = |audio: &Audio, name: &str| audio.sound(name).unwrap();
        let encoded = |audio: &Audio, name: &str| {
            let media = &audio.sounds[name].media;
            media
                .iter()
                .filter(|media| media.samples().is_none())
                .count()
        };
        let params = PlayParams::default();
        let pair = sound(&audio, "pair");
        assert!(audio.play_one_shot(pair, Emit::Ui, &params).is_some());
        // One of two files decoded, and the other cue that lists it has the same samples.
        assert_eq!((encoded(&audio, "pair"), encoded(&audio, "same")), (1, 1));
        let samples = |audio: &Audio, name: &str| {
            let media = &audio.sounds[name].media;
            Arc::as_ptr(media.iter().find_map(Media::samples).unwrap())
        };
        assert_eq!(samples(&audio, "pair"), samples(&audio, "same"));
        // Refused by its cooldown, then by its bus: neither decodes.
        assert!(audio.play_one_shot(pair, Emit::Ui, &params).is_none());
        assert_eq!(encoded(&audio, "pair"), 1);
        audio.set_voice_limit(crate::Bus::Music, 0);
        let shut = sound(&audio, "shut");
        assert!(audio.play_one_shot(shut, Emit::Ui, &params).is_none());
        assert_eq!(encoded(&audio, "shut"), 1);

        // A file that does not decode is tried once.
        audio.set_voice_limit(crate::Bus::Music, 4);
        let bad = sound(&audio, "bad");
        let voices = audio.voices.len();
        for _ in 0..3 {
            // Without output too: the play neither starts, nor takes a voice, nor starts the cue's cooldown.
            assert!(!audio.wants_output);
            assert!(audio.play_one_shot(bad, Emit::Ui, &params).is_none());
        }
        assert_eq!(audio.stats.decode_errors, 1);
        assert_eq!((audio.voices.len(), audio.stats.stolen), (voices, 0));
        assert!(audio.sounds["bad"].last_played.is_none());

        // A cue that attaches the clip only after another cue played it gets the samples that play decoded.
        let late = audio.sounds["shut"].media[0].clone();
        let shut = sound(&audio, "shut");
        assert!(audio.play_one_shot(shut, Emit::Ui, &params).is_some());
        let first = audio.sounds["shut"].media[0].samples().unwrap();
        assert!(Arc::ptr_eq(first, late.samples().unwrap()));
    }

    #[test]
    fn web_bank_streams_music_through_a_bounded_buffer() {
        use crate::{bank::Bank, tests::test_wave};
        use amper_client_core::DataPath;

        let bank = DataPath::from_bytes(
            "bank.json",
            br#"{
            "theme":{"files":["theme.wav"],"bus":"music"},
            "other":{"files":["other.wav"],"bus":"music"}
        }"#
            .as_slice(),
            0,
        );
        let bytes = test_wave(48_000 * 180);
        let bank = Bank::load(
            &bank,
            Some(|_: &std::path::Path| Ok(bytes.clone().into())),
            true,
            counter(),
            &Buses::default(),
            false,
        )
        .unwrap();
        for cue in bank.sounds.values() {
            assert!(matches!(&cue.media[0], Media::WebStream(stream, _) if stream.shares(&bytes)));
        }

        let mut output = Output::<Render>::new(0, &[1.0; MAX_BUSES], &Buses::default()).unwrap();
        output
            .start_music(0, &bank.sounds["theme"].media[0], 1.0, 0.0)
            .unwrap();
        assert!((render(&mut output)[255] - 0.25).abs() < 1e-5);
        // Playback has at most 16,384 stereo frames ready without a game-thread refill.
        let buffered = (0..=128)
            .flat_map(|_| render(&mut output))
            .filter(|&sample| sample != 0.0)
            .count();
        assert!((31_000..=32_768).contains(&buffered), "{buffered}");
        assert!(render(&mut output).into_iter().all(|frame| frame == 0.0));
        assert_eq!(output.refill_music([true, false]), [false, false]);
        // It fades back in over 256 frames.
        render(&mut output);
        render(&mut output);
        assert!((render(&mut output)[255] - 0.25).abs() < 1e-5);
    }

    /// An output playing a three-minute constant 0.25 as browser streamed music.
    fn streaming_output() -> Output<Render> {
        use crate::{bank::Bank, tests::test_wave};
        use amper_client_core::DataPath;

        let bank = DataPath::from_bytes(
            "bank.json",
            br#"{"theme":{"files":["theme.wav"],"bus":"music"}}"#.as_slice(),
            0,
        );
        let bytes = test_wave(48_000 * 180);
        let bank = Bank::load(
            &bank,
            Some(|_: &std::path::Path| Ok(bytes.clone().into())),
            true,
            counter(),
            &Buses::default(),
            false,
        )
        .unwrap();
        let mut output = Output::<Render>::new(0, &[1.0; MAX_BUSES], &Buses::default()).unwrap();
        output
            .start_music(0, &bank.sounds["theme"].media[0], 1.0, 0.0)
            .unwrap();
        output
    }

    #[test]
    fn timer_ticks_keep_streamed_music_playing_without_any_frame() {
        // 100 ms is the visible tab's timer; a hidden tab's timers run about once a second. One block is 128
        // frames, so a second is 375 blocks. No frame runs: nothing calls `refill_music`.
        for blocks_per_tick in [37, 375] {
            let mut output = streaming_output();
            let feed = Arc::clone(&output.web_music);
            render(&mut output);
            // The tab was visible when the track started, so the first tick came within 100 ms.
            for block in 1..37 {
                assert!(
                    render(&mut output).iter().all(|sample| *sample == 0.25),
                    "{block}"
                );
            }
            for block in 37..375 * 5 {
                if block % blocks_per_tick == 0 || block == 37 {
                    feed.lock().unwrap().refill();
                }
                let frames = render(&mut output);
                assert!(
                    frames.iter().all(|sample| (sample - 0.25).abs() < 1e-5),
                    "a tick every {blocks_per_tick} blocks left block {block} short"
                );
            }
        }
    }

    #[test]
    fn starved_streamed_music_fades_out_and_back_in() {
        let mut output = streaming_output();
        render(&mut output);
        // Never fed: the 16,384 frames decoded at the start run out.
        let mut left = Vec::new();
        for _ in 0..140 {
            left.extend(render(&mut output).into_iter().step_by(2));
        }
        assert_eq!(left.first(), Some(&0.25));
        assert_eq!(left.last(), Some(&0.0));
        output.music_feed().refill();
        for _ in 0..4 {
            left.extend(render(&mut output).into_iter().step_by(2));
        }
        assert!((left.last().unwrap() - 0.25).abs() < 1e-5);
        // Full level to silence and back, with no step larger than the 256-frame fade's.
        let largest = left
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0, f32::max);
        assert!(largest <= 0.25 / 256.0 + 1e-6, "{largest}");
    }

    #[test]
    fn narration_and_alerts_gain_changes_reach_cues_already_playing() {
        let mut output = Output::<Render>::new(2, &[1.0; MAX_BUSES], &Buses::default()).unwrap();
        let mut audio = Audio::with_capacity(2);
        let narration = audio
            .register_bus(crate::BusSpec::new("narration"))
            .unwrap();
        let alerts = audio.register_bus(crate::BusSpec::new("alerts")).unwrap();
        output
            .add_buses(2, &audio.buses.0[Bus::NAMES.len()..])
            .unwrap();
        let start = |output: &mut Output<Render>, audio: &mut Audio, bus, level| {
            let handle = audio
                .play(SoundId(0), Emit::Ui, &PlayParams::default())
                .unwrap();
            let mix = Mix {
                gain: 1.0,
                pan: 0.0,
            };
            let clip = constant_clip(level);
            let (looped, spatial, rate) = (true, false, 1.0);
            output.start(
                bus,
                handle,
                Sample {
                    route: None,
                    clip,
                    rate,
                    looped,
                    spatial,
                    mix,
                },
            );
        };
        start(&mut output, &mut audio, narration, 0.1);
        start(&mut output, &mut audio, alerts, 0.2);
        let level = |output: &mut Output<Render>| {
            render(output);
            render(output)[255]
        };
        assert!((level(&mut output) - 0.3).abs() < 1e-5);
        // Neither track sits under SFX.
        output.set_volume(Bus::Sfx, 0.0);
        assert!((level(&mut output) - 0.3).abs() < 1e-5);
        output.set_volume(narration, 0.0);
        assert!((level(&mut output) - 0.2).abs() < 1e-5);
        output.set_volume(alerts, 0.5);
        assert!((level(&mut output) - 0.1).abs() < 1e-5);
    }

    #[test]
    fn output_opens_with_the_current_master_and_child_cutoffs() {
        let mut audio = Audio::with_capacity(1);
        let child = audio
            .register_bus(crate::BusSpec::new("radio").low_pass_hz(8000.))
            .unwrap();
        let master = crate::BusId::from(Bus::Master);
        audio.snapshot(
            &[master, child].map(|bus| crate::BusMix {
                bus,
                gain: 1.,
                low_pass_hz: 2000.,
            }),
            1.,
        );
        crate::mix_tests::frame(&mut audio, 0.5);
        audio.enable_output().unwrap();
        let output = audio.output.as_ref().unwrap();
        for (bus, expected) in [(master, 13000.), (child, 5000.)] {
            assert_eq!(
                f32::from_bits(
                    output.cutoffs[bus.index()].load(std::sync::atomic::Ordering::Relaxed)
                ),
                expected
            );
        }
    }

    #[test]
    fn low_pass_softens_the_attack_and_bypass_restores_samples() {
        let mut output = Output::<Render>::new(0, &[1.; MAX_BUSES], &Buses::default()).unwrap();
        output.set_cutoff(Bus::Music.into(), 20.);
        output
            .start_music(0, &Media::Samples(constant_clip(0.2)), 1., 0.)
            .unwrap();
        let attack = render(&mut output)[255];
        assert!(attack > 0. && attack < 0.12, "{attack}");
        output.set_cutoff(Bus::Music.into(), 24000.);
        assert!((render(&mut output)[255] - 0.2).abs() < 1e-5);
    }
    #[test]
    fn rendered_music_mixes_both_tracks_through_the_overlap() {
        let mut output = Output::<Render>::new(0, &[1.0; MAX_BUSES], &Buses::default()).unwrap();
        let a = Media::Samples(constant_clip(0.2));
        let b = Media::Samples(constant_clip(0.4));
        output.start_music(0, &a, 1.0, 0.0).unwrap();
        assert!((render(&mut output)[255] - 0.2).abs() < 1e-5);
        let duration = 512.0 / 48_000.0;
        output.start_music(1, &b, 1.0, duration).unwrap();
        output.fade_music(0, duration);
        render(&mut output);
        assert!((render(&mut output)[255] - 0.3).abs() < 0.001);
        render(&mut output);
        render(&mut output);
        assert!((render(&mut output)[255] - 0.4).abs() < 1e-5);
    }

    #[test]
    fn kira_routes_reusable_slots_without_allocating_or_stopping_muted_loops() {
        let mut output = Output::<Render>::new(64, &[1.0; MAX_BUSES], &Buses::default()).unwrap();
        let mut audio = Audio::with_capacity(64);
        let clip = constant_clip(0.01);
        for id in 0..64 {
            let handle = audio
                .play(SoundId(id), Emit::Ui, &PlayParams::default())
                .unwrap();
            output.start(
                Bus::Sfx,
                handle,
                Sample {
                    route: None,
                    clip: clip.clone(),
                    rate: 1.0,
                    looped: true,
                    spatial: true,
                    mix: Mix {
                        gain: 0.5,
                        pan: 1.0,
                    },
                },
            );
        }
        let frames = render(&mut output);
        assert_eq!(frames[254], 0.0);
        assert!((frames[255] - 64.0 * 0.01 * 0.5 * std::f32::consts::SQRT_2).abs() < 1e-5);
        let count = allocations(|| {
            for _ in 0..8 {
                std::hint::black_box(render(&mut output));
            }
        });
        assert_eq!(count, 0);

        output.set_volume(Bus::Sfx, 0.5);
        render(&mut output);
        let frames = render(&mut output);
        assert!((frames[255] - 0.22627417).abs() < 1e-5);
        output.set_volume(Bus::Master, 0.0);
        render(&mut output);
        render(&mut output);
        assert!(render(&mut output).into_iter().all(|sample| sample == 0.0));
        output.set_volume(Bus::Master, 1.0);
        render(&mut output);
        assert!(render(&mut output)[255] > 0.2);
    }
}
