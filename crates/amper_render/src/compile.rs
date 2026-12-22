//! Compiles render pipelines on the browser's own threads.
//!
//! wgpu has no asynchronous creation, and a browser runs `createRenderPipeline` where it also
//! draws: one large material can hold up every frame for a second. This starts the same
//! description through `createRenderPipelineAsync`, then hands wgpu the finished pipeline.

use wgpu::{Device, RenderPipeline};

#[cfg(all(target_arch = "wasm32", feature = "webgpu"))]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = "
let current = null, patched = false;
export function amper_compile_with(job) {
  if (!patched) {
    patched = true;
    const device = GPUDevice.prototype, create = device.createRenderPipeline;
    device.createRenderPipeline = function (description) {
      const job = current;
      if (!job) return create.call(this, description);
      if (job.pipeline) return job.pipeline;
      this.createRenderPipelineAsync(description).then(
        pipeline => { job.pipeline = pipeline; job.state = 1; },
        error => { job.error = String(error?.message ?? error); job.state = 2; });
      return Object.create(GPURenderPipeline.prototype);
    };
  }
  current = job;
}
export function amper_compile_job() { return {state: 0, error: ''}; }
export function amper_compile_state(job) { return job.state; }
export function amper_compile_error(job) { return job.error; }
")]
extern "C" {
    fn amper_compile_job() -> wasm_bindgen::JsValue;
    fn amper_compile_with(job: &wasm_bindgen::JsValue);
    fn amper_compile_state(job: &wasm_bindgen::JsValue) -> u32;
    fn amper_compile_error(job: &wasm_bindgen::JsValue) -> String;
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
