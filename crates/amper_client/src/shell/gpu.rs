//! Device creation and rendering shared by window and offscreen targets.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = "
export function amper_graphics(event) { window.amper?.graphics?.(event); }
export function amper_canvas(canvas) { window.amper?.setCanvas?.(canvas); }
")]
extern "C" {
    pub(super) fn amper_graphics(event: &str);
    pub(super) fn amper_canvas(canvas: &web_sys::HtmlCanvasElement);
}

use crate::{
    Error,
    app::{FrameRender, RenderSample},
    clock::Instant,
    render::{
        FrameGpu, GpuCx, MainView, PassContributor, PassId, Preset, RenderSetup, RenderTarget,
        SceneOverlays, TargetBatchItem, TargetId,
        pipeline_stats::{FrameStage, FrameStats, FrameUploads},
        validate_target_size, wgpu,
    },
};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use wgpu::*;

#[cfg(not(target_arch = "wasm32"))]
/// Offscreen format with eight-bit normalized RGBA channels and sRGB-encoded color.
pub const OFFSCREEN_FORMAT: TextureFormat = TextureFormat::Rgba8UnormSrgb;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use crate::pipeline_cache::Policy as CachePolicy;

/// Native builds use the store's policy; browser builds never persist.
#[cfg(target_arch = "wasm32")]
pub(crate) struct CachePolicy;

/// What a device's error callbacks reported.
///
/// Native callbacks can run on any thread, so they set flags and store one message.
/// The frame loop reads a flag; the lock is taken when a callback fires and when the error
/// is reported, never while a frame is drawn.
#[derive(Clone, Default)]
pub struct DeviceHealth(std::sync::Arc<HealthState>);

const OUT_OF_MEMORY: &str = if cfg!(target_arch = "wasm32") {
    "This device ran out of graphics memory. Close other tabs, then reload."
} else {
    "This device ran out of graphics memory. Close other applications, then restart the game."
};

/// The text of `wgpu::hal::DeviceError::OutOfMemory`, which the device-lost callback receives.
const HAL_OUT_OF_MEMORY: &str = "Out of memory";

#[derive(Default)]
struct HealthState {
    lost: std::sync::atomic::AtomicBool,
    failed: std::sync::atomic::AtomicBool,
    message: std::sync::Mutex<Option<String>>,
}

impl HealthState {
    /// Keeps the first message. Later ones are consequences of it.
    fn fail(&self, message: String) {
        use std::sync::atomic::Ordering;

        let mut first = self
            .message
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if first.is_none() {
            log::error!("{message}");
            *first = Some(message);
        }
        drop(first);
        self.failed.store(true, Ordering::Release);
    }

    fn uncaptured(&self, error: &wgpu::Error) {
        use std::sync::atomic::Ordering;

        if self.lost.load(Ordering::Acquire) || self.failed.load(Ordering::Acquire) {
            // Using a resource whose allocation failed can itself produce a validation error.
            log::debug!("graphics error after device failure: {error}");
            return;
        }
        match error {
            wgpu::Error::OutOfMemory { .. } => {
                self.fail(OUT_OF_MEMORY.into());
                #[cfg(target_arch = "wasm32")]
                {
                    amper_graphics("out-of-memory");
                    crate::assets::show_reload(OUT_OF_MEMORY);
                }
            }
            _ if cfg!(target_arch = "wasm32") => {
                let text = error.to_string();
                // Each browser and backend words it in its own way.
                if [
                    "CreateRenderPipeline",
                    "createRenderPipeline",
                    "create_render_pipeline",
                ]
                .iter()
                .any(|call| text.contains(call))
                {
                    crate::render::reject(text);
                } else {
                    log::error!("wgpu error: {text}");
                    // Nothing can be drawn on a canvas the browser refused.
                    #[cfg(target_arch = "wasm32")]
                    if text.contains("Surface::configure") {
                        crate::assets::show_reload(
                            "This browser cannot draw a picture this large. Make the window smaller, then reload.",
                        );
                    }
                }
            }
            // A validation error is a bug in the engine or the game. Stay loud.
            wgpu::Error::Validation { .. } => panic!("wgpu error: {error}\n"),
            error => self.fail(format!("the graphics device failed: {error}")),
        }
    }

    /// What wgpu's device-lost callback says.
    fn lost_by_wgpu(&self, reason: DeviceLostReason, message: &str) {
        let message = message.trim();
        // wgpu gives the device up when memory runs out in a submit, a pipeline or a mapping, and
        // says so with this text on every native backend. It reports the loss before the error,
        // which `uncaptured` then drops. In browsers WebGL2 gives the same text when the context
        // is lost, and WebGPU passes on words of the browser's own, so neither counts there.
        if cfg!(not(target_arch = "wasm32"))
            && matches!(reason, DeviceLostReason::Unknown)
            && message == HAL_OUT_OF_MEMORY
        {
            self.fail(OUT_OF_MEMORY.into());
        }
        self.lose(match reason {
            DeviceLostReason::Destroyed => "it was destroyed",
            DeviceLostReason::Unknown if message.is_empty() => "the driver stopped it",
            DeviceLostReason::Unknown => message,
        });
    }

    fn lose(&self, cause: &str) {
        self.lost.store(true, std::sync::atomic::Ordering::Release);
        let action = if cfg!(target_arch = "wasm32") {
            " Reload the page."
        } else if cfg!(target_os = "ios") {
            // The alert of `show_stopped` says what to do.
            ""
        } else {
            " Restart the game."
        };
        let mut first = self
            .message
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let loss = format!("the graphics device was lost: {cause}.{action}");
        // The loss explains any error recorded just before it, except exhausted memory. That is
        // what a driver gives up on, and what the player can do something about.
        if first.as_deref() == Some(OUT_OF_MEMORY) {
            log::error!("{loss}");
        } else {
            *first = Some(loss);
        }
    }
}

impl DeviceHealth {
    /// Replaces wgpu's handlers on `device`. The default uncaptured-error handler panics.
    fn watch(device: &Device) -> Self {
        let health = Self::default();
        let state = std::sync::Arc::clone(&health.0);
        device.set_device_lost_callback(move |reason, message| {
            // Destroying a device also ends here. Dropping it does not: wgpu then drops this
            // callback without a call. So the message of a start that failed and dropped its
            // device stays the one to report.
            #[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
            amper_graphics("device-lost");
            state.lost_by_wgpu(reason, &message);
        });
        let state = std::sync::Arc::clone(&health.0);
        device.on_uncaptured_error(std::sync::Arc::new(move |error: wgpu::Error| {
            state.uncaptured(&error);
        }));
        health
    }

    /// Marks the device lost because the browser took the canvas's WebGL context away. wgpu is
    /// not told of that, and every call on the context then does nothing.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn lose_context(&self) {
        self.0.lose("the browser took the WebGL context away");
    }

    /// What to report for `error`. A failed device explains the errors that follow from it, so its
    /// own message comes first. The log keeps `error`, which can have a cause of its own.
    pub(crate) fn explain(&self, error: Error) -> Error {
        let Err(failure) = self.check() else {
            return error;
        };
        let replaced = error.to_string();
        if replaced != failure.to_string() {
            log::error!("reported as a failure of the graphics device: {replaced}");
        }
        failure
    }

    /// `result` of work on this device, or the device's failure. See [`explain`](Self::explain).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn outcome<T>(&self, result: Result<T, Error>) -> Result<T, Error> {
        match result {
            Ok(value) => self.check().map(|()| value),
            Err(error) => Err(self.explain(error)),
        }
    }

    /// The device's first unrecoverable error, if it has one. Costs two atomic loads while healthy.
    pub fn check(&self) -> Result<(), Error> {
        use std::sync::atomic::Ordering;

        if !self.0.lost.load(Ordering::Acquire) && !self.0.failed.load(Ordering::Acquire) {
            return Ok(());
        }
        let message = self
            .0
            .message
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Err(message
            .unwrap_or_else(|| "the graphics device was lost".into())
            .into())
    }
}

/// Whether the browser took the WebGL context away. That can happen while the device is still
/// being made, so a loss is kept until there is one to report it to.
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Default)]
pub(super) struct ContextState {
    lost: std::cell::Cell<bool>,
    device: std::cell::RefCell<Option<DeviceHealth>>,
}

#[cfg(any(target_arch = "wasm32", test))]
impl ContextState {
    pub(super) fn lose(&self) {
        self.lost.set(true);
        if let Some(health) = &*self.device.borrow() {
            health.lose_context();
        }
    }

    /// The device that draws with the context.
    pub(super) fn set_device(&self, health: &DeviceHealth) {
        self.device.replace(Some(health.clone()));
        if self.lost.get() {
            health.lose_context();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Compiler {
    Other,
    Dxc,
    Fxc,
}

impl Compiler {
    pub(crate) fn status(self) -> &'static str {
        match self {
            Self::Other => "",
            Self::Dxc => " dx12_compiler=dxc",
            Self::Fxc => " dx12_compiler=fxc",
        }
    }
}

#[cfg_attr(not(target_arch = "wasm32"), derive(Clone))]
/// Graphics context shared by windowed and offscreen renderers.
pub struct GpuDevice {
    /// D3D12 shader compiler field for diagnostics, empty on other backends.
    pub(crate) compiler: Compiler,
    /// Adapter selected for this rendering context.
    pub adapter: Adapter,
    /// Logical device used to allocate graphics resources.
    pub device: Device,
    /// Submission queue for uploads and rendering commands.
    pub queue: Queue,
    /// Identifies this device to uploads a `RenderSetup` keeps between renderers.
    pub token: crate::render::DeviceToken,
    /// Device loss and errors wgpu reported outside an error scope.
    pub health: DeviceHealth,
    /// Persistent pipeline cache owned by this device.
    pub cache: Option<PipelineCache>,
    #[cfg(not(target_arch = "wasm32"))]
    /// Persistence policy for the optional pipeline cache.
    pub cache_policy: Option<CachePolicy>,
    #[cfg(windows)]
    pub(crate) shader_cache: Option<std::sync::Arc<crate::shader_cache::Store>>,
    #[cfg(not(target_arch = "wasm32"))]
    /// Graphics instance retained for the device lifetime.
    pub instance: Instance,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
fn first_hardware(types: impl IntoIterator<Item = DeviceType>) -> Option<usize> {
    types.into_iter().position(|kind| kind != DeviceType::Cpu)
}

#[cfg(all(
    test,
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
#[test]
fn hardware_precedes_software_across_backends() {
    use Backend::{Dx12, Vulkan};
    use DeviceType::{Cpu, DiscreteGpu, IntegratedGpu};
    let pick = |devices: &[(Backend, DeviceType)]| {
        first_hardware(devices.iter().map(|&(_, kind)| kind)).map(|index| devices[index])
    };
    assert_eq!(
        pick(&[(Vulkan, Cpu), (Dx12, IntegratedGpu)]),
        Some((Dx12, IntegratedGpu))
    );
    assert_eq!(
        pick(&[(Vulkan, DiscreteGpu), (Dx12, DiscreteGpu)]),
        Some((Vulkan, DiscreteGpu))
    );
    assert_eq!(pick(&[(Vulkan, Cpu), (Dx12, Cpu)]), None);
}

#[cfg(not(target_arch = "wasm32"))]
fn startup_preset(
    saved: bool,
    device: DeviceType,
    current: crate::settings::QualityPreset,
) -> (crate::settings::QualityPreset, &'static str) {
    use crate::settings::QualityPreset::{High, Low};
    // Only the desktop defaults to High. Preserve the other platform profiles.
    if saved {
        (current, "saved")
    } else if device == DeviceType::Cpu && current == High {
        (Low, "software")
    } else {
        (current, "default")
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn software_changes_only_the_unsaved_desktop_default() {
    use crate::settings::QualityPreset::{High, Low, Medium, Mobile};
    use DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other, VirtualGpu};
    assert_eq!(startup_preset(false, Cpu, High), (Low, "software"));
    for preset in [High, Medium, Low, Mobile] {
        assert_eq!(startup_preset(true, Cpu, preset), (preset, "saved"));
    }
    for preset in [Medium, Low, Mobile] {
        assert_eq!(startup_preset(false, Cpu, preset), (preset, "default"));
    }
    for device in [DiscreteGpu, IntegratedGpu, VirtualGpu, Other] {
        assert_eq!(startup_preset(false, device, High), (High, "default"));
    }
}

impl GpuDevice {
    /// The context rendering work on this device runs in, counting into `collector`.
    fn cx(&self, collector: &crate::render::pipeline_stats::PipelineCollector) -> GpuCx<'_> {
        GpuCx {
            device: &self.device,
            queue: &self.queue,
            collector: collector.clone(),
            cache: self.cache.as_ref(),
            token: Some(&self.token),
        }
    }

    /// Request a device compatible with the optional surface, optionally forcing a fallback
    /// adapter.
    ///
    /// # Errors
    ///
    /// Reports adapter selection or device creation failures.
    #[cfg(all(
        any(test, all(feature = "capture", feature = "intro")),
        not(target_arch = "wasm32")
    ))]
    pub async fn new(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        fallback: bool,
    ) -> Result<Self, Error> {
        Self::new_with_cache(instance, surface, fallback, None).await
    }

    /// Native entry point that can enable persistent pipeline-cache storage.
    #[cfg(all(
        any(test, all(feature = "capture", feature = "intro")),
        not(target_arch = "wasm32")
    ))]
    pub async fn new_with_cache(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        fallback: bool,
        policy: Option<CachePolicy>,
    ) -> Result<Self, Error> {
        let adapter = Self::select(instance, surface, fallback).await?;
        Self::create(instance, adapter, policy, None, false).await
    }

    pub(crate) async fn select(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        fallback: bool,
    ) -> Result<Adapter, Error> {
        #[cfg(target_arch = "wasm32")]
        amper_graphics("requesting-device");
        let power_preference =
            PowerPreference::from_env().unwrap_or(PowerPreference::HighPerformance);
        let adapter = instance
            .request_adapter(&RequestAdapterOptions {
                power_preference,
                force_fallback_adapter: fallback,
                compatible_surface: surface,
                ..Default::default()
            })
            .await
            .inspect_err(|_| {
                #[cfg(target_arch = "wasm32")]
                amper_graphics("adapter-failed");
            })?;
        #[cfg(target_arch = "wasm32")]
        super::marks::mark("amper:adapter");
        // wgpu ranks CPUs last across all backends except with WGPU_POWER_PREF=none.
        // In that case preserve enumeration order among surface-compatible GPUs.
        #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
        let adapter = if let Some(surface) = surface
            && !fallback
            && power_preference == PowerPreference::None
            && adapter.get_info().device_type == DeviceType::Cpu
        {
            let mut candidates = instance.enumerate_adapters(Backends::all()).await;
            candidates.retain(|candidate| candidate.is_surface_supported(surface));
            first_hardware(
                candidates
                    .iter()
                    .map(|candidate| candidate.get_info().device_type),
            )
            .map_or(adapter, |index| candidates.swap_remove(index))
        } else {
            adapter
        };
        Ok(adapter)
    }

    pub(crate) async fn create(
        instance: &Instance,
        adapter: Adapter,
        policy: Option<CachePolicy>,
        window: Option<(&mut crate::settings::DisplaySettings, bool, &'static str)>,
        dxc: bool,
    ) -> Result<Self, Error> {
        #[cfg(target_arch = "wasm32")]
        let _ = (window, instance);
        let info = adapter.get_info();
        let compiler = match (info.backend, dxc) {
            (Backend::Dx12, true) => Compiler::Dxc,
            (Backend::Dx12, false) => Compiler::Fxc,
            _ => Compiler::Other,
        };
        let required_limits = required_limits(info.backend, adapter.limits());
        let mut optional = Features::TEXTURE_COMPRESSION_BC | Features::TEXTURE_COMPRESSION_ASTC;
        if info.backend != Backend::Gl {
            optional |= Features::TIMESTAMP_QUERY | Features::DEPTH32FLOAT_STENCIL8;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let cache_requested = policy.is_some();
        #[cfg(windows)]
        let shader_cache = if info.backend == Backend::Dx12 {
            crate::shader_cache::install(policy.as_ref())
        } else {
            None
        };
        #[cfg(not(target_arch = "wasm32"))]
        let cache_policy = policy.filter(|policy| {
            cache_backend_supported(info.backend)
                && adapter.features().contains(Features::PIPELINE_CACHE)
                && policy.path(&info).is_ok()
        });
        #[cfg(not(target_arch = "wasm32"))]
        if cache_policy.is_some() {
            optional |= Features::PIPELINE_CACHE;
        }
        #[cfg(target_arch = "wasm32")]
        let _ = policy;
        // Disk reads and envelope validation can overlap device initialization.
        #[cfg(not(target_arch = "wasm32"))]
        let pending_seed = cache_policy.as_ref().and_then(|policy| {
            let policy = policy.clone();
            let info = info.clone();
            let (send, recv) = std::sync::mpsc::sync_channel(1);
            std::thread::Builder::new()
                .name("pipeline cache".into())
                .spawn(move || {
                    let _ = send.send(policy.load(&info));
                })
                .ok()
                .map(|_| recv)
        });
        let required_features = adapter.features() & optional;
        let (device, queue) = adapter
            .request_device(&DeviceDescriptor {
                required_features,
                required_limits,
                memory_hints: memory_hints(),
                ..Default::default()
            })
            .await
            .inspect_err(|_| {
                #[cfg(target_arch = "wasm32")]
                amper_graphics("device-failed");
            })?;
        #[cfg(target_arch = "wasm32")]
        {
            amper_graphics("device-ready");
            super::display::CANVAS_LIMIT.store(
                device.limits().max_texture_dimension_2d,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        let health = DeviceHealth::watch(&device);
        #[cfg(target_arch = "wasm32")]
        super::marks::mark("amper:device");
        #[cfg(not(target_arch = "wasm32"))]
        let cache_started = std::time::Instant::now();
        #[cfg(not(target_arch = "wasm32"))]
        let (cache, outcome, seed_bytes) = match &cache_policy {
            Some(policy) if device.features().contains(Features::PIPELINE_CACHE) => {
                let seed = match pending_seed {
                    Some(recv) => recv
                        .recv_timeout(std::time::Duration::from_millis(100))
                        .map_err(Error::from)
                        .and_then(|result| result),
                    None => policy.load(&info),
                };
                initialize_cache(&device, seed).await
            }
            Some(_) => (None, CacheOutcome::Unsupported, 0),
            None if cache_requested => (None, CacheOutcome::Unsupported, 0),
            None => (None, CacheOutcome::Disabled, 0),
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut detail = format!(
                "outcome={} seed_bytes={} init_ms={:.3} adapter=\"{}\" vendor={:#06x} device={:#06x} driver=\"{}\" driver_info=\"{}\"{}",
                outcome.label(),
                seed_bytes,
                cache_started.elapsed().as_secs_f64() * 1000.0,
                info.name,
                info.vendor,
                info.device,
                info.driver,
                info.driver_info,
                compiler.status(),
            );
            if let Some((display, saved, backend_source)) = window {
                use std::fmt::Write;
                let (preset, source) = startup_preset(saved, info.device_type, display.preset);
                if preset != display.preset {
                    display.set_preset(preset);
                }
                let _ = write!(
                    detail,
                    " adapter_type={:?} preset={preset:?} preset_source={source} backend_source={backend_source}",
                    info.device_type
                );
            }
            super::timing::mark("cache-init", &detail);
        }
        #[cfg(target_arch = "wasm32")]
        let cache = None;
        Ok(Self {
            compiler,
            adapter,
            device,
            queue,
            token: crate::render::DeviceToken::new(),
            health,
            cache,
            #[cfg(not(target_arch = "wasm32"))]
            cache_policy,
            #[cfg(windows)]
            shader_cache,
            #[cfg(not(target_arch = "wasm32"))]
            instance: instance.clone(),
        })
    }

    /// Exports and stores the current cache snapshot. Returns the byte count when it wrote one.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_pipeline_cache(&self) -> Result<Option<usize>, Error> {
        let Some(policy) = &self.cache_policy else {
            return Ok(None);
        };
        let Some(cache) = &self.cache else {
            return Ok(None);
        };
        let Some(data) = cache.get_data() else {
            return Ok(None);
        };
        if data.is_empty() {
            return Ok(None);
        }
        policy.save(&self.adapter.get_info(), &data)?;
        Ok(Some(data.len()))
    }
}

/// How wgpu sizes the memory blocks it places buffers and textures in.
///
/// Native devices ask for small blocks. A game uploads a few hundred megabytes once and little
/// after, and on D3D12 every bind group with a sampler keeps a 64 KiB buffer in an upload-heap
/// block, so each block the load's staging buffers opened stays reserved for the life of the
/// models. wgpu's default opens 64 to 128 MiB upload blocks and 128 to 256 MiB GPU blocks;
/// `MemoryUsage` opens 4 to 32 MiB and 8 to 64 MiB, and gives a larger resource a block of its
/// own that is returned when the resource is. The browser ignores the hint.
fn memory_hints() -> MemoryHints {
    if cfg!(target_arch = "wasm32") {
        MemoryHints::default()
    } else {
        MemoryHints::MemoryUsage
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CacheOutcome {
    Disabled,
    Unsupported,
    Empty,
    Seeded,
    Rejected,
}

#[cfg(not(target_arch = "wasm32"))]
impl CacheOutcome {
    fn label(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Unsupported => "unsupported",
            Self::Empty => "empty",
            Self::Seeded => "seed-supplied",
            Self::Rejected => "rejected",
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cache_backend_supported(backend: Backend) -> bool {
    backend == Backend::Vulkan
}

#[cfg(not(target_arch = "wasm32"))]
async fn initialize_cache(
    device: &Device,
    seed: Result<Option<Vec<u8>>, Error>,
) -> (Option<PipelineCache>, CacheOutcome, usize) {
    let (seed, seed_bytes, load_rejected) = match seed {
        Ok(Some(data)) => {
            let bytes = data.len();
            (Some(data), bytes, false)
        }
        Ok(None) => (None, 0, false),
        Err(error) => {
            log::warn!("pipeline cache ignored: {error}");
            (None, 0, true)
        }
    };
    let (cache, outcome) = seed_then_empty(seed.map(std::sync::Arc::new), |data| {
        Box::pin(async move {
            create_cache_scoped(device, data.as_ref().map(|data| data.as_slice())).await
        })
    })
    .await;
    let outcome = if outcome == CacheOutcome::Empty && (load_rejected || seed_bytes > 0) {
        CacheOutcome::Rejected
    } else {
        outcome
    };
    (cache, outcome, seed_bytes)
}

#[cfg(not(target_arch = "wasm32"))]
type CacheCreateFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, String>> + 'a>>;

/// Tries the seed once, then retries exactly once with no data.
#[cfg(not(target_arch = "wasm32"))]
async fn seed_then_empty<'a, T, F>(
    seed: Option<std::sync::Arc<Vec<u8>>>,
    mut create: F,
) -> (Option<T>, CacheOutcome)
where
    F: FnMut(Option<std::sync::Arc<Vec<u8>>>) -> CacheCreateFuture<'a, T>,
{
    if let Some(data) = seed.clone() {
        match create(Some(data)).await {
            Ok(cache) => return (Some(cache), CacheOutcome::Seeded),
            Err(error) => log::warn!("pipeline cache seed was rejected: {error}"),
        }
    }
    match create(None).await {
        Ok(cache) => (Some(cache), CacheOutcome::Empty),
        Err(error) => {
            log::warn!("pipeline cache unavailable, continuing without it: {error}");
            (None, CacheOutcome::Rejected)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(unsafe_code)] // The single wgpu disk-persistence trust boundary; see the safety comment.
async fn create_cache_scoped(
    device: &Device,
    data: Option<&[u8]>,
) -> Result<PipelineCache, String> {
    let validation = device.push_error_scope(ErrorFilter::Validation);
    let internal = device.push_error_scope(ErrorFilter::Internal);
    let out_of_memory = device.push_error_scope(ErrorFilter::OutOfMemory);
    // SAFETY: `data` is either `None` or the unchanged bytes returned by
    // `PipelineCache::get_data` for this adapter. The writer is the sole
    // producer. The store's trust boundary is the user's own account, exactly
    // like `settings.json` and save files: anyone who can plant files or links
    // in the user's local data directory can already write a valid-looking
    // envelope. On Unix the per-settings and pipeline-cache directories are
    // created with mode 0700 from the outset, and the loader opens the final
    // file and accepts only an opened regular-file handle. The envelope checks
    // magic, version, game key, adapter key, driver fields, length and SHA-256
    // digest to catch accidental substitution and corruption. wgpu applies its
    // own validation key, and `fallback: true` lets it discard a mismatched
    // seed instead of trusting it. A rejected descriptor can only raise an
    // error, which the enclosing scopes capture; the handle is discarded on any
    // error.
    let cache = unsafe {
        device.create_pipeline_cache(&PipelineCacheDescriptor {
            label: Some("amper pipeline cache"),
            data,
            fallback: true,
        })
    };
    let out_of_memory = out_of_memory.pop().await;
    let internal = internal.pop().await;
    let validation = validation.pop().await;
    if let Some(error) = out_of_memory.or(internal).or(validation) {
        return Err(error.to_string());
    }
    Ok(cache)
}

/// Coordinates scene and interface drawing for a target format.
pub struct Renderer {
    triangle: Option<DiagnosticTriangle>,
    clear: Color,
    scene: Option<crate::render::Renderer>,
    targets: BTreeMap<TargetId, TargetImage>,
    // Targets whose invalid submission was logged, so a collapsed panel warns once.
    invalid_sizes: BTreeSet<TargetId>,
    // Incremented per drawn frame; TargetImage::encoded compares against it.
    frame_stamp: u64,
    output: TextureFormat,
    collector: crate::render::pipeline_stats::PipelineCollector,
}

/// A target's own lighting, from its view or its scene, comes before that of the main scene.
fn target_lighting(
    view: &crate::render::TargetView,
    target: &crate::render::Scene,
    main: &crate::render::Scene,
) -> Option<crate::render::LightingFrame> {
    view.lighting
        .or_else(|| target.lighting_override())
        .or_else(|| main.lighting_override())
}

#[test]
fn a_target_prefers_its_own_lighting_to_the_main_scenes() {
    use crate::{
        glam::{Mat4, Vec3},
        render::{FrameInputs, LightingFrame, Scene, TargetView},
    };
    let lit = |color: Vec3| {
        let mut lighting = LightingFrame::default();
        lighting.sun.color = color;
        lighting
    };
    let scene = |color: Vec3| {
        let mut scene = Scene::default();
        scene.set_frame_inputs(FrameInputs {
            lighting: Some(lit(color)),
            ..Default::default()
        });
        scene
    };
    let (main, own) = (scene(Vec3::X), scene(Vec3::Y));
    let mut view = TargetView {
        view: Mat4::IDENTITY,
        projection: Mat4::IDENTITY,
        eye: Vec3::ZERO,
        clear: Color::TRANSPARENT,
        lighting: None,
    };
    let sun = |view: &TargetView, target: &Scene, main: &Scene| {
        target_lighting(view, target, main).map(|lighting| lighting.sun.color)
    };
    assert_eq!(sun(&view, &own, &main), Some(Vec3::Y));
    assert_eq!(sun(&view, &Scene::default(), &main), Some(Vec3::X));
    assert_eq!(sun(&view, &Scene::default(), &Scene::default()), None);
    view.lighting = Some(lit(Vec3::Z));
    assert_eq!(sun(&view, &own, &main), Some(Vec3::Z));
}

/// Frames without a new picture after which a target frees everything but its last one.
const TARGET_REST_FRAMES: u64 = 60;

struct TargetImage {
    // None for a picture from the renderer before a rebuild, until the target is drawn again.
    target: Option<RenderTarget>,
    // Which lifetime of the ID owns this cached target.
    generation: u64,
    // Frame stamp of the last successful encode. The UI uses the current attachment
    // only for targets stamped this frame and the retained image for every other.
    encoded: Option<u64>,
    // A resize can be encoded before a later view fails. Keep the last submitted view.
    rendered: Option<TextureView>,
}

impl Renderer {
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) fn preview_layers(
        &mut self,
        gpu: &GpuDevice,
        id: crate::render::ModelId,
        m: &amper_assets::Material,
    ) {
        if let Some(scene) = &mut self.scene {
            scene.preview_layers(&gpu.queue, id, m);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Prepare a renderer for the supplied device, target format and game setup.
    ///
    /// # Errors
    ///
    /// Reports renderer resource and pipeline setup failures.
    pub fn new(gpu: &GpuDevice, format: TextureFormat, setup: &RenderSetup) -> Result<Self, Error> {
        Self::new_with_collector(
            gpu,
            format,
            setup,
            None,
            crate::render::pipeline_stats::PipelineCollector::default(),
            crate::render::Warmup::Now,
        )
    }

    pub(crate) fn new_with_collector(
        gpu: &GpuDevice,
        format: TextureFormat,
        setup: &RenderSetup,
        display: Option<&crate::settings::DisplaySettings>,
        collector: crate::render::pipeline_stats::PipelineCollector,
        warmup: crate::render::Warmup,
    ) -> Result<Self, Error> {
        let [r, g, b, a] = setup.clear_color();
        let triangle = setup
            .diagnostic_triangle()
            .then(|| DiagnosticTriangle::new(&gpu.device, format, &collector, gpu.cache.as_ref()));
        let scene = if triangle.is_some() {
            None
        } else {
            let profile = display.map(crate::settings::DisplaySettings::render_profile);
            let (preset, quality) = profile.map_or((setup.preset, None), |(preset, quality)| {
                (preset, Some(quality))
            });
            let preset = if gpu.adapter.get_info().backend == Backend::Gl {
                preset.fallback()
            } else {
                preset
            };
            let cx = gpu.cx(&collector);
            let mut scene = crate::render::Renderer::new_with_warmup(
                &cx,
                format,
                preset,
                setup,
                quality,
                collector.clone(),
                warmup,
            )?;
            // The tests do as a browser does: a texture used after it is destroyed fails them.
            if cfg!(any(target_arch = "wasm32", test)) {
                scene.collect_replaced();
            }
            Some(scene)
        };
        Ok(Self {
            triangle,
            clear: Color { r, g, b, a },
            scene,
            targets: BTreeMap::new(),
            invalid_sizes: BTreeSet::new(),
            frame_stamp: 0,
            output: format,
            collector,
        })
    }

    /// A shell renderer that can present a clear + UI frame without a scene renderer.
    pub(crate) fn ui_only(
        gpu: &GpuDevice,
        format: TextureFormat,
        setup: &RenderSetup,
        collector: crate::render::pipeline_stats::PipelineCollector,
    ) -> Self {
        let [r, g, b, a] = setup.clear_color();
        let triangle = setup
            .diagnostic_triangle()
            .then(|| DiagnosticTriangle::new(&gpu.device, format, &collector, gpu.cache.as_ref()));
        Self {
            triangle,
            clear: Color { r, g, b, a },
            scene: None,
            targets: BTreeMap::new(),
            invalid_sizes: BTreeSet::new(),
            frame_stamp: 0,
            output: format,
            collector,
        }
    }

    // A window without a menu still waits for every material. Keep the draws
    // batched so the window can handle events between submissions.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn prepare_eager_startup(&mut self, gpu: &GpuDevice, setup: &RenderSetup) {
        if let Some(scene) = &mut self.scene {
            if setup.has_warm_first() {
                scene.warm_with_first(&setup.material_models().collect::<Vec<_>>());
            }
            scene.prepare_step(&gpu.cx(&self.collector), usize::MAX);
        }
    }

    // Desktop worker. Resolve all deferred program pipelines without drawing.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn prepare_startup(&mut self, gpu: &GpuDevice) {
        if let Some(scene) = &mut self.scene {
            let cx = gpu.cx(&self.collector);
            // Development builds and tests check every shader variant of the game while loading.
            scene.leave_unused_variants(!cfg!(debug_assertions));
            scene.prepare_step(&cx, usize::MAX);
        }
    }

    /// Builds and draws the materials of the first scene and of `models`, and leaves the others
    /// to [`prepare_later`](Self::prepare_later). Returns once the first are ready.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn prepare_first(
        &mut self,
        gpu: &GpuDevice,
        models: &[crate::render::ModelId],
    ) -> Result<(), Error> {
        if let Some(scene) = &mut self.scene {
            scene.warm_with_first(models);
        }
        self.prepare_startup(gpu);
        if let Some(scene) = &mut self.scene {
            let cx = gpu.cx(&self.collector);
            while scene.warm_step(&cx, usize::MAX)?.is_some() {}
        }
        Ok(())
    }

    /// See [`prepare_later`](crate::render::Renderer::prepare_later).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn prepare_later(&mut self, gpu: &GpuDevice) {
        if let Some(scene) = &mut self.scene {
            scene.prepare_later(&gpu.cx(&self.collector));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn want_models(&mut self, models: &[crate::render::ModelId]) {
        if let Some(scene) = &mut self.scene {
            scene.want_models(models);
        }
    }

    /// Materials whose pipelines are not ready.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn materials_left(&self) -> usize {
        self.scene.as_ref().map_or(0, |scene| scene.programs_left())
    }

    /// Models with such a material.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn waiting_models(&self) -> impl Iterator<Item = crate::render::ModelId> + '_ {
        self.scene
            .as_ref()
            .into_iter()
            .flat_map(|scene| scene.waiting_models())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn submit_startup_batch(&mut self, gpu: &GpuDevice) -> Result<bool, Error> {
        let Some(scene) = &mut self.scene else {
            return Ok(false);
        };
        let cx = gpu.cx(&self.collector);
        scene.submit_warm_step(&cx, 4)
    }

    /// How many steps of the start-up warm-up are left.
    pub(crate) fn warmup_waiting(&self) -> usize {
        crate::render::compiling()
            + self
                .scene
                .as_ref()
                .map_or(0, |scene| scene.warmup_waiting())
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn prepare_pack_pipelines(
        &mut self,
        limit: usize,
        budget: std::time::Duration,
    ) -> bool {
        self.scene
            .as_mut()
            .is_none_or(|scene| scene.prepare_pack_pipelines(limit, budget))
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn prepare_background_pipelines(
        &mut self,
        max_pipelines: usize,
        budget: std::time::Duration,
    ) {
        if let Some(scene) = &mut self.scene {
            scene.prepare_background_pipelines(max_pipelines, budget);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn submit_startup_vfx(
        &mut self,
        gpu: &GpuDevice,
        vfx: &mut crate::vfx::Vfx,
    ) -> Result<bool, Error> {
        let Some(scene) = &mut self.scene else {
            return Ok(false);
        };
        let cx = gpu.cx(&self.collector);
        vfx.submit_warmup(&cx, scene, self.output)?;
        Ok(true)
    }

    /// Warm up visual effects when a scene renderer is available, except on browser GL.
    ///
    /// # Errors
    ///
    /// Reports warmup rendering errors and, on native platforms, device polling failures.
    pub fn warmup_vfx(&mut self, gpu: &GpuDevice, vfx: &mut crate::vfx::Vfx) -> Result<(), Error> {
        if !(cfg!(target_arch = "wasm32") && gpu.device.adapter_info().backend == Backend::Gl)
            && let Some(scene) = &mut self.scene
        {
            vfx.warmup(&gpu.cx(&self.collector), scene, self.output)?;
        }
        Ok(())
    }

    /// Forward a content change to the renderer’s resource cache.
    pub fn asset_event(&mut self, gpu: &GpuDevice, event: crate::assets::AssetEvent) {
        if let Some(scene) = &mut self.scene
            && let Err(error) = scene.asset_event(&gpu.cx(&self.collector), event)
        {
            log::warn!("could not upload streamed asset: {error}");
        }
    }

    // Only the lavapipe tests call this.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn set_stream_decode_budget(&mut self, bytes: usize) {
        if let Some(scene) = &mut self.scene {
            scene.set_stream_decode_budget(bytes);
        }
    }

    // Only the lavapipe tests call this.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn deferred_stream_events(&self) -> usize {
        self.scene
            .as_ref()
            .map_or(0, |scene| scene.deferred_stream_events())
    }

    /// Moves model uploads from the previous renderer on this device, and shares the finished
    /// pictures of its render targets: a game may have drawn them only once.
    pub fn take_models(&mut self, gpu: &GpuDevice, previous: &mut Self) {
        if let (Some(scene), Some(previous)) = (&mut self.scene, &mut previous.scene) {
            scene.take_models(&gpu.cx(&self.collector), previous);
        }
        for (&id, image) in &previous.targets {
            if let (Some(rendered), Entry::Vacant(entry)) =
                (&image.rendered, self.targets.entry(id))
            {
                entry.insert(TargetImage {
                    target: None,
                    generation: image.generation,
                    encoded: None,
                    rendered: Some(rendered.clone()),
                });
            }
        }
    }

    /// Uploads models the game asked for ahead of their first draw. See
    /// [`upload_ahead`](crate::render::renderer::Renderer::upload_ahead).
    pub fn upload_ahead(
        &mut self,
        gpu: &GpuDevice,
        assets: &crate::assets::Assets,
        queue: &mut std::collections::VecDeque<crate::render::ModelId>,
        budget: usize,
    ) -> Result<(), Error> {
        let Some(scene) = &mut self.scene else {
            return Ok(());
        };
        let cx = gpu.cx(&self.collector);
        scene.upload_ahead(&cx, assets, queue, budget)
    }

    /// Models that finished uploading since the last call, with their revisions.
    pub fn take_uploads(&mut self) -> impl Iterator<Item = (crate::render::ModelId, u64)> + '_ {
        self.scene
            .as_mut()
            .into_iter()
            .flat_map(|scene| scene.take_uploads())
    }

    /// Models whose upload failed since the last call, with their revisions and the reasons.
    pub fn take_failed_uploads(
        &mut self,
    ) -> impl Iterator<Item = (crate::render::ModelId, u64, String)> + '_ {
        self.scene
            .as_mut()
            .into_iter()
            .flat_map(|scene| scene.take_failed_uploads())
    }

    /// Textures of half-uploaded models whose pixels are no longer needed. See
    /// [`take_texture_uploads`](crate::render::renderer::Renderer::take_texture_uploads).
    pub fn take_texture_uploads(
        &mut self,
    ) -> impl Iterator<Item = (crate::render::ModelId, u64, u32)> + '_ {
        self.scene
            .as_mut()
            .into_iter()
            .flat_map(|scene| scene.take_texture_uploads())
    }

    /// Released models this renderer could not upload. The host reloads each one.
    pub fn take_reload_requests(&mut self) -> Vec<crate::render::ModelId> {
        self.scene
            .as_mut()
            .map_or_else(Vec::new, |scene| scene.take_reload_requests())
    }

    /// Clears a reload request that failed so the released model is asked for again.
    pub fn reload_failed(&mut self, id: crate::render::ModelId) {
        if let Some(scene) = &mut self.scene {
            scene.reload_failed(id);
        }
    }

    /// Try to prepare the selected models when a scene renderer is available. Success does not
    /// guarantee residency because unavailable models are skipped, reloads may be queued and
    /// upload failures are logged.
    pub fn prewarm_models(
        &mut self,
        gpu: &GpuDevice,
        assets: &crate::assets::Assets,
        models: &[crate::render::ModelId],
    ) -> Result<(), Error> {
        if let Some(scene) = &mut self.scene {
            let cx = gpu.cx(&self.collector);
            for &model in models {
                scene.prepare_model(&cx, assets, model)?;
            }
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Number of warmup draws and elapsed scene warmup time, if recorded.
    pub fn pipeline_warmup(&self) -> Option<(usize, std::time::Duration)> {
        self.scene.as_ref()?.pipeline_warmup()
    }

    /// The scene renderer's effective preset after quality and adapter limits.
    pub fn preset(&self) -> Option<Preset> {
        self.scene.as_ref().map(crate::render::Renderer::preset)
    }

    /// See [`set_point_lights`](crate::render::Renderer::set_point_lights).
    pub(crate) fn set_point_lights(&mut self, budget: usize) {
        if let Some(scene) = &mut self.scene {
            scene.set_point_lights(budget);
        }
    }

    /// The scene renderer's preset and shadow settings, as it runs them.
    pub(crate) fn scene_settings(&self) -> Option<(Preset, crate::render::ShadowSettings)> {
        self.scene
            .as_ref()
            .map(|scene| (scene.preset(), scene.shadow_settings()))
    }

    /// Whether this renderer draws a scene, not only the UI.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn has_scene(&self) -> bool {
        self.scene.is_some()
    }

    pub(crate) fn pipeline_collector(&self) -> &crate::render::pipeline_stats::PipelineCollector {
        &self.collector
    }

    // Only the lavapipe tests call this.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn pipeline_counts_for_test(&self) -> crate::render::pipeline_stats::PipelineCounts {
        self.collector.counts()
    }

    /// Frees what the next frame can make again: the view's buffers, the working buffers of
    /// the render targets, and particle storage. The targets keep their pictures.
    ///
    /// This can run in the background, where iOS ends an app that sends work to the graphics
    /// chip. It submits nothing: the poll only collects what finished frames still held.
    pub(crate) fn release_memory(&mut self, gpu: &GpuDevice, vfx: &mut crate::vfx::Vfx) {
        vfx.release_view_memory();
        if let Some(scene) = &mut self.scene {
            scene.release_view_memory(&gpu.device);
            for target in self
                .targets
                .values_mut()
                .flat_map(|image| &mut image.target)
            {
                scene.rest_target(target);
            }
            // Every frame is submitted by the time `draw` returns.
            scene.destroy_replaced();
        }
        let _ = gpu.device.poll(PollType::Poll);
    }

    /// Frees the view's buffers of a renderer that another one replaces. The pictures of its
    /// render targets stay: [`take_models`](Self::take_models) shares them.
    pub(crate) fn retire(mut self, gpu: &GpuDevice) {
        if let Some(mut scene) = self.scene.take() {
            for target in self
                .targets
                .values_mut()
                .flat_map(|image| &mut image.target)
            {
                scene.rest_target(target);
            }
            scene.retire(&gpu.device);
        }
    }

    /// Encode and submit a frame into the supplied target view at the given pixel size.
    ///
    /// # Errors
    ///
    /// Reports render target creation, resize and scene encoding failures. Check device health
    /// separately for asynchronous errors.
    pub fn draw(
        &mut self,
        gpu: &GpuDevice,
        view: &TextureView,
        size: [u32; 2],
        mut frame: FrameRender<'_>,
    ) -> Result<RenderSample, Error> {
        amper_client_core::heap_scope!(Render);
        let desc = FrameGpu {
            time: frame.time,
            size,
            scene: frame.scene,
            palettes: frame.palettes,
            view_projection: frame.view_projection,
            view: frame.view,
            eye: frame.eye,
            render_scale: frame.render_scale,
        };
        let cx = gpu.cx(&self.collector);
        let (stats, mut commands) = self.begin_frame(gpu, "client frame", &frame.view_projection);
        if let Some(scene) = &mut self.scene {
            scene.set_main_view_scale(frame.manual_scale);
            scene.set_draw_upload_budget(frame.model_upload_budget);
            scene.apply_worlds(frame.worlds);
            let mut sample = RenderSample::default();
            self.frame_stamp = self.frame_stamp.wrapping_add(1);
            let stamp = self.frame_stamp;
            self.targets.retain(|id, image| {
                let kept = frame
                    .targets
                    .get(id)
                    .is_some_and(|submission| submission.generation == image.generation);
                if !kept && let Some(target) = &mut image.target {
                    scene.rest_target(target);
                }
                kept
            });
            self.invalid_sizes
                .retain(|id| frame.targets.contains_key(id));
            // Create GPU targets for new, valid submissions before preparing the batch.
            for (&id, submission) in frame.targets {
                let Some((size, _)) = submission.pending else {
                    continue;
                };
                // A panel can collapse for a frame. Skip only this submission and keep the
                // target's last valid image so the rest of the frame still draws.
                if let Err(error) = validate_target_size(&gpu.device, size) {
                    if self.invalid_sizes.insert(id) {
                        log::warn!("skipping render target {} at size {size:?}: {error}", id.0);
                    }
                    continue;
                }
                let image = self.targets.entry(id).or_insert_with(|| TargetImage {
                    target: None,
                    generation: submission.generation,
                    encoded: None,
                    rendered: None,
                });
                if image.target.is_none() {
                    image.target = Some(scene.create_target(&cx, size)?);
                }
            }
            // Resize and stamp valid submissions. The encode below walks this map directly,
            // so an idle frame does not allocate a batch list.
            for (id, image) in self.targets.iter_mut() {
                let Some(submission) = frame.targets.get(id) else {
                    continue;
                };
                let Some((size, _)) = submission.pending else {
                    continue;
                };
                if validate_target_size(&gpu.device, size).is_err() {
                    continue;
                }
                if let Some(target) = &mut image.target {
                    scene.resize_target(&cx, target, size)?;
                    image.encoded = Some(stamp);
                }
            }
            let (ui_upload, ui_elapsed) = if let Some(ui) = &mut frame.ui {
                let started = Instant::now();
                let uploads = ui.upload_counted(&cx, |id| {
                    let image = self.targets.get(&id)?;
                    if image.encoded == Some(stamp) {
                        image.target.as_ref().map(RenderTarget::color)
                    } else {
                        image.rendered.as_ref()
                    }
                });
                (uploads, started.elapsed())
            } else {
                (FrameUploads::default(), std::time::Duration::ZERO)
            };
            let targets = self.targets.iter_mut().filter_map(|(id, image)| {
                if image.encoded != Some(stamp) {
                    return None;
                }
                let submission = frame.targets.get(id)?;
                let (_, mut view) = submission.pending?;
                view.lighting = target_lighting(&view, &submission.scene, frame.scene);
                Some(TargetBatchItem {
                    target: image.target.as_mut()?,
                    view,
                    scene: &submission.scene,
                })
            });
            scene.encode_with_targets(
                &cx,
                &mut commands,
                MainView {
                    output: view,
                    frame: &desc,
                    assets: frame.assets,
                    overlays: SceneOverlays {
                        vfx: Some(frame.vfx),
                        ui: frame.ui.as_deref().map(|ui| ui as &dyn PassContributor),
                    },
                },
                targets,
            )?;
            sample.render = scene.frame_stats();
            sample.render.record_cpu(FrameStage::Ui, ui_elapsed);
            sample.render.record_uploads(ui_upload);
            sample.render.record_uploads(stats.uploads);
            sample.palette_bytes += scene.palette_upload_bytes();
            sample.model_uploads += scene.model_uploads();
            submit(gpu, commands, &mut sample.render);
            if let Some(ui) = frame.ui {
                ui.frame_submitted();
            }
            if amper_debug::active() {
                scene.profile_submitted(&cx);
            }
            sample.targets_done = true;
            for image in self.targets.values_mut() {
                let Some(target) = &mut image.target else {
                    continue;
                };
                if image.encoded == Some(stamp) {
                    let color = target.color();
                    if image.rendered.as_ref() != Some(color) {
                        image.rendered = Some(color.clone());
                    }
                } else if image
                    .encoded
                    .is_some_and(|last| stamp.wrapping_sub(last) == TARGET_REST_FRAMES)
                {
                    scene.rest_target(target);
                }
            }
            scene.destroy_replaced();
            return Ok(sample);
        }
        Ok(self.draw_without_scene(gpu, view, frame, commands, stats, false))
    }

    /// Encodes a clear + UI frame without a scene renderer or VFX overlays.
    pub(crate) fn draw_first_frame(
        &mut self,
        gpu: &GpuDevice,
        view: &TextureView,
        frame: FrameRender<'_>,
    ) -> Result<RenderSample, Error> {
        amper_client_core::heap_scope!(Render);
        let (stats, commands) = self.begin_frame(gpu, "client first frame", &frame.view_projection);
        Ok(self.draw_without_scene(gpu, view, frame, commands, stats, true))
    }

    /// Starts a frame's statistics and encoder, and uploads the diagnostic triangle's camera.
    fn begin_frame(
        &self,
        gpu: &GpuDevice,
        label: &str,
        view_projection: &crate::glam::Mat4,
    ) -> (FrameStats, CommandEncoder) {
        let mut stats = FrameStats::default();
        if let Some(triangle) = &self.triangle {
            stats.uploads.uniform_bytes += size_of::<[f32; 16]>();
            amper_client_core::heap_scope!(
                Wgpu,
                gpu.queue.write_buffer(
                    &triangle.camera,
                    0,
                    bytemuck::bytes_of(&view_projection.to_cols_array()),
                )
            );
        }
        let commands = amper_client_core::heap_scope!(
            Wgpu,
            gpu.device
                .create_command_encoder(&CommandEncoderDescriptor { label: Some(label) })
        );
        (stats, commands)
    }

    /// Encodes and submits a frame that has no scene. The first one leaves the VFX out.
    fn draw_without_scene(
        &self,
        gpu: &GpuDevice,
        view: &TextureView,
        mut frame: FrameRender<'_>,
        mut commands: CommandEncoder,
        mut stats: FrameStats,
        first: bool,
    ) -> RenderSample {
        if let Some(ui) = &mut frame.ui {
            let started = Instant::now();
            stats.record_uploads(ui.upload_counted(&gpu.cx(&self.collector), |_| None));
            stats.record_cpu(FrameStage::Ui, started.elapsed());
        }
        {
            let desc = RenderPassDescriptor {
                label: Some(if first {
                    "client first frame color"
                } else {
                    "client color"
                }),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(self.clear),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            };
            let mut pass = stats.begin_pass(&mut commands, &desc, FrameStage::Opaque);
            if let Some(triangle) = &self.triangle {
                pass.set_pipeline(&triangle.pipeline);
                pass.set_bind_group(0, &triangle.bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            if !first {
                pass.stage(FrameStage::Vfx);
                frame.vfx.draw_counted(PassId::Ground, &mut pass);
                frame.vfx.draw_counted(PassId::Vfx, &mut pass);
            }
            if let Some(ui) = frame.ui.as_deref() {
                pass.stage(FrameStage::Ui);
                ui.draw_counted(PassId::WorldUi, &mut pass);
                ui.draw_counted(PassId::Ui, &mut pass);
            }
        }
        submit(gpu, commands, &mut stats);
        if let Some(ui) = frame.ui {
            ui.frame_submitted();
        }
        RenderSample {
            render: stats,
            ..Default::default()
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Borrow the scene capture mask texture when available.
    pub fn capture_mask(&self) -> Option<&Texture> {
        self.scene.as_ref()?.capture_mask()
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Read scene GPU pass durations in milliseconds or an empty list when unavailable.
    ///
    /// # Errors
    ///
    /// Propagates timing readback errors.
    pub fn read_timings(&self, gpu: &GpuDevice) -> Result<Vec<(&'static str, f64)>, Error> {
        let cx = gpu.cx(&self.collector);
        self.scene
            .as_ref()
            .map_or_else(|| Ok(Vec::new()), |scene| scene.read_timings(&cx))
    }
}
/// Closes the frame's encoder and hands it to the queue, timing each as its own render stage.
fn submit(gpu: &GpuDevice, commands: CommandEncoder, stats: &mut FrameStats) {
    let started = Instant::now();
    let buffer = amper_client_core::heap_scope!(Wgpu, commands.finish());
    let finished = Instant::now();
    stats.record_cpu(FrameStage::Finish, finished - started);
    amper_client_core::heap_scope!(Wgpu, gpu.queue.submit([buffer]));
    stats.record_cpu(FrameStage::Submit, finished.elapsed());
}

struct DiagnosticTriangle {
    pipeline: RenderPipeline,
    camera: Buffer,
    bind_group: BindGroup,
}

impl DiagnosticTriangle {
    fn new(
        device: &Device,
        format: TextureFormat,
        collector: &crate::render::pipeline_stats::PipelineCollector,
        cache: Option<&PipelineCache>,
    ) -> Self {
        let shader = collector.create_shader_module(
            device,
            ShaderModuleDescriptor {
                label: Some("diagnostic triangle"),
                source: ShaderSource::Wgsl(include_str!("triangle.wgsl").into()),
            },
        );
        let pipeline = collector.create_render_pipeline(
            device,
            crate::render::pipeline_stats::PipelineOrigin::Shell,
            &RenderPipelineDescriptor {
                label: Some("diagnostic triangle"),
                layout: None,
                vertex: VertexState {
                    module: &shader,
                    entry_point: Some("vertex"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(FragmentState {
                    module: &shader,
                    entry_point: Some("fragment"),
                    compilation_options: Default::default(),
                    targets: &[Some(ColorTargetState {
                        format,
                        blend: None,
                        write_mask: ColorWrites::ALL,
                    })],
                }),
                primitive: PrimitiveState::default(),
                depth_stencil: None,
                multisample: MultisampleState::default(),
                multiview_mask: None,
                cache,
            },
        );
        let camera = amper_client_core::heap_scope!(
            Wgpu,
            device.create_buffer(&BufferDescriptor {
                label: Some("diagnostic camera"),
                size: size_of::<[f32; 16]>() as u64,
                usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        );
        let bind_group = device.create_bind_group(&BindGroupDescriptor {
            label: Some("diagnostic camera"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[BindGroupEntry {
                binding: 0,
                resource: camera.as_entire_binding(),
            }],
        });
        Self {
            pipeline,
            camera,
            bind_group,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Convert width and height in pixels to a single-layer texture extent.
pub fn extent([width, height]: [u32; 2]) -> Extent3d {
    Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::pipeline_cache::Policy;
    use std::{fs, path::PathBuf};

    /// A machine without the GPU feature a test needs skips it. CI has lavapipe, so a skip there means a broken
    /// image, and the test fails instead.
    fn skip(reason: &str) {
        let ci = std::env::var("CI").is_ok_and(|value| {
            !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
        });
        assert!(!ci, "{reason}: CI must run this test");
        eprintln!("skipping: {reason}");
    }

    fn vulkan_instance() -> Instance {
        let mut descriptor = InstanceDescriptor::new_without_display_handle_from_env();
        descriptor.backends = Backends::VULKAN;
        Instance::new(descriptor)
    }

    fn lavapipe_supports_pipeline_cache(instance: &Instance) -> bool {
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })) else {
            return false;
        };
        adapter.features().contains(Features::PIPELINE_CACHE)
    }

    fn temp_root(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "amper-pipeline-cache-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("test root");
        root
    }

    fn create_triangle_pipeline(device: &Device, cache: Option<&PipelineCache>) {
        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("cache test triangle"),
            source: ShaderSource::Wgsl(include_str!("triangle.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("cache test camera"),
            entries: &[BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::VERTEX,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("cache test triangle"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let _ = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("cache test triangle"),
            layout: Some(&pipeline_layout),
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                targets: &[Some(ColorTargetState {
                    format: TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            multiview_mask: None,
            cache,
        });
    }

    /// Compare identical pipeline descriptors on independent devices. Disable
    /// Mesa's implicit disk cache to isolate bytes saved by the engine.
    #[test]
    #[ignore = "Vulkan pipeline creation timing"]
    fn persistent_pipeline_timing() -> Result<(), Error> {
        if !lavapipe_supports_pipeline_cache(&vulkan_instance()) {
            skip("lavapipe has no pipeline-cache feature");
            return Ok(());
        }
        let mut samples = [Vec::new(), Vec::new()];
        for _ in 0..11 {
            let root = temp_root("timing");
            let policy = Policy::with_root("timing", root.clone());
            for (index, times) in samples.iter_mut().enumerate() {
                let gpu = pollster::block_on(GpuDevice::new_with_cache(
                    &vulkan_instance(),
                    None,
                    true,
                    Some(policy.clone()),
                ))?;
                let cache = gpu.cache.as_ref().expect("lavapipe cache");
                let before = cache.get_data().map(|data| data.len());
                let mut cx = GpuCx::new(&gpu.device, &gpu.queue);
                cx.cache = Some(cache);
                let renderer = crate::render::Renderer::new(
                    &cx,
                    OFFSCREEN_FORMAT,
                    Preset::High,
                    &RenderSetup::default(),
                )?;
                let stats = renderer.pipeline_collector().startup_stats();
                assert!(stats.before_first_present.total() > 0);
                eprintln!("startup {index} {stats}");
                times.push(std::time::Duration::from_secs_f64(
                    stats.creation_ms / 1000.,
                ));
                if index == 0 {
                    let bytes = gpu.save_pipeline_cache()?.expect("export");
                    eprintln!("empty {before:?}, saved {bytes} bytes");
                }
            }
            fs::remove_dir_all(root)?;
        }
        for (name, mut times) in ["cold", "warm"].into_iter().zip(samples) {
            times.sort();
            eprintln!("{name} median {:?}, samples {times:?}", times[5]);
        }
        Ok(())
    }

    #[test]
    fn unsupported_backends_do_not_enable_pipeline_persistence() {
        for backend in [
            Backend::Dx12,
            Backend::Metal,
            Backend::Gl,
            Backend::BrowserWebGpu,
        ] {
            assert!(!cache_backend_supported(backend), "{backend:?}");
        }
        assert!(cache_backend_supported(Backend::Vulkan));
    }

    #[test]
    fn lavapipe_cold_export_save_and_fresh_device_reload() -> Result<(), Error> {
        let instance = vulkan_instance();
        if !lavapipe_supports_pipeline_cache(&instance) {
            skip("lavapipe has no pipeline-cache feature");
            return Ok(());
        }
        let root = temp_root("round-trip");
        let policy = Policy::with_root("round-trip", root.clone());
        let gpu = pollster::block_on(GpuDevice::new_with_cache(
            &instance,
            None,
            true,
            Some(policy.clone()),
        ))?;
        let cache = gpu.cache.as_ref().expect("lavapipe cache");
        create_triangle_pipeline(&gpu.device, Some(cache));
        if gpu.save_pipeline_cache()?.is_none() {
            skip("lavapipe exported no pipeline-cache bytes");
            let _ = fs::remove_dir_all(&root);
            return Ok(());
        }
        let path = policy.path(&gpu.adapter.get_info())?;
        assert!(fs::metadata(&path)?.len() > 0);
        let adapter = gpu.adapter.get_info();
        drop(gpu);

        let fresh_instance = vulkan_instance();
        let fresh = pollster::block_on(GpuDevice::new_with_cache(
            &fresh_instance,
            None,
            true,
            Some(policy.clone()),
        ))?;
        assert_eq!(fresh.adapter.get_info().vendor, adapter.vendor);
        assert!(fresh.cache.is_some());
        assert!(fresh.cache_policy.is_some());
        drop(fresh);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn headless_device_entry_point_stays_cache_free() -> Result<(), Error> {
        let instance = vulkan_instance();
        let Ok(gpu) = pollster::block_on(GpuDevice::new(&instance, None, true)) else {
            skip("no adapter for the headless pipeline-cache test");
            return Ok(());
        };
        assert!(gpu.cache.is_none());
        assert!(gpu.cache_policy.is_none());
        assert!(gpu.save_pipeline_cache()?.is_none());
        Ok(())
    }

    fn triangle_model() -> crate::assets::Model {
        use crate::assets::{Bounds, Indices, Mesh, Model, Primitive, Vertex};

        let vertices = [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]]
            .into_iter()
            .map(|position| Vertex {
                position,
                normal: [0, 32767],
                tangent: [32766, 0],
                uv: [0; 2],
                joints: [0; 4],
                weights: [255, 0, 0, 0],
            })
            .collect();
        Model {
            meshes: vec![Mesh {
                name: "triangle".into(),
                lod: 0,
                transform: glam::Mat4::IDENTITY,
                skinned: false,
                primitives: vec![Primitive {
                    material: None,
                    bounds: Bounds {
                        min: glam::Vec3::new(-1.0, -1.0, 0.0),
                        max: glam::Vec3::new(1.0, 1.0, 0.0),
                    },
                    vertices,
                    indices: Indices::U16(vec![0, 1, 2]),
                    uv_scale: [1.0; 2],
                    uv_offset: [0.0; 2],
                    uv1: None,
                    colors: vec![],
                }],
            }],
            ..Default::default()
        }
    }

    fn register_static_triangle(setup: &mut RenderSetup) {
        use crate::render::{MaterialModule, MaterialPass, MaterialPhase, ModelId};

        let module = MaterialModule {
            label: "flat".into(),
            source: "@fragment fn shade(v: Fragment) -> @location(0) vec4<f32> { \
                     return vec4<f32>(v.uv, 0.0, 1.0); }"
                .into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("shade"),
            )],
            textures: vec![],
        };
        setup.register_static_model(ModelId(0xff90), triangle_model(), module, Vec::new());
    }

    #[test]
    fn a_lost_device_is_reported_and_a_fresh_device_rebuilds_the_renderer() -> Result<(), Error> {
        use std::sync::atomic::Ordering;

        let instance = vulkan_instance();
        let Ok(gpu) = pollster::block_on(GpuDevice::new(&instance, None, true)) else {
            skip("no lavapipe adapter for the device loss test");
            return Ok(());
        };
        let mut setup = RenderSetup::default();
        register_static_triangle(&mut setup);
        setup.set_static_model_reload(|setup| {
            register_static_triangle(setup);
            Ok(())
        });
        let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT, &setup)?;
        gpu.health.check()?;

        // The nearest thing to a driver reset this machine can do.
        gpu.device.destroy();
        for _ in 0..1_000 {
            if gpu.health.0.lost.load(Ordering::Acquire) {
                break;
            }
            let _ = gpu.device.poll(PollType::Poll);
            std::thread::yield_now();
        }
        assert!(
            gpu.health.0.lost.load(Ordering::Acquire),
            "the lost callback ran"
        );
        let error = gpu.health.check().expect_err("a lost device is an error");
        assert!(
            error.to_string().contains("graphics device was lost"),
            "{error}"
        );
        // A frame already in flight keeps calling the dead device. None of it may reach
        // wgpu's default handler, which panics.
        let buffer = gpu.device.create_buffer(&BufferDescriptor {
            label: Some("after loss"),
            size: 64,
            usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.queue.write_buffer(&buffer, 0, &[0; 64]);
        let encoder = gpu
            .device
            .create_command_encoder(&CommandEncoderDescriptor::default());
        gpu.queue.submit([encoder.finish()]);
        drop(renderer);

        // The restart path: a new instance and device, the same setup.
        let fresh_instance = vulkan_instance();
        let fresh = pollster::block_on(GpuDevice::new(&fresh_instance, None, true))?;
        assert!(
            Renderer::new(&fresh, OFFSCREEN_FORMAT, &setup).is_err(),
            "the static model's source was dropped after its first upload"
        );
        assert!(setup.reload_static_models()?);
        let _rebuilt = Renderer::new(&fresh, OFFSCREEN_FORMAT, &setup)?;
        fresh.health.check()?;
        Ok(())
    }

    #[test]
    fn a_failed_allocation_is_reported_even_after_an_invalid_write() {
        let health = DeviceHealth::default();
        health.0.uncaptured(&wgpu::Error::OutOfMemory {
            source: "allocation failed".into(),
        });
        health.0.uncaptured(&wgpu::Error::Validation {
            source: "invalid texture".into(),
            description: "write to an invalid texture".into(),
        });
        let error = health.check().unwrap_err().to_string();
        assert!(error.contains("ran out of graphics memory"), "{error}");
    }

    #[test]
    fn a_failed_device_explains_the_error_of_a_frame() {
        let health = DeviceHealth::default();
        let error = health.explain("a frame failed".into());
        assert_eq!(error.to_string(), "a frame failed");
        health.0.uncaptured(&wgpu::Error::OutOfMemory {
            source: "allocation failed".into(),
        });
        let error = health.explain("a frame failed".into());
        assert_eq!(error.to_string(), OUT_OF_MEMORY);
    }

    #[test]
    fn a_failed_device_decides_the_outcome_of_its_work() {
        let health = DeviceHealth::default();
        assert_eq!(health.outcome(Ok(1)).unwrap(), 1);
        let failed = || Err::<u32, Error>("a frame failed".into());
        let error = health.outcome(failed()).unwrap_err();
        assert_eq!(error.to_string(), "a frame failed");
        health.0.fail("no memory left".into());
        for result in [Ok(1), failed()] {
            let error = health.outcome(result).unwrap_err();
            assert_eq!(error.to_string(), "no memory left");
        }
    }

    #[test]
    fn dropping_a_device_is_no_failure() -> Result<(), Error> {
        let instance = vulkan_instance();
        let Ok(gpu) = pollster::block_on(GpuDevice::new(&instance, None, true)) else {
            skip("no adapter to drop");
            return Ok(());
        };
        let health = gpu.health.clone();
        drop(gpu);
        assert!(health.check().is_ok());
        Ok(())
    }

    #[test]
    fn the_first_device_failure_is_the_one_reported() {
        let health = DeviceHealth::default();
        assert!(health.check().is_ok());
        health
            .0
            .fail("the graphics device failed: out of memory".into());
        health.0.fail("a later consequence".into());
        let error = health.check().expect_err("a failed device is an error");
        assert_eq!(
            error.to_string(),
            "the graphics device failed: out of memory"
        );
    }

    #[test]
    fn a_lost_webgl_context_is_a_lost_device() {
        let health = DeviceHealth::default();
        health.0.fail("an error the loss caused".into());
        health.lose_context();
        let error = health
            .check()
            .expect_err("nothing can be drawn")
            .to_string();
        assert!(error.contains("graphics device was lost"), "{error}");
        assert!(error.contains("WebGL context"), "{error}");
    }

    #[test]
    fn exhausted_memory_stays_the_reason_when_the_device_is_lost_over_it() {
        use std::sync::atomic::Ordering;

        let health = DeviceHealth::default();
        health.0.uncaptured(&wgpu::Error::OutOfMemory {
            source: "allocation failed".into(),
        });
        health.0.lose("the driver stopped it");
        assert!(health.0.lost.load(Ordering::Acquire), "still a lost device");
        let error = health.check().unwrap_err().to_string();
        assert!(error.contains("ran out of graphics memory"), "{error}");
    }

    #[test]
    fn a_device_lost_for_want_of_memory_says_so() {
        use std::sync::atomic::Ordering;

        assert_eq!(
            wgpu::hal::DeviceError::OutOfMemory.to_string(),
            HAL_OUT_OF_MEMORY
        );
        let report = |reason, message: &str| {
            let health = DeviceHealth::default();
            health.0.lost_by_wgpu(reason, message);
            assert!(health.0.lost.load(Ordering::Acquire));
            // The error of the call that lost the device follows the loss.
            health.0.uncaptured(&wgpu::Error::OutOfMemory {
                source: "Not enough memory left.".into(),
            });
            let failed = health.0.failed.load(Ordering::Acquire);
            (failed, health.check().unwrap_err().to_string())
        };
        let unknown = DeviceLostReason::Unknown;
        assert_eq!(
            report(unknown, HAL_OUT_OF_MEMORY),
            (true, OUT_OF_MEMORY.into())
        );
        for (reason, message, cause) in [
            (unknown, "Device is lost", "Device is lost"),
            (unknown, "", "the driver stopped it"),
            (DeviceLostReason::Destroyed, "", "it was destroyed"),
        ] {
            let (failed, error) = report(reason, message);
            assert!(!failed, "{error}");
            assert!(
                error.contains(&format!("device was lost: {cause}")),
                "{error}"
            );
        }
    }

    #[test]
    fn a_context_lost_before_its_device_is_known_is_reported_with_it() {
        let state = ContextState::default();
        let health = DeviceHealth::default();
        state.lose();
        state.set_device(&health);
        assert!(health.check().is_err());

        let state = ContextState::default();
        let health = DeviceHealth::default();
        state.set_device(&health);
        assert!(health.check().is_ok());
        state.lose();
        assert!(health.check().is_err());
    }

    #[test]
    fn rejected_seed_retries_with_no_data() {
        let seed = vec![7; 32];
        let mut attempts = Vec::new();
        let (recovered, outcome) = pollster::block_on(seed_then_empty(
            Some(std::sync::Arc::new(seed.clone())),
            |data| {
                attempts.push(data.map(|data| (*data).clone()));
                let result = if attempts.len() == 1 {
                    Err("injected scoped-creation error".to_string())
                } else {
                    Ok(())
                };
                Box::pin(async move { result })
            },
        ));
        assert_eq!(attempts, [Some(seed), None]);
        assert_eq!(outcome, CacheOutcome::Empty);
        assert_eq!(recovered, Some(()));
    }
}

/// The portable limits, with the adapter's own texture sizes: a canvas on a large or
/// high-density screen is wider than the 2048 pixels WebGL2 promises.
fn required_limits(backend: Backend, adapter: Limits) -> Limits {
    if backend == Backend::Gl {
        Limits::downlevel_webgl2_defaults()
    } else {
        Limits::downlevel_defaults()
    }
    .using_resolution(adapter)
}

#[cfg(test)]
#[test]
fn gl_draws_windows_wider_than_2048_pixels() {
    let adapter = Limits {
        max_texture_dimension_2d: 16384,
        ..Limits::downlevel_webgl2_defaults()
    };
    let limits = required_limits(Backend::Gl, adapter);
    assert_eq!(limits.max_texture_dimension_2d, 16384);
    assert_eq!(limits.max_storage_buffers_per_shader_stage, 0);
}
