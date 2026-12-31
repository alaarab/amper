//! Pipeline creation and per-frame render encoding statistics.
//!
//! WebGPU compiles a pipeline during creation, so startup time depends on how many
//! exist before the first frame is submitted. A renderer and every path that creates
//! pipelines for it (materials, post, VFX, UI and the shell) share one
//! [`PipelineCollector`]. The startup marks take a coherent snapshot at the submission
//! boundary; rendering never depends on the counts.

use std::{
    ops::Range,
    sync::{Arc, Mutex, MutexGuard},
};

use wgpu::{
    Backend, BindGroup, ComputePipeline, ComputePipelineDescriptor, Device, RenderPipeline,
    RenderPipelineDescriptor, ShaderModule, ShaderModuleDescriptor, ShaderSource,
};

/// What a pipeline or shader module was created for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipelineOrigin {
    /// Game, engine and VFX material permutations registered in the renderer.
    Materials,
    /// Fullscreen post, bloom, SSAO and multiply passes.
    Post,
    /// VFX quads and scene batches such as water.
    Vfx,
    /// UI pipelines.
    Ui,
    /// Shell-only drawing such as the diagnostic triangle.
    Shell,
}

/// Counts of pipelines and shader modules created by one renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipelineCounts {
    /// Render pipelines created.
    pub render: usize,
    /// Compute pipelines created.
    pub compute: usize,
    /// Shader modules created. wgpu does not deduplicate equal sources.
    pub shader_modules: usize,
    /// Render pipelines created for material permutations.
    pub materials: usize,
    /// Render pipelines created for fullscreen and post effects.
    pub post: usize,
    /// Render pipelines created for VFX quads and scene batches.
    pub vfx: usize,
    /// Render pipelines created for the UI.
    pub ui: usize,
    /// Render pipelines created by the shell itself.
    pub shell: usize,
}

impl PipelineCounts {
    /// Render and compute pipelines together.
    pub fn total(&self) -> usize {
        self.render + self.compute
    }

    /// Render pipelines attributed to an origin. Equals [`Self::render`].
    pub fn by_origin(&self) -> usize {
        self.materials + self.post + self.vfx + self.ui + self.shell
    }
}

/// A device paired with the collector that should count its creations.
#[derive(Clone, Copy)]
pub struct PipelineCtx<'a> {
    /// GPU device on which the instrumented resources are created.
    pub device: &'a Device,
    /// Shared destination for pipeline timings and creation counts.
    pub collector: &'a PipelineCollector,
    /// Optional persistent pipeline cache owned by the device.
    pub cache: Option<&'a wgpu::PipelineCache>,
}

impl<'a> PipelineCtx<'a> {
    /// Pairs the device and collector without a pipeline cache.
    pub fn new(device: &'a Device, collector: &'a PipelineCollector) -> Self {
        Self {
            device,
            collector,
            cache: None,
        }
    }

    /// Pairs the device and collector with an optional cache for pipeline construction.
    pub fn with_cache(
        device: &'a Device,
        collector: &'a PipelineCollector,
        cache: Option<&'a wgpu::PipelineCache>,
    ) -> Self {
        Self {
            device,
            collector,
            cache,
        }
    }

    /// Creates a shader module and records its creation with the collector.
    pub fn create_shader_module(&self, desc: ShaderModuleDescriptor<'_>) -> ShaderModule {
        self.collector.create_shader_module(self.device, desc)
    }

    /// Creates a render pipeline, counting it by origin and adding its build time to the overall total.
    pub fn create_render_pipeline(
        &self,
        origin: PipelineOrigin,
        desc: &RenderPipelineDescriptor<'_>,
    ) -> RenderPipeline {
        self.collector
            .create_render_pipeline(self.device, origin, desc)
    }

    /// Creates a compute pipeline with this context's cache and collector.
    pub fn create_compute_pipeline(&self, desc: &ComputePipelineDescriptor<'_>) -> ComputePipeline {
        let desc = ComputePipelineDescriptor {
            cache: self.cache,
            ..desc.clone()
        };
        self.collector.create_compute_pipeline(self.device, &desc)
    }
}

/// Pipeline creation split at the first successful present (or offscreen submission).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PipelineStartupStats {
    /// Creations up to the first present, or all creations so far if one is pending.
    pub before_first_present: PipelineCounts,
    /// Creations since the first present.
    pub after_first_present: PipelineCounts,
    /// Whether the renderer has presented or submitted its first offscreen frame.
    pub first_presented: bool,
    /// Sum of CPU time spent in render and compute pipeline creation.
    pub creation_ms: f64,
    /// Time spent waiting for pipeline warm-up submissions.
    pub warmup_wait_ms: f64,
}

impl std::fmt::Display for PipelineStartupStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "before={} after={} materials_before={} materials_after={} creation_ms={:.3} warmup_wait_ms={:.3}",
            self.before_first_present.total(),
            self.after_first_present.total(),
            self.before_first_present.materials,
            self.after_first_present.materials,
            self.creation_ms,
            self.warmup_wait_ms,
        )
    }
}

impl PipelineStartupStats {
    fn current_counts(&mut self) -> &mut PipelineCounts {
        if self.first_presented {
            &mut self.after_first_present
        } else {
            &mut self.before_first_present
        }
    }
}

/// A renderer's pipeline counts, shared with the paths that create its pipelines.
///
/// Cloning is cheap and shares the same counters. Every update and every snapshot takes
/// one lock, so a snapshot never shows a render pipeline without its origin bucket.
#[derive(Clone, Debug, Default)]
pub struct PipelineCollector {
    stats: Arc<Mutex<PipelineStartupStats>>,
    shader_times: Arc<Mutex<(std::time::Duration, std::time::Duration)>>,
    /// Pipelines made on other threads while frames go on, and the time that took.
    beside: Arc<Mutex<(usize, std::time::Duration)>>,
}

impl PipelineCollector {
    fn state(&self) -> MutexGuard<'_, PipelineStartupStats> {
        self.stats.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Coherent snapshot of pipeline creation and warm-up.
    pub fn startup_stats(&self) -> PipelineStartupStats {
        *self.state()
    }

    /// Separates subsequent creations from those preceding the first present.
    pub fn mark_presented(&self) {
        self.state().first_presented = true;
    }

    /// Waits until the GPU has finished a submission that draws `count` materials or effects for
    /// the first time, and records the time. Before the first presented frame it waits as long as
    /// that takes: a software GPU can be slow, and there is no picture yet to go back to.
    ///
    /// # Errors
    /// Once a frame was presented, returns an error if the GPU is not done in time. The wait holds
    /// up the caller's thread, and a stalled GPU must not hold it for good. A driver may compile
    /// each of the `count` now, so the limit is 10 seconds and one more for each.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn wait_for_warmup(
        &self,
        device: &Device,
        submission: wgpu::SubmissionIndex,
        count: usize,
    ) -> Result<(), amper_client_core::Error> {
        let started = std::time::Instant::now();
        let limit = warmup_limit(self.startup_stats().first_presented, count);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: limit,
            })
            .map_err(|error| format!("the GPU did not finish a warm-up of {count}: {error}"))?;
        self.record_warmup_wait(started.elapsed());
        Ok(())
    }

    /// Adds elapsed time waiting for GPU warm-up.
    pub fn record_warmup_wait(&self, elapsed: std::time::Duration) {
        self.state().warmup_wait_ms += elapsed.as_secs_f64() * 1_000.0;
    }

    /// Coherent snapshot of everything counted so far.
    pub fn counts(&self) -> PipelineCounts {
        let state = self.state();
        let a = state.before_first_present;
        let b = state.after_first_present;
        PipelineCounts {
            render: a.render + b.render,
            compute: a.compute + b.compute,
            shader_modules: a.shader_modules + b.shader_modules,
            materials: a.materials + b.materials,
            post: a.post + b.post,
            vfx: a.vfx + b.vfx,
            ui: a.ui + b.ui,
            shell: a.shell + b.shell,
        }
    }

    /// Pipelines a frame waited for or start-up made, and the milliseconds that took: all but
    /// those made on other threads while frames went on.
    pub(crate) fn in_frames(&self) -> (usize, f64) {
        // Held until the totals are read, so the two agree.
        let beside = self.beside.lock().unwrap_or_else(|e| e.into_inner());
        let made = self.startup_stats().creation_ms - beside.1.as_secs_f64() * 1_000.0;
        (self.counts().total() - beside.0, made)
    }

    fn record_render(&self, origin: PipelineOrigin, elapsed: std::time::Duration) {
        let mut beside = BESIDE_FRAMES
            .get()
            .then(|| self.beside.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(beside) = &mut beside {
            beside.0 += 1;
            beside.1 += elapsed;
        }
        let mut state = self.state();
        state.creation_ms += elapsed.as_secs_f64() * 1_000.0;
        let counts = state.current_counts();
        counts.render += 1;
        match origin {
            PipelineOrigin::Materials => counts.materials += 1,
            PipelineOrigin::Post => counts.post += 1,
            PipelineOrigin::Vfx => counts.vfx += 1,
            PipelineOrigin::Ui => counts.ui += 1,
            PipelineOrigin::Shell => counts.shell += 1,
        }
    }

    fn record_compute(&self, elapsed: std::time::Duration) {
        let mut state = self.state();
        state.creation_ms += elapsed.as_secs_f64() * 1_000.0;
        state.current_counts().compute += 1;
    }

    fn record_shader_module(&self) {
        self.state().current_counts().shader_modules += 1;
    }

    /// Startup instrumentation sums WGSL assembly and module creation milliseconds across workers.
    #[doc(hidden)]
    pub fn shader_times_ms(&self) -> (f64, f64) {
        let (assembly, modules) = *self.shader_times.lock().unwrap_or_else(|e| e.into_inner());
        (
            assembly.as_secs_f64() * 1000.,
            modules.as_secs_f64() * 1000.,
        )
    }

    pub(crate) fn assemble<T>(&self, build: impl FnOnce() -> T) -> T {
        let start = web_time::Instant::now();
        let result = build();
        let elapsed = start.elapsed();
        self.shader_times
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0 += elapsed;
        result
    }

    /// Creates a shader module and counts it.
    pub fn create_shader_module(
        &self,
        device: &Device,
        desc: ShaderModuleDescriptor<'_>,
    ) -> ShaderModule {
        let source = match &desc.source {
            ShaderSource::Wgsl(source) => KEPT_SHADERS.with_borrow(|kept| {
                let kept = kept.as_ref()?;
                Some(match kept.get(source.as_ref()) {
                    Some(module) => Ok(module.clone()),
                    None => Err(source.to_string()),
                })
            }),
            _ => None,
        };
        let source = match source {
            Some(Ok(module)) => return module,
            Some(Err(source)) => Some(source),
            None => None,
        };
        let desc = match desc.source {
            ShaderSource::Wgsl(source) if device.adapter_info().backend == Backend::Dx12 => {
                ShaderModuleDescriptor {
                    label: desc.label,
                    source: ShaderSource::Wgsl(
                        self.assemble(|| crate::geometry::d3d12_wgsl(source)),
                    ),
                }
            }
            source => ShaderModuleDescriptor {
                label: desc.label,
                source,
            },
        };
        let start = web_time::Instant::now();
        let module = amper_client_core::heap_scope!(Wgpu, device.create_shader_module(desc));
        let elapsed = start.elapsed();
        self.shader_times
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1 += elapsed;
        self.record_shader_module();
        if let Some(source) = source {
            KEPT_SHADERS.with_borrow_mut(|kept| {
                if let Some(kept) = kept {
                    kept.insert(source, module.clone());
                }
            });
        }
        module
    }

    /// Creates a render pipeline and counts it under `origin`.
    pub fn create_render_pipeline(
        &self,
        device: &Device,
        origin: PipelineOrigin,
        desc: &RenderPipelineDescriptor<'_>,
    ) -> RenderPipeline {
        let started = web_time::Instant::now();
        let pipeline = amper_client_core::heap_scope!(Wgpu, device.create_render_pipeline(desc));
        // Counted once, when it is finished.
        if !left_compiling() && !UNCOUNTED.get() {
            self.record_render(origin, started.elapsed());
        }
        pipeline
    }

    /// Creates a compute pipeline and counts it.
    pub fn create_compute_pipeline(
        &self,
        device: &Device,
        desc: &ComputePipelineDescriptor<'_>,
    ) -> ComputePipeline {
        let started = web_time::Instant::now();
        let pipeline = amper_client_core::heap_scope!(Wgpu, device.create_compute_pipeline(desc));
        self.record_compute(started.elapsed());
        pipeline
    }
}

/// Runs `create` without blocking on GL. True if the driver is still compiling: discard the
/// invalid pipeline and create it again in a later frame.
///
/// GL finds the program it has started only through the same shader modules. Repeat the creation
/// inside [`keeping_shaders`], or with modules of your own.
pub(crate) fn without_waiting<T>(create: impl FnOnce() -> T) -> (T, bool) {
    #[cfg(test)]
    if let Some(left) = PRETEND_COMPILING.get().checked_sub(1) {
        PRETEND_COMPILING.set(left);
        return (create(), true);
    }
    #[cfg(any(not(target_arch = "wasm32"), feature = "webgl2"))]
    {
        wgpu::hal::without_waiting(create)
    }
    #[cfg(not(any(not(target_arch = "wasm32"), feature = "webgl2")))]
    (create(), false)
}

/// Shader modules by their source.
pub(crate) type Shaders = std::collections::BTreeMap<String, ShaderModule>;

/// Runs `create`, which takes its shader modules from `shaders` and leaves new ones there.
pub(crate) fn keeping_shaders<T>(shaders: &mut Shaders, create: impl FnOnce() -> T) -> T {
    struct Restore(Option<Shaders>);
    impl Drop for Restore {
        fn drop(&mut self) {
            KEPT_SHADERS.set(self.0.take());
        }
    }
    let _restore = Restore(KEPT_SHADERS.replace(Some(std::mem::take(shaders))));
    let result = create();
    *shaders = KEPT_SHADERS.take().unwrap_or_default();
    result
}

#[cfg(test)]
thread_local! {
    /// How many of the next [`without_waiting`] calls report a driver that is still compiling.
    pub(crate) static PRETEND_COMPILING: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

thread_local! {
    static KEPT_SHADERS: std::cell::RefCell<Option<Shaders>> = const { std::cell::RefCell::new(None) };
    static UNCOUNTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BESIDE_FRAMES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread runs inside [`beside_frames`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_beside_frames() -> bool {
    BESIDE_FRAMES.get()
}

/// With `on`, no frame waits for the pipelines `create` makes, so none counts them as its own.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn beside_frames<T>(on: bool, create: impl FnOnce() -> T) -> T {
    let before = BESIDE_FRAMES.replace(on);
    let result = create();
    BESIDE_FRAMES.set(before);
    result
}

/// Runs `create` without counting the pipelines it only starts.
#[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
pub(crate) fn uncounted(create: impl FnOnce()) {
    UNCOUNTED.set(true);
    create();
    UNCOUNTED.set(false);
}

fn left_compiling() -> bool {
    #[cfg(any(not(target_arch = "wasm32"), feature = "webgl2"))]
    {
        wgpu::hal::left_compiling()
    }
    #[cfg(not(any(not(target_arch = "wasm32"), feature = "webgl2")))]
    false
}

/// Threads that build pipelines side by side while a renderer loads: 1 builds them one after
/// another. Metal, Vulkan and D3D12 use bounded parallel warmup by default.
///
/// D3D12 compiles a pipeline's shader stages with FXC inside pipeline creation, on the thread
/// that asked, and on a cold start that is nearly all of the load. `AMPER_PIPELINE_THREADS`
/// sets the count on any native backend; 1 turns the threads off.
pub fn pipeline_threads(device: &Device) -> usize {
    if cfg!(target_arch = "wasm32") {
        return 1;
    }
    threads_beside(device, 0)
}

/// Threads that build pipelines while a menu is on screen: [`pipeline_threads`] for a machine
/// with [`MENU_CORES`] fewer cores. A count asked for by name is taken as it is.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn warmup_threads(device: &Device) -> usize {
    threads_beside(device, MENU_CORES)
}

/// Cores a warm-up leaves to the game's main thread and to audio.
#[cfg(not(target_arch = "wasm32"))]
const MENU_CORES: usize = 2;

fn threads_beside(device: &Device, busy: usize) -> usize {
    pipeline_threads_for(
        device.adapter_info().backend,
        std::env::var("AMPER_PIPELINE_THREADS")
            .ok()
            .and_then(|threads| threads.parse().ok()),
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .saturating_sub(busy),
    )
}

/// How long [`PipelineCollector::wait_for_warmup`] waits at most.
#[cfg(not(target_arch = "wasm32"))]
fn warmup_limit(first_presented: bool, count: usize) -> Option<std::time::Duration> {
    first_presented.then(|| std::time::Duration::from_secs(10 + count as u64))
}

fn pipeline_threads_for(backend: wgpu::Backend, requested: Option<usize>, cores: usize) -> usize {
    requested
        .unwrap_or(match backend {
            wgpu::Backend::Dx12 => cores.min(8),
            wgpu::Backend::Metal | wgpu::Backend::Vulkan => cores.min(4),
            _ => 1,
        })
        .max(1)
}

/// Runs `work` on up to `threads` threads, this one among them. `work` returns when nothing is
/// left to take, so if the system refuses a thread, those that run do its share. A panic in one
/// panics here once the others are done.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn drain_on_threads(threads: usize, work: impl Fn() + Sync) {
    drain_with(std::thread::Builder::new, threads, &work);
}

/// Measurement only: the calling thread builds with the priority of work the player waits for.
#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
pub fn raise_priority() {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
    }
    if std::env::var_os("AMPER_BUILD_PRIORITY").is_some() {
        // QOS_CLASS_USER_INITIATED
        let refused = unsafe { pthread_set_qos_class_self_np(0x19, 0) };
        println!("amper:build-priority refused={refused}");
    }
}

#[cfg(not(target_vendor = "apple"))]
pub fn raise_priority() {}

#[cfg(not(target_arch = "wasm32"))]
fn drain_with(
    builder: impl Fn() -> std::thread::Builder,
    threads: usize,
    work: &(impl Fn() + Sync),
) {
    std::thread::scope(|scope| {
        for _ in 1..threads {
            let thread = builder().name("pipelines".into());
            let urgent = || {
                raise_priority();
                work();
            };
            if let Err(error) = thread.spawn_scoped(scope, urgent) {
                log::warn!("could not start a pipeline thread: {error}");
                break;
            }
        }
        work();
    });
}

/// Runs `build` for every index below `count` on up to `threads` threads, this one among
/// them, and returns the results in index order. A build that panics panics here.
#[cfg(not(target_arch = "wasm32"))]
pub fn build_on_threads<T: Send + Sync>(
    threads: usize,
    count: usize,
    build: impl Fn(usize) -> T + Sync,
) -> Vec<T> {
    if threads < 2 || count < 2 {
        return (0..count).map(build).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let built: Vec<std::sync::OnceLock<T>> = (0..count).map(|_| Default::default()).collect();
    let work = || {
        while let Some((index, slot)) = {
            let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            built.get(index).map(|slot| (index, slot))
        } {
            let _ = slot.set(build(index));
        }
    };
    drain_on_threads(threads.min(count), work);
    built
        .into_iter()
        .map(|slot| slot.into_inner().expect("every index is built"))
        .collect()
}

/// CPU work attributed to a render stage. Depth and outlines are part of opaque;
/// fullscreen effects and presentation are post. Capture geometry is opaque.
/// Finish closes the frame's command encoder and submit hands it to the queue;
/// the caller that owns the encoder records both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameStage {
    /// Prepare frame resources before drawing.
    Prep,
    /// Record shadow caster passes.
    Shadow,
    /// Record solid geometry and related passes.
    Opaque,
    /// Record sorted translucent draws.
    Transparent,
    /// Record visual effects.
    Vfx,
    /// Record interface draws.
    Ui,
    /// Process the scene image for presentation.
    Post,
    /// Finish encoding command buffers before submission.
    Finish,
    /// Send recorded work to the GPU queue.
    Submit,
}

/// Bytes actually written for frame uniforms and instance vertex data.
/// The separate palette counter covers skin matrices, including texture palettes.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameUploads {
    /// Bytes written for shader uniforms.
    pub uniform_bytes: usize,
    /// Bytes written for per-instance data.
    pub instance_bytes: usize,
}

/// Work recorded for the last encode, including any preview targets in the batch.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    /// Render passes begun for the frame. On a tiled GPU each one that loads the scene moves the
    /// whole picture between memory and the tiles.
    pub passes: usize,
    /// Colour, depth and stencil attachments those passes read back from memory. A phone's GPU
    /// copies each of them into its tiles first.
    pub attachment_loads: usize,
    /// Colour, depth and stencil attachments and resolve targets those passes write to memory.
    pub attachment_stores: usize,
    /// Tracked draw commands including indexed and instanced draws.
    pub draws: usize,
    /// Subset of draws whose instance range contains more than one instance.
    pub instanced_draws: usize,
    /// Changes to a different pipeline, including the first bind in each pass.
    pub pipeline_switches: usize,
    /// Changes to a group's binding at its slot, including first binds.
    pub bind_group_switches: usize,
    /// Pipeline, bind group, vertex buffer, index buffer and stencil reference calls
    /// the engine's recorders made.
    pub state_calls: usize,
    /// The state calls that reached wgpu: the rest repeated what the pass had bound.
    pub state_calls_forwarded: usize,
    /// Total reported uniform and instance buffer traffic for this frame.
    pub uploads: FrameUploads,
    /// Primitive instances that reached batching: the ones no view could see were left out.
    pub jobs: usize,
    /// Static-world primitives resolved from their models. Zero while the kept list is reused.
    pub static_resolved: usize,
    /// Skinned instances left out because their posed bounds lay outside the main view and
    /// every shadow cascade.
    pub culled_skinned: usize,
    /// Milliseconds this thread spent uploading models since the last frame was encoded. What a
    /// draw asked for is also part of [`FrameStage::Prep`].
    pub model_upload_ms: f64,
    /// Render and compute pipelines created since the last frame was encoded.
    pub pipelines: usize,
    /// Milliseconds spent creating them. Pipelines made on other threads count too.
    pub pipeline_ms: f64,
    pub(crate) effect_lights: crate::effect_lights::EffectLightStats,
    pub(crate) local_lights: u32,
    cpu_ms: [f64; 9],
}

impl FrameStats {
    /// Admission and retirement counters from main-scene effect lights.
    pub fn effect_lights(&self) -> crate::effect_lights::EffectLightStats {
        self.effect_lights
    }

    /// Local lights written to the main view uniform after renderer selection.
    pub fn local_lights(&self) -> u32 {
        self.local_lights
    }

    /// Accumulated CPU time in milliseconds for one stage of this frame.
    pub fn cpu_ms(&self, stage: FrameStage) -> f64 {
        self.cpu_ms[stage as usize]
    }

    /// Adds a measured duration to this stage’s CPU total.
    pub fn record_cpu(&mut self, stage: FrameStage, elapsed: std::time::Duration) {
        self.cpu_ms[stage as usize] += elapsed.as_secs_f64() * 1_000.0;
    }

    /// Adds uniform and instance byte counts to the frame totals.
    pub fn record_uploads(&mut self, uploads: FrameUploads) {
        self.uploads.uniform_bytes += uploads.uniform_bytes;
        self.uploads.instance_bytes += uploads.instance_bytes;
    }

    /// Starts a tracked render pass that charges encoding time to the selected stage.
    pub fn begin_pass<'a, 'p>(
        &'a mut self,
        encoder: &'p mut wgpu::CommandEncoder,
        desc: &wgpu::RenderPassDescriptor<'_>,
        stage: FrameStage,
    ) -> FramePass<'a, 'p> {
        let start = web_time::Instant::now();
        self.passes += 1;
        let [loads, stores] = attachment_traffic(desc);
        self.attachment_loads += loads;
        self.attachment_stores += stores;
        FramePass {
            raw: Some(PassInner::Owned(encoder.begin_render_pass(desc))),
            stats: Some(self),
            clock: Some((stage, start)),
            bound: Bound::default(),
        }
    }
}

/// How many attachments a pass loads from memory and stores to it.
fn attachment_traffic(desc: &wgpu::RenderPassDescriptor<'_>) -> [usize; 2] {
    fn operations<V>(ops: &wgpu::Operations<V>) -> [bool; 2] {
        [
            matches!(ops.load, wgpu::LoadOp::Load),
            ops.store == wgpu::StoreOp::Store,
        ]
    }
    let mut traffic = [0; 2];
    let mut count = |[load, store]: [bool; 2]| {
        traffic[0] += usize::from(load);
        traffic[1] += usize::from(store);
    };
    for color in desc.color_attachments.iter().flatten() {
        count(operations(&color.ops));
        count([false, color.resolve_target.is_some()]);
    }
    if let Some(depth) = &desc.depth_stencil_attachment {
        // Without operations the pass only reads what is there.
        count(depth.depth_ops.as_ref().map_or([true, false], operations));
        if depth.view.texture().format().has_stencil_aspect() {
            count(depth.stencil_ops.as_ref().map_or([true, false], operations));
        }
    }
    traffic
}

#[allow(
    clippy::large_enum_variant,
    reason = "keep the render pass inline to avoid a heap allocation per pass"
)]
enum PassInner<'a, 'p> {
    Owned(wgpu::RenderPass<'p>),
    Borrowed(&'a mut wgpu::RenderPass<'p>),
}

/// Vertex buffer slots whose binding is remembered. Higher slots are always forwarded.
const VERTEX_SLOTS: usize = 4;

/// A buffer range as last bound. The clone keeps the buffer alive, so a buffer
/// created later in the pass can never compare equal to it.
struct BoundBuffer {
    buffer: wgpu::Buffer,
    offset: u64,
    size: u64,
}

impl BoundBuffer {
    fn new(slice: &wgpu::BufferSlice<'_>) -> Self {
        Self {
            buffer: slice.buffer().clone(),
            offset: slice.offset(),
            size: slice.size(),
        }
    }

    /// Records `slice` as the binding and returns whether it already was.
    fn rebind(&mut self, slice: &wgpu::BufferSlice<'_>) -> bool {
        let range = (slice.offset(), slice.size());
        let same_buffer = self.buffer == *slice.buffer();
        if !same_buffer {
            self.buffer = slice.buffer().clone();
        }
        let same = same_buffer && (self.offset, self.size) == range;
        (self.offset, self.size) = range;
        same
    }
}

/// What a pass has bound through [`FramePass`]. `None` is unknown and forwards the next call.
#[derive(Default)]
struct Bound {
    pipeline: Option<RenderPipeline>,
    groups: [Option<BindGroup>; 4],
    vertices: [Option<BoundBuffer>; VERTEX_SLOTS],
    indices: Option<(BoundBuffer, wgpu::IndexFormat)>,
    stencil: Option<u32>,
}

/// A render pass that records engine draw commands while preserving their wgpu order.
/// A state call that repeats what the pass already has bound is not forwarded to wgpu.
pub struct FramePass<'a, 'p> {
    raw: Option<PassInner<'a, 'p>>,
    stats: Option<&'a mut FrameStats>,
    clock: Option<(FrameStage, web_time::Instant)>,
    bound: Bound,
}

impl<'a, 'p> FramePass<'a, 'p> {
    /// Uses the same drawing code when a caller supplies an uninstrumented pass.
    /// Nothing is assumed about what that pass already has bound.
    pub fn untracked(pass: &'a mut wgpu::RenderPass<'p>) -> Self {
        Self {
            raw: Some(PassInner::Borrowed(pass)),
            stats: None,
            clock: None,
            bound: Bound::default(),
        }
    }

    /// Moves CPU timing to a new stage within this pass, crediting elapsed time to the previous
    /// stage.
    pub fn stage(&mut self, stage: FrameStage) {
        if let Some((previous, start)) = &mut self.clock
            && *previous != stage
        {
            let now = web_time::Instant::now();
            self.stats
                .as_deref_mut()
                .expect("timed pass")
                .record_cpu(*previous, now - *start);
            *previous = stage;
            *start = now;
        }
    }

    fn pass(&mut self) -> &mut wgpu::RenderPass<'p> {
        match self.raw.as_mut().expect("open pass") {
            PassInner::Owned(pass) => pass,
            PassInner::Borrowed(pass) => pass,
        }
    }

    /// Legacy contributors draw directly with wgpu. Their CPU work is timed,
    /// but only commands issued through this wrapper can be counted. What they
    /// bind is unknown, so the next state calls are all forwarded.
    pub fn raw(&mut self) -> &mut wgpu::RenderPass<'p> {
        self.bound = Bound::default();
        self.pass()
    }

    /// Counts a state call and returns the pass when the call has to reach wgpu.
    fn state(&mut self, repeated: bool) -> Option<&mut wgpu::RenderPass<'p>> {
        if let Some(stats) = &mut self.stats {
            stats.state_calls += 1;
            stats.state_calls_forwarded += usize::from(!repeated);
        }
        (!repeated).then(|| self.pass())
    }

    /// Selects the pipeline for subsequent draws and tracks changes to the active pipeline.
    pub fn set_pipeline(&mut self, pipeline: &RenderPipeline) {
        let repeated = self.bound.pipeline.as_ref() == Some(pipeline);
        if !repeated {
            self.bound.pipeline = Some(pipeline.clone());
            if let Some(stats) = &mut self.stats {
                stats.pipeline_switches += 1;
            }
        }
        if let Some(pass) = self.state(repeated) {
            pass.set_pipeline(pipeline);
        }
    }

    /// Binds resources at a group index. Dynamic byte offsets force the bind to be forwarded.
    pub fn set_bind_group(&mut self, index: u32, group: &BindGroup, offsets: &[u32]) {
        let slot = self.bound.groups.get_mut(index as usize);
        let same = slot
            .as_ref()
            .is_some_and(|slot| slot.as_ref() == Some(group));
        // Dynamic offsets are not remembered, so such a group is always forwarded
        // and so is the next bind at its slot.
        let repeated = same && offsets.is_empty();
        if !repeated {
            if let Some(slot) = slot {
                *slot = offsets.is_empty().then(|| group.clone());
            }
            if let Some(stats) = &mut self.stats {
                stats.bind_group_switches += 1;
            }
        }
        if let Some(pass) = self.state(repeated) {
            pass.set_bind_group(index, group, offsets);
        }
    }

    /// Supplies a slice of vertex or instance data to a pipeline input slot.
    pub fn set_vertex_buffer(&mut self, slot: u32, slice: wgpu::BufferSlice<'_>) {
        let repeated = match self.bound.vertices.get_mut(slot as usize) {
            Some(Some(bound)) => bound.rebind(&slice),
            Some(unbound) => {
                *unbound = Some(BoundBuffer::new(&slice));
                false
            }
            None => false,
        };
        if let Some(pass) = self.state(repeated) {
            pass.set_vertex_buffer(slot, slice);
        }
    }

    /// Selects the index data and integer format used by indexed draws.
    pub fn set_index_buffer(&mut self, slice: wgpu::BufferSlice<'_>, format: wgpu::IndexFormat) {
        let repeated = match &mut self.bound.indices {
            Some((bound, bound_format)) => {
                let same = bound.rebind(&slice) && *bound_format == format;
                *bound_format = format;
                same
            }
            unbound => {
                *unbound = Some((BoundBuffer::new(&slice), format));
                false
            }
        };
        if let Some(pass) = self.state(repeated) {
            pass.set_index_buffer(slice, format);
        }
    }

    /// Sets the comparison and replacement value for stencil operations.
    pub fn set_stencil_reference(&mut self, reference: u32) {
        let repeated = self.bound.stencil.replace(reference) == Some(reference);
        if let Some(pass) = self.state(repeated) {
            pass.set_stencil_reference(reference);
        }
    }

    /// Sets the viewport in pixels and depth interval within 0 through 1.
    pub fn set_viewport(&mut self, x: f32, y: f32, w: f32, h: f32, min: f32, max: f32) {
        self.pass().set_viewport(x, y, w, h, min, max);
    }

    /// Restricts rasterization to a rectangle in target pixels, specified by origin and size.
    pub fn set_scissor_rect(&mut self, x: u32, y: u32, w: u32, h: u32) {
        self.pass().set_scissor_rect(x, y, w, h);
    }

    fn record_draw(&mut self, instances: &Range<u32>) {
        if let Some(stats) = &mut self.stats {
            stats.draws += 1;
            stats.instanced_draws += usize::from(instances.len() > 1);
        }
    }

    /// Draws half-open vertex and instance ranges and counts the command when tracked.
    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        self.record_draw(&instances);
        self.pass().draw(vertices, instances);
    }

    /// Draws a half-open index range with a signed vertex offset for the selected instances.
    pub fn draw_indexed(&mut self, indices: Range<u32>, base: i32, instances: Range<u32>) {
        self.record_draw(&instances);
        self.pass().draw_indexed(indices, base, instances);
    }
}

impl Drop for FramePass<'_, '_> {
    fn drop(&mut self) {
        drop(self.raw.take());
        if let Some((stage, start)) = self.clock {
            self.stats
                .as_deref_mut()
                .expect("timed pass")
                .record_cpu(stage, start.elapsed());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn native_pipeline_workers_respect_limits_and_overrides() {
        use wgpu::Backend::{Dx12, Vulkan};
        assert_eq!(pipeline_threads_for(Dx12, None, 16), 8);
        assert_eq!(pipeline_threads_for(Dx12, None, 4), 4);
        assert_eq!(pipeline_threads_for(Vulkan, None, 16), 4);
        assert_eq!(pipeline_threads_for(Vulkan, None, 1), 1);
        assert_eq!(pipeline_threads_for(wgpu::Backend::Gl, None, 16), 1);
        assert_eq!(pipeline_threads_for(Dx12, Some(1), 16), 1);
        assert_eq!(pipeline_threads_for(Vulkan, Some(6), 16), 6);
        assert_eq!(pipeline_threads_for(Dx12, Some(0), 16), 1);
    }

    /// A slow GPU may take as long as it needs before the first picture. After it, a stalled one must not freeze the
    /// window for good.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_warm_up_has_a_time_limit_once_there_is_a_picture() {
        for count in [0, 1, 400] {
            assert_eq!(warmup_limit(false, count), None);
            let limit = Duration::from_secs(10 + count as u64);
            assert_eq!(warmup_limit(true, count), Some(limit));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_warm_up_leaves_cores_to_the_menu() {
        use wgpu::Backend::{Dx12, Metal, Vulkan};
        let beside = |backend, requested, cores: usize| {
            pipeline_threads_for(backend, requested, cores.saturating_sub(MENU_CORES))
        };
        assert_eq!(beside(Vulkan, None, 1), 1);
        assert_eq!(beside(Vulkan, None, 2), 1);
        assert_eq!(beside(Vulkan, None, 4), 2);
        assert_eq!(beside(Metal, None, 8), 4);
        assert_eq!(beside(Dx12, None, 8), 6);
        assert_eq!(beside(Dx12, None, 16), 8);
        assert_eq!(beside(Dx12, Some(3), 4), 3);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn builds_on_threads_come_back_in_index_order() {
        for threads in [1, 3, 16] {
            let built = build_on_threads(threads, 9, |index| index * index);
            assert_eq!(built, (0..9).map(|index| index * index).collect::<Vec<_>>());
        }
        assert!(build_on_threads(4, 0, |index| index).is_empty());
    }

    // A stack larger than the address space is refused like a thread too many.
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn a_refused_thread_leaves_its_share_to_the_others() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let work = || {
            while next.fetch_add(1, Relaxed) < 9 {
                done.fetch_add(1, Relaxed);
            }
        };
        let refused = || std::thread::Builder::new().stack_size(1 << 60);
        assert!(refused().spawn(|| ()).is_err());
        drain_with(refused, 4, &work);
        assert_eq!(done.load(Relaxed), 9);
    }

    #[test]
    fn collectors_are_independent_and_snapshots_are_coherent() {
        let first = PipelineCollector::default();
        let second = PipelineCollector::default();

        first.record_render(PipelineOrigin::Materials, Duration::from_millis(7));
        second.record_render(PipelineOrigin::Post, Duration::ZERO);
        first.record_shader_module();
        second.record_compute(Duration::ZERO);
        first.mark_presented();
        first.record_render(PipelineOrigin::Vfx, Duration::from_millis(2));
        first.record_warmup_wait(Duration::from_millis(5));

        let startup = first.startup_stats();
        assert!(startup.first_presented);
        assert_eq!(startup.before_first_present.render, 1);
        assert_eq!(startup.after_first_present.render, 1);
        assert_eq!(startup.creation_ms, 9.0);
        assert_eq!(startup.warmup_wait_ms, 5.0);
        let first = first.counts();
        let second = second.counts();
        assert_eq!(first.render, 2);
        assert_eq!(first.shader_modules, 1);
        assert_eq!(first.compute, 0);
        assert_eq!(first.materials, 1);
        assert_eq!(first.vfx, 1);
        assert_eq!(first.post, 0);
        assert_eq!(first.render, first.by_origin());
        assert_eq!(second.render, 1);
        assert_eq!(second.compute, 1);
        assert_eq!(second.post, 1);
        assert_eq!(second.shader_modules, 0);
        assert_eq!(second.render, second.by_origin());
    }

    #[test]
    fn snapshot_while_writers_are_active_is_coherent() {
        use std::sync::{Arc, Barrier};

        let collector = PipelineCollector::default();
        // Writers fill most of their total, meet the reader, then wait before finishing so the
        // intermediate snapshot is guaranteed to fall between the initial and final totals.
        let started = Arc::new(Barrier::new(3));
        let finish = Arc::new(Barrier::new(3));
        let writers: Vec<_> = [PipelineOrigin::Materials, PipelineOrigin::Post]
            .into_iter()
            .map(|origin| {
                let collector = collector.clone();
                let started = Arc::clone(&started);
                let finish = Arc::clone(&finish);
                std::thread::spawn(move || {
                    collector.record_render(origin, Duration::ZERO);
                    for _ in 0..4000 {
                        collector.record_render(origin, Duration::ZERO);
                    }
                    started.wait();
                    finish.wait();
                    for _ in 0..1000 {
                        collector.record_render(origin, Duration::ZERO);
                    }
                })
            })
            .collect();

        started.wait();
        let during = collector.counts();
        assert!(during.render > 2, "both writers are partway through");
        assert!(during.render < 10002, "both writers still have work queued");
        assert_eq!(during.render, during.by_origin());
        assert_eq!(during.total(), during.render);
        finish.wait();

        for writer in writers {
            writer.join().expect("collector writer thread");
        }
        let snapshot = collector.counts();
        assert_eq!(snapshot.render, 10002);
        assert_eq!(snapshot.render, snapshot.by_origin());
    }

    #[test]
    fn interleaved_threads_keep_each_snapshot_coherent() {
        let first = PipelineCollector::default();
        let second = PipelineCollector::default();
        let one = first.clone();
        let two = second.clone();
        let a = std::thread::spawn(move || {
            for index in 0..1000 {
                let origin = if index % 2 == 0 {
                    PipelineOrigin::Materials
                } else {
                    PipelineOrigin::Post
                };
                one.record_render(origin, Duration::ZERO);
            }
        });
        let b = std::thread::spawn(move || {
            for index in 0..1000 {
                let origin = if index % 2 == 0 {
                    PipelineOrigin::Vfx
                } else {
                    PipelineOrigin::Shell
                };
                two.record_render(origin, Duration::ZERO);
            }
        });
        a.join().expect("first collector thread");
        b.join().expect("second collector thread");

        let first = first.counts();
        let second = second.counts();
        assert_eq!(first.render, 1000);
        assert_eq!(first.render, first.by_origin());
        assert_eq!(second.render, 1000);
        assert_eq!(second.render, second.by_origin());
    }
}
