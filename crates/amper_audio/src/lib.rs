//! Buses, sound banks, music and bounded spatial voice playback.
//!
//! [`Audio`] plays named sounds from loaded banks on built-in and game-registered buses, with a voice
//! limit per bus and priority-based stealing. A presenter asks for a sound at a UI point, a
//! world position or a rig, and the mixer resolves distance, attenuation, ducking and fades.
//! Footstep cues can be driven from animation's contact events.
//!
//! # Main types
//!
//! - [`Audio`]: loaded banks, voices, music and bus volumes.
//! - [`SoundId`]: a sound resolved by name from a bank.
//! - [`BusId`], [`BusSpec`] and [`BusVolumes`]: the mix tree and its five user-facing sliders.
//! - [`Emit`]: where a voice is heard: UI, a world point, or a rig.
//! - [`PlayParams`]: volume, pitch and a seed for variation.
//! - [`VoiceHandle`]: a live voice; [`Audio::stop`] fades it out.
//! - [`Listener`], [`Attenuation`] and [`Mix`]: spatial placement and blending.
//! - [`AudioStats`]: steals, rejections and decode errors for diagnostics.
//! - [`MusicLayer`]: a crossfading music track.
//!
//! # Features
//!
//! This crate has no Cargo features. The native mixer uses Kira through `cpal`; the browser
//! build uses Web Audio.
//!
//! # Platform notes
//!
//! A browser page may only start audio after a user gesture: call [`Audio::unlock`] from a
//! click or key press. Before unlock, one-shots are skipped and loops and music wait. Voice
//! limits are lower on `wasm32` by default.
//!
//! # Example
//!
//! Setting the mixer up before any bank is loaded:
//!
//! ```
//! use amper_audio::{Audio, Bus, BusVolumes};
//!
//! let mut audio = Audio::with_capacity(32);
//! audio.set_bus_volumes(BusVolumes {
//!     master: 0.8,
//!     ..BusVolumes::default()
//! });
//! assert_eq!(audio.bus_volume(Bus::Sfx), 1.0);
//! ```
#![allow(clippy::disallowed_methods)]

mod bank;
#[cfg(not(target_arch = "wasm32"))]
mod device;
mod routing;
pub use routing::{BusMix, Occlusion, Steal};
mod fx;
mod held;
mod layout;
mod mixer;
mod opus;
pub use fx::{Effect, Insert, Tuning};
pub use kira::Frame as StereoFrame;
pub use layout::{BusLayout, BusRenderer, Room, Strip};
mod output;
mod score;
pub use score::Boundary;
mod spatial;
#[cfg(not(target_arch = "wasm32"))]
mod stream;
#[cfg(any(target_arch = "wasm32", test))]
mod web_music;

mod meter;
pub use meter::{Levels, measure_clip};

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use amper_client_core::{
    AnimEvent, DataPath, Error, FrameTime, Handle, IdMap, Observer, Pool, RigId, Sockets,
    glam::Vec3,
};
use serde::Deserialize;

pub use bank::ClipBytes;
use bank::{Bank, Class, Cue, DuckRule, Media, lerp, nonnegative, progress};
use mixer::{STEAL_FADE, Sample};
use output::Output;
use spatial::level;
pub use spatial::{Attenuation, AudioArea, DistanceModel, Listener, Mix};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
/// Cue index resolved by [`Audio::sound`] in this mixer.
pub struct SoundId(
    /// Zero-based slot in the mixer's sound table.
    pub u32,
);
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
/// Game-defined material used to choose a footstep cue.
pub struct SurfaceId(
    /// Material code supplied by the surface lookup.
    pub u32,
);

/// Where a voice is heard: attached to the UI, fixed at a world point, or following a rig's
/// current position. A rig voice resolves its position after animation each frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Emit {
    /// Play centered without distance attenuation.
    Ui,
    /// Pan and attenuate from a fixed position.
    World(
        /// World coordinates in metres.
        Vec3,
    ),
    /// Follow the animated root, falling silent while unresolved.
    Rig(
        /// Rig whose root supplies the source position.
        RigId,
    ),
}

/// Per-play volume and pitch multipliers, plus a seed that selects a variation from the
/// bank's cue. The defaults play the sound unmodified.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayParams {
    /// Linear gain clamped to 0–1, with nonfinite values silenced.
    pub volume: f32,
    /// Positive multiplier applied to bank pitch, capped at 16 before Doppler adjustment.
    /// Nonfinite or nonpositive values leave bank pitch unchanged.
    pub pitch: f32,
    /// Seed mixed with the sound ID to choose file, gain and pitch.
    pub seed: u32,
}

impl Default for PlayParams {
    fn default() -> Self {
        Self {
            volume: 1.0,
            pitch: 1.0,
            seed: 0,
        }
    }
}

/// Built-in buses. Each child routes to Master. Register game buses with Audio::register_bus.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Bus {
    /// Final output shared by all buses.
    Master,
    /// Background tracks and music crossfades.
    Music,
    /// Gameplay sound effects.
    Sfx,
    /// Interface feedback sounds.
    Ui,
    /// Speech and dialogue.
    Voice,
}

impl Bus {
    const NAMES: [&'static str; 5] = ["master", "music", "sfx", "ui", "voice"];

    const fn index(self) -> usize {
        self as usize
    }
}

const MAX_BUSES: usize = 64;

/// A mixer bus handle. Registered handles belong to the [`Audio`] that issued them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BusId(u16);

impl From<Bus> for BusId {
    fn from(bus: Bus) -> Self {
        Self(bus as u16)
    }
}

impl BusId {
    const MASTER: Self = Self(Bus::Master as u16);

    fn index(self) -> usize {
        usize::from(self.0)
    }
}

/// Initial settings for a game-registered bus.
#[derive(Clone, Debug)]
pub struct BusSpec {
    /// Unique name used by bank declarations and [`Audio::bus`].
    pub name: String,
    /// Defaults to Master.
    pub parent: Option<BusId>,
    /// Defaults to the voice pool's capacity.
    pub voice_limit: Option<usize>,
    /// Linear base gain, multiplied by the slider and ducking.
    pub gain: f32,
    /// Initial slider position, from zero to one.
    pub volume: f32,
    /// Initial cutoff in Hz. None bypasses filtering.
    pub low_pass_hz: Option<f32>,
}

impl BusSpec {
    fn validate(&self) -> Result<(), Error> {
        if self.name.is_empty() || !nonnegative(self.gain) {
            return Err(format!("invalid name or gain for audio bus {:?}", self.name).into());
        }
        if !(0.0..=1.0).contains(&self.volume)
            || self
                .low_pass_hz
                .is_some_and(|hz| !(20.0..=24000.0).contains(&hz))
        {
            return Err(format!("invalid volume or cutoff for audio bus {:?}", self.name).into());
        }
        Ok(())
    }

    /// Starts a bus at a gain of 1 with implicit master routing and no explicit voice limit.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            parent: None,
            voice_limit: None,
            gain: 1.0,
            volume: 1.0,
            low_pass_hz: None,
        }
    }

    pub fn parent(mut self, parent: impl Into<BusId>) -> Self {
        self.parent = Some(parent.into());
        self
    }

    pub fn voice_limit(mut self, limit: usize) -> Self {
        self.voice_limit = Some(limit);
        self
    }

    pub fn volume(mut self, volume: f32) -> Self {
        self.volume = volume;
        self
    }

    pub fn low_pass_hz(mut self, hz: f32) -> Self {
        self.low_pass_hz = Some(hz);
        self
    }

    pub fn gain(mut self, gain: f32) -> Self {
        self.gain = gain;
        self
    }
}

#[derive(Clone)]
struct RegisteredBus {
    spec: BusSpec,
    // Closest parent first, ending at Master. The mask includes this bus too.
    ancestors: Vec<BusId>,
    family: u64,
}

impl RegisteredBus {
    fn includes(&self, bus: BusId) -> bool {
        self.family & (1 << bus.index()) != 0
    }
}

#[derive(Clone)]
struct Buses(Vec<RegisteredBus>);

impl Default for Buses {
    fn default() -> Self {
        let mut buses = Self(vec![RegisteredBus {
            spec: BusSpec::new(Bus::NAMES[0]),
            ancestors: Vec::new(),
            family: 1,
        }]);
        for &name in &Bus::NAMES[1..] {
            buses.push(BusSpec::new(name)).expect("built-in bus");
        }
        buses
    }
}

impl Buses {
    #[cfg(not(target_arch = "wasm32"))]
    fn routing(&self) -> impl Iterator<Item = (Option<BusId>, Option<f32>)> + '_ {
        self.0.iter().map(|b| (b.spec.parent, b.spec.low_pass_hz))
    }

    fn find(&self, name: &str) -> Option<BusId> {
        self.0
            .iter()
            .position(|bus| bus.spec.name == name)
            .map(|i| BusId(i as u16))
    }

    fn entry(&self, mut spec: BusSpec) -> Result<RegisteredBus, Error> {
        if self.find(&spec.name).is_some() {
            return Err(format!("duplicate audio bus {:?}", spec.name).into());
        }
        spec.validate()?;
        if self.0.len() >= MAX_BUSES {
            return Err(format!("audio bus limit of {MAX_BUSES} reached").into());
        }
        let parent = *spec.parent.get_or_insert(BusId::MASTER);
        let entry = self
            .0
            .get(parent.index())
            .ok_or_else(|| format!("unknown parent {parent:?} for audio bus {:?}", spec.name))?;
        let mut ancestors = Vec::with_capacity(entry.ancestors.len() + 1);
        ancestors.push(parent);
        ancestors.extend_from_slice(&entry.ancestors);
        Ok(RegisteredBus {
            spec,
            ancestors,
            family: entry.family | (1 << self.0.len()),
        })
    }

    fn push(&mut self, spec: BusSpec) -> Result<(), Error> {
        self.0.push(self.entry(spec)?);
        Ok(())
    }
}

/// The shell's five user-facing linear volume sliders.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BusVolumes {
    /// Overall output slider from 0 (silent) to 1 (unchanged).
    pub master: f32,
    /// Music slider from 0 to 1 before master gain.
    pub music: f32,
    /// Effects slider from 0 to 1 before master gain.
    pub sfx: f32,
    /// Interface slider from 0 to 1 before master gain.
    pub ui: f32,
    /// Dialogue slider from 0 to 1 before master gain.
    pub voice: f32,
}

impl Default for BusVolumes {
    fn default() -> Self {
        Self {
            master: 1.0,
            music: 1.0,
            sfx: 1.0,
            ui: 1.0,
            voice: 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
/// Cumulative playback and recording diagnostics for one [`Audio`] instance.
pub struct AudioStats {
    /// Voices displaced to admit another cue.
    pub stolen: u64,
    /// Failed admissions through `play`, `play_loop` and `play_one_shot`, plus music requests rejected for missing media.
    /// Failures through `play_at` and `play_window` are excluded.
    pub rejected: u64,
    /// Failures reported by the audio backend.
    pub backend_errors: u64,
    /// Calls omitted because the recording buffer was full.
    pub unrecorded_calls: u64,
    /// One-shots skipped while waiting for browser audio to unlock.
    pub expired_before_unlock: u64,
    /// One-shots cut short or skipped because the output stopped running after it had started: the browser
    /// suspended or interrupted the audio context, or a computer lost its sound device.
    pub dropped_while_suspended: u64,
    /// Deferred clips that failed to decode and left their cues silent, each logged once.
    pub decode_errors: u64,
    /// Cues from [`Audio::load_bank_on_demand`] that were played before [`Audio::prepare`] had them ready, so the
    /// play decoded them in its frame.
    pub decoded_late: u64,
}

/// Playback state owned by [`Audio`] and addressed through a [`VoiceHandle`].
pub struct Voice {
    handle: VoiceHandle,
    sound: SoundId,
    bus: BusId,
    class: Class,
    priority: i32,
    order: u64,
    at: Emit,
    resolved: Option<Vec3>,
    /// A rig cue no update has placed yet. Its position comes from the sockets, which only an update has.
    unplaced: bool,
    /// Trigger the class event at sample start if play deferred it.
    duck_on_start: bool,
    /// An unplaced cue that was there when a frame began.
    waited: bool,
    model: DistanceModel,
    doppler: bool,
    previous: Option<f32>,
    route: Option<spatial::Route>,
    base_rate: f32,
    source_gain: f32,
    rate: f32,
    curve: Attenuation,
    mix: Mix,
    ends_at: Option<f64>,
    pending: Option<Sample>,
}

impl Voice {
    fn start_pending(&self, output: &mut Output, sample: Sample, rules: &mut [DuckRule], now: f64) {
        output.start(self.bus, self.handle, sample);
        if self.duck_on_start {
            for rule in rules {
                rule.trigger(self.class.event(), now);
            }
        }
    }
}

/// A playing voice. It goes stale when the sound ends or is stolen; [`Audio::voice_mix`]
/// and [`Audio::stop`] ignore a stale handle.
pub type VoiceHandle = Handle<Voice>;

/// A cue excerpt in seconds. A zero duration runs to the end of the sample.
#[derive(Clone, Debug, Default)]
pub struct CueWindow {
    pub offset: f32,
    pub duration: f32,
    pub fade_in: f32,
    /// Length of the fade that ends with the excerpt, or with the sample when `duration` is zero.
    pub fade_out: f32,
    /// Additional linear fades, multiplied together at each sample.
    pub fades: Vec<CueFade>,
}

/// A fade applied to a cue excerpt, such as an enclosing cinematic dissolve.
#[derive(Clone, Debug)]
pub struct CueFade {
    /// Seconds relative to the excerpt. Negative when already in progress.
    pub start: f32,
    /// Fade length in seconds.
    pub duration: f32,
    /// True when the gain rises from 0 to 1, false when it falls.
    pub incoming: bool,
}
impl CueWindow {
    /// The combined gain of every fade `elapsed` seconds into the excerpt. With a zero duration
    /// the end depends on the sample, so this leaves `fade_out` to the mixer.
    pub fn gain_at(&self, elapsed: f32) -> f32 {
        let left = if self.duration > 0. {
            self.duration - elapsed
        } else {
            f32::INFINITY
        };
        self.gain(elapsed, left)
    }

    fn faded(&self) -> bool {
        self.fade_in > 0. || self.fade_out > 0. || !self.fades.is_empty()
    }

    /// The gain `elapsed` seconds into the excerpt, `left` seconds before its end.
    fn gain(&self, elapsed: f32, left: f32) -> f32 {
        if elapsed < 0. || left <= 0. {
            return 0.;
        }
        let mut gain = 1.;
        if elapsed < self.fade_in {
            gain *= elapsed / self.fade_in;
        }
        if left < self.fade_out {
            gain *= left / self.fade_out;
        }
        for fade in &self.fades {
            let u = ((elapsed - fade.start) / fade.duration).clamp(0., 1.);
            gain *= if fade.incoming { u } else { 1. - u };
        }
        gain
    }
}

/// A stopped voice whose fade the mixer is still playing. Its pool slot is the mixer's slot, so the slot stays out
/// of the pool until the fade is over.
struct Fading {
    handle: VoiceHandle,
    bus: BusId,
    /// Frame-clock time after which the slot is released even without the mixer's report.
    until: f64,
}

/// How long a one-shot that is playing waits for another device when its own is gone, in seconds.
const DEVICE_GRACE: f64 = 1.0;

/// How long past its fade a stopped voice may keep its slot when the mixer has not reported the fade finished,
/// which happens while the device or the browser context is not running.
const FADE_GRACE: f64 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq)]
/// Playback or gain change reported to [`Audio::observer`].
pub enum AudioCall {
    /// A cue request and its outcome.
    Play(
        /// Requested cue.
        SoundId,
        /// Source placement.
        Emit,
        /// Per-play overrides.
        PlayParams,
        /// Assigned voice, or `None` if rejected. Playback may still be pending.
        Option<VoiceHandle>,
    ),
    /// A voice stop request.
    Stop(
        /// Voice to release.
        VoiceHandle,
        /// Requested fade in seconds. Playback treats negative or nonfinite values as zero.
        f32,
    ),
    /// Request to change the background track, recorded before validation.
    Music(
        /// Requested track, or `None` for silence.
        Option<SoundId>,
        /// Requested crossfade in seconds. Playback treats negative or nonfinite values as zero.
        f32,
    ),
    /// Change to the final output level.
    MasterVolume(
        /// Applied linear master gain.
        f32,
    ),
    /// Change to an individual bus level.
    BusVolume(
        /// Affected mixer bus.
        BusId,
        /// Applied linear gain.
        f32,
    ),
    /// A voice displaced by a new request.
    Stolen(
        /// Evicted voice.
        VoiceHandle,
        /// Cue that lost the voice.
        SoundId,
    ),
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// One side of a music crossfade at the current mixer time.
pub struct MusicLayer {
    /// Track playing on this layer.
    pub sound: SoundId,
    /// Fade gain before the music bus and ducking.
    pub gain: f32,
}

#[derive(Clone, Copy)]
struct MusicTrack {
    sound: SoundId,
    from: f32,
    to: f32,
    start: f64,
    duration: f32,
}

impl MusicTrack {
    fn gain(self, now: f64) -> f32 {
        lerp(
            self.from,
            self.to,
            progress(now - self.start, self.duration),
        )
    }
}

type FootstepCue = dyn Fn(RigId, u8, f32, SurfaceId) -> Option<(SoundId, PlayParams)>;

/// Where a pending decode gets its clips: a thread's results, or in the browser the clips themselves.
#[cfg(not(target_arch = "wasm32"))]
type DecodeSource = std::sync::mpsc::Receiver<Vec<Result<Media, String>>>;
#[cfg(target_arch = "wasm32")]
type DecodeSource = Vec<bank::ClipJob>;

/// A bank from [Audio::load_bank_deferred], or cues from [Audio::prepare], whose clips are still decoding: natively on a thread, in the browser
/// between frames ([Audio::begin_frame]) and, for a cue played before its turn, at once.
struct Decoding {
    path: DataPath,
    /// The bank's cues: their sound and their clips' jobs.
    cues: Vec<(SoundId, Vec<usize>)>,
    /// Which failed clips were already logged, so that cues sharing one do not warn once each.
    logged: Vec<bool>,
    #[cfg(not(target_arch = "wasm32"))]
    done: DecodeSource,
    #[cfg(target_arch = "wasm32")]
    jobs: Vec<Option<bank::ClipJob>>,
    /// The next job [Audio::begin_frame]'s decode pass starts at: earlier jobs are decoded or skipped for good.
    #[cfg(target_arch = "wasm32")]
    next_job: usize,
    /// How many pending variant references still use each job: a cue that lists the same file twice contributes
    /// two. Zero releases the job's bytes and decoded result.
    #[cfg(target_arch = "wasm32")]
    live: Vec<u32>,
    #[cfg(target_arch = "wasm32")]
    decoded: Vec<Option<Result<Media, String>>>,
    #[cfg(target_arch = "wasm32")]
    decoders: bank::Decoders,
    /// The job whose clip the last decode pass left part way.
    #[cfg(target_arch = "wasm32")]
    partial: Option<(usize, bank::PartialClip)>,
}

#[cfg(target_arch = "wasm32")]
impl Decoding {
    /// Attaches every ready cue and returns whether none is left. Each attached cue releases its claim on its jobs.
    fn attach_finished(&mut self, sounds: &mut IdMap<String, Cue>, errors: &mut u64) -> bool {
        let mut cue = 0;
        while cue < self.cues.len() {
            let done = {
                let (sound, jobs) = &self.cues[cue];
                attach(
                    sounds,
                    &self.path,
                    *sound,
                    jobs,
                    &self.decoded,
                    &mut self.logged,
                    errors,
                )
            };
            if done {
                let (_, jobs) = self.cues.swap_remove(cue);
                self.release(&jobs);
            } else {
                cue += 1;
            }
        }
        self.cues.is_empty()
    }

    /// Decodes a job's clip, going on where an earlier pass left it, until it is done or `pause` says so. Returns
    /// whether it is done. A job that is already decoded is done.
    fn decode_job(
        &mut self,
        job: usize,
        pause: &dyn Fn() -> bool,
        decoded_bytes: &Arc<AtomicUsize>,
    ) -> bool {
        let clip = match self.partial.take_if(|(part, _)| *part == job) {
            Some((_, clip)) => Ok(clip),
            None => {
                let Some(clip) = self.jobs[job].take() else {
                    return true;
                };
                bank::PartialClip::start(clip, &mut self.decoders)
            }
        };
        match clip.map(|clip| clip.run(pause, &mut self.decoders, decoded_bytes)) {
            Ok(Err(clip)) => {
                self.partial = Some((job, clip));
                false
            }
            Ok(Ok(media)) | Err(media) => {
                self.decoded[job] = Some(media);
                true
            }
        }
    }

    /// Drops one cue's claim on its jobs; the last claim releases the job's bytes and decoded result.
    fn release(&mut self, jobs: &[usize]) {
        for &job in jobs {
            self.live[job] -= 1;
            if self.live[job] == 0 {
                self.partial.take_if(|(paused, _)| *paused == job);
                self.jobs[job] = None;
                self.decoded[job] = None;
            }
        }
    }
}

/// Lets a test hold a native decode worker where it started, release it, and see it finish: the worker signals
/// `started`, waits for a `release`, and signals `finished` after sending its results.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) struct DecodeGate {
    pub started: std::sync::mpsc::Sender<()>,
    pub release: std::sync::mpsc::Receiver<()>,
    pub finished: std::sync::mpsc::Sender<()>,
}

/// Browser decoding between frames stops once this many milliseconds of the frame have gone to it, part way through a
/// long clip if need be (at least one packet, or one block of a clip being made compact, per frame), so frames stay
/// fast; a cue played before its turn still decodes its own clips at once.
#[cfg(target_arch = "wasm32")]
const DECODE_BUDGET_MS: f64 = 3.0;

/// Seconds between requests to resume a browser context that stopped after it had run.
#[cfg(target_arch = "wasm32")]
const RESUME_RETRY: f64 = 1.0;

/// An audio device being opened on its own thread, from [`Audio::open_output`].
#[cfg(not(target_arch = "wasm32"))]
pub struct OpeningOutput {
    capacity: usize,
    applied: [f32; MAX_BUSES],
    routing: Vec<(Option<BusId>, Option<f32>)>,
    ready: std::sync::mpsc::Receiver<Result<Box<Output>, Error>>,
    #[cfg(test)]
    worker: std::thread::JoinHandle<()>,
}

/// The audio runtime: loaded banks, the voice pool, the music track and bus volumes. Start
/// the output with [`Audio::enable_output`] (or [`Audio::null`] for a headless run), load a
/// bank, then play sounds by [`SoundId`] each frame.
pub struct Audio {
    sounds: IdMap<String, Cue>,
    decoding: Vec<Decoding>,
    held: Vec<held::Held>,
    prepared_budget: Option<usize>,
    compact: bool,
    voices: Pool<Voice>,
    /// Stopped voices still fading out, at most one per pool slot.
    fading: Vec<Fading>,
    capacity: usize,
    buses: Buses,
    stealing: [Option<Steal>; MAX_BUSES],
    transition: Option<Box<routing::Transition>>,
    space: spatial::Space,
    layout: Option<BusLayout>,
    layout_gain: [f32; MAX_BUSES],
    occlusion: Option<Box<Occlusion>>,
    limits: [usize; MAX_BUSES],
    volumes: [f32; MAX_BUSES],
    applied: [f32; MAX_BUSES],
    ducking: Vec<DuckRule>,
    muted: bool,
    /// The host has the app in the background: the master bus is silent, and clearing this
    /// restores the volumes the sliders and [`Audio::set_muted`] ask for.
    suspended: bool,
    listener: Listener,
    footstep_surface: Option<Box<dyn Fn(Vec3) -> SurfaceId>>,
    footstep_cue: Option<Box<FootstepCue>>,
    now: f64,
    order: u64,
    /// The last [FrameTime::index] whose deferred decode pass ran; the client calls [Audio::begin_frame] twice per
    /// frame, once directly and once through [Audio::update_spatial].
    last_decode_frame: Option<u64>,
    music: [Option<MusicTrack>; 2],
    current_music: Option<usize>,
    score: score::Score,
    /// Frame-clock time at which the one-shots that wait for another device are stopped. Infinite when none do.
    cut_at: f64,
    wants_output: bool,
    /// Whether the output is running now, read every frame. It stands still while there is no sound device. The
    /// browser's context starts suspended and can stop again at any time.
    ready: bool,
    /// Whether the output has ever run: tells a context that stopped from one still waiting for its gesture.
    unlocked: bool,
    /// One-shots are in the mixer for a device that is still being opened for the first time.
    #[cfg(not(target_arch = "wasm32"))]
    early: bool,
    /// Frame-clock time before which a stopped context is not asked to resume again.
    #[cfg(target_arch = "wasm32")]
    resume_after: f64,
    output: Option<Box<Output>>,
    pending_music: Option<(SoundId, f32)>,
    #[cfg(all(test, not(target_arch = "wasm32")))]
    decode_gate: Option<DecodeGate>,
    /// Bytes of decoded PCM allocated for this `Audio`, including clips still decoding or held by old voices.
    decoded_bytes: Arc<AtomicUsize>,
    stats: AudioStats,
    calls: Vec<AudioCall>,
    call_limit: usize,
    /// Receives mixer calls even when the recording buffer is full.
    pub observer: Observer<AudioCall>,
}

impl Default for Audio {
    fn default() -> Self {
        Self::with_capacity(if cfg!(target_arch = "wasm32") { 32 } else { 64 })
    }
}

impl Audio {
    /// Creates a headless mixer. The shell can call [Self::enable_output] before loading banks.
    pub fn with_capacity(voices: usize) -> Self {
        amper_client_core::heap_scope!(Audio);
        Self::null(voices, 0)
    }

    /// Creates a headless mixer with room for `recorded_calls` calls between drains.
    /// Overflow is counted in [AudioStats::unrecorded_calls].
    pub fn null(voices: usize, recorded_calls: usize) -> Self {
        Self {
            sounds: IdMap::new(),
            decoding: Vec::new(),
            held: Vec::new(),
            prepared_budget: None,
            compact: false,
            voices: Pool::with_capacity(voices),
            fading: Vec::with_capacity(voices),
            capacity: voices,
            buses: Buses::default(),
            stealing: [None; MAX_BUSES],
            transition: None,
            space: Default::default(),
            layout: None,
            layout_gain: [1.; MAX_BUSES],
            occlusion: None,
            limits: [voices; MAX_BUSES],
            volumes: [1.0; MAX_BUSES],
            applied: [1.0; MAX_BUSES],
            ducking: Vec::new(),
            muted: false,
            suspended: false,
            listener: Vec3::ZERO.into(),
            footstep_surface: None,
            footstep_cue: None,
            now: 0.0,
            order: 0,
            last_decode_frame: None,
            music: [None; 2],
            current_music: None,
            score: Default::default(),
            cut_at: f64::INFINITY,
            wants_output: false,
            ready: false,
            unlocked: false,
            #[cfg(not(target_arch = "wasm32"))]
            early: false,
            #[cfg(target_arch = "wasm32")]
            resume_after: 0.0,
            output: None,
            pending_music: None,
            #[cfg(all(test, not(target_arch = "wasm32")))]
            decode_gate: None,
            decoded_bytes: Arc::new(AtomicUsize::new(0)),
            stats: AudioStats::default(),
            calls: Vec::with_capacity(recorded_calls),
            call_limit: recorded_calls,
            observer: Observer::default(),
        }
    }

    fn create_output(&mut self) -> Result<(), Error> {
        let output = Box::new(Output::new(self.capacity, &self.applied, &self.buses)?);
        self.install_output(output)
    }

    fn install_output(&mut self, output: Box<Output>) -> Result<(), Error> {
        // Browser unlock can happen midway through a snapshot, before the next frame.
        if let Some(transition) = &self.transition {
            for i in 0..self.buses.0.len() {
                output.set_cutoff(BusId(i as u16), transition.sample(i, self.now).hz);
            }
        }
        if let Some(layout) = &self.layout {
            output.ports.install(layout.prepare()?);
        }
        self.output = Some(output);
        Ok(())
    }

    /// Enables native device output or prepares browser output for [Self::unlock].
    /// Call during initialization, before loading banks or playing cues.
    /// Without a sound device it succeeds too, and sound begins once there is one; see
    /// `Audio::has_output`.
    /// Does not wait for the device, which the system can take seconds to hand out. What is
    /// played meanwhile sounds once it is open. If it does not open, one-shots are dropped,
    /// and loops and music wait for another device.
    pub fn enable_output(&mut self) -> Result<(), Error> {
        amper_client_core::heap_scope!(Audio);
        if self.wants_output {
            return Ok(());
        }
        if !self.sounds.is_empty() || !self.voices.is_empty() || self.current_music.is_some() {
            return Err("enable audio output before loading banks or playing cues".into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.create_output()?;
            self.output_enabled();
        }
        self.wants_output = true;
        Ok(())
    }

    /// [`Self::enable_output`], with a call on the thread that opens the device, before it looks
    /// for one. For what the system must know first, such as the audio session of an iPhone.
    ///
    /// # Errors
    /// Fails as [`Self::enable_output`] does.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn enable_output_after(
        &mut self,
        prepare: impl FnOnce() + Send + 'static,
    ) -> Result<(), Error> {
        amper_client_core::heap_scope!(Audio);
        if self.wants_output {
            return Ok(());
        }
        if !self.sounds.is_empty() || !self.voices.is_empty() || self.current_music.is_some() {
            return Err("enable audio output before loading banks or playing cues".into());
        }
        let output = Output::prepared(self.capacity, &self.applied, &self.buses, prepare)?;
        self.install_output(Box::new(output))?;
        self.output_enabled();
        Ok(())
    }

    /// Starts opening the output [`Self::enable_output`] would open, on a thread of its own. The
    /// system can take a while to hand out a device, and a game has a window and a graphics
    /// device to make meanwhile. Give the result to [`Self::enable_opened_output`].
    ///
    /// # Errors
    /// Fails if the thread cannot start.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_output(&self) -> Result<OpeningOutput, Error> {
        let (capacity, applied, buses) = (self.capacity, self.applied, self.buses.clone());
        let (send, ready) = std::sync::mpsc::sync_channel(1);
        let _worker = std::thread::Builder::new()
            .name("audio output".into())
            .spawn(move || {
                amper_client_core::heap_scope!(Audio);
                let output = Output::new(capacity, &applied, &buses).map(Box::new);
                drop(buses);
                // Keep the Windows COM apartment alive until the device has been dropped.
                #[cfg(any(windows, test))]
                let (hold, done) = std::sync::mpsc::channel();
                #[cfg(any(windows, test))]
                let output = output.map(|mut output| {
                    output._opener = Some(hold);
                    output
                });
                let _ = send.send(output);
                drop(send);
                #[cfg(any(windows, test))]
                let _ = done.recv();
            })?;
        Ok(OpeningOutput {
            capacity,
            applied,
            routing: self.buses.routing().collect(),
            ready,
            #[cfg(test)]
            worker: _worker,
        })
    }

    /// [`Self::enable_output`] with a device [`Self::open_output`] began to open, waiting for it
    /// if it is not ready yet. Volumes may have changed since. A different voice capacity,
    /// bus routing or low-pass setting requires a new output.
    ///
    /// # Errors
    /// Fails as [`Self::enable_output`] does.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn enable_opened_output(&mut self, opening: OpeningOutput) -> Result<(), Error> {
        amper_client_core::heap_scope!(Audio);
        if self.wants_output
            || opening.capacity != self.capacity
            || self.buses.routing().ne(opening.routing.iter().copied())
            || !self.sounds.is_empty()
            || !self.voices.is_empty()
            || self.current_music.is_some()
        {
            return self.enable_output();
        }
        let mut output = opening
            .ready
            .recv()
            .map_err(|_| "the audio output thread stopped")??;
        for (i, &gain) in self.applied.iter().enumerate().take(opening.routing.len()) {
            if gain != opening.applied[i] {
                output.set_volume(BusId(i as u16), gain);
            }
        }
        self.install_output(output)?;
        self.output_enabled();
        Ok(())
    }

    /// Lets cues reach the output just installed, if its device plays.
    #[cfg(not(target_arch = "wasm32"))]
    fn output_enabled(&mut self) {
        // The app may have gone to the background while this output opened.
        if self.suspended
            && let Some(output) = &mut self.output
        {
            output.rest(true);
        }
        let running = self.output.as_mut().and_then(|output| output.running());
        self.ready = running.unwrap_or(true);
        if let Some(output) = &mut self.output {
            if !self.ready && output.opening() {
                output.expect_first();
            } else {
                output.acknowledge();
            }
        }
        self.unlocked = true;
        self.wants_output = true;
    }

    /// Before the first frame nothing else notices that the device has begun to play, and the intro and a loading game
    /// ask for sounds there. Only `begin_frame` reports that a device is gone: this does nothing while one plays.
    #[cfg(not(target_arch = "wasm32"))]
    fn look_again(&mut self) {
        self.drop_missed();
        if !self.ready
            && self.wants_output
            && let Some(output) = &mut self.output
            && output.running() == Some(true)
        {
            self.output_running(true);
        }
    }

    /// Whether a one-shot can go to the mixer already, to sound as soon as the first device has opened.
    fn opening(&mut self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return !self.ready
            && !self.suspended
            && self.output.as_mut().is_some_and(|output| output.opening());
        #[cfg(target_arch = "wasm32")]
        false
    }

    /// Takes back the one-shots that were to sound on the first device, once that will not happen: they would all
    /// sound late and at once on the next one. If the device has played and is gone again before the game looked, this
    /// is as if it had looked: what sounded has the usual time to go on elsewhere.
    #[cfg(not(target_arch = "wasm32"))]
    fn drop_missed(&mut self) {
        if self.early
            && let Some(output) = &mut self.output
            && output.first_missed()
        {
            let played = output.ports.played.load(Ordering::Acquire) > 0;
            if played && output.first_rests() {
                // It plays on when the app is back, and what waits for it starts then. Until then this stays early:
                // the device can still go.
                if !self.cut_at.is_finite() {
                    self.cut_one_shots(true);
                }
                return;
            }
            self.early = false;
            if played {
                output.saw_first();
                self.ready = true;
            } else {
                self.cut_one_shots(false);
            }
        }
    }

    /// Call directly in a trusted browser pointer or keyboard handler, while user activation is active.
    /// Creates or resumes WebAudio synchronously. The browser may finish resuming asynchronously.
    /// [Self::begin_frame] drains pending cues once the context is running.
    /// The browser can stop the context again later (a call, an app switch, a device change). While it is
    /// stopped the mixer behaves as before the unlock: one-shots are dropped, the ones playing are cut, and
    /// loops and music are held and carry on when it runs again. [Self::begin_frame] asks a stopped context to
    /// resume once a second; a gesture that calls this resumes it at once.
    /// Has no effect on native or with output disabled.
    pub fn unlock(&mut self) -> Result<(), Error> {
        amper_client_core::heap_scope!(Audio);
        #[cfg(target_arch = "wasm32")]
        if self.wants_output {
            if let Some(output) = &mut self.output {
                if !output.is_running() {
                    output.resume()?;
                }
            } else {
                self.create_output()?;
            }
        }
        Ok(())
    }

    /// Keeps clips that decode from now on with 16 bits a sample instead of 32, in half the memory. Set it before
    /// loading banks, for a device with little memory. Clips from sources of 16 bits or fewer sound exactly the same;
    /// others, such as Opus, are rounded to 16 bits. Streams, stereo clips of cues on the music bus, and music that a
    /// cue plays as a voice, are not affected.
    pub fn set_compact_samples(&mut self, compact: bool) {
        self.compact = compact;
    }

    /// Loads JSON on all targets. With output enabled on native, also loads
    /// referenced files from disk relative to the bank. Use [Self::load_bank_with]
    /// for packaged assets and browser audio.
    pub fn load_bank(&mut self, path: &DataPath) -> Result<(), Error> {
        amper_client_core::heap_scope!(Audio);
        if self.wants_output {
            #[cfg(target_arch = "wasm32")]
            return Err(path.error("browser audio requires load_bank_with"));
            #[cfg(not(target_arch = "wasm32"))]
            return self.load_bank_with(path, |file| Ok(std::fs::read(file)?.into()));
        }
        let bank = Bank::load(
            path,
            None::<fn(&Path) -> Result<ClipBytes, Error>>,
            cfg!(target_arch = "wasm32"),
            Arc::clone(&self.decoded_bytes),
            &self.buses,
            self.compact,
        )?;
        self.install(bank)
    }

    /// Loads a bank using application-provided bytes, including prefetched web
    /// assets. File entries use relative asset URI syntax. The callback receives
    /// the path joined to the bank's parent, URL-encoded on the browser.
    /// Failed reads or eager decodes leave previously loaded cues intact.
    /// Browser streaming music is decoded on demand by [Self::music].
    /// Each clip is its own buffer; use [Self::load_bank_shared] when clips are ranges of one file or built into the
    /// program.
    pub fn load_bank_with(
        &mut self,
        path: &DataPath,
        mut read: impl FnMut(&Path) -> Result<Arc<[u8]>, Error>,
    ) -> Result<(), Error> {
        self.load_bank_shared(path, move |file| read(file).map(ClipBytes::from))
    }

    /// [Self::load_bank_with] for clips that share buffers: the callback returns a whole buffer or
    /// [ClipBytes::slice] of one, and no clip is copied on the way to its decoder. Streamed music keeps its buffer
    /// alive while the cue is installed. Clips from `include_bytes!` need no buffer: return `ClipBytes::from(bytes)`.
    pub fn load_bank_shared(
        &mut self,
        path: &DataPath,
        read: impl FnMut(&Path) -> Result<ClipBytes, Error>,
    ) -> Result<(), Error> {
        amper_client_core::heap_scope!(Audio);
        let bank = Bank::load(
            path,
            Some(read),
            cfg!(target_arch = "wasm32"),
            Arc::clone(&self.decoded_bytes),
            &self.buses,
            self.compact,
        )?;
        self.install(bank)
    }

    /// Like [Self::load_bank_with], but returns before decoding: cue names and ids are final at once, and the clips
    /// decode afterwards (on a thread natively, between frames in the browser, and at once for a cue played early).
    /// A game uses it when decoding must not delay the first frame; without output it loads eagerly, so recorded
    /// runs keep their clip durations.
    pub fn load_bank_deferred(
        &mut self,
        path: &DataPath,
        mut read: impl FnMut(&Path) -> Result<Arc<[u8]>, Error>,
    ) -> Result<(), Error> {
        self.load_bank_deferred_shared(path, move |file| read(file).map(ClipBytes::from))
    }

    /// [Self::load_bank_deferred] for clips that share buffers, as [Self::load_bank_shared] is to
    /// [Self::load_bank_with]. A shared buffer stays alive until the last of its clips has decoded.
    pub fn load_bank_deferred_shared(
        &mut self,
        path: &DataPath,
        read: impl FnMut(&Path) -> Result<ClipBytes, Error>,
    ) -> Result<(), Error> {
        amper_client_core::heap_scope!(Audio);
        if !self.wants_output {
            return self.load_bank_shared(path, read);
        }
        let (bank, clips) = Bank::read(path, Some(read), &self.buses)?;
        bank.validate(path)?;
        let names: Vec<String> = bank.sounds.iter().map(|(name, _)| name.clone()).collect();
        if names.is_empty() {
            return self.install(bank);
        }
        let job_count = clips.jobs.len();
        // Start the worker before changing the mixer, so a failed spawn leaves the loaded cues as they were.
        let source = self.decode_source(clips.jobs)?;
        self.install(bank)?;
        let cues: Vec<(SoundId, Vec<usize>)> = names
            .iter()
            .zip(clips.uses)
            .filter_map(|(name, uses)| Some((self.sound(name)?, uses)))
            .collect();
        self.queue_decoding(path, cues, job_count, source);
        Ok(())
    }

    /// Decodes clips off the frame and attaches them to installed cues.
    fn start_decoding(
        &mut self,
        path: &DataPath,
        jobs: Vec<bank::ClipJob>,
        cues: Vec<(SoundId, Vec<usize>)>,
    ) -> Result<(), Error> {
        let job_count = jobs.len();
        let source = self.decode_source(jobs)?;
        self.queue_decoding(path, cues, job_count, source);
        Ok(())
    }

    /// Hands the clips to a decode thread.
    #[cfg(not(target_arch = "wasm32"))]
    fn decode_source(&mut self, mut jobs: Vec<bank::ClipJob>) -> Result<DecodeSource, Error> {
        for job in &mut jobs {
            job.compact = self.compact;
        }
        let (send, done) = std::sync::mpsc::channel();
        let decoded_bytes = Arc::clone(&self.decoded_bytes);
        #[cfg(test)]
        let gate = self.decode_gate.take();
        // One path for production and tests, so a test that drops the receiver exercises the real send too.
        let work = move || {
            let _ = send.send(bank::decode_all(jobs, false, decoded_bytes));
        };
        std::thread::Builder::new()
            .name("amper-audio-decode".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some(gate) = gate {
                    let _ = gate.started.send(());
                    let _ = gate.release.recv();
                    work();
                    let _ = gate.finished.send(());
                    return;
                }
                work();
            })?;
        Ok(done)
    }

    /// The browser decodes the clips between frames.
    #[cfg(target_arch = "wasm32")]
    #[allow(clippy::unnecessary_wraps)] // The native twin can fail.
    fn decode_source(&mut self, mut jobs: Vec<bank::ClipJob>) -> Result<DecodeSource, Error> {
        for job in &mut jobs {
            job.compact = self.compact;
        }
        Ok(jobs)
    }

    fn queue_decoding(
        &mut self,
        path: &DataPath,
        cues: Vec<(SoundId, Vec<usize>)>,
        job_count: usize,
        source: DecodeSource,
    ) {
        if cues.is_empty() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let decoding = Decoding {
            path: path.clone(),
            cues,
            logged: vec![false; job_count],
            done: source,
        };
        #[cfg(target_arch = "wasm32")]
        let decoding = {
            let mut live = vec![0_u32; job_count];
            for (_, jobs) in &cues {
                for &job in jobs {
                    live[job] += 1;
                }
            }
            Decoding {
                path: path.clone(),
                cues,
                decoded: source.iter().map(|_| None).collect(),
                jobs: source.into_iter().map(Some).collect(),
                next_job: 0,
                live,
                logged: vec![false; job_count],
                decoders: bank::Decoders::default(),
                partial: None,
            }
        };
        self.decoding.push(decoding);
    }

    /// Remove superseded cues and release the clips only they used.
    fn forget_pending(&mut self, replaced: impl Fn(SoundId) -> bool) {
        for decoding in &mut self.decoding {
            let mut at = 0;
            while at < decoding.cues.len() {
                if replaced(decoding.cues[at].0) {
                    let (_, _jobs) = decoding.cues.swap_remove(at);
                    #[cfg(target_arch = "wasm32")]
                    decoding.release(&_jobs);
                } else {
                    at += 1;
                }
            }
        }
        // A decode entry with no pending cues has nothing left to attach: drop it so `decoded()` does not wait on
        // clips no cue uses.
        self.decoding.retain(|decoding| !decoding.cues.is_empty());
    }

    /// Whether no installed cue is waiting for deferred media: every deferred bank has finished decoding, including
    /// clips that failed and stay silent (a superseded native worker may still be running). A game polls this between
    /// frames (after [Self::begin_frame]) to hold gameplay sounds until they can play, or to drop a loading
    /// indicator.
    pub fn decoded(&self) -> bool {
        self.decoding.is_empty()
    }

    /// Attaches finished deferred clips: natively whole banks whose thread is done, in the browser the clips decoded
    /// within this frame's [DECODE_BUDGET_MS].
    fn attach_decoded(&mut self) {
        if self.decoding.is_empty() {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        let performance = web_sys::window().and_then(|window| window.performance());
        #[cfg(target_arch = "wasm32")]
        let started = performance.as_ref().map(web_sys::Performance::now);
        #[cfg(target_arch = "wasm32")]
        let elapsed_ms = || {
            performance
                .as_ref()
                .and_then(|performance| started.map(|started| performance.now() - started))
        };
        #[cfg(target_arch = "wasm32")]
        let decoded_bytes = Arc::clone(&self.decoded_bytes);
        // Without a clock, decode one packet per frame instead of the whole bank at once.
        #[cfg(target_arch = "wasm32")]
        let over_budget = || elapsed_ms().is_none_or(|elapsed| elapsed >= DECODE_BUDGET_MS);
        // Whether this frame has decoded anything: the first work of a frame is always done.
        #[cfg(target_arch = "wasm32")]
        let mut decoded_some = false;
        let mut index = 0;
        while index < self.decoding.len() {
            #[cfg(target_arch = "wasm32")]
            if decoded_some && over_budget() {
                break;
            }
            #[cfg(not(target_arch = "wasm32"))]
            let empty = {
                let decoding = &mut self.decoding[index];
                let decoded = match decoding.done.try_recv() {
                    Ok(decoded) => decoded.into_iter().map(Some).collect::<Vec<_>>(),
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        index += 1;
                        continue;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        log::warn!(
                            "{}: audio decoding stopped",
                            decoding.path.as_path().display()
                        );
                        self.decoding.remove(index);
                        continue;
                    }
                };
                let Decoding {
                    path, cues, logged, ..
                } = decoding;
                let sounds = &mut self.sounds;
                let errors = &mut self.stats.decode_errors;
                cues.retain(|(sound, jobs)| {
                    !attach(sounds, path, *sound, jobs, &decoded, logged, errors)
                });
                cues.is_empty()
            };
            #[cfg(target_arch = "wasm32")]
            let empty = {
                let decoding = &mut self.decoding[index];
                // Continue where the last frame stopped instead of rescanning decoded clips every frame.
                let mut job = decoding.next_job;
                while job < decoding.jobs.len() {
                    if decoded_some && over_budget() {
                        break;
                    }
                    // Skip clips that only cues this bank no longer owns used, and those already decoded.
                    if decoding.live[job] == 0 {
                        decoding.partial = None;
                    } else if decoding.partial.is_some() || decoding.jobs[job].is_some() {
                        decoded_some = true;
                        if !decoding.decode_job(job, &over_budget, &decoded_bytes) {
                            break;
                        }
                    }
                    job += 1;
                }
                decoding.next_job = job;
                let sounds = &mut self.sounds;
                let errors = &mut self.stats.decode_errors;
                decoding.attach_finished(sounds, errors)
            };
            if empty {
                self.decoding.remove(index);
            } else {
                index += 1;
            }
        }
    }

    /// In the browser, decodes a cue's own clips at once when it is played before its turn.
    #[cfg(target_arch = "wasm32")]
    fn decode_now(&mut self, sound: SoundId) {
        amper_client_core::heap_scope!(Audio);
        let Some(index) = self
            .decoding
            .iter()
            .position(|decoding| decoding.cues.iter().any(|(id, _)| *id == sound))
        else {
            return;
        };
        let decoded_bytes = Arc::clone(&self.decoded_bytes);
        let decoding = &mut self.decoding[index];
        let at = decoding
            .cues
            .iter()
            .position(|(id, _)| *id == sound)
            .expect("cue found above");
        let (_, jobs) = decoding.cues.swap_remove(at);
        for &job in &jobs {
            decoding.decode_job(job, &|| false, &decoded_bytes);
        }
        let sounds = &mut self.sounds;
        let errors = &mut self.stats.decode_errors;
        if attach(
            sounds,
            &decoding.path,
            sound,
            &jobs,
            &decoding.decoded,
            &mut decoding.logged,
            errors,
        ) {
            decoding.release(&jobs);
        } else {
            decoding.cues.push((sound, jobs));
        }
        if decoding.cues.is_empty() {
            self.decoding.remove(index);
        }
    }

    /// Browser Opus music stays encoded for [Self::music]. A game may also play such a cue as a voice, which needs its
    /// samples, so the first such play decodes the file it chose whole. `false` when the file does not decode.
    #[cfg(any(target_arch = "wasm32", test))]
    fn decode_opus_voice(&mut self, sound: SoundId, seed: u32) -> bool {
        let Some((name, cue)) = self.sounds.get_index(sound.0 as usize) else {
            return true;
        };
        let (Some(media), ..) = cue.variation(sound, seed) else {
            return true;
        };
        media
            .decode_voice(&self.decoded_bytes)
            .unwrap_or_else(|error| {
                log::warn!("{name}: {error}");
                self.stats.decode_errors += 1;
                false
            })
    }

    fn install(&mut self, bank: Bank) -> Result<(), Error> {
        if let Some(output) = &mut self.output {
            output.add_buses(self.capacity, &bank.buses)?;
        }
        for bus in bank.buses {
            self.install_bus(bus);
        }
        // Sound IDs are dense and stable. Detach all previous owners before installing
        // the new media so an old decode cannot attach to a replacement cue.
        if !self.held.is_empty() || !self.decoding.is_empty() {
            let mut replaced = vec![false; self.sounds.len()];
            for (name, _) in &bank.sounds {
                if let Some(id) = self.sound(name) {
                    replaced[id.0 as usize] = true;
                }
            }
            let replaced = |id: SoundId| replaced[id.0 as usize];
            self.forget_pending(replaced);
            self.disown_held(replaced);
        }
        for (name, mut cue) in bank.sounds {
            if let Some(old) = self.sounds.get(&name) {
                cue.last_played = old.last_played;
            }
            self.sounds.insert(name, cue);
        }
        // Only a `ducking` section changes the rules, and it replaces all of them. A game can send the same section
        // with every bank: a rule that is installed again keeps the duck it has in progress.
        if let Some(mut rules) = bank.ducking {
            for rule in &mut rules {
                rule.resume(&mut self.ducking);
            }
            self.ducking = rules;
        }
        self.apply_volumes();
        Ok(())
    }

    /// Looks up a loaded cue by exact name, or yields `None` for an unknown name.
    pub fn sound(&self, name: &str) -> Option<SoundId> {
        self.sounds.get_index_of(name).map(|i| SoundId(i as u32))
    }

    /// Release the bank's reference to a synchronously loaded cue's media.
    /// Active voices own their samples through playback or a fade. The name
    /// and ID stay reserved. Reload the bank before playing the cue again; a cue
    /// from [`Self::load_bank_on_demand`] decodes again by itself.
    pub fn release_media(&mut self, sound: SoundId) {
        if let Some((_, cue)) = self.sounds.get_index_mut(sound.0 as usize) {
            cue.media.clear();
        }
        self.release_held(sound);
    }

    /// Plays a cue using the bank's loop flag. A handle identifies just this instance.
    pub fn play(&mut self, sound: SoundId, at: Emit, params: &PlayParams) -> Option<VoiceHandle> {
        self.play_cue(sound, at, params, None)
    }

    /// Starts a loop even when the bank's cue is authored as a one-shot.
    pub fn play_loop(
        &mut self,
        sound: SoundId,
        at: Emit,
        params: &PlayParams,
    ) -> Option<VoiceHandle> {
        self.play_cue(sound, at, params, Some(true))
    }

    /// Overrides the bank loop flag to play once. Yields `None` if the cue cannot start.
    pub fn play_one_shot(
        &mut self,
        sound: SoundId,
        at: Emit,
        params: &PlayParams,
    ) -> Option<VoiceHandle> {
        self.play_cue(sound, at, params, Some(false))
    }

    fn play_cue(
        &mut self,
        sound: SoundId,
        at: Emit,
        params: &PlayParams,
        looped: Option<bool>,
    ) -> Option<VoiceHandle> {
        amper_client_core::heap_scope!(Audio);
        let handle = self.admit(sound, at, params, looped, CueWindow::default());
        if handle.is_none() {
            self.stats.rejected += 1;
        }
        self.record(AudioCall::Play(sound, at, *params, handle));
        handle
    }

    /// Start a non-spatial, non-looping cue at a source time in seconds.
    /// The returned gain is the bank level before timeline automation.
    pub fn play_at(
        &mut self,
        sound: SoundId,
        seconds: f32,
        weight: f32,
    ) -> Option<(VoiceHandle, f32)> {
        self.play_window(
            sound,
            CueWindow {
                offset: seconds,
                ..Default::default()
            },
            weight,
        )
    }
    /// Start a cue with a sample-clock duration and optional linear edge fades.
    pub fn play_window(
        &mut self,
        sound: SoundId,
        window: CueWindow,
        weight: f32,
    ) -> Option<(VoiceHandle, f32)> {
        if !weight.is_finite()
            || window
                .fades
                .iter()
                .any(|f| !f.start.is_finite() || !f.duration.is_finite() || f.duration <= 0.)
            || [
                window.offset,
                window.duration,
                window.fade_in,
                window.fade_out,
            ]
            .iter()
            .any(|v| !v.is_finite() || *v < 0.)
        {
            return None;
        }
        let params = PlayParams {
            volume: weight.clamp(0.0001, 1.),
            ..Default::default()
        };
        amper_client_core::heap_scope!(Audio);
        let handle = self.admit(sound, Emit::Ui, &params, Some(false), window);
        self.record(AudioCall::Play(sound, Emit::Ui, params, handle));
        let handle = handle?;
        let gain = self.voices.get(handle)?.source_gain / params.volume;
        self.voice_gain(handle, gain * weight);
        Some((handle, gain))
    }
    /// Automate the source level of a playing voice. The mixer ramps between updates.
    pub fn voice_gain(&mut self, handle: VoiceHandle, gain: f32) {
        if gain.is_finite()
            && let Some(voice) = self.voices.get_mut(handle)
        {
            voice.source_gain = gain.max(0.);
        }
    }

    fn admit(
        &mut self,
        sound: SoundId,
        at: Emit,
        params: &PlayParams,
        looped: Option<bool>,
        window: CueWindow,
    ) -> Option<VoiceHandle> {
        // Before the device is looked at: it may open in between, and then the cue goes the usual way.
        let opening = self.opening();
        // A cue played in the gesture that unlocks audio must see the context running. Once it runs, its state
        // is read once a frame, in `begin_frame`.
        #[cfg(target_arch = "wasm32")]
        if !self.ready {
            self.sync_output();
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.look_again();
        #[cfg(target_arch = "wasm32")]
        if !self.decoding.is_empty() {
            self.decode_now(sound);
        }
        self.retire_voices();
        let cue = self.sounds.get_index(sound.0 as usize).map(|(_, cue)| cue);
        if cue.is_none() && self.wants_output {
            return None;
        }
        let looped = looped.unwrap_or_else(|| cue.is_some_and(|cue| cue.looped));
        let early = !looped && opening && !self.ready;
        if self.wants_output && (!self.ready || self.suspended) && !looped && !early {
            if self.unlocked {
                self.stats.dropped_while_suspended += 1;
            } else {
                self.stats.expired_before_unlock += 1;
            }
            return None;
        }
        let bus = cue.map_or(Bus::Sfx.into(), |cue| cue.bus);
        let class = cue.map_or(Class::Normal, |cue| cue.class);
        let priority = cue.map_or(class as i32, Cue::priority);
        let curve = cue.and_then(|cue| cue.attenuation).unwrap_or_default();
        let mut same = None;
        if let Some(cue) = cue {
            if cue
                .last_played
                .is_some_and(|last| self.now - last < f64::from(cue.retrigger))
            {
                return None;
            }
            let count = self.voices.iter().filter(|v| v.sound == sound).count();
            if count > cue.limit() {
                return None;
            }
            if count == cue.limit() {
                same = Some(cue.steal?);
            }
        }
        let mut full = None;
        for check in std::iter::once(bus).chain(self.buses.0[bus.index()].ancestors.iter().copied())
        {
            let limit = self.limits[check.index()];
            let active = self.active_voices(check);
            if limit == 0 || active > limit {
                return None;
            }
            if active == limit && full.is_none() {
                full = Some(check);
            }
        }
        let stolen = if full.is_some() || same.is_some() {
            // A single replacement must free every saturated quota, even after a bank reload.
            let policy = same.or_else(|| full.and_then(|b| self.stealing[b.index()]));
            let victim = self
                .voices
                .iter()
                .filter(|v| {
                    (same.is_none() || v.sound == sound)
                        && full.is_none_or(|b| self.buses.0[v.bus.index()].includes(b))
                        && (policy.is_some() || v.priority <= priority)
                })
                .min_by(|a, b| {
                    let age = a.order.cmp(&b.order);
                    let quiet = || self.loudness(a).total_cmp(&self.loudness(b)).then(age);
                    match policy {
                        Some(Steal::Oldest) => age,
                        Some(Steal::Quietest) => quiet(),
                        None => a.priority.cmp(&b.priority).then_with(quiet),
                    }
                });
            Some(cue.and(victim).map(|voice| (voice.handle, voice.sound))?)
        } else {
            None
        };
        // The play is accepted, so it may cost a decode.
        self.decode_held(sound);
        #[cfg(any(target_arch = "wasm32", test))]
        if !self.decode_opus_voice(sound, params.seed) {
            return None;
        }
        let cue = self.sounds.get_index(sound.0 as usize).map(|(_, cue)| cue);
        let (media, pitch, gain, variant) =
            cue.map_or((None, 1., 1., 0), |cue| cue.variation(sound, params.seed));
        let rate = if params.pitch.is_finite() && params.pitch > 0.0 {
            (pitch * params.pitch).clamp(f32::EPSILON, 16.0)
        } else {
            pitch
        };
        let source_gain = gain * slider(params.volume);
        let duration = media
            .and_then(Media::duration)
            .unwrap_or_else(|| f64::from(cue.map_or(1.0, |cue| cue.duration)));
        let mut duration = duration - f64::from(window.offset);
        if window.duration > 0. {
            duration = duration.min(f64::from(window.duration) * f64::from(rate));
        }
        if window.offset > 0. && duration <= 0. {
            return None;
        }
        let mut resolved = None;
        let mut mix = level(
            at,
            &mut resolved,
            self.listener,
            None,
            source_gain,
            curve,
            self.space.model,
        );
        let (previous, route) = self.space.resolve(at, resolved, self.listener);
        routing::occlude(&mut mix, &self.occlusion, self.listener, at, resolved);
        let unplaced = matches!(at, Emit::Rig(_));
        let sample = media.and_then(Media::samples).map(|clip| Sample {
            clip: clip.clone(),
            rate,
            looped,
            spatial: at != Emit::Ui,
            route,
            mix,
        });
        if self.wants_output && sample.is_none() {
            return None;
        }

        if let Some((handle, stolen)) = stolen {
            // A few milliseconds of fade instead of a click. The new cue may take this very slot; the mixer then
            // finishes the fade beside it.
            self.remove_voice(handle, STEAL_FADE);
            self.stats.stolen += 1;
            self.record(AudioCall::Stolen(handle, stolen));
        }

        // Voices still fading out hold every free slot: take one, so a burst of stops never rejects a cue. Each
        // bus mixes its own slots. Prefer another bus so the new voice can start without displacing a tail.
        if self.voices.len() + self.fading.len() >= self.capacity
            && let Some(taken) = (0..self.fading.len()).min_by(|&a, &b| {
                let (a, b) = (&self.fading[a], &self.fading[b]);
                (a.bus == bus)
                    .cmp(&(b.bus == bus))
                    .then_with(|| a.until.total_cmp(&b.until))
            })
        {
            let fading = self.fading.swap_remove(taken);
            // A start on another bus never reaches the old mixer to shorten its displaced fade.
            if fading.bus != bus
                && let Some(output) = &self.output
            {
                output.stop(fading.bus, fading.handle, STEAL_FADE);
            }
            self.voices.release(fading.handle.slot());
        }

        self.order += 1;
        let trigger_now = !self.wants_output || self.ready || (early && !unplaced);
        let handle = self.voices.insert(Voice {
            handle: VoiceHandle::INVALID,
            sound,
            bus,
            class,
            priority,
            order: self.order,
            at,
            resolved,
            unplaced,
            duck_on_start: !trigger_now,
            waited: false,
            model: self.space.model,
            doppler: self.space.doppler,
            previous,
            route,
            base_rate: rate,
            source_gain,
            rate,
            curve,
            mix,
            ends_at: (!looped).then_some(self.now + duration / f64::from(rate)),
            pending: sample,
        })?;
        let voice = self.voices.get_mut(handle).expect("inserted voice");
        voice.handle = handle;
        if !self.wants_output {
            voice.pending = None;
        } else if unplaced {
            // The frame's update starts a rig cue with the rig's gain and pan. Started here it would begin
            // silent and centred and ramp in, which removes the attack of an impact or a footstep.
        } else if let Some(output) = self.output.as_mut().filter(|_| self.ready || early) {
            output.start_at(
                bus,
                handle,
                voice.pending.take().expect("loaded sample"),
                window,
            );
        }
        if let Some((_, cue)) = self.sounds.get_index_mut(sound.0 as usize) {
            cue.last_played = Some(self.now);
            if cue.no_repeat {
                cue.last_variant = Some(variant);
                cue.sequence = cue.sequence.wrapping_add(1);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            // A rig cue too, which waits here for the first frame with the device.
            self.early |= early;
        }
        if trigger_now {
            self.trigger(class.event());
        }
        Some(handle)
    }

    /// Stops a cue, fading it out over `fade` seconds. The handle is invalid at once and the voice no longer counts
    /// toward any limit. With output, the fade keeps the voice's slot until the mixer has finished it; see
    /// the README for what happens when every slot is fading.
    pub fn stop(&mut self, voice: VoiceHandle, fade: f32) {
        amper_client_core::heap_scope!(Audio);
        if self.remove_voice(voice, seconds(fade)) {
            self.record(AudioCall::Stop(voice, fade));
            if self.score.duck.is_some() {
                self.apply_volumes();
            }
        }
    }

    fn remove_voice(&mut self, handle: VoiceHandle, fade: f32) -> bool {
        let Some((bus, started)) = self
            .voices
            .get(handle)
            .map(|voice| (voice.bus, voice.pending.is_none()))
        else {
            return false;
        };
        let Some(output) = self.output.as_mut().filter(|_| started) else {
            // Nothing is sounding: the slot is free at once.
            self.voices.remove(handle);
            return true;
        };
        // Before the first device plays, the mixer has not begun the cue: it must not begin only to fade.
        let fade = if self.ready || output.started(bus, handle) {
            fade
        } else {
            0.0
        };
        output.stop(bus, handle, fade);
        if fade > 0.0 {
            // The mixer fades this slot's voice, so the next cue must not start in it: a start replaces what the
            // slot plays.
            self.voices.remove_held(handle);
            self.fading.push(Fading {
                handle,
                bus,
                until: self.now + f64::from(fade) + FADE_GRACE,
            });
        } else {
            self.voices.remove(handle);
        }
        true
    }

    /// Fires a game-authored ducking event. Multiple rules targeting a bus combine
    /// by taking the strongest duck. Routes beneath that bus inherit its gain.
    pub fn trigger(&mut self, event: &str) {
        amper_client_core::heap_scope!(Audio);
        for rule in &mut self.ducking {
            rule.trigger(event, self.now);
        }
        self.apply_volumes();
    }

    /// Crossfades to a continuously looping track. Passing `None` fades to silence, and with a fade of zero it also
    /// ends a crossfade that still runs.
    pub fn music(&mut self, track: Option<SoundId>, fade: f32) {
        amper_client_core::heap_scope!(Audio);
        self.score.queued = None;
        self.record(AudioCall::Music(track, fade));
        let fade = seconds(fade);
        if let Some(id) = track {
            #[cfg(target_arch = "wasm32")]
            if !self.decoding.is_empty() {
                self.decode_now(id);
            }
            if self.music_media(id).is_none() && self.is_decoding(id) {
                // The cue's clips are still decoding: start the track once they attach.
                self.pending_music = Some((id, fade));
                return;
            }
        }
        // This command replaces any track still queued for later.
        self.pending_music = None;
        #[cfg(not(target_arch = "wasm32"))]
        self.look_again();
        if track.is_none() && fade == 0.0 {
            // An immediate stop ends both sides of a crossfade, also when the mixer stands still.
            if let Some(output) = &mut self.output {
                for lane in 0..self.music.len() {
                    output.fade_music(lane, 0.0);
                }
            }
            self.music.fill(None);
            self.current_music = None;
        } else if self.wants_output && !self.ready {
            match track {
                Some(id) if self.music_media(id).is_some() => {
                    self.pending_music = Some((id, fade));
                }
                Some(_) => self.stats.rejected += 1,
                None => self.change_music(None, fade),
            }
        } else {
            self.change_music(track, fade);
        }
    }

    /// Whether `sound` is one of the cues a deferred bank has not attached yet.
    fn is_decoding(&self, sound: SoundId) -> bool {
        self.decoding
            .iter()
            .any(|decoding| decoding.cues.iter().any(|(id, _)| *id == sound))
    }

    /// Starts a track queued while its cue still decoded, or before the output unlocked, once its media is there
    /// and the output can play it.
    fn flush_pending_music(&mut self) {
        let Some((id, fade)) = self.pending_music else {
            return;
        };
        if self.wants_output && !self.ready {
            return;
        }
        self.pending_music = None;
        if self.music_media(id).is_some() {
            self.change_music(Some(id), fade);
        } else if self.is_decoding(id) {
            self.pending_music = Some((id, fade));
        } else {
            self.stats.rejected += 1;
        }
    }

    fn music_media(&self, id: SoundId) -> Option<(&Media, f32)> {
        let cue = &self.sounds.get_index(id.0 as usize)?.1;
        Some((cue.media.first()?, cue.volume))
    }

    fn change_music(&mut self, track: Option<SoundId>, fade: f32) {
        let now = self.score.stopped.unwrap_or(self.now);
        let previous = self.current_music;
        let playing = previous
            .and_then(|lane| self.music[lane])
            .map(|track| track.sound);
        if track == playing {
            return;
        }

        let next = if let Some(id) = track {
            let lane =
                previous.map_or_else(|| usize::from(self.music[0].is_some()), |lane| 1 - lane);
            if self.output.is_some() {
                let Some((_, cue)) = self.sounds.get_index(id.0 as usize) else {
                    self.stats.rejected += 1;
                    return;
                };
                let Some(media) = cue.media.first() else {
                    self.stats.rejected += 1;
                    return;
                };
                if let Some(output) = &mut self.output
                    && let Err(error) = output.start_music(lane, media, cue.volume, fade)
                {
                    self.stats.backend_errors += 1;
                    log::error!("music cue {}: {error}", id.0);
                    return;
                }
            }
            self.music[lane] = Some(MusicTrack {
                sound: id,
                from: 0.0,
                to: 1.0,
                start: now,
                duration: fade,
            });
            Some(lane)
        } else {
            None
        };

        if let Some(lane) = previous
            && let Some(track) = self.music[lane]
        {
            if let Some(output) = &mut self.output {
                output.fade_music(lane, fade);
            }
            self.music[lane] = Some(MusicTrack {
                from: track.gain(now),
                to: 0.0,
                start: now,
                duration: fade,
                ..track
            });
        }
        self.current_music = next;
        self.retire_music();
    }

    fn retire_music(&mut self) {
        let now = self.score.stopped.unwrap_or(self.now);
        for (i, track) in self.music.iter_mut().enumerate() {
            if Some(i) != self.current_music
                && track.is_some_and(|track| now - track.start >= f64::from(track.duration))
            {
                *track = None;
            }
        }
    }

    /// Samples both crossfade slots at the current time, leaving unused slots as `None`.
    pub fn music_layers(&self) -> [Option<MusicLayer>; 2] {
        self.music.map(|track| {
            track.map(|track| MusicLayer {
                sound: track.sound,
                gain: track.gain(self.score.stopped.unwrap_or(self.now)),
            })
        })
    }

    /// Installs the world-position lookup used to select a surface for footstep events.
    pub fn set_footstep_surface(&mut self, f: Box<dyn Fn(Vec3) -> SurfaceId>) {
        self.footstep_surface = Some(f);
    }

    /// Supplies the game's rig weight/surface mapping. See [Self::update_spatial].
    pub fn set_footstep_cue(&mut self, cue: Box<FootstepCue>) {
        self.footstep_cue = Some(cue);
    }

    /// Registers a named bus under Master or an existing parent. The registry holds up to 64 buses,
    /// including the built-ins. Observe a custom bus's current local gain with [Self::bus_volume].
    pub fn register_bus(&mut self, spec: BusSpec) -> Result<BusId, Error> {
        let bus = self.buses.entry(spec)?;
        if let Some(output) = &mut self.output {
            output.add_bus(self.capacity, &bus, bus.spec.gain * bus.spec.volume)?;
        }
        Ok(self.install_bus(bus))
    }

    fn install_bus(&mut self, bus: RegisteredBus) -> BusId {
        let i = self.buses.0.len();
        self.limits[i] = bus
            .spec
            .voice_limit
            .unwrap_or(self.capacity)
            .min(self.capacity);
        self.volumes[i] = bus.spec.volume;
        self.applied[i] = bus.spec.gain * bus.spec.volume;
        if let Some(t) = &mut self.transition {
            t.install(i, bus.spec.low_pass_hz);
        }
        self.buses.0.push(bus);
        BusId(i as u16)
    }

    /// Looks up a built-in or game-registered bus by its bank name.
    pub fn bus(&self, name: &str) -> Option<BusId> {
        self.buses.find(name)
    }

    /// Mixer rows in registration order. Each row contains the ID, original
    /// registration settings and live slider position before ducking and gain.
    /// The spec does not reflect later changes through [Self::set_voice_limit].
    pub fn mixer_buses(&self) -> impl Iterator<Item = (BusId, &BusSpec, f32)> {
        self.buses
            .0
            .iter()
            .enumerate()
            .map(|(i, b)| (BusId(i as u16), &b.spec, self.volumes[i]))
    }

    /// Applies all five built-in sliders together, clamping to 0–1 and silencing nonfinite values.
    pub fn set_bus_volumes(&mut self, volumes: BusVolumes) {
        for (bus, value) in [
            (Bus::Master, volumes.master),
            (Bus::Music, volumes.music),
            (Bus::Sfx, volumes.sfx),
            (Bus::Ui, volumes.ui),
            (Bus::Voice, volumes.voice),
        ] {
            self.volumes[bus.index()] = slider(value);
        }
        self.apply_volumes();
    }

    /// Sets one slider to 0–1, ignoring unknown buses and treating nonfinite values as silence.
    pub fn set_bus_volume(&mut self, bus: impl Into<BusId>, volume: f32) {
        if let Some(value) = self.volumes[..self.buses.0.len()].get_mut(bus.into().index()) {
            *value = slider(volume);
            self.apply_volumes();
        }
    }

    /// The base gain and slider multiplied by the local duck and focus mute.
    /// Child track gain also inherits its parents during mixing.
    pub fn bus_volume(&self, bus: impl Into<BusId>) -> f32 {
        self.applied[..self.buses.0.len()]
            .get(bus.into().index())
            .copied()
            .unwrap_or(0.0)
    }

    /// Silences or restores master output while preserving slider settings.
    pub fn set_muted(&mut self, muted: bool) {
        if self.muted != muted {
            self.muted = muted;
            self.apply_volumes();
        }
    }

    /// Silences the mixer while the host has the app in the background: the master bus drops to
    /// zero and cues that arrive are not heard, and one-shots are dropped. With a native sound device,
    /// voices, loops and music keep their place, also when the device plays on. If frames go on meanwhile, the
    /// one-shots among them end after a second. In a browser everything goes on unheard while the context runs.
    /// Clearing it restores the volumes the sliders and [`Self::set_muted`] ask for, so a game's
    /// mute setting survives a suspend and resume. Meanwhile no sound device is looked for, and clearing it looks at
    /// once whether there is one to play on. The client shell calls this from its suspend
    /// and resume handlers; a game can call it too.
    pub fn set_suspended(&mut self, suspended: bool) {
        if self.suspended != suspended {
            self.suspended = suspended;
            self.apply_volumes();
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(output) = &mut self.output {
                output.rest(suspended);
            }
            // No frame may come before the app is back, and then it is too late for them.
            #[cfg(not(target_arch = "wasm32"))]
            self.drop_missed();
        }
    }

    /// Whether [`Self::set_suspended`] holds the mixer silent.
    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    fn apply_volumes(&mut self) {
        let mut duck = [1.0_f32; MAX_BUSES];
        duck[Bus::Music.index()] = self.music_duck();
        for rule in &self.ducking {
            let i = rule.duck.index();
            duck[i] = duck[i].min(rule.gain(self.now));
        }
        for (i, duck) in duck.into_iter().enumerate().take(self.buses.0.len()) {
            let bus = BusId(i as u16);
            let mut gain = if bus == BusId::MASTER && (self.muted || self.suspended) {
                0.0
            } else {
                self.volumes[i] * self.buses.0[i].spec.gain * duck
            };
            if let Some(s) = &self.transition {
                let setting = s.sample(i, self.now);
                gain *= setting.gain;
                if let Some(output) = &self.output {
                    output.set_cutoff(bus, setting.hz);
                }
            }
            if gain != self.applied[i] {
                self.applied[i] = gain;
                if let Some(output) = &mut self.output {
                    output.set_volume(bus, gain);
                }
                if bus == BusId::MASTER {
                    self.record(AudioCall::MasterVolume(gain));
                } else {
                    self.record(AudioCall::BusVolume(bus, gain));
                }
            }
        }
    }

    /// Sets a cue quota including the bus's descendants. A lower quota takes
    /// effect as existing voices retire. Music crossfade lanes have separate capacity.
    pub fn set_voice_limit(&mut self, bus: impl Into<BusId>, limit: usize) {
        if let Some(value) = self.limits[..self.buses.0.len()].get_mut(bus.into().index()) {
            *value = limit.min(self.capacity);
        }
    }

    /// Counts live cue voices on this bus and its descendants.
    pub fn active_voices(&self, bus: impl Into<BusId>) -> usize {
        let bus = bus.into();
        self.voices
            .iter()
            .filter(|voice| self.buses.0[voice.bus.index()].includes(bus))
            .count()
    }

    /// What a voice contributes to its bus now: its gain after distance, times the bus volumes below master
    /// (sliders and ducks). Voice stealing takes the smallest.
    fn loudness(&self, voice: &Voice) -> f32 {
        // A rig cue no update has placed yet has no distance gain: count it at full gain, not as silent.
        let gain = if voice.unplaced {
            voice.source_gain
        } else {
            voice.mix.gain
        };
        self.buses.0[voice.bus.index()]
            .ancestors
            .iter()
            .copied()
            .take_while(|&bus| bus != BusId::MASTER)
            .fold(gain * self.applied[voice.bus.index()], |gain, bus| {
                gain * self.applied[bus.index()]
            })
    }

    /// Current spatial gain and pan before bus processing, or `None` for a stale handle.
    pub fn voice_mix(&self, voice: VoiceHandle) -> Option<Mix> {
        self.voices.get(voice).map(|voice| voice.mix)
    }

    /// Current playback multiplier including cue variation and Doppler shift, or `None` for a stale voice.
    pub fn voice_pitch(&self, voice: VoiceHandle) -> Option<f32> {
        self.voices.get(voice).map(|voice| voice.rate)
    }

    /// Copies the mixer's cumulative counters without resetting them.
    pub fn stats(&self) -> AudioStats {
        self.stats
    }

    /// Reports the bytes of decoded PCM this `Audio` currently holds: bank clips, clips waiting to attach after
    /// deferred decoding, and clips still owned by queued or playing voices. A clip shared by cues counts once.
    /// It includes expanded mono music and the PCM Kira holds until it drops the sound.
    pub fn sample_bytes(&self) -> usize {
        self.decoded_bytes.load(Ordering::Relaxed)
    }

    /// Drains the bounded null-backend call buffer while retaining its storage.
    pub fn drain_calls(&mut self) -> impl Iterator<Item = AudioCall> + '_ {
        self.calls.drain(..)
    }

    fn record(&mut self, call: AudioCall) {
        self.observer.emit(call);
        if self.call_limit > 0 {
            if self.calls.len() < self.call_limit {
                self.calls.push(call);
            } else {
                self.stats.unrecorded_calls += 1;
            }
        }
    }

    /// Advances unscaled cue timing before gameplay presents sounds for this frame.
    /// Call on minimized frames too, when a spatial update may be skipped.
    /// Callers driving frames themselves must advance [FrameTime::index] between frames: the deferred decode pass
    /// runs once per index, so repeating the default index stalls attachment.
    pub fn begin_frame(&mut self, time: FrameTime) {
        // A cue on a rig waits for the update of its frame, or of the next one if it was played after that. A frame
        // without an update belongs to a minimized window, and its cues must not all sound late when it is shown.
        self.voices.retain(|voice| {
            !voice.unplaced
                || voice.pending.is_none()
                || voice.ends_at.is_none()
                || !std::mem::replace(&mut voice.waited, true)
        });
        self.advance(time);
    }

    /// Discard unplaced one-shots when a minimized frame ends without a spatial update.
    /// Loops still wait for the next update.
    pub fn end_minimized_frame(&mut self) {
        self.voices
            .retain(|voice| !voice.unplaced || voice.ends_at.is_none());
    }

    fn advance(&mut self, time: FrameTime) {
        amper_client_core::heap_scope!(Audio);
        #[cfg(not(target_arch = "wasm32"))]
        let previous = self.now;
        if time.now.is_finite() {
            self.now = self.now.max(time.now);
        }
        if let Some(output) = &self.output {
            output.collect_retired();
        }
        self.retire_voices();
        #[cfg(target_arch = "wasm32")]
        self.sync_output();
        #[cfg(not(target_arch = "wasm32"))]
        self.drop_missed();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(output) = &mut self.output
            && let Some(running) = output.running()
        {
            // A replacement cannot mix until acknowledged. Only the old stream contributed these frames.
            let lost = self.ready && !running;
            // A spatial update can repeat the frame time.
            let played = if previous < self.now || lost {
                output.ports.played.swap(0, Ordering::Acquire)
            } else {
                0
            };
            let rate = output.ports.rate.load(Ordering::Relaxed).max(1);
            self.output_running(running);
            if lost {
                self.score.stopped =
                    Some((previous + f64::from(played) / f64::from(rate)).min(self.now));
            }
        }
        self.retire_music();
        self.advance_score();
        if self.last_decode_frame != Some(time.index) {
            self.last_decode_frame = Some(time.index);
            self.attach_decoded();
            self.trim_held();
            self.flush_pending_music();
        }
        #[cfg(target_arch = "wasm32")]
        {
            if let Some(output) = &mut self.output {
                let active = self.music.map(|track| track.is_some());
                for (lane, failed) in output.refill_music(active).into_iter().enumerate() {
                    if failed {
                        self.stats.backend_errors += 1;
                        self.music[lane] = None;
                        if self.current_music == Some(lane) {
                            self.current_music = None;
                        }
                    }
                }
            }
        }
        self.apply_volumes();
    }

    /// Advances the mixer using the unscaled frame clock and a world-X listener.
    pub fn update(&mut self, time: FrameTime, listener: Vec3, events: &[AnimEvent]) {
        self.update_with(time, listener.into(), None, events);
    }

    /// Advances the mixer, resolves rig emitters and dispatches configured footstep cues.
    pub fn update_spatial(
        &mut self,
        time: FrameTime,
        listener: Listener,
        sockets: &dyn Sockets,
        events: &[AnimEvent],
    ) {
        amper_client_core::heap_scope!(Audio);
        self.update_with(time, listener, Some(sockets), events);
    }

    fn update_with(
        &mut self,
        time: FrameTime,
        mut listener: Listener,
        sockets: Option<&dyn Sockets>,
        events: &[AnimEvent],
    ) {
        self.advance(time);
        listener.right = listener.right.try_normalize().unwrap_or(Vec3::X);
        self.listener = listener;

        let (output, ready) = (&mut self.output, self.ready);
        let mut ducked = false;
        self.voices.retain(|voice| {
            let mut mix = level(
                voice.at,
                &mut voice.resolved,
                listener,
                sockets,
                voice.source_gain,
                voice.curve,
                voice.model,
            );
            routing::occlude(
                &mut mix,
                &self.occlusion,
                listener,
                voice.at,
                voice.resolved,
            );
            let (distance, route) = self.space.resolve(voice.at, voice.resolved, listener);
            let rate = voice.base_rate
                * spatial::Space::pitch(voice.doppler, voice.previous, distance, time.real_dt);
            voice.previous = distance;
            if mix != voice.mix || voice.rate != rate || voice.route != route {
                voice.rate = rate;
                voice.route = route;
                if let Some(pending) = &mut voice.pending {
                    pending.route = route;
                    pending.rate = rate;
                } else if let Some(o) = output.as_mut() {
                    o.motion(voice.bus, voice.handle, route, rate);
                }

                voice.mix = mix;
                if let Some(pending) = &mut voice.pending {
                    pending.mix = mix;
                } else if let Some(output) = output.as_mut() {
                    output.mix(voice.bus, voice.handle, mix);
                }
            }
            if voice.resolved.is_some_and(|position| position.is_finite())
                && std::mem::take(&mut voice.unplaced)
                && ready
                && let Some(output) = output.as_mut()
                && let Some(sample) = voice.pending.take()
            {
                voice.start_pending(output, sample, &mut self.ducking, self.now);
                ducked |= voice.duck_on_start;
            }
            true
        });

        if ducked {
            self.apply_volumes();
        }
        if let Some(sockets) = sockets {
            self.footsteps(sockets, events);
        }
    }

    fn retire_voices(&mut self) {
        let output = &self.output;
        self.voices.retain(|voice| {
            // A pending voice waits for the output or for its first update.
            voice.pending.is_some()
                || match output {
                    Some(output) => !output.finished(voice.bus, voice.handle),
                    None => voice.ends_at.is_none_or(|end| end > self.now),
                }
        });
        let (voices, now) = (&mut self.voices, self.now);
        self.fading.retain(|fading| {
            if let Some(output) = output
                && !output.finished(fading.bus, fading.handle)
            {
                if now < fading.until {
                    return true;
                }
                // The mixer stood still, and would play the rest of the fade when it runs again.
                output.stop(fading.bus, fading.handle, STEAL_FADE);
            }
            voices.release(fading.handle.slot());
            false
        });
    }

    fn footsteps(&mut self, sockets: &dyn Sockets, events: &[AnimEvent]) {
        for event in events {
            let (Some(surface), Some(cue), AnimEvent::FootContact { rig, foot, speed }) =
                (&self.footstep_surface, &self.footstep_cue, *event)
            else {
                continue;
            };
            if let Some(root) = sockets.root(rig) {
                let position = root.translation.into();
                if let Some((sound, params)) = cue(rig, foot, speed, surface(position)) {
                    self.play(sound, Emit::World(position), &params);
                }
            }
        }
    }

    /// Reads the browser context's state and follows it. A context that ran and then stopped is asked to
    /// resume, which browsers allow without a new gesture once the page has had one.
    #[cfg(target_arch = "wasm32")]
    fn sync_output(&mut self) {
        let Some(output) = &mut self.output else {
            return;
        };
        let running = output.is_running();
        if !running && self.unlocked && self.now >= self.resume_after {
            self.resume_after = self.now + RESUME_RETRY;
            if output.resume().is_err() {
                self.stats.backend_errors += 1;
            }
        }
        self.output_running(running);
    }

    /// Applies a change in whether the output is running. The browser build calls it with the context's state
    /// each frame, and before a cue while the context is not running; computers call it each frame with whether a
    /// sound device plays. Nothing else decides whether cues reach the mixer.
    ///
    /// Stopping: one-shots are removed, because the mixer would hold them frozen and play them all, late and at
    /// once, when it runs again; while stopped, new one-shots are dropped and loops and music are held. A one-shot that
    /// a sound device was playing first waits `DEVICE_GRACE` for another one, and goes on there.
    /// Running again: held loops and music start, and loops and music that were playing continue.
    fn output_running(&mut self, running: bool) {
        // On recovery include any silence before the frame that noticed
        // the loss. The score clock already accounts for samples played
        // by the old device during that frame.
        if self.now >= self.cut_at
            || (running
                && self.cut_at.is_finite()
                && self
                    .score
                    .stopped
                    .is_some_and(|stop| self.now - stop >= DEVICE_GRACE))
        {
            self.cut_one_shots(false);
        }
        if running == self.ready {
            return;
        }
        let Some(output) = &mut self.output else {
            return;
        };
        self.ready = running;
        if running {
            self.cut_at = f64::INFINITY;
            self.unlocked = true;
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.early = false;
            }
            drain_pending_cues(&mut self.voices, |voice, sample| {
                voice.start_pending(output, sample, &mut self.ducking, self.now);
            });
            self.resume_score();
            // Waits for clips that are still decoding instead of rejecting the request on unlock.
            self.flush_pending_music();
            self.apply_volumes();
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(output) = &mut self.output {
                output.acknowledge();
            }
        } else {
            self.score.stopped = Some(self.now);
            #[cfg(not(target_arch = "wasm32"))]
            let wait = output.can_change();
            #[cfg(target_arch = "wasm32")]
            let wait = false;
            // Their fades are not to be heard after the silence either.
            for fading in self.fading.drain(..) {
                output.stop(fading.bus, fading.handle, STEAL_FADE);
                self.voices.release(fading.handle.slot());
            }
            self.cut_one_shots(wait);
        }
    }

    /// Removes the one-shots of an output that stands still. With `wait`, those the mixer had begun stay until
    /// `DEVICE_GRACE` has passed.
    fn cut_one_shots(&mut self, wait: bool) {
        self.cut_at = if wait {
            self.now + DEVICE_GRACE
        } else {
            f64::INFINITY
        };
        let Some(output) = &self.output else {
            return;
        };
        let mut dropped = 0;
        self.voices.retain(|voice| {
            if voice.ends_at.is_none()
                || (wait && voice.pending.is_none() && output.started(voice.bus, voice.handle))
            {
                return true;
            }
            if voice.pending.is_none() {
                // The mixer applies this before it renders again, so the cue never sounds late.
                output.stop(voice.bus, voice.handle, 0.0);
            }
            dropped += 1;
            false
        });
        self.stats.dropped_while_suspended += dropped;
    }
}

fn drain_pending_cues(voices: &mut Pool<Voice>, mut start: impl FnMut(&Voice, Sample)) {
    // The voice pool bounds pending cues and supports cancellation. Its swap removals can reorder live entries.
    let mut pending: Vec<_> = voices
        .iter()
        .filter(|voice| !voice.unplaced && voice.pending.is_some())
        .map(|voice| (voice.order, voice.handle))
        .collect();
    pending.sort_unstable_by_key(|&(order, _)| order);
    for (_, handle) in pending {
        let voice = voices.get_mut(handle).expect("pending voice");
        let sample = voice.pending.take().expect("pending sample");
        start(voice, sample);
    }
}

fn slider(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn seconds(value: f32) -> f32 {
    if nonnegative(value) { value } else { 0.0 }
}

/// Gives a deferred cue its clips once all of them are decoded; returns whether the cue is done (attached, or
/// silent after a failed clip). A failed clip leaves every cue using it silent, but is logged once (`logged` and
/// `errors` track it across those cues).
fn attach(
    sounds: &mut IdMap<String, Cue>,
    path: &DataPath,
    sound: SoundId,
    jobs: &[usize],
    decoded: &[Option<Result<Media, String>>],
    logged: &mut [bool],
    errors: &mut u64,
) -> bool {
    let Some((name, cue)) = sounds.get_index_mut(sound.0 as usize) else {
        return true;
    };
    // Check every ready job, so each distinct failure is logged even when another one is found first or a later
    // job still decodes.
    let mut failed = false;
    let mut pending = false;
    for (file, &job) in cue.files().iter().zip(jobs) {
        match decoded.get(job) {
            Some(Some(Err(error))) => {
                failed = true;
                if let Some(seen) = logged.get_mut(job).filter(|seen| !**seen) {
                    *seen = true;
                    *errors += 1;
                    log::warn!("{}", path.error(format!("{name} ({file}): {error}")));
                }
            }
            Some(Some(Ok(_))) => {}
            None | Some(None) => pending = true,
        }
    }
    if pending {
        // Keep the cue until every clip has decoded, so each corrupt variant is logged in its own pass.
        return false;
    }
    if failed {
        // A cue with a failed clip never attaches; it stays silent with its media empty.
        return true;
    }
    let mut media = Vec::with_capacity(jobs.len());
    for &job in jobs {
        if let Some(Some(Ok(clip))) = decoded.get(job) {
            media.push(clip.clone());
        }
    }
    cue.media = media;
    true
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod mix_tests;
#[test]
fn sequence_audio_offset_gain_and_retirement() {
    let mut audio = Audio::with_capacity(2);
    let (handle, base) = audio.play_at(SoundId(0), 0.75, 0.5).expect("timed cue");
    audio.voice_gain(handle, base * 0.25);
    audio.update(
        FrameTime {
            now: 0.1,
            ..Default::default()
        },
        Vec3::ZERO,
        &[],
    );
    assert_eq!(audio.voice_mix(handle).map(|m| m.gain), Some(base * 0.25));
    audio.update(
        FrameTime {
            now: 0.3,
            ..Default::default()
        },
        Vec3::ZERO,
        &[],
    );
    assert!(audio.voice_mix(handle).is_none());
    assert!(audio.play_at(SoundId(0), 1.2, 1.).is_none());
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod routing_tests;
