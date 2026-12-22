//! Read-only renderer state shared with the game.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{
    Error,
    assets::{Assets, ModelId},
    gpu_memory::GpuMemory,
    render::{Preset, RetainedTexture, ShadowSettings},
};

/// Whether startup allows scene drawing and what the scene renderer actually runs with.
///
/// Clones share one state. The shell owns the writes; game contexts get a read-only clone.
#[derive(Clone, Debug)]
pub struct RenderStatus {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    warm: AtomicBool,
    scene: Mutex<Option<(Preset, ShadowSettings)>>,
    retained_textures: Mutex<Vec<RetainedTexture>>,
    pipelines: Mutex<Option<crate::render::pipeline_stats::PipelineCollector>>,
    models: Mutex<Models>,
    /// The device the renderer draws with. Browser devices have no allocator report.
    #[cfg(not(target_arch = "wasm32"))]
    device: Mutex<Option<crate::render::wgpu::Device>>,
}

/// Models asked for ahead of a draw, and what the renderer holds.
#[derive(Debug)]
struct Models {
    ahead: VecDeque<ModelId>,
    budget: usize,
    uploaded: BTreeMap<u32, u64>,
}

impl Default for Models {
    fn default() -> Self {
        Self {
            ahead: VecDeque::new(),
            budget: 8 * 1024 * 1024,
            uploaded: BTreeMap::new(),
        }
    }
}

impl RenderStatus {
    /// Create a shared renderer status with the supplied initial pipeline readiness.
    pub fn new(warm: bool) -> Self {
        Self {
            shared: Arc::new(Shared {
                warm: AtomicBool::new(warm),
                scene: Mutex::new(None),
                retained_textures: Mutex::new(Vec::new()),
                pipelines: Mutex::new(None),
                models: Mutex::default(),
                #[cfg(not(target_arch = "wasm32"))]
                device: Mutex::new(None),
            }),
        }
    }

    /// True when the startup renderer's warmup has completed.
    ///
    /// On default native, `Headless` and default WebGL2 this starts true. With desktop
    /// [`menu_first`](crate::app::InitCx::menu_first), browser pack warmup or WebGPU it is
    /// false during the two-stage startup and true when the shell opens the scene gate.
    pub fn pipelines_warm(&self) -> bool {
        self.shared.warm.load(Ordering::Acquire)
    }

    /// The preset the scene renderer runs at, or `None` before one exists. It can differ
    /// from the preset asked for: a GL adapter forces Medium.
    pub fn preset(&self) -> Option<Preset> {
        self.scene().map(|(preset, _)| preset)
    }

    /// The shadow distance, cascades, fade border and biases the scene renderer fits,
    /// fades and samples with, or `None` before one exists.
    pub fn shadows(&self) -> Option<ShadowSettings> {
        self.scene().map(|(_, shadows)| shadows)
    }

    /// The instances the current preset budgets for, or `None` before a renderer exists or on
    /// a tier without a soft budget. A scene still grows past it.
    pub fn instance_budget(&self) -> Option<usize> {
        self.preset().and_then(Preset::instance_budget)
    }

    /// What the GPU allocator holds now, with its `top` largest blocks and resources, or `None`
    /// before a renderer exists and on a backend that does not report (GL, Metal, the browser).
    /// It is not free: see [`GpuMemory`].
    pub fn gpu_memory(&self, top: usize) -> Option<GpuMemory> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let device = self
                .shared
                .device
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            GpuMemory::read(device.as_ref()?, top)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = top;
            None
        }
    }

    /// The decoded texture pixels the render setup held when the latest renderer was
    /// prepared, largest first, or nothing before one was
    /// ([`RenderSetup::retained_textures`](crate::render::RenderSetup::retained_textures)).
    /// A module texture registered with a source has left the list by then; one without, and
    /// every shared texture, stays on it.
    pub fn retained_textures(&self) -> Vec<RetainedTexture> {
        self.shared
            .retained_textures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Uploads this model without drawing it, so its first draw does not pause the game.
    ///
    /// Models upload after each frame in the order asked for, as many as fit the
    /// [budget](Self::set_upload_budget). One that is still loading waits without holding up
    /// the others. Call [`Assets::load`] first: a model that is not requested, fails or is
    /// unloaded leaves the queue. [`uploaded`](Self::uploaded) says when it is there.
    pub fn upload_model(&self, id: ModelId) {
        let mut models = self.models();
        if !models.ahead.contains(&id) {
            models.ahead.push_back(id);
        }
    }

    /// Bytes [`upload_model`](Self::upload_model) may upload after one frame, 8 MiB unless set.
    /// A model is uploaded whole, so one larger than this has a frame to itself.
    pub fn set_upload_budget(&self, bytes: usize) {
        self.models().budget = bytes;
    }

    /// Whether the renderer holds the current revision of this model, so drawing it uploads
    /// nothing. False without a renderer.
    pub fn uploaded(&self, assets: &Assets, id: ModelId) -> bool {
        assets
            .revision(id)
            .is_some_and(|revision| self.models().uploaded.get(&id.0) == Some(&revision))
    }

    fn models(&self) -> std::sync::MutexGuard<'_, Models> {
        self.shared
            .models
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn upload_ahead(
        &self,
        upload: impl FnOnce(&mut VecDeque<ModelId>, usize) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut models = self.models();
        if models.ahead.is_empty() {
            return Ok(());
        }
        let budget = models.budget;
        upload(&mut models.ahead, budget)
    }

    pub(crate) fn set_uploaded(&self, id: ModelId, revision: u64) {
        self.models().uploaded.insert(id.0, revision);
    }

    pub(crate) fn clear_uploaded(&self) {
        self.models().uploaded.clear();
    }

    fn scene(&self) -> Option<(Preset, ShadowSettings)> {
        *self
            .shared
            .scene
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Startup and later pipeline creation for the active renderer.
    pub fn pipeline_stats(&self) -> Option<crate::render::pipeline_stats::PipelineStartupStats> {
        Some(
            self.shared
                .pipelines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()?
                .startup_stats(),
        )
    }

    pub(crate) fn set_pipelines(
        &self,
        collector: &crate::render::pipeline_stats::PipelineCollector,
    ) {
        *self
            .shared
            .pipelines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(collector.clone());
    }

    pub(crate) fn set_warm(&self, warm: bool) {
        self.shared.warm.store(warm, Ordering::Release);
    }

    pub(crate) fn set_scene(&self, scene: Option<(Preset, ShadowSettings)>) {
        *self
            .shared
            .scene
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = scene;
    }

    pub(crate) fn set_retained_textures(&self, retained: Vec<RetainedTexture>) {
        *self
            .shared
            .retained_textures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = retained;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_device(&self, device: &crate::render::wgpu::Device) {
        *self
            .shared
            .device
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(device.clone());
    }
}

impl Default for RenderStatus {
    fn default() -> Self {
        Self::new(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_instance_budget_follows_the_reported_preset() {
        let status = RenderStatus::new(true);
        assert_eq!(status.instance_budget(), None, "no renderer yet");
        status.set_scene(Some((
            Preset::Mobile,
            ShadowSettings::for_preset(Preset::Mobile),
        )));
        assert_eq!(status.instance_budget(), Some(2048));
        status.set_scene(Some((
            Preset::High,
            ShadowSettings::for_preset(Preset::High),
        )));
        assert_eq!(status.instance_budget(), None);
    }
}
