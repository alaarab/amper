//! A shareable environment. Resolve a camera override before configuring its view.
use crate::{
    Ao, GpuCx, Preset, RenderQuality, RenderSetup, Scene, SsaoNormals, SsaoSettings, Tonemapper,
    bloom::Bloom,
    exposure::Exposure,
    fog::Fog,
    pipeline_stats::PipelineCtx,
    sky::{SkyAsset, Source},
    ssao::{Horizon, Ssao},
};
use amper_client_core::Error;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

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
        if let Some(density) = self.fog_density {
            if density > 0. {
                setup.fog.get_or_insert_default().density = density;
            } else {
                setup.fog = None;
            }
        }
    }
    /// Stores these effects on the scene and applies any fog density override with the supplied
    /// ambient colour.
    pub fn apply(self, scene: &mut Scene, ambient: crate::Rgb) {
        // A caller can select another camera on the same scene before clearing it.
        if let Some(previous) = scene.environment.and_then(|e| e.fog_density) {
            if previous == 0. {
                scene.skip_fog = false;
            } else if scene.fog_override.is_some_and(|(d, _)| d == previous) {
                scene.fog_override = None;
            }
        }
        scene.environment = Some(self);
        if let Some(density) = self.fog_density {
            if density > 0. {
                scene.set_fog_medium(density, ambient);
            } else {
                scene.skip_fog();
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
    input: crate::PostInput,
    selective: bool,
    bloom: crate::BloomSettings,
    exposure: crate::AutoExposure,
    fog: Option<crate::FogSettings>,
}

impl Build {
    fn run(&self, gpu: &GpuCx<'_>) -> Result<Passes, Error> {
        let device = gpu.device;
        let preset = self.preset;
        let missing = self.missing;
        Ok(Passes {
            bloom: missing.bloom.then(|| {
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
            exposure: missing
                .exposure
                .then(|| Exposure::new(gpu, self.exposure))
                .transpose()?,
            fog: missing.grid.map(|grid| {
                Fog::new(
                    PipelineCtx::with_cache(device, &gpu.collector, gpu.cache),
                    preset,
                    self.fog.as_ref().expect("requested medium"),
                    grid,
                )
            }),
            ao: missing.ao.map(|mode| {
                Ssao::new(
                    device,
                    mode.normals,
                    mode.horizon,
                    preset.color_format(),
                    preset.samples(),
                    &gpu.collector,
                    gpu.cache,
                )
            }),
        })
    }
}

pub(crate) struct Live {
    enabled: bool,
    pub active: Selection,
    pub ready: bool,
    pub bloom_pending: bool,
    initial: Selection,
    preset: Preset,
    quality: Option<RenderQuality>,
    fallback: bool,
    grid_supported: bool,
    normals: SsaoNormals,
    pub sampling: SsaoSettings,
    input: crate::PostInput,
    selective: bool,
    bloom: crate::BloomSettings,
    exposure: crate::AutoExposure,
    fog: Option<crate::FogSettings>,
    #[cfg(not(target_arch = "wasm32"))]
    threaded: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pending: Option<(Selection, std::thread::JoinHandle<Result<Passes, Error>>)>,
    #[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
    pending: Option<(Selection, Box<Passes>)>,
}

impl Live {
    pub fn new(
        setup: &RenderSetup,
        quality: Option<RenderQuality>,
        preset: Preset,
        device: &wgpu::Device,
        _workers: usize,
        initial: Selection,
        sampling: Option<SsaoSettings>,
    ) -> Self {
        Self {
            enabled: setup.live_environment,
            active: initial,
            ready: true,
            bloom_pending: false,
            initial,
            preset,
            quality,
            fallback: device.limits().max_storage_buffers_per_shader_stage == 0
                || device.adapter_info().backend == wgpu::Backend::Gl,
            grid_supported: Fog::supports_grid(device, preset),
            normals: setup.ssao_normals,
            sampling: sampling.unwrap_or_default(),
            input: setup.post.input,
            selective: setup.highlights.overlay_queue.is_some()
                && setup.post.input == crate::PostInput::Linear,
            bloom: setup.post.bloom.unwrap_or_default(),
            exposure: setup.post.auto_exposure.unwrap_or_default(),
            fog: setup.fog.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            threaded: _workers > 1 && device.adapter_info().backend != wgpu::Backend::Gl,
            #[cfg(any(not(target_arch = "wasm32"), feature = "webgpu"))]
            pending: None,
        }
    }

    pub fn idle(&self) -> bool {
        #[cfg(any(not(target_arch = "wasm32"), feature = "webgpu"))]
        if self.pending.is_some() {
            return false;
        }
        self.ready
    }

    pub fn select(&self, scene: &Scene, contacts: bool, contact_length: f32) -> Selection {
        // A setup made by hand keeps its passes, whatever effects its scenes carry.
        let Some(e) = scene.environment.filter(|_| self.enabled) else {
            return self.initial;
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
        let medium = !scene.skip_fog && (self.fog.is_some() || scene.fog_override.is_some());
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
    pub fn update(
        &mut self,
        gpu: &GpuCx<'_>,
        want: Selection,
    ) -> Result<(Selection, Passes), Error> {
        let old = self.active;
        let missing = Selection {
            bloom: want.bloom && !old.bloom,
            exposure: want.exposure && !old.exposure,
            grid: want.grid.filter(|_| want.grid != old.grid),
            ao: want
                .ao
                .filter(|m| Some(m.pipeline()) != old.ao.map(Occlusion::pipeline)),
        };
        let mut next = want;
        let passes = match self.poll(gpu, missing)? {
            Some(passes) => passes,
            None => {
                next.bloom &= !missing.bloom;
                next.exposure &= !missing.exposure;
                if missing.grid.is_some() {
                    next.grid = None;
                }
                if missing.ao.is_some() {
                    next.ao = None;
                }
                Passes::default()
            }
        };
        self.ready = next == want;
        self.bloom_pending = want.bloom && !next.bloom;
        Ok((next, passes))
    }

    fn poll(&mut self, gpu: &GpuCx<'_>, missing: Selection) -> Result<Option<Passes>, Error> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((_, job)) = &self.pending {
            if !job.is_finished() {
                return Ok(None);
            }
            let (requested, job) = self.pending.take().unwrap();
            let passes = job
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
            if requested == missing {
                return Ok(Some(passes));
            }
        }
        #[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
        if self.pending.is_some() {
            if !crate::compiled() {
                return Ok(None);
            }
            let (requested, passes) = self.pending.take().unwrap();
            if requested == missing {
                return Ok(Some(*passes));
            }
        }
        if missing == Selection::default() {
            return Ok(Some(Passes::default()));
        }
        let build = Build {
            missing,
            preset: self.preset,
            input: self.input,
            selective: self.selective,
            bloom: self.bloom,
            exposure: self.exposure,
            fog: missing.grid.map(|_| self.fog.clone().unwrap_or_default()),
        };
        #[cfg(not(target_arch = "wasm32"))]
        if self.threaded {
            let device = gpu.device.clone();
            let queue = gpu.queue.clone();
            let cache = gpu.cache.cloned();
            let collector = gpu.collector.clone();
            let job = std::thread::Builder::new()
                .name("environment pipelines".into())
                .spawn(move || {
                    build.run(&GpuCx {
                        device: &device,
                        queue: &queue,
                        collector,
                        cache: cache.as_ref(),
                        token: None,
                    })
                })?;
            self.pending = Some((missing, job));
            return Ok(None);
        }
        #[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
        if crate::compile::Compile::supported(gpu.device) {
            let passes = crate::compile_aside(|| build.run(gpu))?;
            if crate::compiled() {
                return Ok(Some(passes));
            }
            self.pending = Some((missing, Box::new(passes)));
            return Ok(None);
        }
        if gpu.device.adapter_info().backend == wgpu::Backend::Gl {
            // GL reports unfinished links as failed creations. Discard those handles
            // and ask the driver for the same programs again on the next frame.
            let validation = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
            let internal = gpu.device.push_error_scope(wgpu::ErrorFilter::Internal);
            let (passes, compiling) = crate::pipeline_stats::without_waiting(|| build.run(gpu));
            let internal = internal.pop();
            let validation = validation.pop();
            if compiling {
                return Ok(None);
            }
            use std::task::{Context, Poll, Waker};
            let mut check = std::pin::pin!(async move { internal.await.or(validation.await) });
            if let Poll::Ready(Some(error)) =
                check.as_mut().poll(&mut Context::from_waker(Waker::noop()))
            {
                return Err(error.to_string().into());
            }
            return passes.map(Some);
        }
        build.run(gpu).map(Some)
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
}
