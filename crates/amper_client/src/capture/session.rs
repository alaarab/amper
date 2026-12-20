//! Fixed-rate offscreen capture with queued frame readback.
use crate::{
    Error,
    app::{Game, InitCx},
    glam::Mat4,
    headless::{Gpu, Headless, HeadlessConfig, Image, ScriptedInput},
};

use super::readback::Staging;

/// View and projection as separate matrices. Projection uses wgpu's [0, 1] clip depth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraMatrices {
    /// World-to-camera transform for the captured view.
    pub view: Mat4,
    /// Camera-to-clip transform using the wgpu depth range.
    pub projection: Mat4,
}

impl CameraMatrices {
    /// Converts a projection matrix (OpenGL clip depth) for the same view.
    pub fn from_opengl(view: Mat4, projection: Mat4) -> Self {
        #[rustfmt::skip]
        const DEPTH: Mat4 = Mat4::from_cols_array(&[
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 0.5, 0.0,
            0.0, 0.0, 0.5, 1.0,
        ]);
        Self {
            view,
            projection: DEPTH * projection,
        }
    }

    /// World-to-clip matrix formed by applying the view then the projection.
    pub fn view_projection(self) -> Mat4 {
        self.projection * self.view
    }
}

/// Maps a capture frame index to its exact simulation tick and fractional tick.
#[derive(Clone, Copy, Debug)]
pub struct FixedStep {
    tick: u64,
    subtick: f64,
    tick_hz: u32,
    fps: u32,
}

impl FixedStep {
    /// Anchor frame zero at a whole tick plus a fractional tick.
    ///
    /// # Errors
    ///
    /// Rejects zero rates or a subtick outside the half-open interval from zero to one.
    pub fn new(tick: u64, subtick: f64, tick_hz: u32, fps: u32) -> Result<Self, Error> {
        if !(0.0..1.0).contains(&subtick) || tick_hz == 0 || fps == 0 {
            return Err(
                "capture requires a subtick in [0, 1) and positive tick and frame rates".into(),
            );
        }
        Ok(Self {
            tick,
            subtick,
            tick_hz,
            fps,
        })
    }

    /// Output frames per second used to sample journal time.
    pub fn fps(self) -> u32 {
        self.fps
    }

    /// Games can use this in their simulation hook to advance authority and prediction to the
    /// same sample the presentation hook receives. The integer part avoids floating point drift.
    pub fn tick_at(self, frame: u64) -> (u128, f64) {
        let offset = u128::from(frame) * u128::from(self.tick_hz);
        let fps = u128::from(self.fps);
        let fraction = self.subtick + (offset % fps) as f64 / f64::from(self.fps);
        let carry = fraction.floor();
        (
            u128::from(self.tick) + offset / fps + carry as u128,
            fraction - carry,
        )
    }

    pub(crate) fn seconds_at(self, frame: u64) -> f64 {
        let (tick, subtick) = self.tick_at(frame);
        (tick as f64 + subtick) / f64::from(self.tick_hz)
    }
}

const STAGING_SLOTS: usize = 3;

/// Fixed-rate offscreen frames with FIFO GPU readback. Start the game at the matching journal
/// state when starting from a nonzero tick. The first live frame hook samples the configured origin.
pub struct Capture<G> {
    headless: Headless<G>,
    staging: [Staging; STAGING_SLOTS],
    oldest: usize,
    queued: usize,
    fps: u32,
    stepped: u64,
    mixed: u64,
}

impl<G: Game> Capture<G> {
    /// Sample rate of [`Self::frame_audio`] in stereo frames per second.
    pub const AUDIO_RATE: u32 = 48_000;

    /// Start GPU capture at the supplied fixed rate, replacing scripted intervals and optionally
    /// overriding the camera.
    ///
    /// # Errors
    ///
    /// Requires a GPU and propagates setup, camera validation and staging allocation failures.
    pub fn new(
        mut cfg: HeadlessConfig,
        step: FixedStep,
        camera: Option<CameraMatrices>,
        draw_ui: bool,
        make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error>,
    ) -> Result<Self, Error> {
        if cfg.gpu == Gpu::None {
            return Err("capture requires a headless GPU".into());
        }
        cfg.scripted_steps.clear();
        cfg.step_seconds = 1.0 / f64::from(step.fps());
        let size = cfg.size;
        let mut headless = Headless::new(cfg, make)?;
        headless.configure_capture(step, draw_ui);
        let device = &headless.offscreen()?.gpu.device;
        let allocate = || Staging::new(device, size);
        let mut capture = Self {
            staging: [allocate()?, allocate()?, allocate()?],
            headless,
            oldest: 0,
            queued: 0,
            fps: step.fps(),
            stepped: 0,
            mixed: 0,
        };
        capture.set_camera(camera)?;
        Ok(capture)
    }

    /// Pipeline creations before and after the first captured submission.
    pub fn pipeline_stats(&self) -> Option<crate::render::pipeline_stats::PipelineStartupStats> {
        self.headless.pipeline_stats()
    }

    /// Reports the D3D12 shader compiler, or an empty string on other backends. Outside the stable API.
    #[doc(hidden)]
    pub fn compiler_status(&self) -> &'static str {
        self.headless.compiler_status()
    }

    /// The adapter the frames are rendered on.
    pub fn adapter_info(&self) -> Option<crate::render::wgpu::AdapterInfo> {
        self.headless.adapter_info()
    }

    /// Pins the camera for subsequent frames. Pass None to use the game's camera.
    pub fn set_camera(&mut self, camera: Option<CameraMatrices>) -> Result<(), Error> {
        let view_projection = camera.map(CameraMatrices::view_projection);
        if view_projection.is_some_and(|matrix| !matrix.is_finite()) {
            return Err("capture camera matrices must produce a finite view-projection".into());
        }
        self.headless.set_capture_camera(
            camera
                .zip(view_projection)
                .map(|(camera, view_projection)| (camera.view, view_projection)),
        );
        Ok(())
    }

    /// Mixes the game's sound for the frames stepped since the last call, at
    /// [`Self::AUDIO_RATE`], into `out`, replacing its contents. Frame `i` covers
    /// `floor(i * rate / fps)` up to `floor((i + 1) * rate / fps)` samples, so calling this
    /// after every [`Self::push_frame`] yields a track exactly as long as the frames with
    /// each sound starting on the frame that played it. The readback ring delays images, not
    /// sound. Returns false, leaving `out` empty, unless the run was created with
    /// [`HeadlessConfig::offline_audio`].
    pub fn frame_audio(&mut self, out: &mut Vec<[f32; 2]>) -> bool {
        let samples = |frames: u64| frames * u64::from(Self::AUDIO_RATE) / u64::from(self.fps);
        let due = samples(self.stepped) - samples(self.mixed);
        out.clear();
        out.resize(due as usize, [0.0; 2]);
        if !self.headless.render_audio(out) {
            out.clear();
            return false;
        }
        self.mixed = self.stepped;
        true
    }

    /// Schedule controls for upcoming capture frames.
    pub fn input(&mut self) -> &mut ScriptedInput {
        self.headless.input()
    }

    /// Renders and queues a frame. Once the ring fills, returns the oldest frame in order.
    /// GPU waiting only occurs when reusing a slot whose copy has not completed.
    pub fn push_frame(&mut self) -> Result<Option<Image>, Error> {
        let oldest = if self.queued == STAGING_SLOTS {
            self.read_frame()?
        } else {
            None
        };
        self.headless.try_step()?;
        self.stepped += 1;
        let target = self.headless.offscreen()?;
        let next = (self.oldest + self.queued) % STAGING_SLOTS;
        self.staging[next].submit(&target.gpu, &target.color);
        self.queued += 1;
        Ok(oldest)
    }

    /// Drains the oldest queued frame, waiting for its copy if needed.
    pub fn read_frame(&mut self) -> Result<Option<Image>, Error> {
        if self.queued == 0 {
            return Ok(None);
        }
        let slot = self.oldest;
        self.oldest = (self.oldest + 1) % STAGING_SLOTS;
        self.queued -= 1;
        self.staging[slot]
            .read(&self.headless.offscreen()?.gpu.device)
            .map(Some)
    }
}
