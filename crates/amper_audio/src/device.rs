//! The sound device of a computer or a phone: opens it, follows it, and looks for it again once it is gone.
//!
//! Kira's own cpal backend gives up for good when the last device disappears or the next one does not open, and
//! its renderer is lost with it. Here the renderer is only lent to a stream that plays. It comes back when the stream
//! closes, so the same mix, with its loops and its music, goes on once there is a device again.
//! Browsers do not use this file.

use std::{
    any::Any,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use kira::backend::cpal::cpal::{self, ErrorKind};
#[cfg(not(test))]
use kira::backend::cpal::cpal::{
    Device, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use kira::backend::{Renderer, cpal::Error};

/// Time between two looks at the device.
const CHECK: Duration = Duration::from_millis(500);
/// Time between two looks for a device that has been missing for `EAGER_CHECKS`.
const PATIENT_CHECK: Duration = Duration::from_secs(5);
/// A minute of `CHECK`.
const EAGER_CHECKS: u32 = 120;
/// Checks in a row without a callback after which a stream counts as dead. Four seconds leave room for the largest
/// buffers and for a device that takes long to wake. Checks and not the clock, so that a computer that slept or a
/// game that a debugger held does not look like one.
const STALLED_CHECKS: u32 = 8;
/// Give a new device at least fifteen seconds to start, even if the keeper wakes early.
const STARTUP: Duration = Duration::from_secs(15);
/// How long after the first opening one-shots still wait for the device to ask for samples, instead of being skipped.
const FIRST_CALLBACK: Duration = Duration::from_millis(250);
/// The number of the stream that the first attempt opens. If that fails, no stream has it.
const FIRST: u32 = 1;
/// The rate to mix at until there is a device.
const RATE: u32 = 48_000;

fn stalled(checks: u32, callbacks: u32, age: Duration) -> bool {
    checks >= STALLED_CHECKS && (callbacks != 0 || age >= STARTUP)
}

/// Ten milliseconds each for pending stops to settle and for sound to rise without a click.
fn ramp_frames(rate: u32) -> u32 {
    rate.div_ceil(100).max(1)
}

/// The default output device: what tells it from another one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Found {
    pub id: String,
    pub rate: u32,
}

/// The system's side of the output. Tests have one without a device.
pub(crate) trait Driver: Send {
    /// Called once on the keeper's thread, before the first look for a device.
    fn prepare(&mut self) {}
    /// Whether the keeper must compare the default device with the one that plays. False if a stream follows it alone.
    fn watched(&self) -> bool;
    /// The default output device now.
    fn find(&mut self) -> Result<Found, Error>;
    /// Plays on the device found last, until the result is dropped.
    fn open(&mut self, loan: Loan, line: Line) -> Result<Box<dyn Any + Send>, Error>;
    /// Who makes the first attempt in a test.
    #[cfg(test)]
    fn opener(&self) -> tests::Opener {
        tests::Opener::Start
    }
}

/// What the game thread, the keeper's thread and the streams tell each other.
#[derive(Default)]
struct Shared {
    /// The number of the stream that plays, 0 for none.
    live: AtomicU32,
    /// The stream still waiting for its first callback, or zero.
    starting: AtomicU32,
    /// The number of the last stream the game knows of. Until then a stream is silent: the cues that the lost one left
    /// in the mixer would sound late, and all at once.
    known: AtomicU32,
    /// The first attempt to open the device has not ended yet.
    opening: AtomicBool,
    /// Counts the game's frames.
    beat: AtomicU32,
    /// The app is in the background.
    resting: AtomicBool,
    /// An interruption holds the session. Keep the stream until the system can restart it.
    interrupted: AtomicBool,
    /// Waiting for the first callback after an interruption.
    resuming: AtomicBool,
    /// The app came back from there.
    woken: AtomicBool,
    stop: AtomicBool,
    /// Empty while a stream has it.
    renderer: Mutex<Option<Renderer>>,
    ports: std::sync::OnceLock<Arc<crate::layout::Ports>>,
}

impl Shared {
    fn renderer(&self) -> MutexGuard<'_, Option<Renderer>> {
        self.renderer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until the stream that has just opened asks for samples, at most for `FIRST_CALLBACK`. Without a stream it
    /// does not wait. `elapsed` pauses and returns the time since the start.
    fn wait_for_callback(&self, mut elapsed: impl FnMut() -> Duration) {
        while self.live.load(Ordering::SeqCst) != 0
            && self.starting.load(Ordering::SeqCst) != 0
            && elapsed() < FIRST_CALLBACK
        {
            std::hint::spin_loop();
        }
    }
}

/// What a stream's callback has. It takes the renderer only once the stream plays and the game knows, because the
/// system's libraries can leak the callback of a stream that failed to open. Dropping it, on whichever thread, gives
/// the renderer back.
pub(crate) struct Loan {
    renderer: Option<Renderer>,
    /// Frames mixed so far, up to the end of the rise.
    mixed: u32,
    /// Frames mixed since the app went to the background, up to the end of the master's fade.
    rested: u32,
    rate: u32,
    line: Line,
}

impl Loan {
    /// Mixes the next interleaved samples. For the audio callback: it never waits for a lock and never allocates.
    pub fn render(&mut self, samples: &mut [f32], channels: u16) {
        let Some(shared) = self.line.shared.upgrade() else {
            samples.fill(0.0);
            return;
        };
        if shared.interrupted.load(Ordering::SeqCst) {
            samples.fill(0.0);
            return;
        }
        if shared.resuming.load(Ordering::SeqCst)
            && shared.live.load(Ordering::SeqCst) == self.line.number
        {
            // A retained stream has the same pending stops and volume changes as a replacement.
            self.mixed = 0;
            shared.resuming.store(false, Ordering::SeqCst);
        }
        if self.line.pulse.fetch_add(1, Ordering::Relaxed) == 0 {
            let _ = shared.starting.compare_exchange(
                self.line.number,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
        if shared.known.load(Ordering::SeqCst) != self.line.number
            || shared.live.load(Ordering::SeqCst) != self.line.number
        {
            samples.fill(0.0);
            return;
        }
        if self.renderer.is_none()
            && let Ok(mut place) = shared.renderer.try_lock()
            && shared.live.load(Ordering::SeqCst) == self.line.number
            && shared.known.load(Ordering::SeqCst) == self.line.number
        {
            self.renderer = place.take();
        }
        let Some(renderer) = &mut self.renderer else {
            samples.fill(0.0);
            return;
        };
        let ports = shared.ports.get().expect("acknowledged stream");
        let width = usize::from(channels.max(1));
        let ramp = ramp_frames(self.rate);
        let mut samples = samples;
        if shared.resting.load(Ordering::SeqCst) {
            // Some systems let the device play on. Voices and music keep their place until the app is back.
            let fade = (ramp.saturating_sub(self.rested) as usize).saturating_mul(width);
            let (fading, silent) = samples.split_at_mut(fade.min(samples.len()));
            silent.fill(0.0);
            if fading.is_empty() {
                self.mixed = 0;
                return;
            }
            self.rested += (fading.len() / width) as u32;
            samples = fading;
        } else {
            self.rested = 0;
        }
        ports.rate.store(self.rate, Ordering::Relaxed);
        ports
            .played
            .fetch_add((samples.len() / width) as u32, Ordering::Release);
        let quiet = (ramp.saturating_sub(self.mixed) as usize).saturating_mul(width);
        let (silent, audible) = samples.split_at_mut(quiet.min(samples.len()));
        if !silent.is_empty() {
            ports.quiet.store(true, Ordering::Relaxed);
            renderer.on_start_processing();
            renderer.process(silent, channels);
            ports.quiet.store(false, Ordering::Relaxed);
            silent.fill(0.0);
            self.mixed += (silent.len() / width) as u32;
        }
        if audible.is_empty() {
            return;
        }
        renderer.on_start_processing();
        renderer.process(audible, channels);
        if self.mixed < ramp * 2 && ports.master_muted() {
            audible.fill(0.0);
        }
        for frame in audible.chunks_mut(width) {
            if self.mixed == ramp * 2 {
                break;
            }
            let gain = (self.mixed - ramp) as f32 / ramp as f32;
            for sample in frame {
                *sample *= gain;
            }
            self.mixed += 1;
        }
    }
}

impl Drop for Loan {
    fn drop(&mut self) {
        if let Some(renderer) = self.renderer.take()
            && let Some(shared) = self.line.shared.upgrade()
        {
            *shared.renderer() = Some(renderer);
        }
        // Without its callback a stream plays nothing more, whether or not the system reported an error.
        self.line.broke();
    }
}

/// Lets a stream report that its device is lost.
#[derive(Clone)]
pub(crate) struct Line {
    number: u32,
    broken: Arc<AtomicBool>,
    stale: Arc<AtomicBool>,
    /// Counts the stream's callbacks.
    pulse: Arc<AtomicU32>,
    // A failed registration can retain the callback forever. It must not keep the mixer alive.
    shared: std::sync::Weak<Shared>,
}

impl Line {
    /// The stream plays no more. Any thread may call it, also after another stream took over.
    pub fn broke(&self) {
        self.broken.store(true, Ordering::SeqCst);
        self.hang_up();
    }

    /// The stream still plays, but another one is to take its place at the next check.
    pub fn stale(&self) {
        self.stale.store(true, Ordering::SeqCst);
    }

    fn hang_up(&self) {
        if let Some(shared) = self.shared.upgrade() {
            let _ =
                shared
                    .live
                    .compare_exchange(self.number, 0, Ordering::SeqCst, Ordering::SeqCst);
        }
    }
}

struct Playing {
    _stream: Box<dyn Any + Send>,
    line: Line,
    found: Found,
    opened_at: std::time::Instant,
    /// [`Line::pulse`] at the last check.
    pulse: u32,
    /// Checks in a row without a callback.
    stalled: u32,
}

/// Holds the stream, on a thread of its own: opening a device can take long, and the system calls block.
struct Keeper {
    driver: Box<dyn Driver>,
    shared: Arc<Shared>,
    rate: u32,
    opened: u32,
    playing: Option<Playing>,
    beat: u32,
    /// Checks in a row without a device that plays.
    missing: u32,
    /// The log says that there is no device.
    told: bool,
}

impl Keeper {
    fn new(driver: Box<dyn Driver>, shared: Arc<Shared>, renderer: Renderer, rate: u32) -> Self {
        *shared.renderer() = Some(renderer);
        Self {
            driver,
            shared,
            rate,
            opened: 0,
            playing: None,
            beat: 0,
            missing: 0,
            told: false,
        }
    }

    fn open(&mut self) -> Result<(), Error> {
        let found = self.driver.find()?;
        {
            let mut place = self.shared.renderer();
            let Some(renderer) = place.as_mut() else {
                // The old stream is still closing.
                return Err(Error::NoDefaultOutputDevice);
            };
            if found.rate != self.rate {
                renderer.on_change_sample_rate(found.rate);
                self.rate = found.rate;
            }
        }
        self.opened = self.opened.wrapping_add(1).max(1);
        let line = Line {
            number: self.opened,
            broken: Arc::default(),
            stale: Arc::default(),
            pulse: Arc::default(),
            shared: Arc::downgrade(&self.shared),
        };
        let loan = Loan {
            renderer: None,
            mixed: 0,
            rested: 0,
            rate: found.rate,
            line: line.clone(),
        };
        self.shared.starting.store(line.number, Ordering::SeqCst);
        let stream = self.driver.open(loan, line.clone())?;
        self.shared.live.store(self.opened, Ordering::SeqCst);
        // The device may have gone before the line above.
        if line.broken.load(Ordering::SeqCst) {
            line.hang_up();
            return Err(Error::NoDefaultOutputDevice);
        }
        self.playing = Some(Playing {
            _stream: stream,
            line,
            found,
            // wall-clock: minimum startup time before replacing a silent device
            opened_at: std::time::Instant::now(),
            pulse: 0,
            stalled: 0,
        });
        Ok(())
    }

    /// Closes a stream that lost its device or plays on the wrong one, and opens the default device if there is one.
    /// Returns the time to the next check.
    fn check(&mut self) -> Duration {
        if self.shared.resting.load(Ordering::SeqCst) {
            // Waking up ends the wait early.
            return PATIENT_CHECK;
        }
        if self.shared.interrupted.load(Ordering::SeqCst) {
            if let Some(playing) = &mut self.playing {
                playing.stalled = 0;
            }
            return CHECK;
        }
        let beat = self.shared.beat.load(Ordering::Relaxed);
        let mut frames = std::mem::replace(&mut self.beat, beat) != beat;
        if self.shared.woken.swap(false, Ordering::SeqCst) {
            frames = true;
            self.missing = 0;
        }
        if let Some(playing) = &mut self.playing {
            let pulse = playing.line.pulse.load(Ordering::Relaxed);
            let plays = std::mem::replace(&mut playing.pulse, pulse) != pulse;
            if plays {
                playing.stalled = 0;
            } else if frames {
                playing.stalled += 1;
            }
            let lost = self.shared.live.load(Ordering::SeqCst) != playing.line.number
                || playing.line.stale.load(Ordering::SeqCst)
                || stalled(playing.stalled, pulse, playing.opened_at.elapsed());
            let moved = !lost
                && self.driver.watched()
                && (self.driver.find()).is_ok_and(|found| found != playing.found);
            if !lost && !moved {
                if plays {
                    self.missing = 0;
                    if std::mem::take(&mut self.told) {
                        log::info!("the sound device is back");
                    }
                }
                return self.pace();
            }
            self.shared.live.store(0, Ordering::SeqCst);
            drop(self.playing.take());
        } else if !frames {
            // The game stands still, perhaps on a sleeping computer: leave the hardware alone.
            return self.wait();
        }
        self.attempt()
    }

    /// Opens the default device. Returns the time to the next check.
    fn attempt(&mut self) -> Duration {
        match self.open() {
            // Only a callback shows that it plays. A device that opens and fails again and again is a missing one.
            Ok(()) => {}
            Err(error) => {
                if !std::mem::replace(&mut self.told, true) {
                    log::warn!("no sound device to play on, looking for one: {error}");
                }
            }
        }
        self.wait()
    }

    /// Counts a check without a device that plays and returns the time to the next one.
    fn wait(&mut self) -> Duration {
        self.missing = self.missing.saturating_add(1);
        self.pace()
    }

    /// The time to the next check, longer after a minute without a device that plays.
    fn pace(&self) -> Duration {
        if self.missing > EAGER_CHECKS {
            PATIENT_CHECK
        } else {
            CHECK
        }
    }

    /// Runs a step that calls into the system. Some of its libraries panic, for example when the audio service is gone
    /// while a stream closes. The stream then counts as lost, and the next check goes on.
    fn guarded(&mut self, step: fn(&mut Self) -> Duration) -> Duration {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step(self)))
            .unwrap_or_else(|_| self.wait())
    }

    /// The first attempt. Only a stream it opens has the number [`FIRST`].
    fn begin(&mut self) -> Duration {
        self.driver.prepare();
        let wait = self.attempt();
        self.opened = self.opened.max(FIRST);
        wait
    }

    fn run(mut self) {
        let mut wait = self.guarded(Self::begin);
        // A panic on the way may have left it.
        self.opened = self.opened.max(FIRST);
        // wall-clock: bounded wait for a device that has just started
        let start = std::time::Instant::now();
        self.shared.wait_for_callback(|| {
            std::thread::sleep(Duration::from_millis(1));
            start.elapsed()
        });
        self.shared.opening.store(false, Ordering::SeqCst);
        loop {
            std::thread::park_timeout(wait);
            if self.shared.stop.load(Ordering::SeqCst) {
                return;
            }
            wait = self.guarded(Self::check);
        }
    }
}

/// The output's end of the keeper.
pub(crate) struct Speaker {
    shared: Arc<Shared>,
    /// The stream that played at the last call of [`Speaker::running`].
    seen: AtomicU32,
    driver: Option<Box<dyn Driver>>,
    thread: Option<std::thread::Thread>,
    /// Most tests have no thread and call [`Speaker::check`].
    #[cfg(test)]
    keeper: Option<Box<Keeper>>,
}

impl Speaker {
    /// The keeper makes the first device lookup under its panic guard and adjusts the rate there.
    pub fn setup(driver: Box<dyn Driver>) -> (Self, u32) {
        let speaker = Self {
            shared: Arc::default(),
            seen: AtomicU32::new(0),
            driver: Some(driver),
            thread: None,
            #[cfg(test)]
            keeper: None,
        };
        (speaker, RATE)
    }

    /// Starts to open the device on the keeper's thread and returns at once: the system can take seconds. Without a
    /// device, the keeper goes on looking for one.
    ///
    /// # Errors
    /// Fails if the thread cannot start.
    ///
    /// # Panics
    /// The speaker starts once.
    pub fn start(&mut self, renderer: Renderer) -> Result<(), Error> {
        let driver = self.driver.take().expect("a speaker starts once");
        let keeper = Keeper::new(driver, Arc::clone(&self.shared), renderer, RATE);
        self.shared.opening.store(true, Ordering::SeqCst);
        #[cfg(test)]
        if keeper.driver.opener() != tests::Opener::Thread {
            let now = keeper.driver.opener() == tests::Opener::Start;
            self.keeper = Some(Box::new(keeper));
            if now {
                self.open_first();
            }
            return Ok(());
        }
        let thread = std::thread::Builder::new()
            .name("sound device".into())
            .spawn(move || keeper.run())
            .map_err(|error| {
                cpal::Error::with_message(ErrorKind::ResourceExhausted, error.to_string())
            })?;
        self.thread = Some(thread.thread().clone());
        Ok(())
    }

    /// The first attempt to open the device, as the keeper's thread makes it.
    #[cfg(test)]
    pub(crate) fn open_first(&mut self) {
        let keeper = self.keeper.as_mut().expect("started");
        keeper.guarded(Keeper::begin);
        keeper.opened = keeper.opened.max(FIRST);
        self.shared.opening.store(false, Ordering::SeqCst);
    }

    /// Whether the first attempt to open the device still goes on, so that sounds can wait for it.
    pub(crate) fn opening(&self) -> bool {
        self.shared.opening.load(Ordering::SeqCst) && !self.interrupted()
    }

    /// Whether the first stream is there and only silent because the app is in the background.
    pub(crate) fn first_rests(&self) -> bool {
        !self.interrupted()
            && self.shared.resting.load(Ordering::SeqCst)
            && self.shared.live.load(Ordering::SeqCst) == FIRST
    }

    /// As if [`Speaker::running`] had seen the first stream.
    pub(crate) fn saw_first(&self) {
        self.seen.store(FIRST, Ordering::Relaxed);
    }

    /// Lets the first stream play as soon as it opens, without an acknowledgement: the game may be busy loading.
    /// Call it with a finished mixer, before anything is played.
    pub(crate) fn expect_first(&self, ports: &Arc<crate::layout::Ports>) {
        self.shared.ports.get_or_init(|| Arc::clone(ports));
        self.shared.known.store(FIRST, Ordering::SeqCst);
    }

    /// Whether the sounds given to the mixer for the first stream would come too late: it did not open or is gone, a
    /// call holds the session, or the app is in the background.
    pub(crate) fn first_missed(&self) -> bool {
        self.interrupted()
            || self.shared.resting.load(Ordering::SeqCst)
            || (!self.shared.opening.load(Ordering::SeqCst)
                && self.shared.live.load(Ordering::SeqCst) != FIRST)
    }

    /// Whether a device plays, and the app is not in the background. Call it once a frame: without frames nobody looks for a missing device. False once for
    /// a stream that replaced another between two calls. The caller then clears the mixer of what must not sound late,
    /// and its next call lets the new stream play.
    pub fn running(&self) -> bool {
        self.shared.beat.fetch_add(1, Ordering::Relaxed);
        let live = self.shared.live.load(Ordering::SeqCst);
        let seen = self.seen.load(Ordering::Relaxed);
        if live == 0
            || self.shared.resting.load(Ordering::SeqCst)
            || self.shared.interrupted.load(Ordering::SeqCst)
            || self.shared.resuming.load(Ordering::SeqCst)
            || self.shared.starting.load(Ordering::SeqCst) != 0
            // A restart between observations can revoke the acknowledgement on the same line.
            || (seen != 0 && (seen != live || self.shared.known.load(Ordering::SeqCst) != seen))
        {
            self.seen.store(0, Ordering::Relaxed);
            return false;
        }
        self.seen.store(live, Ordering::Relaxed);
        true
    }

    /// Release only the observed stream, once its recovery commands are queued.
    pub(crate) fn acknowledge(&self, ports: &Arc<crate::layout::Ports>) {
        self.shared.ports.get_or_init(|| Arc::clone(ports));
        self.shared
            .known
            .store(self.seen.load(Ordering::Relaxed), Ordering::SeqCst);
    }

    /// Whether an interruption stopped the output and it does not play again yet.
    pub(crate) fn interrupted(&self) -> bool {
        self.shared.interrupted.load(Ordering::SeqCst)
            || self.shared.resuming.load(Ordering::SeqCst)
    }

    #[cfg(any(target_os = "ios", test))]
    pub(crate) fn interrupt(&self, interrupted: bool) {
        if self.shared.interrupted.load(Ordering::SeqCst) != interrupted {
            if interrupted {
                self.shared.known.store(0, Ordering::SeqCst);
            } else {
                self.shared.resuming.store(true, Ordering::SeqCst);
            }
            self.shared.interrupted.store(interrupted, Ordering::SeqCst);
        }
    }

    /// Leaves the device alone while the app is in the background. When it is back, looks at once whether the device
    /// still plays, and for a missing one as often as at first.
    pub fn rest(&self, resting: bool) {
        self.shared.resting.store(resting, Ordering::SeqCst);
        if !resting {
            self.shared.woken.store(true, Ordering::SeqCst);
            if let Some(thread) = &self.thread {
                thread.unpark();
            }
        }
    }

    /// One look at the device, as the keeper's thread takes it. Returns the time to the next one.
    #[cfg(test)]
    pub(crate) fn check(&mut self) -> Duration {
        self.keeper
            .as_mut()
            .expect("started")
            .guarded(Keeper::check)
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        // The device may still be opening, and would then play what waits for it.
        self.shared.known.store(0, Ordering::SeqCst);
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = &self.thread {
            thread.unpark();
        }
    }
}

/// The system's default device through cpal.
#[cfg(not(test))]
#[derive(Default)]
pub(crate) struct System {
    found: Option<(Device, StreamConfig)>,
    prepare: Option<Box<dyn FnOnce() + Send>>,
}

#[cfg(not(test))]
impl System {
    /// The system's devices, looked for only after `prepare` has run on the thread that opens them.
    pub fn after(prepare: Box<dyn FnOnce() + Send>) -> Self {
        Self {
            found: None,
            prepare: Some(prepare),
        }
    }
}

#[cfg(not(test))]
impl Driver for System {
    fn prepare(&mut self) {
        if let Some(prepare) = self.prepare.take() {
            prepare();
        }
    }

    fn watched(&self) -> bool {
        // On macOS a stream follows the default device alone, and asking for the device while it plays can crackle
        // (https://github.com/tesselode/kira/issues/38). Android's default device and rate are constants here, and a
        // stream reports there that its device changed.
        cfg!(not(any(target_os = "macos", target_os = "android")))
    }

    fn find(&mut self) -> Result<Found, Error> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or(Error::NoDefaultOutputDevice)?;
        let config = device.default_output_config()?.config();
        if config.sample_rate == 0 {
            // iOS without an audio session.
            return Err(Error::NoDefaultOutputDevice);
        }
        let found = Found {
            id: device
                .id()
                .map_or_else(|_| String::new(), |id| id.to_string()),
            rate: config.sample_rate,
        };
        self.found = Some((device, config));
        Ok(found)
    }

    fn open(&mut self, mut loan: Loan, line: Line) -> Result<Box<dyn Any + Send>, Error> {
        let (device, config) = self.found.take().ok_or(Error::NoDefaultOutputDevice)?;
        let channels = config.channels;
        let stream = device.build_output_stream(
            config,
            move |samples: &mut [f32], _| loan.render(samples, channels),
            // Other errors, such as an underrun, leave the stream playing. This may run on the audio thread.
            move |error| match error.kind() {
                // Another route or session category: the old stream plays until the new one is there.
                ErrorKind::StreamInvalidated if cfg!(target_os = "ios") => line.stale(),
                ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated => line.broke(),
                _ => {}
            },
            None,
        )?;
        stream.play()?;
        Ok(Box::new(stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Audio, Bus, DataPath, Emit, PlayParams,
        mix_tests::{frame, level_wave, play},
        tests::pcm_wave,
    };

    /// Who makes the first attempt to open the device.
    #[derive(Clone, Copy, Default, PartialEq)]
    pub(crate) enum Opener {
        /// The start, before it returns.
        #[default]
        Start,
        /// The test, with `open_first`.
        Test,
        /// The keeper's thread, as in a game.
        Thread,
    }

    #[derive(Default)]
    struct Desk {
        opener: Opener,
        /// Opening the device waits for this.
        busy: Option<std::sync::mpsc::Receiver<()>>,
        prepared: bool,
        device: Option<Found>,
        /// How often the device still refuses to open.
        refusals: u32,
        /// It opens, but loses every stream at once.
        broken: bool,
        /// The device waits for the test to request its first samples.
        slow: bool,
        /// The next stream to close panics.
        panics: bool,
        opens: u32,
        /// What a refused stream was given, which nobody frees.
        leaked: Vec<Loan>,
        panic_on_find: bool,
        finds: u32,
        stream: Option<(Loan, Line)>,
    }

    /// A sound device that a test plugs in, unplugs and listens to.
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Desk>>);

    impl Fake {
        fn with(id: &str) -> Self {
            let fake = Self::default();
            fake.plug(id, 48_000);
            fake
        }

        fn plug(&self, id: &str, rate: u32) {
            self.0.lock().unwrap().device = Some(Found {
                id: id.into(),
                rate,
            });
        }

        /// Takes the device away. Windows can report that twice.
        fn unplug(&self) {
            let mut desk = self.0.lock().unwrap();
            desk.device = None;
            if let Some((_, line)) = &desk.stream {
                line.broke();
                line.broke();
            }
        }

        fn refuse(&self, times: u32) {
            self.0.lock().unwrap().refusals = times;
        }

        fn finds(&self) -> u32 {
            self.0.lock().unwrap().finds
        }

        fn opens(&self) -> u32 {
            self.0.lock().unwrap().opens
        }

        /// The next 128 stereo frames the device plays, or `None` while nothing is open.
        fn hear(&self) -> Option<[f32; 256]> {
            let mut desk = self.0.lock().unwrap();
            let (loan, _) = desk.stream.as_mut()?;
            let mut samples = [0.0; 256];
            loan.render(&mut samples, 2);
            Some(samples)
        }

        /// A block at full loudness, after the quiet start of a stream.
        fn loud(&self) -> Option<[f32; 256]> {
            let ramp = ramp_frames(self.0.lock().unwrap().stream.as_ref()?.0.rate);
            for _ in 0..(2 * ramp).div_ceil(128) {
                self.hear()?;
            }
            self.hear()
        }
    }

    impl Driver for Fake {
        fn opener(&self) -> Opener {
            self.0.lock().unwrap().opener
        }

        fn prepare(&mut self) {
            self.0.lock().unwrap().prepared = true;
        }

        fn watched(&self) -> bool {
            true
        }

        fn find(&mut self) -> Result<Found, Error> {
            let mut desk = self.0.lock().unwrap();
            desk.finds += 1;
            if std::mem::take(&mut desk.panic_on_find) {
                drop(desk);
                panic!("device lookup failed");
            }
            desk.device.clone().ok_or(Error::NoDefaultOutputDevice)
        }

        fn open(&mut self, mut loan: Loan, line: Line) -> Result<Box<dyn Any + Send>, Error> {
            let busy = self.0.lock().unwrap().busy.take();
            if let Some(busy) = busy {
                // An end, so that a start that waits for the device fails its test instead of hanging.
                let _ = busy.recv_timeout(Duration::from_secs(5));
            }
            let mut desk = self.0.lock().unwrap();
            assert!(desk.prepared, "opened before it was prepared");
            if desk.refusals > 0 {
                desk.refusals -= 1;
                desk.leaked.push(loan);
                return Err(Error::NoDefaultOutputDevice);
            }
            assert!(desk.stream.is_none(), "two streams at once");
            desk.opens += 1;
            if desk.broken {
                line.broke();
            }
            if !desk.slow {
                loan.render(&mut [0.0; 256], 2);
            }
            desk.stream = Some((loan, line));
            Ok(Box::new(Open(self.clone())))
        }
    }

    struct Open(Fake);

    impl Drop for Open {
        fn drop(&mut self) {
            let panics = {
                let mut desk = self.0.0.lock().unwrap();
                desk.stream = None;
                std::mem::take(&mut desk.panics)
            };
            assert!(!panics, "the test's stream panics while it closes");
        }
    }

    const BANK: &[u8] = br#"{
        "hum":{"files":["hum.wav"],"bus":"ui","loop":true},
        "shot":{"files":["shot.wav"],"bus":"ui","limit":8},
        "line":{"files":["line.wav"],"bus":"ui","limit":2},
        "theme":{"files":["ramp.wav"],"bus":"music","stream":false}
    }"#;

    /// `ramp.wav` rises over its 240 frames, so a block tells its place. The others are a constant 0.25.
    fn audio(fake: &Fake) -> Audio {
        let mut audio = Audio::with_capacity(16);
        audio.enable_driver(Box::new(fake.clone())).unwrap();
        audio
            .load_bank_with(&DataPath::from_bytes("bank.json", BANK, 0), |file| {
                if file.ends_with("line.wav") {
                    // Half a second.
                    let mut line = pcm_wave(24_000, 1);
                    line[44..].fill(160);
                    return Ok(line.into());
                }
                if !file.ends_with("ramp.wav") {
                    return Ok(level_wave(160));
                }
                let mut ramp = pcm_wave(240, 1);
                for (index, sample) in ramp[44..].iter_mut().enumerate() {
                    *sample = 128 + (index / 4) as u8;
                }
                Ok(ramp.into())
            })
            .unwrap();
        audio
    }

    fn same(block: &[f32; 256], expected: &[f32; 256]) {
        let close = |(a, b): (&f32, &f32)| (a - b).abs() < 1e-4;
        assert!(block.iter().zip(expected).all(close), "{block:?}");
    }

    fn check(audio: &mut Audio) -> Duration {
        audio.output.as_mut().unwrap().check_device()
    }

    #[test]
    fn sound_returns_with_the_device_and_without_the_cues_played_meanwhile() {
        let fake = Fake::with("headset");
        let mut audio = audio(&fake);
        assert!(audio.has_output());
        play(&mut audio, "hum", Emit::Ui);
        let alone = fake.loud().unwrap();
        assert!(alone[255] > 0.1);

        fake.unplug();
        // The game hears of it with its next frame. Until then its cues still reach the mixer.
        for _ in 0..4 {
            play(&mut audio, "shot", Emit::Ui);
        }
        frame(&mut audio, 0.1);
        assert!(!audio.has_output());
        let shot = audio.sound("shot").unwrap();
        assert!(audio.play(shot, Emit::Ui, &PlayParams::default()).is_none());
        assert_eq!(audio.stats().dropped_while_suspended, 5);
        check(&mut audio);
        assert!(fake.hear().is_none());
        frame(&mut audio, 0.6);
        check(&mut audio);
        assert!(fake.hear().is_none());

        fake.plug("headset", 48_000);
        frame(&mut audio, 1.1);
        check(&mut audio);
        frame(&mut audio, 1.2);
        assert!(audio.has_output());
        assert_eq!(audio.active_voices(Bus::Master), 1);
        same(&fake.loud().unwrap(), &alone);
        play(&mut audio, "shot", Emit::Ui);
        assert!(fake.hear().unwrap()[255] > alone[255] + 0.1);
    }

    #[test]
    fn cues_do_not_sound_late_when_the_device_returns_before_the_next_frame() {
        let fake = Fake::with("headset");
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        let alone = fake.loud().unwrap();
        // One long frame.
        for _ in 0..4 {
            play(&mut audio, "shot", Emit::Ui);
        }
        fake.unplug();
        fake.plug("headset", 48_000);
        check(&mut audio);
        assert_eq!(fake.hear().unwrap(), [0.0; 256]);
        frame(&mut audio, 1.0);
        assert!(!audio.has_output());
        assert_eq!(fake.hear().unwrap(), [0.0; 256]);
        frame(&mut audio, 1.1);
        assert!(audio.has_output());
        assert_eq!(audio.active_voices(Bus::Master), 1);
        same(&fake.loud().unwrap(), &alone);
    }

    #[test]
    fn a_device_switch_during_a_long_frame_does_not_revive_an_old_line() {
        // The old device plays the first quarter second of a half-second line.
        // Only the rest of the frame was silent.
        for (now, resumes) in [(1.1, true), (5.0, false)] {
            let fake = Fake::with("headset");
            let mut audio = audio(&fake);
            play(&mut audio, "line", Emit::Ui);
            let mut samples = vec![0.0; 24_000];
            fake.0
                .lock()
                .unwrap()
                .stream
                .as_mut()
                .unwrap()
                .0
                .render(&mut samples, 2);
            assert!(*samples.last().unwrap() > 0.1);
            fake.unplug();
            fake.plug("speaker", 44_100);
            check(&mut audio);
            frame(&mut audio, now);
            assert!(!audio.has_output());
            frame(&mut audio, now + 0.05);
            assert!(audio.has_output());
            let heard = fake.loud().unwrap();
            assert_eq!(heard.iter().any(|s| s.abs() > 0.1), resumes, "at {now}");
            assert_eq!(audio.active_voices(Bus::Master), usize::from(resumes));
        }
    }

    #[test]
    fn a_one_shot_goes_on_if_a_device_plays_within_a_second() {
        // The second device plays in time, too late, and in time but with a frame that comes too late.
        for (plugged, seen, goes_on) in [(0.5, 1.0, true), (1.2, 1.3, false), (0.5, 5.0, false)] {
            let fake = Fake::with("headset");
            let mut audio = audio(&fake);
            play(&mut audio, "line", Emit::Ui);
            let alone = fake.loud().unwrap();
            assert!(alone[255] > 0.1);
            fake.unplug();
            // These never reached the lost device, and must not start late.
            for _ in 0..3 {
                play(&mut audio, "shot", Emit::Ui);
            }
            frame(&mut audio, 0.1);
            assert!(!audio.has_output());
            assert_eq!(audio.active_voices(Bus::Master), 1);
            let shot = audio.sound("shot").unwrap();
            assert!(audio.play(shot, Emit::Ui, &PlayParams::default()).is_none());
            assert_eq!(audio.stats().dropped_while_suspended, 4);
            check(&mut audio);
            frame(&mut audio, plugged);
            fake.plug("speaker", 48_000);
            check(&mut audio);
            frame(&mut audio, seen);
            assert!(audio.has_output());
            assert_eq!(audio.active_voices(Bus::Master), usize::from(goes_on));
            let heard = fake.loud().unwrap();
            if goes_on {
                same(&heard, &alone);
            } else {
                assert!(heard.iter().all(|s| s.abs() < 1e-4));
                assert_eq!(audio.stats().dropped_while_suspended, 5);
            }
        }
    }

    #[test]
    fn a_one_shot_ends_with_a_call_and_when_the_silence_has_lasted_a_second() {
        let fake = Fake::with("speaker");
        let mut audio = audio(&fake);
        play(&mut audio, "line", Emit::Ui);
        fake.loud().unwrap();
        audio.set_interrupted(true);
        frame(&mut audio, 0.1);
        assert_eq!(audio.active_voices(Bus::Master), 0);
        audio.set_interrupted(false);
        frame(&mut audio, 0.2);
        fake.hear().unwrap();
        frame(&mut audio, 0.3);
        assert!(audio.has_output());
        assert!(fake.loud().unwrap().iter().all(|s| s.abs() < 1e-4));

        play(&mut audio, "line", Emit::Ui);
        fake.loud().unwrap();
        fake.unplug();
        for (now, voices) in [(1.0, 1), (1.9, 1), (2.0, 0)] {
            frame(&mut audio, now);
            assert_eq!(audio.active_voices(Bus::Master), voices, "at {now}");
        }
    }

    #[test]
    fn a_call_during_a_device_switch_ends_the_old_line() {
        let fake = Fake::with("headset");
        let mut audio = audio(&fake);
        play(&mut audio, "line", Emit::Ui);
        fake.loud().unwrap();
        fake.unplug();
        frame(&mut audio, 0.1);
        check(&mut audio);
        assert_eq!(audio.active_voices(Bus::Master), 1);

        audio.set_interrupted(true);
        frame(&mut audio, 0.2);
        assert_eq!(audio.active_voices(Bus::Master), 0);
        fake.plug("speaker", 48_000);
        audio.set_interrupted(false);
        check(&mut audio);
        frame(&mut audio, 0.3);
        fake.hear().unwrap();
        frame(&mut audio, 0.4);
        assert!(audio.has_output());
        assert!(fake.loud().unwrap().iter().all(|s| s.abs() < 1e-4));
    }

    #[test]
    fn a_beat_requested_without_a_device_reports_the_remaining_wait() {
        let fake = Fake::with("headset");
        let mut audio = audio(&fake);
        let (theme, next) = (audio.sound("theme"), audio.sound("hum"));
        audio.music(theme, 0.0);
        frame(&mut audio, 0.25);
        fake.unplug();
        frame(&mut audio, 0.25);
        check(&mut audio);
        frame(&mut audio, 10.25);
        assert_eq!(
            audio.music_on(next, 0.0, 120.0, crate::Boundary::Beat),
            Some(10.5)
        );
        fake.plug("speaker", 48_000);
        check(&mut audio);
        frame(&mut audio, 10.25);
        assert_eq!(audio.music_layers()[0].map(|l| l.sound), theme);
        frame(&mut audio, 10.5);
        assert!(
            audio
                .music_layers()
                .iter()
                .flatten()
                .any(|l| Some(l.sound) == next)
        );
    }

    #[test]
    fn a_replacement_waits_for_music_commands_and_a_retired_stream_cannot_borrow() {
        let fake = Fake::with("headset");
        let mut audio = audio(&fake);
        audio.music(audio.sound("theme"), 0.0);
        fake.loud().unwrap();
        fake.unplug();
        assert_eq!(fake.hear().unwrap(), [0.0; 256]);
        frame(&mut audio, 1.0);
        audio.music(audio.sound("hum"), 0.0);
        fake.plug("speaker", 48_000);
        check(&mut audio);
        assert_eq!(audio.output.as_mut().unwrap().running(), Some(true));
        assert_eq!(fake.loud().unwrap(), [0.0; 256]);
        audio.output_running(true);
        assert!(audio.pending_music.is_none());
        fake.unplug();
        assert_eq!(fake.loud().unwrap(), [0.0; 256]);
        assert!(
            fake.0
                .lock()
                .unwrap()
                .stream
                .as_ref()
                .unwrap()
                .0
                .renderer
                .is_none()
        );
    }

    #[test]
    fn a_returning_device_starts_without_a_click_and_keeps_a_mute_set_meanwhile() {
        for muted in [false, true] {
            let fake = Fake::with("headset");
            let mut audio = audio(&fake);
            play(&mut audio, "hum", Emit::Ui);
            fake.loud().unwrap();
            fake.unplug();
            frame(&mut audio, 0.1);
            check(&mut audio);
            audio.set_muted(muted);
            fake.plug("headset", 48_000);
            frame(&mut audio, 0.2);
            check(&mut audio);
            frame(&mut audio, 0.3);
            let mut last = 0.0;
            for _ in 0..10 {
                for frame in fake.hear().unwrap().chunks(2) {
                    assert!((frame[0] - last).abs() < 0.002, "a step from {last}");
                    last = frame[0];
                    assert!(!muted || last.abs() < 1e-4, "{last} while muted");
                }
            }
            assert_eq!(last > 0.1, !muted);
        }
    }

    #[test]
    fn recovery_at_each_rate_settles_old_stops_but_keeps_a_fresh_click() {
        for rate in [8_000, 48_000, 192_000] {
            let fake = Fake::with("headset");
            let mut audio = audio(&fake);
            let hum = play(&mut audio, "hum", Emit::Ui);
            fake.loud().unwrap();
            audio.stop(hum, 2.0);
            fake.unplug();
            frame(&mut audio, 1.0);
            fake.plug("speaker", rate);
            check(&mut audio);
            frame(&mut audio, 1.1);
            play(&mut audio, "shot", Emit::Ui);
            let quiet = rate as usize / 100 * 2;
            let mut block = vec![1.0; quiet * 2];
            let mut desk = fake.0.lock().unwrap();
            desk.stream.as_mut().unwrap().0.render(&mut block, 2);
            assert!(block[..quiet].iter().all(|&s| s == 0.0));
            assert!(block[quiet..].iter().any(|&s| s > 0.05));
            assert!(
                block[quiet + quiet * 3 / 4..]
                    .iter()
                    .all(|&s| s.abs() < 1e-4)
            );
        }
    }

    #[test]
    fn a_stopped_loop_does_not_return_with_the_device() {
        // Stopped with a fade before the device goes, and while it is away.
        for before in [true, false] {
            let fake = Fake::with("headset");
            let mut audio = audio(&fake);
            let hum = play(&mut audio, "hum", Emit::Ui);
            fake.loud().unwrap();
            if before {
                audio.stop(hum, 2.0);
                assert!(fake.hear().unwrap()[255] > 0.1);
            }
            fake.unplug();
            frame(&mut audio, 0.1);
            check(&mut audio);
            audio.stop(hum, 2.0);
            frame(&mut audio, 10.0);
            fake.plug("headset", 48_000);
            check(&mut audio);
            frame(&mut audio, 10.1);
            assert!(audio.has_output());
            for _ in 0..20 {
                assert!(fake.hear().unwrap().iter().all(|s| s.abs() < 1e-4));
            }
        }
    }

    #[test]
    fn music_goes_on_where_the_device_left_it() {
        let blocks = |interrupted: bool| {
            let fake = Fake::with("headset");
            let mut audio = audio(&fake);
            audio.music(audio.sound("theme"), 0.0);
            let mut heard = vec![fake.loud().unwrap()];
            if interrupted {
                fake.unplug();
                for now in 1..40 {
                    frame(&mut audio, f64::from(now));
                    check(&mut audio);
                }
                fake.plug("monitor", 48_000);
                frame(&mut audio, 40.0);
                check(&mut audio);
                frame(&mut audio, 40.1);
            }
            heard.push(fake.loud().unwrap());
            heard
        };
        let through = blocks(false);
        assert_ne!(through[0], through[1]);
        for (block, expected) in blocks(true).iter().zip(&through) {
            same(block, expected);
        }
    }

    #[test]
    fn both_music_layers_hold_their_gain_while_the_device_is_away() {
        let fake = Fake::with("speaker");
        let mut audio = audio(&fake);
        audio.music(audio.sound("theme"), 0.0);
        audio.music(audio.sound("hum"), 2.0);
        frame(&mut audio, 1.0);
        let halfway = audio.music_layers();
        assert_eq!(halfway.map(|layer| layer.unwrap().gain), [0.5, 0.5]);
        fake.unplug();
        frame(&mut audio, 1.0);
        check(&mut audio);
        frame(&mut audio, 11.0);
        assert_eq!(audio.music_layers(), halfway);
        fake.plug("speaker", 48_000);
        check(&mut audio);
        frame(&mut audio, 12.0);
        assert_eq!(audio.music_layers(), halfway);
        frame(&mut audio, 13.0);
        assert!(audio.music_layers()[0].is_none());
        assert_eq!(audio.music_layers()[1].unwrap().gain, 1.0);
    }

    #[test]
    fn a_track_queued_for_a_beat_waits_for_that_beat_after_an_interruption() {
        let fake = Fake::with("headset");
        let mut audio = audio(&fake);
        let (theme, next) = (audio.sound("theme"), audio.sound("hum"));
        let current = |audio: &Audio| {
            let lane = audio.current_music.unwrap();
            audio.music[lane].map(|track| track.sound)
        };
        audio.music(theme, 0.0);
        frame(&mut audio, 0.25);
        // Half a beat to go.
        assert_eq!(
            audio.music_on(next, 0.0, 120.0, crate::Boundary::Beat),
            Some(0.5)
        );
        fake.unplug();
        frame(&mut audio, 0.25);
        check(&mut audio);
        frame(&mut audio, 5.0);
        assert_eq!(current(&audio), theme);
        fake.plug("headset", 48_000);
        check(&mut audio);
        frame(&mut audio, 10.25);
        frame(&mut audio, 10.375);
        assert_eq!(current(&audio), theme);
        frame(&mut audio, 10.5);
        assert_eq!(current(&audio), next);
        assert_eq!(
            audio.music_on(theme, 0.0, 120.0, crate::Boundary::Beat),
            Some(11.0)
        );
    }

    #[test]
    fn losing_output_between_frames_keeps_the_unplayed_half_beat() {
        let fake = Fake::with("headset");
        let mut audio = audio(&fake);
        let theme = audio.sound("theme");
        let next = audio.sound("hum");
        audio.music(theme, 0.0);
        assert_eq!(
            audio.music_on(next, 0.0, 120.0, crate::Boundary::Beat),
            Some(0.5)
        );
        {
            let mut desk = fake.0.lock().unwrap();
            desk.stream
                .as_mut()
                .unwrap()
                .0
                .render(&mut vec![0.0; 24_000], 2);
        }
        fake.unplug();
        fake.plug("speaker", 44_100);
        check(&mut audio);
        frame(&mut audio, 0.5);
        assert_eq!(audio.score.stopped, Some(0.25));
        frame(&mut audio, 0.5);
        assert_eq!(audio.music_layers()[0].map(|layer| layer.sound), theme);
        frame(&mut audio, 0.75);
        assert_eq!(audio.music_layers()[1].map(|layer| layer.sound), next);
    }

    #[test]
    fn a_device_that_refuses_to_open_is_tried_again() {
        let fake = Fake::with("speakers");
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        // The player picks another device, which another program holds.
        fake.plug("headset", 44_100);
        fake.refuse(2);
        for now in 1..3 {
            frame(&mut audio, f64::from(now));
            assert_eq!(check(&mut audio), CHECK);
            assert!(fake.hear().is_none());
        }
        frame(&mut audio, 3.0);
        check(&mut audio);
        frame(&mut audio, 3.1);
        assert!(audio.has_output());
        assert!(fake.loud().unwrap()[255] > 0.1);
    }

    #[test]
    fn a_callback_leaked_by_a_failed_open_has_no_renderer() {
        let fake = Fake::with("speakers");
        fake.refuse(1);
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        frame(&mut audio, 1.0);
        check(&mut audio);
        frame(&mut audio, 1.1);
        let mut late = [1.0; 256];
        fake.0.lock().unwrap().leaked[0].render(&mut late, 2);
        assert_eq!(late, [0.0; 256]);
        assert!(fake.loud().unwrap()[255] > 0.1);
        let shared = fake.0.lock().unwrap().leaked[0].line.shared.clone();
        assert!(shared.upgrade().is_some());
        drop(audio);
        assert!(shared.upgrade().is_none());
        late.fill(1.0);
        fake.0.lock().unwrap().leaked[0].render(&mut late, 2);
        assert_eq!(late, [0.0; 256]);
    }

    #[test]
    fn a_game_started_without_a_device_plays_on_the_first_one() {
        let fake = Fake::default();
        let mut audio = audio(&fake);
        assert!(!audio.has_output());
        play(&mut audio, "hum", Emit::Ui);
        audio.music(audio.sound("theme"), 0.0);
        let shot = audio.sound("shot").unwrap();
        assert!(audio.play(shot, Emit::Ui, &PlayParams::default()).is_none());
        frame(&mut audio, 1.0);
        check(&mut audio);
        assert!(fake.hear().is_none());

        fake.plug("headset", 44_100);
        frame(&mut audio, 2.0);
        check(&mut audio);
        frame(&mut audio, 2.1);
        assert!(audio.has_output());
        assert!(audio.music_layers()[0].is_some());
        assert_eq!(audio.active_voices(Bus::Master), 1);
        assert!(fake.loud().unwrap()[255] > 0.1);
    }

    #[test]
    fn a_missing_device_is_looked_for_less_often_after_a_minute_and_never_without_frames() {
        let fake = Fake::with("headset");
        let mut audio = audio(&fake);
        fake.hear().unwrap();
        assert_eq!(check(&mut audio), CHECK);
        fake.unplug();
        let mut waited = Duration::ZERO;
        let mut now = 0.0;
        while waited < Duration::from_secs(60) {
            now += 0.5;
            frame(&mut audio, now);
            let wait = check(&mut audio);
            assert_eq!(wait, CHECK);
            waited += wait;
        }
        frame(&mut audio, now + 1.0);
        assert_eq!(check(&mut audio), PATIENT_CHECK);
        let finds = fake.finds();
        for _ in 0..10 {
            assert_eq!(check(&mut audio), PATIENT_CHECK);
        }
        assert_eq!(fake.finds(), finds);
        // The first frames after that find it again.
        fake.plug("headset", 48_000);
        frame(&mut audio, now + 2.0);
        check(&mut audio);
        frame(&mut audio, now + 3.0);
        assert!(audio.has_output());
        fake.hear().unwrap();
        assert_eq!(check(&mut audio), CHECK);
    }

    #[test]
    fn a_stream_that_ends_without_a_report_is_opened_again() {
        let fake = Fake::with("speakers");
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        fake.hear().unwrap();
        // The system's thread for it ends and drops the callback, while the device stays the same.
        drop(fake.0.lock().unwrap().stream.take());
        frame(&mut audio, 1.0);
        assert!(!audio.has_output());
        check(&mut audio);
        frame(&mut audio, 1.1);
        assert!(audio.has_output());
        assert!(fake.loud().unwrap()[255] > 0.1);
    }

    #[test]
    fn a_panic_on_the_first_lookup_does_not_end_the_search() {
        let fake = Fake::with("speaker");
        fake.0.lock().unwrap().panic_on_find = true;
        let mut audio = audio(&fake);
        assert!(!audio.has_output());
        assert_eq!(fake.finds(), 1);
        play(&mut audio, "hum", Emit::Ui);
        fake.plug("speaker", 44_100);
        frame(&mut audio, 0.5);
        check(&mut audio);
        frame(&mut audio, 0.6);
        assert!(audio.has_output());
        assert!(fake.loud().unwrap()[255] > 0.1);
    }

    #[test]
    fn a_panic_while_a_stream_closes_does_not_end_the_search() {
        let fake = Fake::with("headset");
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        fake.0.lock().unwrap().panics = true;
        fake.unplug();
        fake.plug("speaker", 48_000);
        for now in 1..4 {
            frame(&mut audio, f64::from(now));
            check(&mut audio);
        }
        assert!(audio.has_output());
        assert!(fake.loud().unwrap()[255] > 0.1);
    }

    #[test]
    fn a_slow_device_gets_fifteen_seconds_and_only_plays_after_its_first_callback() {
        let fake = Fake::with("headset");
        assert!(!stalled(30, 0, Duration::from_millis(14_999)));
        assert!(stalled(30, 0, Duration::from_secs(15)));
        assert!(stalled(8, 1, Duration::from_secs(4)));
        fake.0.lock().unwrap().slow = true;
        let mut audio = audio(&fake);
        assert!(!audio.has_output());
        play(&mut audio, "hum", Emit::Ui);
        let shot = audio.sound("shot").unwrap();
        for tick in 1..30 {
            frame(&mut audio, f64::from(tick) * 0.5);
            check(&mut audio);
            assert!(!audio.has_output());
            assert!(audio.play(shot, Emit::Ui, &PlayParams::default()).is_none());
        }
        assert_eq!(fake.opens(), 1);
        assert_eq!(fake.hear().unwrap(), [0.0; 256]);
        frame(&mut audio, 15.0);
        assert!(audio.has_output());
        assert_eq!(audio.active_voices(Bus::Master), 1);
        assert!(fake.loud().unwrap()[255] > 0.1);
    }

    #[test]
    fn a_sound_before_the_first_frame_plays_once_the_device_asks_for_samples() {
        let slow = || {
            let fake = Fake::with("headset");
            fake.0.lock().unwrap().slow = true;
            let audio = audio(&fake);
            assert!(!audio.has_output());
            (fake, audio)
        };
        let (fake, mut one_shot) = slow();
        let shot = one_shot.sound("shot").unwrap();
        let try_shot = |audio: &mut Audio| audio.play(shot, Emit::Ui, &PlayParams::default());
        assert!(try_shot(&mut one_shot).is_none());
        fake.hear().unwrap();
        assert!(try_shot(&mut one_shot).is_some());
        assert!(one_shot.has_output());
        assert!((0..8).any(|_| fake.hear().unwrap().iter().any(|&s| s > 0.05)));

        let (fake, mut music) = slow();
        music.music(music.sound("hum"), 0.0);
        fake.hear().unwrap();
        // It replaces the track that still waits, which must not start first.
        let theme = music.sound("theme");
        music.music(theme, 0.0);
        assert!(music.has_output());
        assert_eq!(music.music_layers()[0].map(|layer| layer.sound), theme);
        assert!(music.music_layers()[1].is_none());
    }

    /// A game that has started while its device is still being opened.
    fn early(id: &str) -> (Fake, Audio) {
        let fake = Fake::with(id);
        fake.0.lock().unwrap().opener = Opener::Test;
        let audio = audio(&fake);
        (fake, audio)
    }

    fn open_first(audio: &mut Audio) {
        audio.output.as_mut().unwrap().open_first();
    }

    #[test]
    fn a_device_that_takes_long_to_open_does_not_hold_up_the_start() {
        let fake = Fake::with("headset");
        let (release, busy) = std::sync::mpsc::channel();
        {
            let mut desk = fake.0.lock().unwrap();
            desk.opener = Opener::Thread;
            desk.busy = Some(busy);
        }
        let mut audio = audio(&fake);
        assert_eq!(fake.opens(), 0, "the start waited for the device");
        assert!(!audio.has_output());
        play(&mut audio, "shot", Emit::Ui);
        release.send(()).unwrap();
        // The game is busy: no frame, no other call.
        // wall-clock: a real thread opens the device
        let start = std::time::Instant::now();
        while fake.opens() == 0 || audio.output.as_mut().unwrap().opening() {
            assert!(start.elapsed() < Duration::from_secs(10), "never opened");
            std::thread::yield_now();
        }
        assert!((0..8).any(|_| fake.hear().unwrap().iter().any(|&s| s > 0.05)));
    }

    #[test]
    fn what_is_played_while_the_first_device_opens_is_not_lost() {
        let (one, mut single) = early("headset");
        play(&mut single, "line", Emit::Ui);
        open_first(&mut single);
        let single = one.loud().unwrap()[255];

        let (fake, mut audio) = early("headset");
        play(&mut audio, "line", Emit::Ui);
        let theme = audio.sound("theme");
        audio.music(theme, 0.0);
        frame(&mut audio, 1.0);
        // Another cue, well after the start.
        play(&mut audio, "line", Emit::Ui);
        frame(&mut audio, 2.5);
        assert!(!audio.has_output());
        assert_eq!(audio.active_voices(Bus::Master), 2);
        assert!(audio.music_layers()[0].is_none());

        open_first(&mut audio);
        let both = fake.loud().unwrap()[255];
        assert!(single > 0.1 && (both - 2. * single).abs() < 0.01, "{both}");
        frame(&mut audio, 2.6);
        assert!(audio.has_output());
        assert_eq!(audio.music_layers()[0].map(|layer| layer.sound), theme);
        assert_eq!(audio.stats().dropped_while_suspended, 0);
        assert_eq!(audio.stats().expired_before_unlock, 0);
        // An unplugged device still has its second of grace.
        fake.unplug();
        frame(&mut audio, 2.7);
        assert!(audio.active_voices(Bus::Master) >= 1);
    }

    #[test]
    fn cues_for_a_first_device_that_does_not_open_never_sound_on_the_next_one() {
        // With and without a frame between the failure and the next device.
        for noticed in [true, false] {
            let (fake, mut audio) = early("headset");
            fake.refuse(1);
            play(&mut audio, "hum", Emit::Ui);
            for _ in 0..4 {
                play(&mut audio, "shot", Emit::Ui);
            }
            open_first(&mut audio);
            if noticed {
                frame(&mut audio, 0.5);
                assert_eq!(audio.active_voices(Bus::Master), 1);
            }
            audio.output.as_mut().unwrap().running();
            check(&mut audio);
            assert_eq!(fake.opens(), 1);
            assert_eq!(fake.hear().unwrap(), [0.0; 256]);
            frame(&mut audio, 1.0);
            assert!(audio.has_output());
            assert_eq!(audio.active_voices(Bus::Master), 1);
            assert_eq!(audio.stats().dropped_while_suspended, 4);
            let alone = fake.loud().unwrap()[255];
            assert!((0.1..0.3).contains(&alone), "{alone}");
        }
    }

    #[test]
    fn no_device_at_the_start_drops_the_early_cues_too() {
        let (fake, mut audio) = early("headset");
        fake.unplug();
        play(&mut audio, "shot", Emit::Ui);
        open_first(&mut audio);
        fake.plug("speakers", 44_100);
        // The first stream that opens is not the first attempt's.
        audio.output.as_mut().unwrap().running();
        check(&mut audio);
        assert_eq!(fake.opens(), 1);
        assert_eq!(fake.loud().unwrap(), [0.0; 256]);
        frame(&mut audio, 1.0);
        assert_eq!(audio.active_voices(Bus::Master), 0);
        assert_eq!(fake.loud().unwrap(), [0.0; 256]);
    }

    #[test]
    fn a_rig_cue_for_a_first_device_that_does_not_open_is_dropped_too() {
        for opens in [false, true] {
            let (fake, mut audio) = early("headset");
            fake.refuse(u32::from(!opens));
            play(&mut audio, "line", Emit::Rig(crate::RigId(1)));
            // The update that places it on its rig.
            let time = crate::FrameTime {
                now: 0.1,
                ..Default::default()
            };
            audio.update_spatial(
                time,
                crate::Vec3::ZERO.into(),
                &crate::mix_tests::RigAt(crate::Vec3::ZERO),
                &[],
            );
            assert_eq!(audio.active_voices(Bus::Master), 1);
            open_first(&mut audio);
            frame(&mut audio, 0.2);
            check(&mut audio);
            frame(&mut audio, 0.3);
            frame(&mut audio, 0.4);
            assert!(audio.has_output());
            assert_eq!(audio.active_voices(Bus::Master), usize::from(opens));
        }
    }

    #[test]
    fn an_early_cue_is_dropped_by_the_background_without_a_frame_there() {
        let (fake, mut audio) = early("headset");
        play(&mut audio, "line", Emit::Ui);
        audio.set_suspended(true);
        open_first(&mut audio);
        fake.hear();
        audio.set_suspended(false);
        for _ in 0..16 {
            assert_eq!(fake.hear().unwrap(), [0.0; 256]);
        }
    }

    #[test]
    fn what_waits_for_the_first_device_survives_the_background_before_the_game_looked() {
        // The device stays, or another takes its place while the app is away.
        for replaced in [false, true] {
            let (fake, mut audio) = early("headset");
            play(&mut audio, "line", Emit::Ui);
            play(&mut audio, "hum", Emit::Ui);
            play(&mut audio, "shot", Emit::Rig(crate::RigId(1)));
            let time = crate::FrameTime {
                now: 0.1,
                ..Default::default()
            };
            audio.update_spatial(
                time,
                crate::Vec3::ZERO.into(),
                &crate::mix_tests::RigAt(crate::Vec3::ZERO),
                &[],
            );
            open_first(&mut audio);
            assert!(fake.loud().unwrap()[255] > 0.1);
            audio.set_suspended(true);
            if replaced {
                fake.unplug();
                fake.plug("speakers", 48_000);
            }
            audio.set_suspended(false);
            check(&mut audio);
            // The line has half a second, and the clock stood still in the background.
            for now in [5.0, 5.1, 5.2] {
                frame(&mut audio, now);
            }
            assert!(audio.has_output());
            for _ in 0..200 {
                fake.hear();
            }
            frame(&mut audio, 5.7);
            assert_eq!(audio.active_voices(Bus::Master), 1, "the loop alone");
            assert!(fake.hear().unwrap()[255] > 0.1);
        }
    }

    #[test]
    fn a_first_device_replaced_before_the_game_looked_passes_its_cue_on() {
        for played in [true, false] {
            let (fake, mut audio) = early("headset");
            play(&mut audio, "line", Emit::Ui);
            open_first(&mut audio);
            if played {
                assert!(fake.loud().unwrap()[255] > 0.1);
            }
            fake.unplug();
            fake.plug("speakers", 48_000);
            check(&mut audio);
            assert_eq!(fake.opens(), 2);
            for now in [0.1, 0.2] {
                frame(&mut audio, now);
            }
            assert!(audio.has_output());
            assert_eq!(audio.active_voices(Bus::Master), usize::from(played));
            assert_eq!(fake.loud().unwrap()[255] > 0.1, played);
        }
    }

    #[test]
    fn a_cue_stopped_before_the_first_device_opens_makes_no_sound() {
        let (fake, mut audio) = early("headset");
        let shot = audio.sound("line").unwrap();
        let voice = audio.play(shot, Emit::Ui, &PlayParams::default()).unwrap();
        audio.stop(voice, 0.15);
        open_first(&mut audio);
        for _ in 0..16 {
            assert_eq!(fake.hear().unwrap(), [0.0; 256]);
        }
    }

    #[test]
    fn early_cues_do_not_wait_for_an_app_in_the_background_or_a_call() {
        for call in [false, true] {
            let (fake, mut audio) = early("headset");
            play(&mut audio, "shot", Emit::Ui);
            if call {
                audio.set_interrupted(true);
            } else {
                audio.set_suspended(true);
            }
            let shot = audio.sound("shot").unwrap();
            open_first(&mut audio);
            frame(&mut audio, 5.0);
            assert!(audio.play(shot, Emit::Ui, &PlayParams::default()).is_none());
            if call {
                audio.set_interrupted(false);
            } else {
                audio.set_suspended(false);
            }
            fake.hear();
            check(&mut audio);
            frame(&mut audio, 5.1);
            frame(&mut audio, 5.2);
            assert!(audio.has_output());
            assert_eq!(audio.active_voices(Bus::Master), 0);
            assert_eq!(fake.loud().unwrap(), [0.0; 256]);
        }
    }

    #[test]
    fn the_start_waits_for_the_first_callback_but_not_for_ever() {
        let shared = Shared::default();
        // Looks at the clock until the wait ends. The device calls back during look `plays_at`.
        let looks = |plays_at: u32| {
            let mut looks = 0;
            shared.wait_for_callback(|| {
                looks += 1;
                if looks == plays_at {
                    shared.starting.store(0, Ordering::SeqCst);
                }
                assert!(looks < 1000, "the wait has no end");
                Duration::from_millis(10) * looks
            });
            looks
        };
        shared.starting.store(1, Ordering::SeqCst);
        assert_eq!(looks(0), 0, "no stream opened");
        shared.live.store(1, Ordering::SeqCst);
        assert_eq!(looks(0), 25, "the device never calls");
        assert_eq!(looks(3), 3);
        assert_eq!(looks(0), 0, "the device plays");
    }

    #[test]
    fn a_stream_that_stands_still_is_opened_again_but_not_a_slow_one() {
        let fake = Fake::with("speakers");
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        let mut now = 0.0;
        let mut checks = |audio: &mut Audio, count: u32| {
            for _ in 0..count {
                now += 0.5;
                frame(audio, now);
                check(audio);
            }
        };
        for _ in 0..5 {
            fake.hear().unwrap();
            checks(&mut audio, STALLED_CHECKS);
        }
        assert_eq!(fake.opens(), 1);
        // A game that stands still too says nothing about the stream.
        for _ in 0..100 {
            check(&mut audio);
        }
        assert_eq!(fake.opens(), 1);
        checks(&mut audio, 1);
        assert_eq!(fake.opens(), 2);
        checks(&mut audio, 2);
        assert!(fake.loud().unwrap()[255] > 0.1);
    }

    #[test]
    fn a_stream_that_the_system_pauses_during_a_call_stays() {
        let fake = Fake::with("speaker");
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        let alone = fake.loud().unwrap();
        frame(&mut audio, 1.0);
        play(&mut audio, "shot", Emit::Ui);
        audio.set_interrupted(true);
        let shot = audio.sound("shot").unwrap();
        for now in 1..100 {
            frame(&mut audio, f64::from(now));
            check(&mut audio);
            assert!(!audio.has_output());
            assert!(audio.play(shot, Emit::Ui, &PlayParams::default()).is_none());
            assert_eq!(audio.score.stopped, Some(1.0));
        }
        assert_eq!(fake.opens(), 1);
        audio.set_interrupted(false);
        frame(&mut audio, 100.0);
        assert!(!audio.has_output());
        assert_eq!(fake.hear().unwrap(), [0.0; 256]);
        frame(&mut audio, 100.1);
        assert!(audio.has_output());
        assert_eq!(fake.hear().unwrap(), [0.0; 256]);
        same(&fake.loud().unwrap(), &alone);
        assert!(fake.loud().unwrap()[255] > 0.1);

        // Both notices can reach audio before the next frame.
        audio.set_interrupted(true);
        audio.set_interrupted(false);
        assert_eq!(fake.hear().unwrap(), [0.0; 256]);
        frame(&mut audio, 101.0);
        assert!(!audio.has_output());
        frame(&mut audio, 101.1);
        assert!(audio.has_output());
        same(&fake.loud().unwrap(), &alone);
    }

    #[test]
    fn a_stream_that_does_not_restart_after_a_call_is_replaced() {
        let fake = Fake::with("speaker");
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        fake.loud().unwrap();
        audio.set_interrupted(true);
        frame(&mut audio, 1.0);
        check(&mut audio);
        audio.set_interrupted(false);
        for tick in 0..=STALLED_CHECKS {
            frame(&mut audio, 2.0 + f64::from(tick) * 0.5);
            assert!(!audio.has_output());
            check(&mut audio);
        }
        assert_eq!(fake.opens(), 2);
        fake.hear().unwrap();
        frame(&mut audio, 7.0);
        assert!(audio.has_output());
        assert!(fake.loud().unwrap()[255] > 0.1);
    }

    #[test]
    fn a_stream_with_an_old_route_plays_until_another_takes_its_place() {
        let fake = Fake::with("phone");
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        fake.loud().unwrap();
        let line = fake.0.lock().unwrap().stream.as_ref().unwrap().1.clone();
        line.stale();
        frame(&mut audio, 1.0);
        assert!(audio.has_output());
        assert!(fake.hear().unwrap()[255] > 0.1);
        // A call holds the output at that moment.
        fake.refuse(1);
        check(&mut audio);
        frame(&mut audio, 1.1);
        assert!(!audio.has_output());
        check(&mut audio);
        frame(&mut audio, 1.2);
        assert!(audio.has_output());
        assert_eq!(fake.opens(), 2);
        assert!(fake.loud().unwrap()[255] > 0.1);
    }

    #[test]
    fn a_device_that_loses_every_stream_at_once_is_tried_less_often_after_a_minute() {
        let fake = Fake::with("speakers");
        fake.0.lock().unwrap().broken = true;
        let mut audio = audio(&fake);
        let mut now = 0.0;
        let mut waited = Duration::ZERO;
        while waited < Duration::from_secs(120) {
            now += 0.5;
            frame(&mut audio, now);
            assert!(!audio.has_output());
            waited += check(&mut audio);
        }
        assert!(fake.opens() < 140, "{} streams", fake.opens());
    }

    #[test]
    fn output_installed_while_suspended_waits_for_resume_to_find_a_device() {
        let fake = Fake::default();
        let mut audio = Audio::with_capacity(4);
        audio.set_suspended(true);
        audio.enable_driver(Box::new(fake.clone())).unwrap();
        let finds = fake.finds();
        fake.plug("speaker", 48_000);
        frame(&mut audio, 1.0);
        check(&mut audio);
        assert_eq!(fake.finds(), finds);
        assert_eq!(fake.opens(), 0);

        audio.set_suspended(false);
        check(&mut audio);
        frame(&mut audio, 1.1);
        assert!(audio.has_output());
    }

    #[test]
    fn an_app_in_the_background_leaves_the_device_alone_and_looks_at_once_when_it_is_back() {
        let fake = Fake::with("headset");
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        frame(&mut audio, 0.1);
        audio.set_suspended(true);
        fake.unplug();
        fake.plug("speaker", 48_000);
        let finds = fake.finds();
        for _ in 0..200 {
            check(&mut audio);
        }
        assert_eq!(fake.finds(), finds);

        // A call still holds the output when the player comes back.
        fake.refuse(1);
        audio.set_suspended(false);
        assert_eq!(check(&mut audio), CHECK);
        assert!(fake.hear().is_none());
        frame(&mut audio, 0.2);
        check(&mut audio);
        frame(&mut audio, 0.3);
        assert!(audio.has_output());
        assert!(fake.loud().unwrap()[255] > 0.1);
    }

    #[test]
    fn a_device_that_plays_on_in_the_background_does_not_use_up_the_sound() {
        // Callbacks of `size` frames, and what is heard after them.
        let heard = |size: usize, away: usize| {
            let fake = Fake::with("phone");
            let mut audio = audio(&fake);
            audio.music(audio.sound("theme"), 0.0);
            play(&mut audio, "line", Emit::Ui);
            frame(&mut audio, 0.1);
            fake.loud().unwrap();
            audio.set_suspended(true);
            let mut block = vec![0.0; size * 2];
            for callback in 0..away {
                let mut desk = fake.0.lock().unwrap();
                desk.stream.as_mut().unwrap().0.render(&mut block, 2);
                let silent = block.iter().all(|&s| s == 0.0);
                assert!(callback * size < 1024 || silent, "sound in the background");
            }
            audio.set_suspended(false);
            frame(&mut audio, 0.1);
            assert!(audio.has_output());
            assert_eq!(audio.active_voices(Bus::Master), 1);
            fake.loud().unwrap()
        };
        let short = heard(128, 20);
        assert!(short[255] > 0.05, "the line ended in the background");
        // The line is half a second long, which is 188 blocks.
        same(&heard(128, 400), &short);
        same(&heard(4096, 1), &short);
        same(&heard(4096, 20), &short);
    }

    #[test]
    fn frames_in_the_background_start_no_one_shot_and_end_a_line_after_a_second() {
        let fake = Fake::with("phone");
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        let alone = fake.loud().unwrap();
        play(&mut audio, "line", Emit::Ui);
        frame(&mut audio, 1.0);
        fake.hear().unwrap();
        audio.set_suspended(true);
        let shot = audio.sound("shot").unwrap();
        // Before the first frame, and with frames.
        for now in [1.0, 1.1, 1.9, 2.2] {
            for _ in 0..10 {
                fake.hear().unwrap();
            }
            let dropped = audio.stats().dropped_while_suspended;
            assert!(audio.play(shot, Emit::Ui, &PlayParams::default()).is_none());
            assert_eq!(audio.stats().dropped_while_suspended, dropped + 1);
            frame(&mut audio, now);
            let voices = if now < 2.0 { 2 } else { 1 };
            assert_eq!(audio.active_voices(Bus::Master), voices, "at {now}");
        }
        audio.set_suspended(false);
        frame(&mut audio, 2.3);
        same(&fake.loud().unwrap(), &alone);
    }

    #[test]
    fn the_background_fades_out_and_back_without_a_click() {
        let fake = Fake::with("phone");
        let mut audio = audio(&fake);
        play(&mut audio, "hum", Emit::Ui);
        let mut last = fake.loud().unwrap()[254];
        let loud = last;
        for suspended in [true, false] {
            audio.set_suspended(suspended);
            for _ in 0..20 {
                for frame in fake.hear().unwrap().chunks(2) {
                    assert!((frame[0] - last).abs() < 0.01, "a step from {last}");
                    last = frame[0];
                }
            }
            let end = if suspended { 0.0 } else { loud };
            assert!((last - end).abs() < 1e-4, "{last}");
        }
    }

    #[test]
    fn a_device_missing_for_long_is_looked_for_often_again_when_the_app_is_back() {
        let fake = Fake::default();
        let mut audio = audio(&fake);
        let mut now = 0.0;
        while check(&mut audio) != PATIENT_CHECK {
            now += 0.5;
            frame(&mut audio, now);
        }
        audio.set_suspended(true);
        audio.set_suspended(false);
        assert_eq!(check(&mut audio), CHECK);
        fake.plug("speaker", 48_000);
        frame(&mut audio, now + 0.5);
        check(&mut audio);
        frame(&mut audio, now + 1.0);
        assert!(audio.has_output());
    }

    #[test]
    fn a_late_report_from_a_closed_stream_does_not_stop_the_next_one() {
        let fake = Fake::with("speakers");
        let mut audio = audio(&fake);
        let old = fake.0.lock().unwrap().stream.as_ref().unwrap().1.clone();
        fake.plug("headset", 48_000);
        check(&mut audio);
        old.broke();
        frame(&mut audio, 1.0);
        frame(&mut audio, 1.1);
        assert!(audio.has_output());
    }
}
