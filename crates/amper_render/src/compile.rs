//! Compiles render pipelines on the browser's own threads.
//!
//! wgpu has no asynchronous creation, and a browser runs `createRenderPipeline` where it also
//! draws: one large material can hold up every frame for a second. This starts the same
//! description through `createRenderPipelineAsync`, then hands wgpu the finished pipeline.

use wgpu::{Device, RenderPipeline};

#[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = "
let current = null, aside = false, waiting = 0, patched = false;
const rejected = [];
function patch() {
  if (!patched) {
    patched = true;
    const device = GPUDevice.prototype, create = device.createRenderPipeline;
    device.createRenderPipeline = function (description) {
      const job = current;
      // The browser derives an automatic layout from the finished pipeline.
      if (!job && aside && typeof description.layout !== 'string') {
        const stand = Object.create(GPURenderPipeline.prototype);
        stand.amper = null;
        waiting++;
        const compile = () => this.createRenderPipelineAsync(description);
        // An internal error can pass. A shader the browser refuses stays refused.
        compile().catch(error => { if (error?.reason === 'internal') return compile(); throw error; }).then(
          pipeline => { stand.amper = pipeline; },
          error => { refused = true; rejected.push(`${description.label}: ${error?.message ?? error}`); }
        ).finally(() => { waiting--; skipping(); });
        return stand;
      }
      if (!job) return create.call(this, description);
      if (job.pipeline) return job.pipeline;
      this.createRenderPipelineAsync(description).then(
        pipeline => { job.pipeline = pipeline; job.state = 1; },
        error => { job.error = String(error?.message ?? error); job.state = 2; });
      return Object.create(GPURenderPipeline.prototype);
    };
    const pass = GPURenderPassEncoder.prototype, set = pass.setPipeline;
    pass.setPipeline = function (pipeline) {
      if (pipeline instanceof GPURenderPipeline && !Object.hasOwn(pipeline, 'amper')) {
        this.amperSkip = false;
        set.call(this, pipeline);
      } else {
        this.amperSkip = !pipeline.amper;
        if (pipeline.amper) set.call(this, pipeline.amper);
      }
    };
  }
}
// Leaves out draws whose pipeline is not finished or was refused. Only then: it costs every draw.
const draws = {};
let refused = false;
function skipping() {
  const pass = GPURenderPassEncoder.prototype, on = aside || waiting > 0 || refused;
  if (on === 'draw' in draws) return;
  for (const name of ['draw', 'drawIndexed', 'drawIndirect', 'drawIndexedIndirect']) {
    if (on) {
      const draw = draws[name] = pass[name];
      pass[name] = function (...values) { if (!this.amperSkip) draw.apply(this, values); };
    } else {
      pass[name] = draws[name];
      delete draws[name];
    }
  }
}
export function amper_compile_with(job) { patch(); current = job; }
export function amper_compile_aside(on) { patch(); aside = on; skipping(); }
export function amper_compile_waiting() { return waiting; }
export function amper_compile_rejected() { return rejected.shift(); }
export function amper_compile_job() { return {state: 0, error: ''}; }
export function amper_compile_state(job) { return job.state; }
export function amper_compile_error(job) { return job.error; }
")]
extern "C" {
    fn amper_compile_job() -> wasm_bindgen::JsValue;
    fn amper_compile_with(job: &wasm_bindgen::JsValue);
    fn amper_compile_state(job: &wasm_bindgen::JsValue) -> u32;
    fn amper_compile_error(job: &wasm_bindgen::JsValue) -> String;
    fn amper_compile_aside(on: bool);
    fn amper_compile_waiting() -> u32;
    fn amper_compile_rejected() -> Option<String>;
}

/// Runs `build` with every render pipeline it creates left to the browser's own threads. Draws
/// with one of them are left out until it is finished, so wait for [`compiled`] before a frame
/// that must be complete. Other backends create them at once.
#[doc(hidden)]
pub fn compile_aside<T>(build: impl FnOnce() -> T) -> T {
    #[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
    amper_compile_aside(true);
    let built = build();
    #[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
    amper_compile_aside(false);
    built
}

/// Whether every pipeline from [`compile_aside`] is finished.
#[doc(hidden)]
pub fn compiled() -> bool {
    compiling() == 0
}

/// How many pipelines from [`compile_aside`] are not finished.
#[doc(hidden)]
pub fn compiling() -> usize {
    #[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
    return amper_compile_waiting() as usize;
    #[cfg(not(all(target_arch = "wasm32", feature = "webgpu")))]
    0
}

static REJECTED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Notes that the browser refused one of the engine's own shaders, so part of the picture is
/// missing. A game's rejected material draws with the stock one instead and is not noted.
#[doc(hidden)]
pub fn reject(message: String) {
    REJECTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(message);
}

/// The next refused shader since the last call.
#[doc(hidden)]
pub fn rejected() -> Option<String> {
    #[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
    if let Some(message) = amper_compile_rejected() {
        return Some(message);
    }
    REJECTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pop()
}

/// Whether `device` is a browser's WebGPU. It answers every check later, never at once.
pub(crate) fn browser_webgpu(device: &Device) -> bool {
    #[cfg(test)]
    if crate::pipeline_stats::PRETEND_BROWSER.get() {
        return true;
    }
    device.adapter_info().backend == wgpu::Backend::BrowserWebGpu
}

/// One pipeline that compiles while frames go on.
#[derive(Default)]
pub(crate) struct Compile {
    #[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
    job: Option<wasm_bindgen::JsValue>,
}

impl Compile {
    /// Whether `device` compiles this way: browser WebGPU only.
    pub fn supported(device: &Device) -> bool {
        cfg!(all(target_arch = "wasm32", feature = "webgpu"))
            && device.adapter_info().backend == wgpu::Backend::BrowserWebGpu
    }

    /// Starts the pipeline `create` makes, or takes it once it is finished. `create` runs once
    /// for each of the two. None while it compiles, the browser's message if it was rejected.
    #[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
    pub fn poll(
        &mut self,
        create: impl FnOnce() -> RenderPipeline,
    ) -> Option<Result<RenderPipeline, String>> {
        let with = |job: &wasm_bindgen::JsValue| {
            amper_compile_with(job);
            let pipeline = create();
            amper_compile_with(&wasm_bindgen::JsValue::NULL);
            pipeline
        };
        let Some(job) = &self.job else {
            let job = amper_compile_job();
            crate::pipeline_stats::uncounted(|| drop(with(&job)));
            self.job = Some(job);
            return None;
        };
        match amper_compile_state(job) {
            0 => None,
            1 => Some(Ok(with(job))),
            _ => Some(Err(amper_compile_error(job))),
        }
    }

    #[cfg(not(all(target_arch = "wasm32", feature = "webgpu")))]
    pub fn poll(
        &mut self,
        create: impl FnOnce() -> RenderPipeline,
    ) -> Option<Result<RenderPipeline, String>> {
        Some(Ok(create()))
    }
}
