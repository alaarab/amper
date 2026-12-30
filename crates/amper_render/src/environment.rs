//! A shareable environment. Resolve a camera override before configuring its view.
use crate::{
    Ao, GpuCx, Preset, RenderQuality, RenderSetup, Scene, SsaoNormals, SsaoSettings, Tonemapper,
    bloom::Bloom,
    exposure::Exposure,
    fog::Fog,
    geometry::ASK_AGAIN,
    pipeline_stats::{PipelineCtx, Shaders, keeping_shaders, without_waiting},
    sky::{SkyAsset, Source},
    ssao::{Horizon, Ssao},
};
use amper_client_core::Error;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use web_time::Instant;

/// Shareable sky and effects resource for a world or camera.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    /// Sky asset used to build the background source.
    pub background: SkyAsset,
    /// Lighting and post-processing choices applied to this view.
    #[serde(default)]
    pub effects: Effects,
}

/// Default environment used by cameras without their own override.
#[derive(Clone, Debug)]
pub struct WorldEnvironment {
    /// Shared sky and effects for the world.
    pub environment: Arc<Environment>,
}
impl WorldEnvironment {
    /// Selects the camera override when supplied, otherwise borrowing the world default.
    pub fn resolve<'a>(&'a self, camera: Option<&'a Environment>) -> &'a Environment {
        camera.unwrap_or(&self.environment)
    }
}

/// Per-view lighting and image controls shared by setup and frame submission.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Effects {
    /// Ambient lighting multiplier from 0 to 4.
    pub ambient_energy: f32,
    /// Whether surfaces reflect the sky, including [`Reflections::sky`](crate::Reflections::sky).
    /// Local reflection probes and screen-space hits stay.
    pub reflected_light: bool,
    /// Curve used to map scene brightness into display colours.
    pub tonemapper: Tonemapper,
    /// Manual compensation from −12 to 12 stops. Each additional stop doubles exposure.
    pub exposure_ev: f32,
    /// Request automatic exposure metering on High and Medium.
    pub auto_exposure: bool,
    /// Bloom intensity from 0 to 1, with zero disabling bloom.
    pub glow: f32,
    /// Screen-space ambient occlusion algorithm for this view. Switching on a normal
    /// prepass requires the material passes to have been built at startup.
    pub ao: Ao,
    /// Enable screen-space reflection tracing at setup on supported backends.
    pub ssr: bool,
    /// Request a short diffuse bounce when using GTAO.
    pub ssil: bool,
    /// Reserved for the probe and distance-field GI backends.
    pub gi: bool,
    /// Reserved request for signed distance field global illumination.
    pub sdfgi: bool,
    /// None inherits the scene medium. Zero disables aerial perspective.
    pub fog_density: Option<f32>,
    /// Requests volumetric integration for an existing fog medium. This flag alone does
    /// not create one.
    pub volumetric_fog: bool,
    /// Image brightness multiplier from 0 to 4.
    pub brightness: f32,
}
impl Default for Effects {
    fn default() -> Self {
        Self {
            ambient_energy: 1.,
            reflected_light: true,
            tonemapper: Tonemapper::Legacy,
            exposure_ev: 0.,
            auto_exposure: false,
            glow: 0.,
            ao: Ao::Off,
            ssr: false,
            ssil: false,
            gi: false,
            sdfgi: false,
            fog_density: None,
            volumetric_fog: true,
            brightness: 1.,
        }
    }
}
impl Effects {
    /// Validate authored values before allocating passes or submitting a frame.
    pub fn validate(self) -> Result<(), &'static str> {
        for (name, value, range) in [
            ("ambient energy", self.ambient_energy, 0.0..=4.0),
            ("exposure EV", self.exposure_ev, -12.0..=12.0),
            ("glow", self.glow, 0.0..=1.0),
            (
                "fog density",
                self.fog_density.unwrap_or_default(),
                0.0..=0.2,
            ),
            ("brightness", self.brightness, 0.0..=4.0),
        ] {
            if !range.contains(&value) {
                return Err(name);
            }
        }
        Ok(())
    }

    /// Apply allocation and pipeline choices before constructing the renderer.
    pub fn configure(self, setup: &mut RenderSetup) {
        let post = &mut setup.post;
        setup.live_environment = true;
        setup.volumetric_fog = self.volumetric_fog;
        post.tonemapper = self.tonemapper;
        post.exposure_ev = self.exposure_ev;
        post.auto_exposure = self.auto_exposure.then(Default::default);
        post.bloom = (self.glow > 0.).then(|| crate::BloomSettings {
            intensity: self.glow,
            ..Default::default()
        });
        post.ao = self.ao;
        post.ssao = (self.ao != Ao::Off).then(Default::default);
        post.ssgi = self.ssil && self.ao == Ao::Gtao;
        if self.ssr || setup.reflections.is_some() {
            setup.reflections.get_or_insert_default().screen_space = self.ssr;
        }
        setup.fog_disabled = self.fog_density == Some(0.);
        if let Some(density) = self.fog_density.filter(|&d| d > 0.) {
            setup.fog.get_or_insert_default().density = density;
        }
    }
    /// Stores these effects on the scene and applies any fog density override with the supplied
    /// ambient colour.
    pub fn apply(self, scene: &mut Scene, ambient: crate::Rgb) {
        scene.environment = Some(self);
        // Hand-configured views retain earlier writes until clear. Live views only
        // use the current camera's density, without erasing an explicit medium.
        if let Some(density) = self.fog_density {
            if density > 0. {
                scene.environment_fog = Some((density, ambient));
            } else {
                scene.environment_skip_fog = true;
            }
        }
    }
}
impl Environment {
    /// Use a cached source loaded from this resource's background.
    pub fn submit(
        &self,
        scene: &mut Scene,
        source: &Source,
        light: &mut crate::DirectionalLight,
        ambient: crate::Rgb,
    ) {
        scene.set_sky(source);
        self.background.apply_hour(light);
        self.effects.apply(scene, ambient);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Occlusion {
    pub normals: SsaoNormals,
    pub horizon: Option<Horizon>,
    pub sampling: bool,
}

impl Occlusion {
    // SSIL adds a colour copy and changes the uniform, but uses the same GTAO shader.
    fn pipeline(self) -> (bool, bool) {
        (self.normals == SsaoNormals::Prepass, self.horizon.is_some())
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Selection {
    pub bloom: bool,
    pub exposure: bool,
    pub grid: Option<bool>,
    pub ao: Option<Occlusion>,
}

impl Selection {
    fn same_pipelines(self, other: Self) -> bool {
        self.bloom == other.bloom
            && self.exposure == other.exposure
            && self.grid == other.grid
            && self.ao.map(Occlusion::pipeline) == other.ao.map(Occlusion::pipeline)
    }
}

#[derive(Default)]
pub(crate) struct Passes {
    pub bloom: Option<Bloom>,
    pub exposure: Option<Exposure>,
    pub fog: Option<Fog>,
    pub ao: Option<Ssao>,
}

// Keep only the construction inputs needed by the fullscreen passes. In particular, a
// worker never holds the scene, material programs, or targets of a possibly outdated size.
struct Build {
    missing: Selection,
    preset: Preset,
    samples: u32,
    depth: wgpu::TextureFormat,
    input: crate::PostInput,
    selective: bool,
    bloom: crate::BloomSettings,
    exposure: crate::AutoExposure,
    fog: Option<crate::FogSettings>,
    smooth_ao: bool,
    /// GL compiles beside the frames, and the build is repeated until it has finished.
    repeats: bool,
}

impl Build {
    fn run(&self, gpu: &GpuCx<'_>, cancel: &AtomicBool) -> Result<Passes, Error> {
        let running = || !cancel.load(Ordering::Relaxed);
        let device = gpu.device;
        let preset = self.preset;
        let missing = self.missing;
        Ok(Passes {
            bloom: (missing.bloom && running()).then(|| {
                Bloom::new(
                    device,
                    self.bloom,
                    device.adapter_info().backend == wgpu::Backend::Gl || preset.reduced(),
                    self.input,
                    self.selective,
                    &gpu.collector,
                    gpu.cache,
                )
            }),
            exposure: (missing.exposure && running())
                .then(|| Exposure::new(gpu, self.exposure))
                .transpose()?,
            fog: missing.grid.filter(|_| running()).map(|grid| {
                Fog::new(
                    PipelineCtx::with_cache(device, &gpu.collector, gpu.cache),
                    (preset, self.samples),
                    self.fog.as_ref().expect("requested medium"),
                    grid,
                    self.depth,
                )
            }),
            ao: missing.ao.filter(|_| running()).map(|mode| {
                Ssao::new(
                    device,
                    mode.normals,
                    (mode.horizon, self.smooth_ao),
                    preset.color_format(),
                    (self.samples, self.depth),
                    &gpu.collector,
                    gpu.cache,
                )
            }),
        })
    }

    /// None while a GL driver compiles. `unfinished` is then what the next call needs.
    fn start(
        &self,
        gpu: &GpuCx<'_>,
        cancel: &AtomicBool,
        unfinished: &mut Unfinished,
    ) -> Result<Option<Pending>, Error> {
        let validation = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let internal = gpu.device.push_error_scope(wgpu::ErrorFilter::Internal);
        let run = || self.run(gpu, cancel);
        let (passes, compiling) = if self.repeats {
            keeping_shaders(&mut unfinished.shaders, || without_waiting(run))
        } else if crate::compile::Compile::supported(gpu.device) {
            (crate::compile_aside(run), false)
        } else {
            (run(), false)
        };
        let internal = internal.pop();
        let validation = validation.pop();
        // GL reports unfinished links as failed creations. The next call finds each program again
        // by its shader modules, and a finished one only while a pipeline still uses it.
        if compiling {
            unfinished.attempt = Some(Attempt {
                requested: self.missing,
                asked: Instant::now(),
                _finished: passes.ok(),
            });
            return Ok(None);
        }
        unfinished.attempt = None;
        let passes = passes?;
        Ok(Some(Pending {
            requested: self.missing,
            check: Mutex::new(Box::pin(async move {
                if let Some(error) = internal.await.or(validation.await) {
                    return Err(error.to_string().into());
                }
                Ok(passes)
            })),
        }))
    }
}

#[cfg(target_arch = "wasm32")]
type Check = dyn Future<Output = Result<Passes, Error>>;
#[cfg(not(target_arch = "wasm32"))]
type Check = dyn Future<Output = Result<Passes, Error>> + Send;

/// What a build on GL leaves for its repetition while the driver compiles.
#[derive(Default)]
struct Unfinished {
    /// Kept for good: without them GL would start the programs again and never drop the old ones.
    shaders: Shaders,
    attempt: Option<Attempt>,
}

struct Attempt {
    requested: Selection,
    asked: Instant,
    _finished: Option<Passes>,
}

struct Pending {
    requested: Selection,
    // Only polled through &mut. Keep the native renderer Sync.
    check: Mutex<std::pin::Pin<Box<Check>>>,
}

impl Pending {
    fn poll(&mut self) -> Poll<Result<Passes, Error>> {
        #[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
        if !crate::compiled() {
            return Poll::Pending;
        }
        self.check
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct Worker {
    requested: Selection,
    cancel: Arc<AtomicBool>,
    job: std::thread::JoinHandle<Result<Option<Pending>, Error>>,
}

pub(crate) struct Live {
    enabled: bool,
    pub active: Selection,
    pub ready: bool,
    pub bloom_pending: bool,
    initial: Selection,
    preset: Preset,
    samples: u32,
    depth: wgpu::TextureFormat,
    quality: Option<RenderQuality>,
    fallback: bool,
    grid_supported: bool,
    disabled_grid: Option<bool>,
    normals: SsaoNormals,
    pub sampling: SsaoSettings,
    input: crate::PostInput,
    selective: bool,
    bloom: crate::BloomSettings,
    exposure: crate::AutoExposure,
    fog: Option<crate::FogSettings>,
    smooth_ao: bool,
    #[cfg(not(target_arch = "wasm32"))]
    threaded: bool,
    #[cfg(not(target_arch = "wasm32"))]
    worker: Option<Worker>,
    repeats: bool,
    unfinished: Unfinished,
    pending: Option<Pending>,
    failed: Option<Selection>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Live {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.cancel.store(true, Ordering::Relaxed);
            let _ = worker.job.join();
        }
    }
}

impl Live {
    /// Starts from the passes the setup built, `initial`. They stay in use until a scene asks for others.
    pub fn new(
        setup: &RenderSetup,
        quality: Option<RenderQuality>,
        (preset, samples, depth): (Preset, u32, wgpu::TextureFormat),
        device: &wgpu::Device,
        _workers: usize,
        initial: Selection,
        sampling: Option<SsaoSettings>,
    ) -> Self {
        let grid_supported = Fog::supports_grid(device, preset);
        Self {
            enabled: setup.live_environment,
            active: initial,
            ready: true,
            bloom_pending: false,
            initial,
            preset,
            samples,
            depth,
            quality,
            fallback: device.limits().max_storage_buffers_per_shader_stage == 0
                || device.adapter_info().backend == wgpu::Backend::Gl,
            grid_supported,
            disabled_grid: setup
                .fog_disabled
                .then_some(setup.volumetric_fog && grid_supported),
            normals: setup.ssao_normals,
            sampling: sampling.unwrap_or_default(),
            input: setup.post.input,
            selective: setup.highlights.overlay_queue.is_some()
                && setup.post.input == crate::PostInput::Linear,
            bloom: setup.post.bloom.unwrap_or_default(),
            exposure: setup.post.auto_exposure.unwrap_or_default(),
            fog: setup.fog.clone(),
            smooth_ao: setup.post.smooth_ao,
            #[cfg(not(target_arch = "wasm32"))]
            threaded: _workers > 1 && device.adapter_info().backend != wgpu::Backend::Gl,
            #[cfg(not(target_arch = "wasm32"))]
            worker: None,
            repeats: device.adapter_info().backend == wgpu::Backend::Gl,
            unfinished: Unfinished::default(),
            pending: None,
            failed: None,
        }
    }

    /// Whether the wanted passes are installed and nothing is being built or has failed.
    pub fn idle(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if self.worker.is_some() {
            return false;
        }
        self.ready && self.pending.is_none() && self.failed.is_none()
    }

    /// Whether this frame draws without fog.
    pub fn skip_fog(&self, scene: &Scene) -> bool {
        scene.skip_fog || (!self.enabled && scene.environment_skip_fog)
    }

    /// The fog density and colour that replace the setup's fog in this scene.
    pub fn fog_override(&self, scene: &Scene) -> Option<(f32, crate::Rgb)> {
        if self.enabled && scene.environment.and_then(|e| e.fog_density).is_none() {
            return scene.fog_override;
        }
        scene.environment_fog.or(scene.fog_override)
    }

    /// The passes this scene asks for, as far as the preset and the device allow them.
    pub fn select(&self, scene: &Scene, contacts: bool, contact_length: f32) -> Selection {
        // A setup made by hand keeps its passes, whatever effects its scenes carry.
        let Some(e) = scene.environment.filter(|_| self.enabled) else {
            let mut initial = self.initial;
            // An explicit scene medium can still use a setup that started at zero density.
            if scene.fog_override.is_some() {
                initial.grid = initial.grid.or(self.disabled_grid);
            }
            return initial;
        };
        let mut ao = self.initial.ao;
        if !contacts && self.quality.is_none_or(|q| q.ao.is_none()) {
            let (settings, normals, horizon) = crate::ssao::resolve_options(
                self.normals,
                e.ao,
                Some(self.sampling),
                e.ssil,
                self.quality,
                self.preset,
                self.fallback,
            );
            // A normal prepass needs variants for every opaque material. Never render
            // into a blank normal buffer if those programs were omitted at startup.
            let prepass = self
                .initial
                .ao
                .is_some_and(|m| m.normals == SsaoNormals::Prepass);
            let sampling = settings.is_some() && (normals != SsaoNormals::Prepass || prepass);
            ao = (sampling || contact_length > 0.).then_some(Occlusion {
                normals: if sampling {
                    normals
                } else {
                    SsaoNormals::DepthLow
                },
                horizon: if sampling { horizon } else { None },
                sampling,
            });
        }
        let medium =
            e.fog_density != Some(0.) && (self.fog.is_some() || self.fog_override(scene).is_some());
        Selection {
            exposure: e.auto_exposure && self.preset != Preset::Mobile,
            bloom: e.glow > 0.
                && self.preset != Preset::Mobile
                && self.quality.is_none_or(|q| q.bloom),
            grid: medium.then_some(e.volumetric_fog && self.grid_supported),
            ao,
        }
    }

    // Remove obsolete passes immediately. Only install results still requested on this
    // frame, even if the camera changed several times while the worker was running.
    /// Moves towards `want`. Returns the passes to draw this frame and those that finished building.
    pub fn update(&mut self, gpu: &GpuCx<'_>, want: Selection) -> (Selection, Passes) {
        let old = self.active;
        if self.failed == Some(want) {
            return (old, Passes::default());
        }
        self.failed = None;
        let missing = Selection {
            bloom: want.bloom && !old.bloom,
            exposure: want.exposure && !old.exposure,
            grid: want.grid.filter(|_| want.grid != old.grid),
            ao: want
                .ao
                .filter(|m| Some(m.pipeline()) != old.ao.map(Occlusion::pipeline)),
        };
        let mut next = want;
        let passes = match self.poll(gpu, missing) {
            Ok(Some(mut passes)) => {
                if let Some(ao) = &mut passes.ao {
                    ao.horizon = want.ao.and_then(|mode| mode.horizon);
                }
                passes
            }
            result => {
                if let Err(error) = result {
                    log::warn!(
                        "optional environment pipelines disabled for this selection: {error}"
                    );
                    self.failed = Some(want);
                }
                next.bloom &= !missing.bloom;
                next.exposure &= !missing.exposure;
                if missing.grid.is_some() {
                    next.grid = None;
                }
                if missing.ao.is_some() {
                    next.ao = None;
                } else if next.ao.is_some()
                    && missing != Selection::default()
                    && self.failed.is_none()
                {
                    // Start SSIL history on the first complete frame.
                    next.ao = old.ao;
                }
                Passes::default()
            }
        };
        self.ready = next == want || self.failed.is_some();
        self.bloom_pending = want.bloom && !next.bloom;
        (next, passes)
    }

    fn poll(&mut self, gpu: &GpuCx<'_>, missing: Selection) -> Result<Option<Passes>, Error> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(worker) = &self.worker {
            if !worker.job.is_finished() {
                return Ok(None);
            }
            let worker = self.worker.take().unwrap();
            let result = worker.job.join();
            if worker.requested.same_pipelines(missing) {
                self.pending = result.map_err(|_| "environment pipeline worker panicked")??;
            }
        }
        if let Some(pending) = &self.pending {
            if pending.requested.same_pipelines(missing) {
                return self.validate();
            }
            self.pending = None;
        }
        if let Some(attempt) = &self.unfinished.attempt {
            if !attempt.requested.same_pipelines(missing) {
                self.unfinished.attempt = None;
            } else if attempt.asked.elapsed() < ASK_AGAIN {
                return Ok(None);
            }
        }
        if missing == Selection::default() {
            return Ok(Some(Passes::default()));
        }
        let build = Build {
            smooth_ao: self.smooth_ao,
            missing,
            preset: self.preset,
            samples: self.samples,
            depth: self.depth,
            input: self.input,
            selective: self.selective,
            bloom: self.bloom,
            exposure: self.exposure,
            fog: missing.grid.map(|_| self.fog.clone().unwrap_or_default()),
            repeats: self.repeats,
        };
        #[cfg(not(target_arch = "wasm32"))]
        if self.threaded {
            let device = gpu.device.clone();
            let queue = gpu.queue.clone();
            let cache = gpu.cache.cloned();
            let collector = gpu.collector.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            let stop = cancel.clone();
            let job = std::thread::Builder::new()
                .name("environment pipelines".into())
                .spawn(move || {
                    build.start(
                        &GpuCx {
                            device: &device,
                            queue: &queue,
                            collector,
                            cache: cache.as_ref(),
                            token: None,
                        },
                        &stop,
                        &mut Unfinished::default(),
                    )
                })?;
            self.worker = Some(Worker {
                requested: missing,
                cancel,
                job,
            });
            return Ok(None);
        }
        self.pending = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            build.start(gpu, &AtomicBool::new(false), &mut self.unfinished)
        }))
        .map_err(|_| "environment pipeline creation panicked")??;
        self.validate()
    }

    fn validate(&mut self) -> Result<Option<Passes>, Error> {
        if let Some(pending) = &mut self.pending
            && let Poll::Ready(result) = pending.poll()
        {
            self.pending = None;
            return result.map(Some);
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn camera_override_is_local_and_round_trips() {
        let world = WorldEnvironment {
            environment: Arc::new(Environment {
                background: SkyAsset {
                    sky: Default::default(),
                    hour: Some(16),
                },
                effects: Effects::default(),
            }),
        };
        let mut camera = world.resolve(None).clone();
        camera.effects.ao = Ao::Gtao;
        camera.effects.ssil = true;
        camera.effects.ssr = true;
        camera.effects.glow = 0.2;
        let mut setup = RenderSetup::default();
        world.resolve(Some(&camera)).effects.configure(&mut setup);
        assert!(setup.post.ssgi && setup.reflections.unwrap().screen_space);
        assert_eq!(setup.post.bloom.unwrap().intensity, 0.2);
        assert_eq!(world.resolve(None).effects, Effects::default());
        let bytes = serde_json::to_vec_pretty(&camera).unwrap();
        assert_eq!(
            serde_json::from_slice::<Environment>(&bytes).unwrap(),
            camera
        );
    }

    #[test]
    fn disabled_fog_keeps_authored_medium() {
        let mut setup = RenderSetup {
            fog: Some(crate::FogSettings {
                distance: 23.,
                height_falloff: 0.7,
                density: 0.08,
                ..Default::default()
            }),
            ..Default::default()
        };
        for (density, expected) in [(Some(0.), 0.08), (None, 0.08), (Some(0.1), 0.1)] {
            Effects {
                fog_density: density,
                ..Default::default()
            }
            .configure(&mut setup);
            assert_eq!(setup.fog_disabled, density == Some(0.));
            let fog = setup.fog.as_ref().unwrap();
            assert_eq!((fog.distance, fog.height_falloff), (23., 0.7));
            assert_eq!(fog.density, expected);
        }
    }

    #[cfg(target_os = "linux")]
    mod live {
        use super::*;
        use crate::pipeline_stats::PRETEND_COMPILING;
        use crate::renderer::shared_texture_tests::device;

        fn live(device: &wgpu::Device) -> Live {
            let mut setup = RenderSetup::default();
            Effects::default().configure(&mut setup);
            Live::new(
                &setup,
                None,
                (Preset::High, 4, wgpu::TextureFormat::Depth32Float),
                device,
                2,
                Selection::default(),
                None,
            )
        }

        fn finish(live: &mut Live, gpu: &GpuCx<'_>, want: Selection) -> (Selection, Passes) {
            // wall-clock: hang guard for a worker that never finishes.
            let start = std::time::Instant::now();
            loop {
                let result = live.update(gpu, want);
                if live.worker.is_none() && live.ready {
                    return result;
                }
                assert!(start.elapsed().as_secs() < 60);
                std::thread::yield_now();
            }
        }

        const BLOOM: Selection = Selection {
            bloom: true,
            exposure: false,
            grid: None,
            ao: None,
        };

        #[test]
        fn failed_worker_stays_off_until_reselected() -> Result<(), Error> {
            let (device, queue) = device()?;
            let gpu = GpuCx::new(&device, &queue);
            let mut live = live(&device);
            for obsolete in [true, false] {
                live.worker = Some(Worker {
                    requested: BLOOM,
                    cancel: Arc::default(),
                    job: std::thread::spawn(move || {
                        if obsolete {
                            panic!("obsolete worker");
                        }
                        Err("failed bloom".into())
                    }),
                });
                let want = if obsolete {
                    Selection::default()
                } else {
                    BLOOM
                };
                assert!(!finish(&mut live, &gpu, want).0.bloom);
                assert_eq!(live.failed.is_some(), !obsolete);
            }
            assert!(!live.update(&gpu, BLOOM).0.bloom);
            assert!(live.ready && live.bloom_pending && live.worker.is_none());
            live.update(&gpu, Selection::default());
            assert!(live.idle() && !live.bloom_pending);
            live.update(&gpu, BLOOM);
            assert!(live.worker.is_some());
            Ok(())
        }

        #[test]
        fn drop_cancels_and_joins_worker() -> Result<(), Error> {
            let (device, _) = device()?;
            let mut live = live(&device);
            let cancel = Arc::new(AtomicBool::new(false));
            let stop = cancel.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            live.worker = Some(Worker {
                requested: BLOOM,
                cancel,
                job: std::thread::spawn(move || {
                    // wall-clock: hang guard for missing cancellation.
                    let start = std::time::Instant::now();
                    while !stop.load(Ordering::Relaxed) && start.elapsed().as_secs() < 60 {
                        std::thread::yield_now();
                    }
                    tx.send(stop.load(Ordering::Relaxed)).unwrap();
                    panic!("retired worker")
                }),
            });
            drop(live);
            assert!(rx.try_recv()?);
            Ok(())
        }

        #[test]
        fn explicit_medium_after_disabled_start() -> Result<(), Error> {
            let (device, _) = device()?;
            let mut setup = RenderSetup::default();
            Effects {
                fog_density: Some(0.),
                volumetric_fog: false,
                ..Default::default()
            }
            .configure(&mut setup);
            let live = Live::new(
                &setup,
                None,
                (Preset::High, 4, wgpu::TextureFormat::Depth32Float),
                &device,
                1,
                Selection::default(),
                None,
            );
            let mut scene = Scene::default();
            assert_eq!(live.select(&scene, false, 0.).grid, None);
            scene.set_fog_medium(0.1, [1.; 3]);
            assert_eq!(live.select(&scene, false, 0.).grid, Some(false));
            scene.clear();
            assert_eq!(live.select(&scene, false, 0.).grid, None);
            Ok(())
        }

        fn gtao(ssgi: bool) -> Selection {
            Selection {
                ao: Some(Occlusion {
                    normals: SsaoNormals::DepthMedium,
                    horizon: Some(Horizon { ssgi }),
                    sampling: true,
                }),
                ..Default::default()
            }
        }

        #[test]
        fn ssil_waits_for_bloom() -> Result<(), Error> {
            let (device, queue) = device()?;
            let gpu = GpuCx::new(&device, &queue);
            let mut live = live(&device);
            live.active = gtao(false);
            let want = Selection {
                bloom: true,
                ..gtao(true)
            };
            assert!(live.update(&gpu, want).0 == gtao(false));
            assert!(!live.ready);
            assert!(finish(&mut live, &gpu, want).0 == want);
            Ok(())
        }

        #[test]
        fn pending_gtao_uses_latest_ssil() -> Result<(), Error> {
            let (device, queue) = device()?;
            let gpu = GpuCx::new(&device, &queue);
            let mut live = live(&device);
            live.update(&gpu, gtao(false));
            let (next, passes) = finish(&mut live, &gpu, gtao(true));
            assert!(next == gtao(true));
            assert!(passes.ao.unwrap().horizon.unwrap().ssgi);
            assert_eq!(gpu.collector.counts().render, 2);
            Ok(())
        }

        #[test]
        fn an_effect_arrives_after_the_driver_took_several_frames() -> Result<(), Error> {
            let (device, queue) = device()?;
            let gpu = GpuCx::new(&device, &queue);
            let mut live = live(&device);
            // As on GL, with a driver that is still compiling the first three times.
            live.threaded = false;
            live.repeats = true;
            PRETEND_COMPILING.set(3);
            let mut modules = None;
            for left in (0..3).rev() {
                assert!(!live.update(&gpu, BLOOM).0.bloom);
                assert!(!live.ready);
                assert_eq!(PRETEND_COMPILING.get(), left);
                // GL would take a new module for another program and start again.
                let made = gpu.collector.counts().shader_modules;
                assert_eq!(*modules.get_or_insert(made), made);

                // The next frames leave the driver alone for a while.
                let attempt = live.unfinished.attempt.as_mut().unwrap();
                assert!(attempt._finished.as_ref().unwrap().bloom.is_some());
                attempt.asked += std::time::Duration::from_secs(3600);
                assert!(!live.update(&gpu, BLOOM).0.bloom);
                assert_eq!(PRETEND_COMPILING.get(), left);
                // wall-clock: epoch for the times this test passes in
                live.unfinished.attempt.as_mut().unwrap().asked = Instant::now() - ASK_AGAIN;
            }
            let (next, passes) = live.update(&gpu, BLOOM);
            assert!(next == BLOOM && passes.bloom.is_some());
            assert!(live.ready && live.unfinished.attempt.is_none());
            assert_eq!(Some(gpu.collector.counts().shader_modules), modules);
            Ok(())
        }

        #[test]
        fn pending_validation_can_still_fail() -> Result<(), Error> {
            let (device, queue) = device()?;
            let gpu = GpuCx::new(&device, &queue);
            let mut live = live(&device);
            let mut first = true;
            live.pending = Some(Pending {
                requested: BLOOM,
                check: Mutex::new(Box::pin(std::future::poll_fn(move |_| {
                    if std::mem::take(&mut first) {
                        Poll::Pending
                    } else {
                        Poll::Ready(Err("late validation error".into()))
                    }
                }))),
            });
            assert!(!live.update(&gpu, BLOOM).0.bloom);
            assert!(!live.ready && live.pending.is_some());
            assert!(!live.update(&gpu, BLOOM).0.bloom);
            assert!(live.ready && live.failed == Some(BLOOM) && live.pending.is_none());
            Ok(())
        }
    }
}
