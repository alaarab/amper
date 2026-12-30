//! Read-only renderer state shared with the game.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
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
    /// Finished and all steps of the warm-up, once they can be counted.
    warming: Mutex<Option<(usize, usize)>>,
    scene: Mutex<Option<(Preset, ShadowSettings)>>,
    /// The bits of the scale the game chose with `set_supersampling`.
    supersampling: AtomicU32,
    retained_textures: Mutex<Vec<RetainedTexture>>,
    pipelines: Mutex<Option<crate::render::pipeline_stats::PipelineCollector>>,
    models: Mutex<Models>,
    /// The device the renderer draws with. Browser devices have no allocator report.
    #[cfg(not(target_arch = "wasm32"))]
    device: Mutex<Option<crate::render::wgpu::Device>>,
}

const UPLOAD_BUDGET: usize = 8 * 1024 * 1024;

/// Which budget the main scene's draws keep to.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum DrawUploads {
    /// The one the game chose, if any.
    #[default]
    Chosen,
    /// The default one if the game chose none.
    Spread,
    /// None: every frame is complete.
    #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
    AtOnce,
}

/// Models asked for ahead of a draw, and what the renderer holds.
#[derive(Debug, Default)]
struct Models {
    ahead: VecDeque<ModelId>,
    /// What the game chose.
    budget: Option<usize>,
    draws: DrawUploads,
    uploaded: BTreeMap<u32, u64>,
    /// Revisions that could not be uploaded, and why.
    failed: BTreeMap<u32, (u64, String)>,
    /// Revisions `prepare_models` asked for. One that left the queue without an upload failed.
    prepared: BTreeMap<u32, u64>,
    /// Models whose pipelines are not ready, and how many materials in all are not.
    waiting: BTreeSet<u32>,
    materials_left: usize,
    /// Models the game asks for in this frame, and those of the last frame that asked for any.
    /// A browser builds every pipeline before the scene, so nothing reads them there.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    asking: BTreeSet<u32>,
    #[cfg(any(test, not(target_arch = "wasm32")))]
    asked: BTreeSet<u32>,
}

impl RenderStatus {
    /// Create a shared renderer status with the supplied initial pipeline readiness.
    pub fn new(warm: bool) -> Self {
        Self {
            shared: Arc::new(Shared {
                warm: AtomicBool::new(warm),
                warming: Mutex::new(None),
                scene: Mutex::new(None),
                supersampling: AtomicU32::new(1.0_f32.to_bits()),
                retained_textures: Mutex::new(Vec::new()),
                pipelines: Mutex::new(None),
                models: Mutex::default(),
                #[cfg(not(target_arch = "wasm32"))]
                device: Mutex::new(None),
            }),
        }
    }

    /// True when the startup renderer's warmup has completed: scenes are drawn from now on.
    ///
    /// After [`RenderSetup::warm_first`](crate::render::RenderSetup::warm_first) that is the
    /// warmup of the models named there. Others follow while the scene is on screen, so a
    /// loading screen asks [`prepare_models`](Self::prepare_models) and
    /// [`prepare_pipelines`](Self::prepare_pipelines) for its own.
    ///
    /// On default native, `Headless` and default WebGL2 this starts true. With desktop
    /// [`menu_first`](crate::app::InitCx::menu_first), browser pack warmup, textures a browser
    /// decodes from a source or WebGPU it is false during the two-stage startup and true when the
    /// shell opens the scene gate.
    pub fn pipelines_warm(&self) -> bool {
        self.shared.warm.load(Ordering::Acquire)
    }

    /// How far the warm-up behind [`pipelines_warm`](Self::pipelines_warm) is: the finished
    /// steps and all of them, for a loading screen. In a browser a step is one pipeline, on the
    /// desktop one material.
    ///
    /// `None` until they can be counted: while the renderer is being built, which on the desktop
    /// is most of the wait, and where nothing is warmed up. A first number that rises means a
    /// slow device, not a stuck one. The two can be equal shortly before `pipelines_warm` is
    /// true, while the graphics card finishes, so do not start the match on this.
    pub fn warmup_progress(&self) -> Option<(usize, usize)> {
        *self.warming()
    }

    /// Notes how many steps of the warm-up are left. The most ever left is all of them.
    pub(crate) fn set_waiting(&self, waiting: usize) {
        let mut warming = self.warming();
        let total = warming.map_or(waiting, |(_, total)| total.max(waiting));
        *warming = (total > 0).then_some((total - waiting, total));
    }

    fn warming(&self) -> std::sync::MutexGuard<'_, Option<(usize, usize)>> {
        self.shared
            .warming
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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

    /// The loading screen's one call: uploads these models ahead of the first draw, and returns
    /// how many are ready and how many there are. Call it every frame with everything the match
    /// can show, and start once both numbers are equal.
    ///
    /// Call [`Assets::load`] first; a model nobody loads never becomes ready. One that fails to
    /// load or upload counts as ready, so it cannot hold the match back. Nothing is ready before
    /// [`pipelines_warm`](Self::pipelines_warm), nor is a model whose pipelines are not: those are
    /// built next. Without a renderer, a loaded model is ready.
    pub fn prepare_models(
        &self,
        assets: &Assets,
        ids: impl IntoIterator<Item = ModelId>,
    ) -> (usize, usize) {
        let warm = self.pipelines_warm();
        let draws = self.preset().is_some();
        let (mut ready, mut total) = (0, 0);
        for id in ids {
            total += 1;
            let done = assets.error(id).is_some()
                || assets.model_complete(id)
                    && (!draws
                        || assets
                            .revision(id)
                            .is_some_and(|revision| self.prepared(id, revision)));
            let pipelines = self.pipelines_ready(id);
            ready += usize::from(warm && done && pipelines);
        }
        (ready, total)
    }

    /// Like [`prepare_models`](Self::prepare_models) for models registered with the
    /// [`RenderSetup`](crate::render::RenderSetup), which have nothing to load: effect meshes,
    /// for example. Their pipelines are built next, and the numbers say how many of the models
    /// have theirs and how many there are.
    pub fn prepare_pipelines(&self, ids: impl IntoIterator<Item = ModelId>) -> (usize, usize) {
        let warm = self.pipelines_warm();
        let (mut ready, mut total) = (0, 0);
        for id in ids {
            total += 1;
            ready += usize::from(self.pipelines_ready(id) && warm);
        }
        (ready, total)
    }

    /// How many materials still wait for their pipelines while the scene is on screen. Zero
    /// after a warmup that left none for later.
    pub fn materials_left(&self) -> usize {
        self.models().materials_left
    }

    /// Whether models or pipelines the game asked for are still on their way to the card.
    pub(crate) fn preparing(&self) -> bool {
        let models = self.models();
        !models.ahead.is_empty() || models.materials_left > 0
    }

    /// Whether this model draws without waiting for a pipeline. Asks for them to be next.
    fn pipelines_ready(&self, id: ModelId) -> bool {
        #[cfg(any(test, not(target_arch = "wasm32")))]
        self.models().asking.insert(id.0);
        !self.models().waiting.contains(&id.0)
    }

    /// The models the game asked for last. A loading screen asks every frame, the renderer may
    /// look more often.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn asked_models(&self) -> Vec<ModelId> {
        self.begin_frame();
        let models = self.models();
        models.asked.iter().map(|&id| ModelId(id)).collect()
    }

    /// A game frame starts: what it asks for replaces what the frames before it asked for, also
    /// while nobody reads it.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn begin_frame(&self) {
        let mut models = self.models();
        if !models.asking.is_empty() {
            models.asked = std::mem::take(&mut models.asking);
        }
    }

    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn set_materials(&self, left: usize, waiting: impl Iterator<Item = ModelId>) {
        let mut models = self.models();
        models.materials_left = left;
        models.waiting = waiting.map(|id| id.0).collect();
    }

    /// Whether this loaded revision needs no more waiting. Asks for its upload the first time.
    fn prepared(&self, id: ModelId, revision: u64) -> bool {
        let mut models = self.models();
        if models.uploaded.get(&id.0) == Some(&revision) {
            return true;
        }
        let asked = models.prepared.insert(id.0, revision) == Some(revision);
        let queued = models.ahead.contains(&id);
        if !asked && !queued {
            models.ahead.push_back(id);
        }
        asked && !queued
    }

    /// Draws the main scene up to 1.5 times as large as the window and averages it down, for
    /// cleaner edges and calmer small detail. 1 is the usual size. It costs about as much more
    /// as there are more pixels, so watch the frame time and lower it when frames run late. It
    /// may change on any frame.
    ///
    /// It only counts where the settings ask for the High renderer at its full size. A smaller
    /// scale, or any scale the player chose on the Video page, wins. WebGL stays at 1, and a
    /// large window gets less, within the limits of the device. Values outside 1 to 1.5 are
    /// brought inside.
    pub fn set_supersampling(&self, scale: f32) {
        let scale = if scale.is_finite() {
            scale.clamp(1.0, 1.5)
        } else {
            1.0
        };
        self.shared
            .supersampling
            .store(scale.to_bits(), Ordering::Relaxed);
    }

    pub(crate) fn supersampling(&self) -> f32 {
        f32::from_bits(self.shared.supersampling.load(Ordering::Relaxed))
    }

    /// Bytes of models one frame may upload, 8 MiB unless set. A model larger than this, and than
    /// 4 MiB, is uploaded over several frames: its textures in steps, then its meshes in one
    /// piece. It is neither drawn nor [`uploaded`](Self::uploaded) before the last of them.
    ///
    /// It covers [`upload_model`](Self::upload_model) and what the main scene draws: a model that
    /// no longer fits is drawn from a later frame on. Static worlds and render targets upload at
    /// once. A headless run also uploads everything its scene draws at once, until this is
    /// called; a capture always does.
    pub fn set_upload_budget(&self, bytes: usize) {
        self.models().budget = Some(bytes);
    }

    pub(crate) fn set_draw_uploads(&self, draws: DrawUploads) {
        self.models().draws = draws;
    }

    /// Bytes the main scene's draws may upload in one frame, `None` for no limit.
    pub(crate) fn draw_budget(&self) -> Option<usize> {
        let models = self.models();
        match models.draws {
            DrawUploads::Chosen => models.budget,
            DrawUploads::Spread => Some(models.budget.unwrap_or(UPLOAD_BUDGET)),
            #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
            DrawUploads::AtOnce => None,
        }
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
        let budget = models.budget.unwrap_or(UPLOAD_BUDGET);
        upload(&mut models.ahead, budget)
    }

    /// Why the renderer could not upload the current revision of this model, or `None`. Such a
    /// model is not drawn until it is loaded or published again, so a game can show something in
    /// its place. [`Assets::error`] tells of files that did not load.
    pub fn upload_error(&self, assets: &Assets, id: ModelId) -> Option<String> {
        let revision = assets.revision(id)?;
        let models = self.models();
        let (failed, error) = models.failed.get(&id.0)?;
        (*failed == revision).then(|| error.clone())
    }

    pub(crate) fn set_uploaded(&self, id: ModelId, revision: u64) {
        let mut models = self.models();
        models.uploaded.insert(id.0, revision);
        // A new renderer reports again what it took over, also when a later revision has failed.
        if (models.failed.get(&id.0)).is_some_and(|(failed, _)| *failed <= revision) {
            models.failed.remove(&id.0);
        }
    }

    pub(crate) fn set_upload_error(&self, id: ModelId, revision: u64, error: String) {
        self.models().failed.insert(id.0, (revision, error));
    }

    pub(crate) fn clear_uploaded(&self) {
        let mut models = self.models();
        models.uploaded.clear();
        models.prepared.clear();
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
        {
            let mut warming = self.warming();
            *warming = warming.filter(|_| warm).map(|(_, total)| (total, total));
        }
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
    fn a_window_limits_draw_uploads_without_being_asked() {
        let status = RenderStatus::default();
        assert_eq!(status.draw_budget(), None, "a headless run");
        status.set_draw_uploads(DrawUploads::Spread);
        assert_eq!(status.draw_budget(), Some(UPLOAD_BUDGET));
        status.set_upload_budget(5);
        assert_eq!(status.draw_budget(), Some(5));
        status.set_draw_uploads(DrawUploads::Chosen);
        assert_eq!(status.draw_budget(), Some(5));
        #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
        {
            status.set_draw_uploads(DrawUploads::AtOnce);
            assert_eq!(status.draw_budget(), None);
        }
    }

    #[test]
    fn the_warm_up_counts_its_steps_and_starts_again_with_a_new_renderer() {
        let status = RenderStatus::new(false);
        assert_eq!(status.warmup_progress(), None, "not counted yet");
        status.set_waiting(8);
        status.set_waiting(3);
        assert_eq!(status.warmup_progress(), Some((5, 8)));
        status.set_warm(true);
        assert_eq!(status.warmup_progress(), Some((8, 8)));
        status.set_warm(false);
        assert_eq!(status.warmup_progress(), None);
    }

    #[test]
    fn a_prepared_model_is_ready_once_uploaded_or_failed() {
        let status = RenderStatus::default();
        let (good, bad) = (ModelId(1), ModelId(2));
        assert!(!status.prepared(good, 7) && !status.prepared(bad, 7));
        assert!(!status.prepared(good, 7), "still queued");
        assert_eq!(status.models().ahead, [good, bad]);
        status
            .upload_ahead(|queue, _| {
                queue.clear();
                Ok(())
            })
            .unwrap();
        status.set_uploaded(good, 7);
        assert!(status.prepared(good, 7));
        assert!(status.prepared(bad, 7), "a failed upload holds nothing up");
        assert!(!status.prepared(good, 8), "a new version uploads again");
        status.clear_uploaded();
        assert!(!status.prepared(bad, 7), "so does a new renderer");
    }

    #[test]
    fn a_model_is_not_ready_before_its_pipelines() {
        let status = RenderStatus::new(false);
        let (hero, effect) = (ModelId(1), ModelId(0x4000_0000));
        assert_eq!(status.prepare_pipelines([hero, effect]), (0, 2));
        status.set_materials(3, [effect].into_iter());
        status.set_warm(true);
        assert_eq!(status.prepare_pipelines([hero, effect]), (1, 2));
        assert_eq!(status.materials_left(), 3);
        assert_eq!(status.asked_models(), [hero, effect]);
        assert_eq!(status.asked_models(), [hero, effect], "until it asks again");

        status.set_materials(0, [].into_iter());
        assert_eq!(status.prepare_pipelines([effect]), (1, 1));
        assert_eq!(status.asked_models(), [effect]);
    }

    #[test]
    fn models_an_earlier_frame_asked_for_are_forgotten_while_nothing_compiles() {
        let status = RenderStatus::default();
        for round in 1..4 {
            status.begin_frame();
            status.prepare_pipelines([ModelId(round), ModelId(100)]);
        }
        // Frames of the match itself, which ask for nothing.
        status.begin_frame();
        status.begin_frame();
        assert_eq!(status.asked_models(), [ModelId(3), ModelId(100)]);
    }

    #[test]
    fn an_older_upload_that_is_reported_late_keeps_a_newer_failure() {
        let status = RenderStatus::default();
        let failed = |status: &RenderStatus| status.models().failed.contains_key(&1);
        status.set_upload_error(ModelId(1), 2, "broken".into());
        status.set_uploaded(ModelId(1), 1);
        assert!(failed(&status));
        status.set_uploaded(ModelId(1), 2);
        assert!(!failed(&status));
    }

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
