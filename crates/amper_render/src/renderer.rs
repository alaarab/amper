//! View preparation, resource management and draw pass encoding.

#[cfg(not(target_arch = "wasm32"))]
mod later;
mod scatter;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex},
};

use amper_assets::{AssetEvent, Assets, occlusion::mirrored};
use amper_client_core::{Error, FrameTime, PaletteArena, PaletteSpace, RigId};
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use web_time::Instant;
use wgpu::*;

use crate::{
    DebugView, FrameGpu, GpuCx, LightingFrame, MaterialVariant, MaterialVariantId, ModelId,
    PassContributor, PassId, Preset, RenderQuality, RenderSetup, Scene, SceneGpu, ShadowFrame,
    ShadowSettings, SsaoNormals, SsaoSettings, StaticWorldDesc, StaticWorlds, WorldUiDepth,
    bloom::{Bloom, BloomTargets},
    compile::Compile,
    debug_view::{DebugPresent, ShadowDebug},
    geometry::{
        AssetDefaults, AssetUploadBudget, AssetUploads, GeometryFormat, GpuModel, GpuPrimitive,
        Instance, InstanceFilter, Layouts, LazyPipeline, MaterialBuild, MaterialModule,
        MaterialPass, MaterialPhase, ModelStyle, ModelUpload, Program, ProgramCache,
        SharedTextures, TextureCaps, TextureUpload, cull_slack, upload_view, view_entry,
    },
    module_texture::{OwnedTexture, RetainedTexture, Step, TextureHold, upload_while},
    pipeline_stats::{FramePass, FrameStage, FrameStats, FrameUploads, PipelineCtx},
    post::{DepthCopy, Multiply, Post, SceneMultiplyPass},
    ssao::{Ssao, SsaoTargets},
};

#[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
pub(crate) mod live;

#[path = "velocity.rs"]
mod velocity;
mod world_chunks;

/// The stock programs of one family: opaque, cut out and blended, each one- and two-sided.
const STOCK_PERMUTATIONS: usize = 6;

fn prepare_batch(
    queue: &mut VecDeque<LazyPipeline>,
    max_pipelines: usize,
    budget: std::time::Duration,
) {
    amper_client_core::heap_scope!(Render);
    let started = Instant::now();
    let mut built = 0;
    while built < max_pipelines && started.elapsed() < budget {
        let Some(pipeline) = queue.pop_front() else {
            break;
        };
        if !pipeline.is_ready() {
            pipeline.get();
            built += 1;
        }
    }
}

// The pack can still be downloading. Use the same program offsets as GpuModel::upload_meshes.
fn pack_programs(
    ids: &[ModelId],
    custom: &BTreeMap<u32, ModelStyle>,
    stock: usize,
    variants: impl Fn(usize) -> bool,
) -> BTreeSet<usize> {
    ids.iter()
        .flat_map(|id| model_programs(custom.get(&id.0), stock, &variants))
        .collect()
}

// Shading strengths alone still select the stock permutations.
fn model_programs(
    style: Option<&ModelStyle>,
    stock: usize,
    variants: impl Fn(usize) -> bool,
) -> std::ops::Range<usize> {
    match style.and_then(|style| style.program) {
        None => 0..stock,
        Some(i) if variants(i) => i..i + stock,
        Some(i) => i..i + 1,
    }
}

/// Bytes a model uploads: everything it holds but its clips. Texture levels that are decoded on
/// the CPU first count with their decoded size.
fn upload_bytes(model: &amper_assets::Model, caps: TextureCaps) -> usize {
    let clips: usize = model.clips.iter().map(amper_assets::Clip::heap_bytes).sum();
    let mut bytes = model.heap_bytes() - clips;
    for texture in &model.textures {
        if let Some(decoded) = caps.decoded_bytes(texture) {
            let packed: usize = texture.mips.iter().map(|mip| mip.bytes.capacity()).sum();
            bytes = bytes - packed + decoded;
        }
    }
    bytes
}

/// The part of [`upload_bytes`] that is not in textures.
fn mesh_bytes(model: &amper_assets::Model) -> usize {
    let clips: usize = model.clips.iter().map(amper_assets::Clip::heap_bytes).sum();
    let mips = model.textures.iter().flat_map(|texture| &texture.mips);
    let pixels: usize = mips.map(|mip| mip.bytes.capacity()).sum();
    model.heap_bytes() - clips - pixels
}

/// A model above the upload budget that is not all on the GPU yet.
struct HalfModel {
    id: ModelId,
    revision: u64,
    upload: ModelUpload,
    /// Of the last call that asked for it. It counts while the draws have none.
    budget: usize,
}

/// A posed bound: (model, LOD, palette base) and the sphere that holds every skinned vertex.
type PoseSphere = ((u32, u8, usize), (Vec3, f32));

/// Camera and shader overrides used alongside scene submissions.
#[derive(Clone, Debug, Default)]
pub struct FrameInputs {
    /// World-to-camera matrix before projection.
    pub view: Option<Mat4>,
    /// World-space camera position for shading and visibility, also used to derive a missing view.
    pub eye: Option<Vec3>,
    /// Overrides the shader and VFX clocks in seconds; the split clock follows the first.
    /// Unset, both follow presentation time wrapped at [`SHADER_CLOCK_PERIOD`].
    pub clocks: Option<[f32; 2]>,
    /// Directional lights and ambient coefficients overriding setup lighting.
    pub lighting: Option<LightingFrame>,
    /// Cascades fitted by the caller. Unset, the renderer fits them from the view and its
    /// own [`Renderer::shadow_settings`]. Cascades fitted for more tiles than the renderer
    /// draws are refitted the same way.
    pub shadows: Option<ShadowFrame>,
    /// Game-defined uniform bytes, in multiples of four up to the configured buffer size.
    pub game_uniform: Vec<u8>,
}

impl FrameGpu<'_> {
    /// Resolve the main camera before jitter. A view override supersedes any lower-priority eye.
    fn with_camera(&self, defaults: &FrameInputs) -> Self {
        let inputs = &self.scene.frame_inputs;
        let given = inputs.view.or(self.view).or(defaults.view);
        let eye = inputs
            .eye
            .or(self.eye.filter(|_| inputs.view.is_none()))
            .or(defaults
                .eye
                .filter(|_| inputs.view.is_none() && self.view.is_none()));
        let view = crate::view_or_derived(given, self.view_projection, eye);
        Self {
            view: Some(view),
            eye: Some(eye.unwrap_or_else(|| view.inverse().w_axis.truncate())),
            ..*self
        }
    }
}

/// Game-chosen ID for a render target used in the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TargetId(
    /// Game-assigned key used to find the target image.
    pub u32,
);

/// Camera, straight linear clear colour, and optional lighting for a target.
#[derive(Clone, Copy, Debug)]
pub struct TargetView {
    /// Transforms world coordinates to view space.
    pub view: Mat4,
    /// Projects view space into wgpu clip space.
    pub projection: Mat4,
    /// Camera position in world space.
    pub eye: Vec3,
    /// Straight linear RGBA used to clear the target.
    pub clear: Color,
    /// Directional and ambient light override. The client inherits the main scene when omitted.
    pub lighting: Option<LightingFrame>,
}

/// The scene and published poses to render with the target's camera.
pub struct TargetFrame<'a> {
    /// Camera, clear colour and lighting for this draw.
    pub view: TargetView,
    /// Time available to the material shaders for this draw.
    pub time: FrameTime,
    /// Geometry and point lights submitted to this target.
    pub scene: &'a Scene,
    /// Published poses used by skinned models in this target.
    pub palettes: &'a PaletteArena,
}

/// One target in a shared-palette batch.
pub struct TargetBatchItem<'a> {
    /// Target receiving this view.
    pub target: &'a mut RenderTarget,
    /// Camera, clear colour and lighting for this view.
    pub view: TargetView,
    /// Geometry and point lights submitted to this target.
    pub scene: &'a Scene,
}

/// The main view encoded after a shared-palette target batch.
pub struct MainView<'a> {
    /// Colour attachment for the main view.
    pub output: &'a TextureView,
    /// Main view camera, size, scene and clock.
    pub frame: &'a FrameGpu<'a>,
    /// Uploaded assets available to the material shaders.
    pub assets: &'a Assets,
    /// VFX and UI overlays drawn with the main view.
    pub overlays: SceneOverlays<'a>,
}

/// GPU attachments and frame buffers for a preview. Create it with its owning renderer.
pub struct RenderTarget {
    owner: TextureView,
    attachments: PreviewAttachments,
    uniforms: FrameUniforms,
    // Built on first use: private palette groups, or the owning renderer's shared ones.
    groups: Option<[BindGroup; FrameUniforms::FRAME_RANGES]>,
    // Generation of the shared palette bound by `groups`; None when they bind `palette`.
    shared_epoch: Option<u64>,
    sky: Option<(TextureView, crate::sky::Pass)>,
    // Allocated only for a standalone encode_target.
    palette: Option<Palette>,
    instances: Buffer,
    world_jobs: WorldJobs,
    world_instances: Buffer,
    scatter: Vec<scatter::Cached>,
}

impl RenderTarget {
    // Resolution and upload must always use the same cache and backing buffer.
    fn swap_streams(&mut self, renderer: &mut Renderer) {
        std::mem::swap(&mut self.scatter, &mut renderer.scatter);
        std::mem::swap(&mut self.world_jobs, &mut renderer.world_jobs);
        std::mem::swap(&mut self.world_instances, &mut renderer.world_instances);
    }

    /// Returns the width and height in physical pixels.
    pub fn size(&self) -> [u32; 2] {
        self.attachments.size
    }

    /// Frees the depth, multisample and intermediate colour buffers and keeps the finished
    /// picture in [`color`](Self::color). The next encode allocates them again.
    pub fn rest(&mut self) {
        self.attachments.work = None;
    }

    /// Returns the target's current colour attachment.
    ///
    /// It holds the output of the last [`Renderer::encode_target`] call, or the
    /// corresponding [`Renderer::encode_with_targets`] item, recorded for this target, and
    /// passes ordered after that render in the same command stream may sample it.
    /// Creation and resize install a fresh attachment that holds nothing useful until a
    /// render succeeds; keep presenting the previous view until then. The view identity
    /// changes whenever the attachment is replaced, so consumers that cache bind groups
    /// must rebuild them when this returns a different view (the UI does).
    pub fn color(&self) -> &TextureView {
        &self.attachments.color
    }
}

struct TargetPass {
    shadow: TextureView,
    samples: BindGroup,
    post: RenderPipeline,
}

/// Reload attempts made for a model whose released pixels could not be restored.
const MAX_RELOAD_ATTEMPTS: u32 = 3;

/// CPU-decoded streamed texture bytes a main view may upload per submission.
///
/// One 1024x1024 RGBA8 mip. The first event of a frame always goes through, so streaming
/// always progresses and a submission can overshoot by at most one mip.
pub const STREAM_DECODE_BUDGET: usize = 4 << 20;

/// Pause after a background pipeline, as a multiple of the time it took.
const BACKGROUND_PAUSE: u32 = 3;

/// A background pipeline that takes longer than this no longer holds up the others. Its
/// first draw still waits for it.
pub(crate) const COMPILING_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Pipelines browser WebGPU prepares at once while frames go on.
const COMPILING_ASIDE: usize = 2;

/// Total streamed texture bytes a main view may upload per submission.
const STREAM_UPLOAD_BUDGET: usize = 4 << 20;

fn stream_revision(event: &AssetEvent) -> Option<(ModelId, u64)> {
    match event {
        AssetEvent::GeometryReady { id, revision, .. }
        | AssetEvent::MipReady { id, revision, .. }
        | AssetEvent::Ready { id, revision } => Some((*id, *revision)),
        _ => None,
    }
}

/// Point lights the frame uniforms have room for.
const MAX_POINT_LIGHTS: usize = 32;

/// Fixed-pass scene renderer. Browsers create material pipelines as the scene uses them.
pub struct Renderer {
    manual_scale: Option<f32>,
    /// Textures the renderer no longer uses, for [`destroy_replaced`](Self::destroy_replaced).
    /// `None` leaves them to the last handle, as a native device frees them.
    replaced: Option<Vec<Texture>>,
    gi: [Option<crate::gi::Gi>; 2],
    /// Whether a refused volume and refused boxes were logged.
    gi_warned: [bool; 2],
    warned_instances: bool,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    live_textures: Vec<(std::path::PathBuf, crate::TextureSource, TextureView)>,
    format: GeometryFormat,
    settings: ShadowSettings,
    /// Main-view distance past which instances are culled, or `None` for the camera's far plane.
    draw_distance: Option<f32>,
    /// The game set `draw_distance`, so it holds for orthographic cameras too.
    draw_distance_chosen: bool,
    shadow_parameters: [f32; 4],
    contact_cap: f32,
    shadow_offsets: [[f32; 4]; 2],
    lighting: LightingFrame,
    inputs: FrameInputs,
    clear: Color,
    worlds: BTreeMap<usize, StaticWorldDesc>,
    next_world: usize,
    /// Bumped when a world is built or replaced, so the kept jobs resolve again.
    world_revisions: BTreeMap<usize, u64>,
    /// Worlds whose id a scene set but which are dropped or were never built, logged once.
    warned_worlds: BTreeSet<u32>,
    warned_short_palette: bool,
    layouts: Layouts,
    uniforms: FrameUniforms,
    bake_atlases: BakeAtlases,
    frame_groups: [BindGroup; FrameUniforms::FRAME_RANGES],
    palette: Palette,
    instances: Buffer,
    /// The active world's instance data, uploaded once when it resolves.
    world_instances: Buffer,
    defaults: AssetDefaults,
    sky: Option<crate::sky::Pass>,
    /// The main view's sky radiance, once a target with a sky takes turns in the cube that
    /// materials sample. Before that the main view bakes into that cube itself.
    main_sky: Option<TextureView>,
    panoramas: crate::sky::Panoramas,
    asset_upload_budget: AssetUploadBudget,
    texture_caps: TextureCaps,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    live_shaders: Vec<live::Shader>,
    programs: Vec<Program>,
    pending_programs: Vec<crate::geometry::PendingProgram>,
    /// Stock programs for materials whose pipelines are built, and so checked, on first use.
    fallback_programs: Vec<(usize, Program, String)>,
    material_errors: crate::geometry::MaterialErrors,
    custom: BTreeMap<u32, ModelStyle>,
    models: Models,
    /// Entries of `models` made by [`Self::copy_model`].
    model_copies: std::collections::BTreeSet<u32>,
    variants: Vec<MaterialVariant>,
    variant_bindings: BTreeMap<(u32, MaterialVariantId), VariantBindings>,
    asset_unload_epoch: u64,
    failed_models: BTreeMap<u32, u64>,
    /// Failures the host has not taken yet.
    failed_uploads: Vec<(ModelId, u64, String)>,
    /// Released revisions this renderer asked to reload, cleared when the reload ends.
    requested_reloads: BTreeMap<u32, u64>,
    /// Failed reload attempts per model, so a broken asset stops being retried.
    reload_attempts: BTreeMap<u32, (u64, u32)>,
    reload_requests: Vec<ModelId>,
    /// Models that reached a finished upload or streamed in, for the host to release.
    uploads: Vec<(ModelId, u64)>,
    /// Streamed events held for a later frame because this one used its decode budget.
    stream_deferred: VecDeque<AssetEvent>,
    /// CPU-decoded bytes written since the last main-view encode.
    stream_decoded: usize,
    stream_uploaded: usize,
    stream_decode_budget: usize,
    frame_stats: FrameStats,
    palette_upload_bytes: usize,
    // Bumped when the main palette storage is reallocated; targets rebind their groups.
    palette_epoch: u64,
    model_uploads: usize,
    model_upload_ms: f64,
    /// Bytes of models uploaded since the last encode began.
    model_upload_bytes: usize,
    draw_upload_budget: Option<usize>,
    /// There is one at most, so only one model is on both sides at once.
    half_model: Option<HalfModel>,
    /// Models published again before all of the last version was uploaded. Until they are
    /// unloaded they go in one piece: one that changes in every frame would never be complete.
    restarted: Vec<ModelId>,
    /// The first model that had no room in the last frame: one the scene draws, or the front of
    /// the queue of [`upload_ahead`](Self::upload_ahead). It goes first in the next frame, so
    /// other uploads cannot take its room for good.
    put_off: Option<ModelId>,
    /// Textures whose pixels the uploads in steps no longer need, and whether real-time lighting
    /// reads them.
    texture_uploads: Vec<(ModelId, u64, u32, bool)>,
    counted_pipelines: (usize, f64),
    point_lights: usize,
    capture_classes: BTreeMap<u32, [u8; 3]>,
    /// Dynamic jobs in submission order, indexed by `dynamic_order` for the sorted merge.
    dynamic_jobs: Vec<Job>,
    dynamic_order: Vec<usize>,
    /// The main camera's levels of the frame's own draws, by who each draw is.
    lod_history: LodHistory,
    // The static world's levels in job order, which never changes.
    world_lod_history: Vec<Option<(DrawKey, u8)>>,
    /// This frame's posed bounds by (model, LOD, palette base), sorted by that key.
    pose_spheres: Vec<PoseSphere>,
    occlusion: crate::occlusion::DepthBuffer,
    world_jobs: WorldJobs,
    scatter: Vec<scatter::Cached>,
    scatter_ranges: Vec<(std::ops::Range<u32>, usize)>,
    jobs: Vec<Job>,
    selectors: Vec<Selector>,
    /// Scratch for the uploaded world runs a batch's selectors draw: first instance and count.
    world_runs: Vec<(u32, u32)>,
    picks: Vec<Pick>,
    /// One past the last order a job of this frame was given, drawn or not.
    job_orders: usize,
    /// Whether an opaque draw among `draws` may come so near the far plane that a sky drawn after
    /// it would cover it.
    nears_far_plane: bool,
    instance_data: Vec<Instance>,
    draws: Vec<Draw>,
    transparent: Vec<TransparentJob>,
    shadow: TextureView,
    local_depth: TextureView,
    /// What each tile of `local_depth` shows, or `None` if it has to be drawn again.
    local_marks: [Option<crate::shadows::Mark>; 12],
    /// Clears one tile. Made when a frame first keeps some tiles and draws others.
    clear_tile: Option<RenderPipeline>,
    local: crate::shadows::LocalAtlas,
    shadow_sampler: Sampler,
    depth_copy: DepthCopy,
    world_ui_depth_layout: BindGroupLayout,
    camera_effects: crate::CameraEffects,
    camera_pipelines: velocity::Pipelines,
    diffusion_pipelines: Option<crate::post::DiffusionPipelines>,
    post: Post,
    output: TextureFormat,
    debug_present: Option<DebugPresent>,
    shadow_debug: Option<ShadowDebug>,
    target_pass: Option<TargetPass>,
    reflections: Option<crate::reflections::Pass>,
    environment: crate::environment::Live,
    fog: Option<crate::fog::Fog>,
    bloom: Option<Bloom>,
    ssao: Option<Ssao>,
    ssao_settings: Option<SsaoSettings>,
    ao_previous: (Mat4, Mat4, u32),
    ssao_normals: SsaoNormals,
    multiply: Multiply,
    scene_multiply: SceneMultiplyPass,
    targets: Option<Targets>,
    timings: Option<Timings>,
    explicit_timings: bool,
    warmup: Option<(usize, std::time::Duration)>,
    /// A batched warm-up still in progress: see [`Renderer::warm_step`].
    pending_warmup: Option<PendingWarmup>,
    /// See [`Renderer::leave_unused_variants`].
    #[cfg(not(target_arch = "wasm32"))]
    variants_on_use: bool,
    /// See [`RenderSetup::warm_debug_views`].
    #[cfg(not(target_arch = "wasm32"))]
    debug_views: bool,
    stock_programs: usize,
    staged_models: Vec<ModelId>,
    startup_materials: VecDeque<LazyPipeline>,
    /// Material pipelines wait for a draw or for background preparation.
    on_demand: bool,
    /// Every material pipeline starts with the renderer, and a browser compiles each by itself.
    eager_jobs: bool,
    /// Draws name their first instance and share one instance buffer binding. OpenGL has no
    /// first instance: there each draw binds the buffer at its own offset.
    first_instance: bool,
    /// The browser compiles on its own threads and frames leave out what is not ready.
    compiles_aside: bool,
    /// Unbuilt pipelines of uploaded models, and the model generation they were listed at.
    deferred_materials: VecDeque<LazyPipeline>,
    /// The pipeline the driver is compiling in the background, and since when.
    compiling_material: Option<(LazyPipeline, Instant)>,
    deferred_generation: Option<u64>,
    background_after: Option<Instant>,
    warming: bool,
    collector: crate::pipeline_stats::PipelineCollector,
}

/// A material module the setup builds into every renderer: its own textures bind first, then
/// the shared ones.
pub(crate) struct ModuleEntry {
    pub id: ModelId,
    pub module: Arc<MaterialModule>,
    pub owned: Vec<OwnedTexture<ModuleUpload>>,
    pub shared: Vec<Arc<amper_assets::Texture>>,
}

/// A module texture's GPU texture and the device that made it.
#[derive(Clone)]
pub(crate) struct ModuleUpload {
    device: Device,
    token: Option<crate::DeviceToken>,
    view: TextureView,
}

impl ModuleUpload {
    fn new(gpu: &GpuCx<'_>, view: TextureView) -> Self {
        Self {
            device: gpu.device.clone(),
            token: gpu.token.cloned(),
            view,
        }
    }

    fn is_on(&self, gpu: &GpuCx<'_>) -> bool {
        same_device(&self.device, self.token.as_ref(), gpu)
    }
}

impl OwnedTexture<ModuleUpload> {
    /// This texture's view on `uploads`' device, uploaded now if that device lacks it.
    fn view(&self, uploads: &AssetUploads<'_>) -> Result<TextureView, Error> {
        self.upload(
            |made| made.is_on(uploads.gpu),
            |pixels| {
                Ok(ModuleUpload::new(
                    uploads.gpu,
                    upload_view(uploads, pixels)?,
                ))
            },
        )
        .map(|made| made.view)
    }

    /// The next step of an upload to `uploads`' device. Pixels the setup holds go in one.
    fn step(
        &self,
        half: Option<HalfDone>,
        uploads: &AssetUploads<'_>,
    ) -> Result<Step<HalfDone>, Error> {
        Ok(Step::Part(match half {
            None => match self.open()? {
                Some(decoder) => HalfDone::Decoding(decoder),
                None => {
                    self.view(uploads)?;
                    return Ok(Step::Done);
                }
            },
            Some(HalfDone::Decoding(mut decoder)) => {
                if decoder.step().map_err(|error| self.source_failed(error))? {
                    HalfDone::Uploading(TextureUpload::new(uploads, decoder.finish()?)?)
                } else {
                    HalfDone::Decoding(decoder)
                }
            }
            Some(HalfDone::Uploading(mut upload)) => match upload.step(uploads) {
                Some(view) => {
                    self.set_upload(ModuleUpload::new(uploads.gpu, view));
                    return Ok(Step::Done);
                }
                None => HalfDone::Uploading(upload),
            },
        }))
    }
}

/// A module texture between two calls of `RenderSetup::upload_ahead`. There is one at most, so
/// only one texture's pixels are in memory.
enum HalfDone {
    Decoding(amper_assets::TextureDecoder),
    Uploading(TextureUpload),
}

/// [`upload_while`] on `uploads`' device.
fn upload_owned<'a>(
    textures: impl IntoIterator<Item = &'a OwnedTexture<ModuleUpload>>,
    half: &mut Option<(usize, HalfDone)>,
    uploads: &AssetUploads<'_>,
    time_left: impl Fn() -> bool,
) -> Result<bool, Error> {
    upload_while(
        textures,
        half,
        time_left,
        |made| made.is_on(uploads.gpu),
        |texture, half| texture.step(half, uploads),
    )
}

impl crate::RenderSetup {
    /// The current device's module-owned texture, for streaming updates after renderer creation.
    /// Index zero is group 1 binding 6. Reacquire when rebuilding on another device.
    pub fn material_texture(
        &self,
        device: &Device,
        model: ModelId,
        index: usize,
    ) -> Option<TextureView> {
        let entry = self.modules.iter().find(|entry| entry.id == model)?;
        let upload = entry.owned.get(index)?.uploaded()?;
        (upload.device == *device).then_some(upload.view)
    }
}

impl ModuleEntry {
    pub(crate) fn has_unread(&self) -> bool {
        self.owned.iter().any(OwnedTexture::unread)
    }

    pub(crate) fn cpu_bytes(
        &self,
        count_textures: impl FnOnce(&[Arc<amper_assets::Texture>]) -> usize,
    ) -> usize {
        use amper_client_core::vec_bytes;

        vec_bytes(&self.owned)
            + self
                .owned
                .iter()
                .map(OwnedTexture::cpu_bytes)
                .sum::<usize>()
            + vec_bytes(&self.shared)
            + count_textures(&self.shared)
    }

    /// Adds the pixels this module holds to `retained`; `seen` lists shared textures already
    /// counted.
    pub(crate) fn retained(
        &self,
        seen: &mut std::collections::BTreeSet<*const amper_assets::Texture>,
        retained: &mut Vec<RetainedTexture>,
    ) {
        retained.extend(self.owned.iter().filter_map(OwnedTexture::retained));
        retained.extend(
            self.shared
                .iter()
                .filter(|texture| seen.insert(Arc::as_ptr(texture)))
                .map(|texture| shared_retained(texture, TextureHold::ForRebuilds)),
        );
    }

    /// The views this module binds on `uploads`' device, uploading what that device lacks.
    fn views(
        &self,
        uploads: &AssetUploads<'_>,
        cache: &mut ProgramCache,
    ) -> Result<Vec<TextureView>, Error> {
        let mut views = self
            .owned
            .iter()
            .map(|texture| texture.view(uploads))
            .collect::<Result<Vec<_>, Error>>()?;
        views.extend(cache.shared_textures(uploads, &self.shared)?);
        Ok(views)
    }
}

fn shared_retained(texture: &amper_assets::Texture, hold: TextureHold) -> RetainedTexture {
    RetainedTexture {
        name: texture.name.clone(),
        bytes: size_of_val(texture) + texture.heap_bytes(),
        hold,
    }
}

pub(crate) struct StaticModel {
    pub id: ModelId,
    module: MaterialModule,
    data: Mutex<StaticModelData>,
}

enum StaticModelData {
    /// Dropped by the upload, with the sources and the bytes they hold.
    Pending {
        model: Box<amper_assets::Model>,
        textures: Vec<Arc<amper_assets::Texture>>,
        /// Textures read from their source at the upload, each with its place among the
        /// bindings, in order.
        unread: Vec<(usize, OwnedTexture<ModuleUpload>)>,
    },
    Uploaded {
        device: Device,
        /// The uploading device's identity, when its context named one.
        token: Option<crate::DeviceToken>,
        model: GpuModel,
        extra: Vec<TextureView>,
        /// Identity of each extra texture's source, so a same-device rebuild can seed a
        /// new renderer's cache before its modules upload the same `Arc`s again. Empty for a
        /// texture that came from a [`TextureSource`](crate::TextureSource).
        sources: Vec<std::sync::Weak<amper_assets::Texture>>,
    },
}

/// Whether `gpu` is the device that made an upload.
fn same_device(device: &Device, token: Option<&crate::DeviceToken>, gpu: &GpuCx<'_>) -> bool {
    gpu.is_same_device(device, token)
}

/// Views of shared module textures, with the device that holds them.
pub(crate) struct UploadedAhead {
    device: Device,
    token: Option<crate::DeviceToken>,
    textures: SharedTextures,
    /// Registrations, modules first, whose textures are all on the device. The next call goes on
    /// behind them.
    finished: usize,
    /// The texture the last call stopped in, with its place among those the first unfinished
    /// registration owns.
    half: Option<(usize, HalfDone)>,
}

impl UploadedAhead {
    /// The registrations changed, so the next call looks at all of them again.
    pub(crate) fn start_over(&mut self) {
        self.finished = 0;
        self.half = None;
        self.forget_unowned();
    }

    /// Drops the views of textures that nobody holds any more.
    fn forget_unowned(&mut self) {
        self.textures
            .retain(|_, (source, _)| source.strong_count() != 0);
    }
}

impl crate::RenderSetup {
    /// Uploads the textures of the game's materials before the renderer is built, for about
    /// `budget` a call. True once none are left. Building then binds these views.
    ///
    /// A call takes no step after `budget`, but finishes the one it is at. Any budget above zero
    /// is enough for one step. The next call goes on in the same texture. One step is a slice of
    /// about 65,000 pixels of a PNG or of a smaller level, or up to 4 MiB of one level's upload.
    /// Some steps cannot be split and take as long as they take: the callback of
    /// [`TextureSource::new`](crate::TextureSource::new), a KTX2 or an interlaced PNG, and the
    /// upload of a texture whose pixels the setup holds or shares.
    ///
    /// Another registration or another device drops a texture that is half done, and so does
    /// building the renderer: its source is then read again.
    /// # Errors
    /// Propagates texture upload failures, including invalid mip data and failed sources.
    pub fn upload_ahead(
        &self,
        gpu: &GpuCx<'_>,
        budget: std::time::Duration,
    ) -> Result<bool, Error> {
        let started = Instant::now();
        let first = std::cell::Cell::new(!budget.is_zero());
        self.upload_ahead_while(gpu, || first.replace(false) || started.elapsed() < budget)
    }

    fn upload_ahead_while(
        &self,
        gpu: &GpuCx<'_>,
        time_left: impl Fn() -> bool,
    ) -> Result<bool, Error> {
        let mut slot = self
            .ahead
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut cache = ProgramCache::default();
        let mut finished = 0;
        let mut half = None;
        if let Some(mut ahead) = slot
            .take()
            .filter(|ahead| same_device(&ahead.device, ahead.token.as_ref(), gpu))
        {
            // The game can let go of a replaced texture later than of its material.
            ahead.forget_unowned();
            cache.take_ahead(ahead.textures);
            finished = ahead.finished;
            half = ahead.half;
        }
        let limit = AssetUploadBudget::new(gpu.device);
        let uploads = AssetUploads::new(gpu, &limit);
        let mut upload = |textures: &[Arc<amper_assets::Texture>]| {
            for texture in textures {
                if cache.holds(texture) {
                    continue;
                }
                if !time_left() {
                    return Ok(false);
                }
                cache.upload_ahead(&uploads, texture)?;
            }
            Ok::<_, Error>(true)
        };
        let mut done = true;
        for entry in self.modules.iter().skip(finished) {
            done = upload_owned(&entry.owned, &mut half, &uploads, &time_left)?
                && upload(&entry.shared)?;
            if !done {
                break;
            }
            half = None;
            finished += 1;
        }
        let models = finished.saturating_sub(self.modules.len());
        for model in self.static_models.iter().skip(models) {
            if !done {
                break;
            }
            let data = model
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let StaticModelData::Pending {
                textures, unread, ..
            } = &*data
            {
                let unread = unread.iter().map(|(_, texture)| texture);
                done = upload_owned(unread, &mut half, &uploads, &time_left)? && upload(textures)?;
            }
            if done {
                finished += 1;
                half = None;
            }
        }
        *slot = Some(UploadedAhead {
            device: gpu.device.clone(),
            token: gpu.token.cloned(),
            textures: cache.into_textures(),
            finished,
            half,
        });
        Ok(done)
    }
}

impl StaticModel {
    /// Packages a model and shader module under an existing model ID. The module's own textures
    /// bind first, then the shared ones.
    #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
    pub fn new(
        id: ModelId,
        model: amper_assets::Model,
        mut module: MaterialModule,
        mut shared: Vec<Arc<amper_assets::Texture>>,
    ) -> Self {
        let mut unread = Vec::new();
        let mut textures = Vec::new();
        for (place, texture) in module.textures.drain(..).enumerate() {
            if texture.unread() {
                unread.push((place, OwnedTexture::new(texture)));
            } else {
                textures.push(Arc::new(texture.texture));
            }
        }
        textures.append(&mut shared);
        Self {
            id,
            module,
            data: Mutex::new(StaticModelData::Pending {
                model: Box::new(model),
                textures,
                unread,
            }),
        }
    }

    pub(crate) fn cpu_bytes(
        &self,
        mut count_textures: impl FnMut(&[Arc<amper_assets::Texture>]) -> usize,
    ) -> usize {
        use amper_client_core::vec_bytes;

        let data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.module.cpu_bytes()
            + match &*data {
                StaticModelData::Pending {
                    model,
                    textures,
                    unread,
                } => {
                    size_of_val(model.as_ref())
                        + model.heap_bytes()
                        + vec_bytes(textures)
                        + count_textures(textures)
                        + vec_bytes(unread)
                        + unread
                            .iter()
                            .map(|(_, texture)| texture.cpu_bytes())
                            .sum::<usize>()
                }
                StaticModelData::Uploaded {
                    model,
                    extra,
                    sources,
                    ..
                } => model.cpu_draw_bytes() + vec_bytes(extra) + vec_bytes(sources),
            }
    }

    /// Adds the textures this model holds until its upload to `retained`, skipping the ones
    /// in `seen`.
    pub(crate) fn retained(
        &self,
        seen: &mut std::collections::BTreeSet<*const amper_assets::Texture>,
        retained: &mut Vec<RetainedTexture>,
    ) {
        let data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let StaticModelData::Pending { textures, .. } = &*data {
            retained.extend(
                textures
                    .iter()
                    .filter(|texture| seen.insert(Arc::as_ptr(texture)))
                    .map(|texture| shared_retained(texture, TextureHold::UntilUpload)),
            );
        }
    }

    pub(crate) fn has_unread(&self) -> bool {
        let data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        matches!(&*data, StaticModelData::Pending { unread, .. }
            if unread.iter().any(|(_, texture)| texture.unread()))
    }

    /// Reuses this model's already uploaded views in a new renderer's cache, when it runs on
    /// the same device. Call before compiling modules so shared `Arc`s keep one GPU texture.
    fn seed_cache(&self, gpu: &GpuCx<'_>, cache: &mut ProgramCache) -> Result<(), Error> {
        let data = self
            .data
            .lock()
            .map_err(|_| "static model upload did not finish")?;
        let StaticModelData::Uploaded {
            device,
            token,
            extra,
            sources,
            ..
        } = &*data
        else {
            return Ok(());
        };
        if same_device(device, token.as_ref(), gpu) {
            for (source, view) in sources.iter().zip(extra) {
                cache.reuse_texture(source, view);
            }
        }
        Ok(())
    }

    fn upload(
        &self,
        uploads: &AssetUploads<'_>,
        layouts: &Layouts,
        format: &GeometryFormat,
        programs: &mut Vec<Program>,
        defaults: &AssetDefaults,
        cache: &mut ProgramCache,
    ) -> Result<GpuModel, Error> {
        let gpu = uploads.gpu;
        let mut data = self
            .data
            .lock()
            .map_err(|_| "static model upload did not finish")?;
        let extra = match &*data {
            StaticModelData::Pending {
                textures, unread, ..
            } => {
                let mut views = cache.shared_textures(uploads, textures)?;
                // In order, so each one moves the views behind it to their place.
                for (place, texture) in unread {
                    views.insert(*place, texture.view(uploads)?);
                }
                views
            }
            StaticModelData::Uploaded {
                device,
                token,
                extra,
                ..
            } if same_device(device, token.as_ref(), gpu) => extra.clone(),
            StaticModelData::Uploaded { .. } => {
                return Err(format!(
                    "static model {} belongs to another GPU device and its source data was \
                     dropped after upload; call RenderSetup::reload_static_models first",
                    self.id.0
                )
                .into());
            }
        };
        let index = programs.len();
        programs.push(Program::checked(
            gpu,
            layouts,
            format,
            &self.module,
            extra.clone(),
            cache,
            index,
            &self.module.fallback(),
        )?);
        match &*data {
            StaticModelData::Pending {
                model,
                textures,
                unread,
            } => {
                let mut sources: Vec<_> = textures.iter().map(Arc::downgrade).collect();
                for (place, _) in unread {
                    sources.insert(*place, std::sync::Weak::new());
                }
                let model = GpuModel::upload(
                    uploads,
                    model,
                    ModelStyle {
                        program: Some(index),
                        ..Default::default()
                    },
                    programs,
                    defaults,
                )?;
                *data = StaticModelData::Uploaded {
                    device: gpu.device.clone(),
                    token: gpu.token.cloned(),
                    model: model.clone(),
                    extra,
                    sources,
                };
                Ok(model)
            }
            StaticModelData::Uploaded { model, .. } => {
                let mut model = model.clone();
                model.rebind_static(gpu, index, programs, defaults);
                Ok(model)
            }
        }
    }
}

/// When a [`RenderSetup::prewarm`] renderer draws each of its pipelines once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warmup {
    /// Inside the constructor, in one submission on eager backends.
    Now,
    /// Through [`Renderer::prepare_step`] and [`Renderer::warm_step`].
    /// Browsers create material pipelines on demand and prepare unused ones after present.
    Batched,
}

/// How far a batched warm-up has drawn: `done` of `total` material programs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WarmupProgress {
    /// Material programs processed so far in this warmup stage.
    pub done: usize,
    /// Number of programs to process before the stage completes.
    pub total: usize,
}

struct PendingWarmup {
    /// The programs the first scene waits for, in the order they are built and drawn.
    order: Vec<usize>,
    /// Those of `order` whose pipelines [`Renderer::prepare_step`] has created.
    prepared: usize,
    /// Those of `order` that are drawn.
    next: usize,
    draws: usize,
    started: Instant,
    /// Every other program.
    #[cfg(not(target_arch = "wasm32"))]
    later: later::Later,
}

/// Samples per pixel of the scene targets: the preset's, or four on Mobile where the game asks
/// for them and the device draws and resolves them.
fn scene_samples(device: &Device, setup: &RenderSetup, preset: Preset) -> u32 {
    let flags = preset
        .color_format()
        .guaranteed_format_features(device.features())
        .flags;
    let backend = device.adapter_info().backend;
    samples_on(backend, flags, setup.mobile_msaa, preset)
}

/// WebGL2 takes no part: its table of formats promises more than a phone's browser gives.
fn samples_on(
    backend: Backend,
    flags: wgpu::TextureFormatFeatureFlags,
    mobile_msaa: bool,
    preset: Preset,
) -> u32 {
    use wgpu::TextureFormatFeatureFlags as Flags;
    let resolves = flags.contains(Flags::MULTISAMPLE_X4 | Flags::MULTISAMPLE_RESOLVE);
    if preset == Preset::Mobile && mobile_msaa && resolves && backend != Backend::Gl {
        4
    } else {
        preset.samples()
    }
}

#[test]
fn mobile_takes_four_samples_only_where_they_resolve_and_never_on_gl() {
    use wgpu::TextureFormatFeatureFlags as Flags;
    let able = Flags::MULTISAMPLE_X4 | Flags::MULTISAMPLE_RESOLVE;
    let mobile = |backend, flags, asked| samples_on(backend, flags, asked, Preset::Mobile);
    for backend in [Backend::Vulkan, Backend::Metal, Backend::BrowserWebGpu] {
        assert_eq!(mobile(backend, able, true), 4);
        assert_eq!(mobile(backend, able, false), 1);
        assert_eq!(mobile(backend, Flags::MULTISAMPLE_X4, true), 1);
    }
    assert_eq!(mobile(Backend::Gl, able, true), 1);
    for preset in [Preset::Medium, Preset::High] {
        assert_eq!(
            samples_on(Backend::Vulkan, able, true, preset),
            preset.samples()
        );
    }
}

impl Renderer {
    /// Changes [`RenderQuality::point_lights`] for the next frame.
    pub fn set_point_lights(&mut self, budget: usize) {
        self.point_lights = budget.min(MAX_POINT_LIGHTS);
    }

    /// Collects the view textures that a new size, quality or effect replaces, for a host that
    /// calls [`destroy_replaced`](Self::destroy_replaced) after every submission.
    ///
    /// A browser needs this. Dropping a texture there frees nothing until the page's garbage is
    /// collected, and its collector does not see how much graphics memory waits for it.
    pub fn collect_replaced(&mut self) {
        self.replaced.get_or_insert_default();
    }

    /// Frees the collected textures now. Call it with nothing recorded but not yet submitted:
    /// submitted work still finishes with them, and no later one may use them.
    pub fn destroy_replaced(&mut self) {
        for texture in self
            .replaced
            .iter_mut()
            .flat_map(|replaced| replaced.drain(..))
        {
            texture.destroy();
        }
    }

    /// Frees the view textures and shadow atlases of a renderer that another one replaces.
    /// The rules are those of [`destroy_replaced`](Self::destroy_replaced). Models and their
    /// textures, which the other may have taken over, and the pictures of render targets stay.
    pub fn retire(mut self, device: &Device) {
        self.release_view_memory(device);
        let shadow = self.shadow.texture().clone();
        self.replace(|| vec![shadow]);
        self.destroy_replaced();
    }

    /// [`RenderTarget::rest`], with the freed buffers among the
    /// [collected](Self::collect_replaced) ones.
    pub fn rest_target(&mut self, target: &mut RenderTarget) {
        if let Some(work) = target.attachments.work.take() {
            self.replace(|| work.textures());
        }
    }

    fn replace(&mut self, textures: impl FnOnce() -> Vec<Texture>) {
        if let Some(replaced) = &mut self.replaced {
            replaced.extend(textures());
        }
    }

    /// The main view's textures, if the host collects them.
    fn view_textures(&self) -> Vec<Texture> {
        self.replaced
            .as_ref()
            .and(self.targets.as_ref())
            .map_or_else(Vec::new, Targets::textures)
    }

    /// Collects those of `before` that the main view no longer has.
    fn replace_view(&mut self, before: Vec<Texture>) {
        if before.is_empty() {
            return;
        }
        let now = self.view_textures();
        self.replace(|| {
            before
                .into_iter()
                .filter(|texture| !now.contains(texture))
                .collect()
        });
    }

    /// GPU texture bytes reserved for screen-space reflections, excluding shared
    /// color, depth, probe cubemaps and driver padding.
    pub fn ssr_texture_bytes(&self) -> u64 {
        self.targets
            .as_ref()
            .and_then(|t| t.reflections.as_ref())
            .map_or(0, crate::reflections::Inputs::texture_bytes)
    }

    /// Builds a renderer for the supplied output format and preset using setup defaults.
    /// # Errors
    /// Fails if required resources or fallback programs cannot be initialized. Invalid custom
    /// programs may use stock materials, and failed ordinary model uploads are logged and skipped.
    pub fn new(
        gpu: &GpuCx<'_>,
        output: TextureFormat,
        preset: Preset,
        setup: &RenderSetup,
    ) -> Result<Self, Error> {
        Self::new_with_quality(gpu, output, preset, setup, None)
    }

    /// Builds a renderer with optional host quality overrides and immediate pipeline warmup when
    /// enabled.
    /// # Errors
    /// Fails if setup data is invalid or required GPU resources cannot be prepared.
    pub fn new_with_quality(
        gpu: &GpuCx<'_>,
        output: TextureFormat,
        preset: Preset,
        setup: &RenderSetup,
        quality: Option<RenderQuality>,
    ) -> Result<Self, Error> {
        Self::new_with_quality_and_collector(
            gpu,
            output,
            preset,
            setup,
            quality,
            crate::pipeline_stats::PipelineCollector::default(),
        )
    }

    /// Builds a renderer whose pipeline counts are shared with the caller's UI, VFX
    /// and shell paths.
    pub fn new_with_quality_and_collector(
        gpu: &GpuCx<'_>,
        output: TextureFormat,
        preset: Preset,
        setup: &RenderSetup,
        quality: Option<RenderQuality>,
        collector: crate::pipeline_stats::PipelineCollector,
    ) -> Result<Self, Error> {
        Self::new_with_warmup(gpu, output, preset, setup, quality, collector, Warmup::Now)
    }

    /// [`new_with_quality_and_collector`](Self::new_with_quality_and_collector), choosing
    /// when a [`RenderSetup::prewarm`] renderer draws its pipelines once.
    pub fn new_with_warmup(
        gpu: &GpuCx<'_>,
        output: TextureFormat,
        mut preset: Preset,
        setup: &RenderSetup,
        quality: Option<RenderQuality>,
        collector: crate::pipeline_stats::PipelineCollector,
        warmup: Warmup,
    ) -> Result<Self, Error> {
        amper_client_core::heap_scope!(Render);
        // Every constructor below reads the collector through the context, so the
        // renderer and its callers always count into the same collector.
        let gpu = &GpuCx {
            device: gpu.device,
            queue: gpu.queue,
            collector: collector.clone(),
            cache: gpu.cache,
            token: gpu.token,
        };
        let device = gpu.device;
        let staged = cfg!(target_arch = "wasm32") && setup.has_pack_pipelines();
        let on_demand = staged
            || setup
                .pipelines_on_demand
                .unwrap_or(cfg!(target_arch = "wasm32"));
        // Naming the first scene's models asks for the warm-up in front of that scene.
        let names_first = warmup == Warmup::Batched && setup.has_warm_first();
        let warmup_started =
            ((setup.warm_pipelines || names_first) && !on_demand).then(Instant::now);
        let features = device.features();
        let texture_palette = device.limits().max_storage_buffers_per_shader_stage == 0;
        if texture_palette {
            preset = preset.fallback();
        }
        let fallback = texture_palette || device.adapter_info().backend == Backend::Gl;
        let (ssao_settings, normals, horizon) =
            crate::ssao::resolve(setup, quality, preset, fallback);
        // Chosen after the adapter may have forced Medium, so the game's Medium values apply.
        let mut settings = setup
            .shadow_settings(preset)
            .clamped(preset, content_limit(device));
        if let Some((constant, slope_scale)) = setup.shadow_raster_bias {
            settings.raster_depth_bias = constant;
            settings.raster_slope_bias = slope_scale;
        }
        if let Some(quality) = quality {
            let count = settings.count as u32;
            let adapter_limit = content_limit(device);
            settings.atlas_size = (quality.shadow_size.min(adapter_limit) / count).max(4) * count;
            settings.soft = quality.soft_shadows;
            // Medium client quality can retain HDR and MSAA. Keep its smaller
            // shadow budget on fixed PCF without a screen-space pass.
            if !quality.soft_shadows || quality.shadow_size < 2048 {
                settings.sun_radius = 0.0;
                settings.contact_length = 0.0;
            }
        }
        if let Some(shadows) = setup.frame_inputs.shadows {
            let count = shadows.count();
            if count > 0 {
                settings.count = count;
                let tile = setup
                    .captured_shadows
                    .map_or(1024, |capture| capture.tile_size);
                if tile == 0 || tile > content_limit(device) / count as u32 {
                    return Err(
                        "captured shadow atlas exceeds this adapter's texture limits".into(),
                    );
                }
                settings.atlas_size = tile * count as u32;
            }
        }
        let shadow_parameters = setup.captured_shadows.map_or_else(
            || settings.shader_parameters(),
            |capture| capture.parameters,
        );
        settings.soft = shadow_parameters[1] > 0.0;
        settings.select_filter(preset, fallback);
        let local = crate::shadows::LocalAtlas::new(preset, fallback);
        if setup.captured_shadows.is_some() {
            settings.sun_radius = 0.0;
            settings.contact_length = 0.0;
            settings.blend = 0.0;
        }
        let contacts = setup
            .contacts
            .filter(|_| {
                !fallback && preset != crate::Preset::Mobile && setup.captured_shadows.is_none()
            })
            .and_then(crate::ContactSettings::active);
        let (ssao_settings, normals, horizon) = if let Some(c) = contacts {
            settings.contact_length = c.length;
            (
                Some(SsaoSettings {
                    radius: if c.radius > 0.0 { c.radius } else { c.length },
                    intensity: if c.radius > 0.0 { c.gain.max(0.0) } else { 0.0 },
                    samples: if preset.is_high() { 8 } else { 4 },
                    ..Default::default()
                }),
                SsaoNormals::DepthMedium,
                None,
            )
        } else {
            (ssao_settings, normals, horizon)
        };
        // Contacts share the half-resolution estimate and bilateral upsample.
        // With AO off, reconstruct from opaque depth and skip the AO sample loop.
        let ssao_normals = if ssao_settings.is_none() && settings.contact_length > 0.0 {
            SsaoNormals::DepthLow
        } else {
            normals
        };
        let screen_occlusion = ssao_settings.is_some() || settings.contact_length > 0.0;
        // A draw distance only culls: the scene still submits, and shadow cascades still see
        // casters outside it within their own shadow distance.
        let draw_distance = setup
            .draw_distance
            .or_else(|| preset.draw_distance())
            .filter(|distance| *distance > 0.0);
        let half_texel = 0.5 / settings.atlas_size as f32;
        let shadow_offsets = setup
            .captured_shadows
            .and_then(|capture| capture.filter_offsets)
            .unwrap_or([
                [-half_texel, -half_texel, half_texel, -half_texel],
                [-half_texel, half_texel, half_texel, half_texel],
            ]);
        let [r, g, b, a] = setup.clear_color();
        let mut fallback = LightingFrame::default();
        fallback.sun.direction = -setup.lighting.sun_direction;
        fallback.sun.color =
            Vec3::from_array(setup.lighting.sun_color) * setup.lighting.sun_intensity;
        fallback.sh[0] = Vec3::from_array(setup.lighting.ambient);
        let lighting = setup.frame_inputs.lighting.unwrap_or(fallback);
        let workers = crate::pipeline_stats::pipeline_threads(device);
        // Behind a menu two cores stay free from the start, not only for the later programs.
        #[cfg(not(target_arch = "wasm32"))]
        let builders = if warmup == Warmup::Batched {
            crate::pipeline_stats::warmup_threads(device)
        } else {
            workers
        };
        #[cfg(target_arch = "wasm32")]
        let builders = workers;
        let layouts = Layouts::new(device, texture_palette);
        let game_size = setup.game_uniform_size;
        if game_size == 0
            || !game_size.is_multiple_of(16)
            || game_size > device.limits().max_uniform_buffer_binding_size
            || setup.frame_inputs.game_uniform.len() as u64 > game_size
            || !setup.frame_inputs.game_uniform.len().is_multiple_of(4)
        {
            return Err("invalid game uniform size or alignment".into());
        }
        let uniforms = FrameUniforms::new(
            device,
            game_size,
            setup.decal_layers.iter().map(|t| t.usage).collect(),
        );
        let palette = Palette::new(device, texture_palette, 256);
        let frame_groups = palette.bind(device, &layouts, &uniforms);
        let instances = buffer(
            device,
            "instances",
            1024 * size_of::<Instance>() as u64,
            BufferUsages::VERTEX,
        );
        let world_instances = buffer(
            device,
            "world instances",
            1024 * size_of::<Instance>() as u64,
            BufferUsages::VERTEX,
        );
        let mut defaults = AssetDefaults::new(gpu, if texture_palette { 1 } else { 16 }, setup)?;
        defaults.init_sky(gpu, preset);
        // One constructor at a time per setup: a second one must see the first one's static
        // uploads when seeding, instead of both seeing `Pending` and uploading a shared
        // texture twice.
        let static_uploads = setup
            .static_uploads
            .lock()
            .map_err(|_| "static model upload did not finish")?;
        // One cache for every material program in the renderer: the default permutations,
        // each module and each static model. Identical shader sources and pass states
        // reuse their compiled shader and pipelines, and shared texture `Arc`s upload once.
        let mut cache = ProgramCache::default();
        cache.batched = warmup == Warmup::Batched && warmup_started.is_some();
        cache.defer = on_demand || cache.batched;
        // A browser answers for each pipeline later, so it gets each as a job of its own.
        let eager_jobs = !on_demand && crate::compile::browser_webgpu(device);
        cache.check_on_use = on_demand || eager_jobs;
        // Handing a browser every material's source at once takes it seconds.
        cache.shaders_on_use = cfg!(target_arch = "wasm32") && on_demand;
        if let Some(ahead) = setup
            .ahead
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .filter(|ahead| same_device(&ahead.device, ahead.token.as_ref(), gpu))
        {
            cache.take_ahead(ahead.textures);
        }
        let asset_upload_budget = AssetUploadBudget::new(device);
        let uploads = AssetUploads::new(gpu, &asset_upload_budget);
        // Same-device rebuilds and retries reuse the textures static models already uploaded,
        // so modules sharing those `Arc`s find them before doing their own uploads.
        for model in &setup.static_models {
            model.seed_cache(gpu, &mut cache)?;
        }
        let mut default_modules: Vec<MaterialModule> = [
            amper_assets::AlphaMode::Opaque,
            amper_assets::AlphaMode::Mask(0.0),
            amper_assets::AlphaMode::Blend,
        ]
        .into_iter()
        .flat_map(|alpha| [false, true].map(|sided| Program::default_module(sided, alpha)))
        .collect();
        // Keep the same alpha/sidedness order in both sets of built-in programs.
        let mut styled_modules: Vec<_> = default_modules
            .iter()
            .filter(|_| !setup.emissive_models.is_empty())
            .map(Program::emissive_module)
            .collect();
        let emissive_count = styled_modules.len();
        if !setup.stylised.is_empty() {
            styled_modules.extend({
                let ink = setup.stylised.iter().any(|(_, style)| style.inked());
                default_modules
                    .iter()
                    .map(move |stock| Program::stylised_module(stock, ink))
            });
        }
        let tag = setup
            .reflections
            .as_ref()
            .and_then(|r| r.stock_material(device));
        if let Some(tag) = tag {
            for module in default_modules.iter_mut().chain(&mut styled_modules) {
                *module = tag(module.clone());
            }
        }
        // Evaluate the stock hook once per permutation. Live shader edits replace
        // WGSL only, so these pass states hold for the lifetime of the renderer.
        let customized = setup.stock_material.map(|customize| {
            default_modules
                .iter()
                .chain(&styled_modules)
                .cloned()
                .map(customize)
                .collect::<Vec<_>>()
        });
        // The hook saw the entry points it knows. From here on the programs for materials
        // without an alpha cutoff, one- and two-sided, never `discard`.
        let solid = |(index, module): (usize, MaterialModule)| {
            if index % STOCK_PERMUTATIONS < 2 {
                module.solid()
            } else {
                module
            }
        };
        let customized = customized.map(|modules| {
            modules
                .into_iter()
                .enumerate()
                .map(solid)
                .collect::<Vec<_>>()
        });
        let default_modules: Vec<_> = default_modules.into_iter().enumerate().map(solid).collect();
        let styled_modules: Vec<_> = styled_modules.into_iter().enumerate().map(solid).collect();
        let needs_stencil = default_modules
            .iter()
            .chain(&styled_modules)
            .chain(customized.iter().flatten())
            .chain(setup.modules.iter().map(|entry| entry.module.as_ref()))
            .chain(setup.static_models.iter().map(|model| &model.module))
            .flat_map(|module| &module.passes)
            .any(|pass| pass.stencil.is_enabled());
        let format = GeometryFormat {
            preset,
            samples: scene_samples(device, setup, preset),
            // WebGL2 keeps its stencil format: no browser run has covered a sampled
            // `Depth32Float` scene depth there yet.
            depth: if !needs_stencil && device.adapter_info().backend != Backend::Gl {
                TextureFormat::Depth32Float
            } else if features.contains(Features::DEPTH32FLOAT_STENCIL8) {
                TextureFormat::Depth32FloatStencil8
            } else {
                TextureFormat::Depth24PlusStencil8
            },
            shadow: if texture_palette {
                TextureFormat::Depth24Plus
            } else {
                TextureFormat::Depth32Float
            },
            soft_cutouts: setup.smooth_cutouts,
            shadow_bias: DepthBiasState {
                constant: settings.raster_depth_bias,
                slope_scale: settings.raster_slope_bias,
                clamp: 0.0,
            },
            texture_palette,
            depth_normals: ssao_settings.is_some() && normals == SsaoNormals::Prepass,
            capture_mask: setup.capture_vfx || !setup.capture_classes.is_empty(),
            capture_vfx: setup.capture_vfx,
        };
        let build_ssao = || {
            screen_occlusion.then(|| {
                Ssao::new(
                    device,
                    ssao_normals,
                    (horizon, setup.post.smooth_ao),
                    preset.color_format(),
                    (format.samples, format.depth),
                    &collector,
                    gpu.cache,
                )
            })
        };
        let ssao = (builders < 2).then(build_ssao).flatten();
        // Pipeline preparation and final assembly must see the same revision.
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        let published: BTreeMap<_, _> = setup
            .modules
            .iter()
            .filter_map(|entry| {
                let watched = setup.shader_paths.get(&entry.id.0)?;
                Some((entry.id.0, watched.snapshot(&entry.module)?))
            })
            .collect();
        let module_for = |index: usize| {
            let entry = &setup.modules[index];
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            if let Some(module) = published.get(&entry.id.0) {
                return module;
            }
            entry.module.as_ref()
        };
        // The fullscreen passes share nothing with the materials. With threads, theirs builds
        // them while the material pipelines compile; without, they are built further down.
        let build_effects = || -> Result<_, Error> {
            let depth_copy =
                DepthCopy::new(device, preset, format.samples > 1, &collector, gpu.cache);
            let bloom = setup
                .post
                .bloom
                .filter(|_| preset != Preset::Mobile && quality.is_none_or(|q| q.bloom))
                .map(|settings| {
                    Bloom::new(
                        device,
                        settings,
                        device.adapter_info().backend == Backend::Gl || preset.reduced(),
                        setup.post.input,
                        setup.highlights.overlay_queue.is_some()
                            && setup.post.input == crate::PostInput::Linear,
                        &collector,
                        gpu.cache,
                    )
                });
            let post = Post::new(
                gpu,
                preset,
                output,
                &setup.post,
                setup.highlights,
                setup.film_grain,
                bloom.is_some(),
            )?;
            let multiply = Multiply::new(
                gpu,
                output,
                uniforms.effects_binding(),
                &setup.multiply_masks,
            )?;
            let scene_multiply = SceneMultiplyPass::new(
                device,
                &format,
                uniforms.effects_binding(),
                &collector,
                gpu.cache,
            );
            Ok((depth_copy, bloom, post, multiply, scene_multiply))
        };
        #[cfg(not(target_arch = "wasm32"))]
        let urgent = crate::urgency::is_waited_for();
        #[cfg(not(target_arch = "wasm32"))]
        let ahead = std::thread::scope(|scope| {
            // Behind a menu this thread counts among the builders, and two are left beside it.
            let least = if warmup == Warmup::Batched { 3 } else { 2 };
            let effects = (builders >= least).then(|| {
                // A system that refuses the thread leaves its part to this one, below.
                std::thread::Builder::new()
                    .name("effect pipelines".into())
                    .spawn_scoped(scope, || {
                        amper_client_core::heap_scope!(Render);
                        if urgent {
                            crate::urgency::player_waits();
                        }
                        (build_ssao(), build_effects())
                    })
                    .inspect_err(|error| log::warn!("could not start a pipeline thread: {error}"))
                    .ok()
            });
            let effects = effects.flatten();
            // Stock passes can be planned individually. Game materials
            // need validation scopes around a whole program below.
            cache.precompile(
                gpu,
                &layouts,
                &format,
                default_modules
                    .iter()
                    .chain(&styled_modules)
                    .map(|module| (module, 0)),
                if effects.is_some() && warmup == Warmup::Batched {
                    builders - 1
                } else {
                    builders
                },
            );
            effects.map(|effects| {
                effects
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
        });
        let mut programs = Vec::new();
        let mut stock = |module: &MaterialModule, index| {
            if let Some(modules) = &customized {
                Program::checked(
                    gpu,
                    &layouts,
                    &format,
                    &modules[index],
                    Vec::new(),
                    &mut cache,
                    index,
                    module,
                )
            } else {
                Program::with_textures(gpu, &layouts, &format, module, Vec::new(), &mut cache)
            }
        };
        for module in &default_modules {
            programs.push(stock(module, programs.len())?);
        }
        let mut custom = BTreeMap::<u32, ModelStyle>::new();
        for &(id, edge) in &setup.character_shading {
            custom.entry(id.0).or_default().edge = edge;
        }
        for id in &setup.emissive_models {
            custom.entry(id.0).or_default().program = Some(programs.len());
        }
        for (id, style) in &setup.stylised {
            let entry = custom.entry(id.0).or_default();
            entry.program = Some(programs.len() + emissive_count);
            entry.stylised = Some(style.clone());
        }
        for (index, module) in styled_modules.iter().enumerate() {
            let mut program = stock(module, programs.len())?;
            program.emissive = index < emissive_count;
            program.variants = true;
            programs.push(program);
        }
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        let mut live_textures = Vec::new();
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        let mut live_shaders = Vec::new();
        let mut jobs = Vec::new();
        for (index, entry) in setup.modules.iter().enumerate() {
            let first = programs.len() + jobs.len();
            custom.entry(entry.id.0).or_default().program = Some(first);
            let extra = entry.views(&uploads, &mut cache)?;
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            for (texture, view) in entry.owned.iter().zip(&extra) {
                if let Some((path, source)) = texture.file_source() {
                    live_textures.push((path.to_owned(), source.clone(), view.clone()));
                }
            }
            let module = module_for(index);
            let graph = module
                .passes
                .iter()
                .any(|pass| pass.debug_terms == Some(crate::shader_graph::DEBUG_TERMS));
            let count = if graph { default_modules.len() } else { 1 };
            for stock in default_modules.iter().take(count) {
                let (material, fallback) = if graph {
                    let variant = module.graph_variant(stock);
                    let variant = match tag {
                        Some(tag) => tag(variant),
                        None => variant,
                    };
                    (Cow::Owned(variant), Cow::Borrowed(stock))
                } else {
                    (Cow::Borrowed(module), Cow::Owned(module.fallback()))
                };
                #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
                if let Some(watched) = setup.shader_paths.get(&entry.id.0)
                    && device.adapter_info().backend != Backend::Gl
                {
                    live_shaders.push(live::Shader::new(
                        programs.len() + jobs.len(),
                        first..first + count,
                        watched.clone(),
                        material.as_ref().clone(),
                        extra.clone(),
                    ));
                }
                jobs.push(MaterialBuild {
                    module: material,
                    fallback,
                    extra: extra.clone(),
                    variants: graph,
                });
            }
        }
        cache.build_materials(gpu, &layouts, &format, &mut programs, &jobs, builders)?;
        drop(jobs);
        let mut models = BTreeMap::new();
        for (id, model) in &setup.models {
            match GpuModel::upload(
                &uploads,
                model,
                custom.get(&id.0).cloned().unwrap_or_default(),
                &programs,
                &defaults,
            ) {
                Ok(data) => {
                    models.insert(id.0, (u64::MAX, data));
                }
                Err(error) => log::warn!("model {}: {error}", id.0),
            }
        }
        for model in &setup.static_models {
            custom.entry(model.id.0).or_default().program = Some(programs.len());
            let data = model.upload(
                &uploads,
                &layouts,
                &format,
                &mut programs,
                &defaults,
                &mut cache,
            )?;
            models.insert(model.id.0, (u64::MAX, data));
        }
        drop(static_uploads);
        let pending_programs = std::mem::take(&mut cache.pending);
        // Start them all now. The loading screen waits for them, and stock is shown until then.
        let eager_materials: VecDeque<_> = pending_programs
            .iter()
            .filter(|_| eager_jobs)
            .flat_map(|pending| &pending.program.pipelines)
            .map(|pipeline| pipeline.gpu.clone())
            .filter(|pipeline| !pipeline.poll())
            .collect();
        let fallback_programs = std::mem::take(&mut cache.fallbacks);
        let material_errors = std::mem::take(&mut cache.errors);
        drop(cache);
        let shadow = target(
            device,
            "shadow atlas",
            settings.atlas_extent(),
            format.shadow,
            1,
            TextureUsages::TEXTURE_BINDING,
        );
        let shadow_sampler = device.create_sampler(&SamplerDescriptor {
            compare: Some(CompareFunction::LessEqual),
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..Default::default()
        });
        #[cfg(not(target_arch = "wasm32"))]
        let (ssao, effects) = ahead.unwrap_or_else(|| {
            let ssao = if builders < 2 { ssao } else { build_ssao() };
            (ssao, build_effects())
        });
        #[cfg(target_arch = "wasm32")]
        let effects = build_effects();
        let (depth_copy, bloom, post, multiply, scene_multiply) = effects?;
        let bloom_enabled = bloom.is_some();
        let depth_normals = format.depth_normals;
        let capture_mask = format.capture_mask;
        let initial_fog = setup.fog.as_ref().filter(|_| !setup.fog_disabled);
        let initial = crate::environment::Selection {
            bloom: bloom_enabled,
            exposure: post.exposure.is_some(),
            grid: initial_fog
                .map(|_| setup.volumetric_fog && crate::fog::Fog::supports_grid(device, preset)),
            ao: screen_occlusion.then_some(crate::environment::Occlusion {
                normals: ssao_normals,
                horizon,
                sampling: ssao_settings.is_some(),
            }),
        };
        let mut renderer = Self {
            replaced: None,
            environment: crate::environment::Live::new(
                setup,
                quality,
                (preset, format.samples, format.depth),
                device,
                workers,
                initial,
                ssao_settings,
            ),
            manual_scale: None,
            // The first light that casts a shadow brings the atlas.
            local_depth: local_shadow_atlas(device, [1; 2], format.shadow),
            local_marks: [None; 12],
            clear_tile: None,
            reflections: setup
                .reflections
                .as_ref()
                .map(|r| crate::reflections::Pass::new(gpu, (preset, format.samples), r)),
            fog: initial_fog.map(|fog| {
                crate::fog::Fog::new(
                    PipelineCtx::with_cache(device, &collector, gpu.cache),
                    (preset, format.samples),
                    fog,
                    setup.volumetric_fog,
                    format.depth,
                )
            }),
            format,
            settings,
            draw_distance,
            draw_distance_chosen: setup.draw_distance.is_some(),
            shadow_parameters,
            contact_cap: contacts.map_or(0.0, |c| c.cap),
            shadow_offsets,
            lighting,
            inputs: setup.frame_inputs.clone(),
            clear: Color { r, g, b, a },
            worlds: setup.worlds.descs.clone(),
            next_world: setup.worlds.next as usize,
            world_revisions: setup.worlds.descs.keys().map(|&id| (id, 0)).collect(),
            warned_worlds: BTreeSet::new(),
            warned_short_palette: false,
            layouts,
            gi: [None, None],
            gi_warned: [false; 2],
            warned_instances: false,
            uniforms,
            bake_atlases: Vec::new(),
            frame_groups,
            palette,
            instances,
            world_instances,
            defaults,
            sky: None,
            main_sky: None,
            panoramas: Vec::new(),
            asset_upload_budget,
            texture_caps: TextureCaps::new(device),
            stock_programs: default_modules.len(),
            staged_models: if staged {
                setup.pack_pipelines.clone()
            } else {
                Vec::new()
            },
            startup_materials: if staged {
                pack_programs(&setup.pack_pipelines, &custom, default_modules.len(), |i| {
                    programs[i].variants
                })
                .into_iter()
                .flat_map(|i| &programs[i].pipelines)
                .map(|pipeline| pipeline.gpu.clone())
                .collect()
            } else {
                eager_materials
            },
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            live_textures,
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            live_shaders,
            on_demand,
            first_instance: device.adapter_info().backend != Backend::Gl,
            eager_jobs,
            compiles_aside: Compile::supported(device),
            deferred_materials: VecDeque::new(),
            compiling_material: None,
            deferred_generation: None,
            background_after: None,
            programs,
            pending_programs,
            fallback_programs,
            material_errors,
            custom,
            models: Models::new(models),
            model_copies: Default::default(),
            variants: setup.variants.clone(),
            variant_bindings: BTreeMap::new(),
            asset_unload_epoch: 0,
            failed_models: BTreeMap::new(),
            failed_uploads: Vec::new(),
            requested_reloads: BTreeMap::new(),
            reload_attempts: BTreeMap::new(),
            reload_requests: Vec::new(),
            uploads: Vec::new(),
            stream_deferred: VecDeque::new(),
            stream_decoded: 0,
            stream_uploaded: 0,
            stream_decode_budget: STREAM_DECODE_BUDGET,
            frame_stats: FrameStats::default(),
            palette_upload_bytes: 0,
            palette_epoch: 0,
            model_uploads: 0,
            model_upload_ms: 0.0,
            model_upload_bytes: 0,
            draw_upload_budget: None,
            half_model: None,
            restarted: Vec::new(),
            put_off: None,
            texture_uploads: Vec::new(),
            // Setup made these, not a frame.
            counted_pipelines: collector.in_frames(),
            point_lights: quality.map_or(preset.point_light_budget(), |q| {
                q.point_lights.min(MAX_POINT_LIGHTS)
            }),
            capture_classes: setup
                .capture_classes
                .iter()
                .map(|&(id, [r, g, b])| (id.0, [r, if setup.capture_vfx { 0 } else { g }, b]))
                .collect(),
            dynamic_jobs: Vec::with_capacity(1024),
            dynamic_order: Vec::new(),
            lod_history: LodHistory::default(),
            world_lod_history: Vec::new(),
            pose_spheres: Vec::with_capacity(256),
            occlusion: Default::default(),
            world_jobs: WorldJobs::default(),
            scatter: Vec::new(),
            scatter_ranges: Vec::new(),
            jobs: Vec::with_capacity(4096),
            selectors: Vec::with_capacity(16),
            world_runs: Vec::new(),
            picks: Vec::with_capacity(4096),
            job_orders: 0,
            nears_far_plane: false,
            instance_data: Vec::with_capacity(4096),
            draws: Vec::with_capacity(256),
            transparent: Vec::with_capacity(128),
            shadow,
            local,
            shadow_sampler,
            depth_copy,
            world_ui_depth_layout: WorldUiDepth::layout(device),
            camera_effects: setup.camera_effects,
            camera_pipelines: Default::default(),
            diffusion_pipelines: None,
            post,
            output,
            debug_present: None,
            shadow_debug: None,
            target_pass: None,
            bloom,
            ssao,
            ssao_settings,
            ao_previous: (Mat4::IDENTITY, Mat4::IDENTITY, 0),
            ssao_normals,
            multiply,
            scene_multiply,
            targets: None,
            explicit_timings: setup.profile_passes,
            timings: setup
                .profile_passes
                .then(|| {
                    Timings::new(
                        device,
                        bloom_enabled,
                        screen_occlusion,
                        depth_normals,
                        capture_mask,
                    )
                })
                .flatten(),
            warmup: None,
            pending_warmup: None,
            #[cfg(not(target_arch = "wasm32"))]
            variants_on_use: false,
            #[cfg(not(target_arch = "wasm32"))]
            debug_views: setup.warm_debug_views,
            warming: false,
            collector: collector.clone(),
        };
        if let Some(started) = warmup_started {
            #[cfg(not(target_arch = "wasm32"))]
            let (order, later) = renderer.split_warmup(warmup, &setup.warm_first);
            #[cfg(target_arch = "wasm32")]
            let order = (0..renderer.programs.len()).collect();
            renderer.pending_warmup = Some(PendingWarmup {
                order,
                prepared: 0,
                next: 0,
                draws: 0,
                started,
                #[cfg(not(target_arch = "wasm32"))]
                later,
            });
            if warmup == Warmup::Now {
                while renderer.warm_step(gpu, usize::MAX)?.is_some() {}
            }
        }
        Ok(renderer)
    }

    /// Whether [`prepare_step`](Self::prepare_step) leaves the debug views of game materials to
    /// their first use, and on a preset that draws no diffuse scattering that variant too. Off
    /// by default, so a shader error in one of them is found while loading and the material is
    /// replaced. When on, it is a warning at the first use. The shell turns it on in builds
    /// without debug assertions. It stays off for a game that called
    /// [`RenderSetup::warm_debug_views`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn leave_unused_variants(&mut self, on: bool) {
        self.variants_on_use = on && !self.debug_views;
    }

    /// Creates the pipelines of the next `programs` material programs the first scene of a
    /// [`Warmup::Batched`] renderer waits for (all of them unless [`RenderSetup::warm_first`]
    /// names some), with their preview-target variants, without drawing anything. Outside the
    /// browser several threads build them, and all are finished on return. Returns how many
    /// programs are prepared, or `None` when no warm-up is pending. Creating needs the GPU to
    /// answer each compile; drawing is what waits for a driver to finish the pipelines, so a
    /// browser prepares every program in short steps and then draws them all with
    /// [`warm_step`](Self::warm_step) in one submission it can wait for without blocking.
    pub fn prepare_step(&mut self, gpu: &GpuCx<'_>, programs: usize) -> Option<WarmupProgress> {
        amper_client_core::heap_scope!(Render);
        let pending = self.pending_warmup.as_mut()?;
        let total = pending.order.len();
        let end = pending.prepared.saturating_add(programs).min(total);
        let chosen: BTreeSet<usize> = pending.order[pending.prepared..end]
            .iter()
            .copied()
            .collect();
        pending.prepared = end;
        #[cfg(not(target_arch = "wasm32"))]
        self.build_pipelines(gpu, &chosen, true);
        self.resolve_programs(gpu, &chosen);
        // What is left on native: the stock program of a material that was just rejected.
        self.finish_pipelines(gpu, &chosen);
        Some(WarmupProgress { done: end, total })
    }

    /// Builds the pipelines these programs still lack.
    fn finish_pipelines(&self, gpu: &GpuCx<'_>, programs: &BTreeSet<usize>) {
        for &program in programs {
            for pipeline in &self.programs[program].pipelines {
                pipeline.gpu.get();
                pipeline.target(gpu.device, &self.format, &self.collector, gpu.cache);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.finish_debug_views(gpu, programs);
    }

    /// Builds the debug pipelines a game asked for. Those of its own materials are there: they
    /// were checked with the material.
    #[cfg(not(target_arch = "wasm32"))]
    fn finish_debug_views(&self, gpu: &GpuCx<'_>, programs: &BTreeSet<usize>) {
        if !self.debug_views {
            return;
        }
        let ctx = PipelineCtx::with_cache(gpu.device, &self.collector, gpu.cache);
        for &program in programs {
            for pipeline in &self.programs[program].pipelines {
                pipeline.debug(ctx, &self.format);
            }
        }
    }

    /// Draws the next `programs` material programs of a [`Warmup::Batched`] renderer once,
    /// with the built-in passes, in one submission. Returns the progress after this batch,
    /// or `None` once every program the first scene waits for has been drawn (the call that
    /// finishes the last program of all records [`pipeline_warmup`](Self::pipeline_warmup)). Once
    /// a frame was presented, it is an error if the GPU takes longer than 10 seconds and one more for each program. A
    /// caller waits for each submission before the next batch, so a software GPU compiles a bounded number at a time.
    pub fn warm_step(
        &mut self,
        gpu: &GpuCx<'_>,
        programs: usize,
    ) -> Result<Option<WarmupProgress>, Error> {
        self.warm_batch(gpu, programs, true)
    }

    /// Submits up to `programs` warm-up draws without waiting for the GPU.
    /// Returns true for every submission, including the last. Wait for queue
    /// completion before calling again. False means no work remains.
    ///
    /// # Errors
    /// Returns a rendering error if the batch could not be encoded.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn submit_warm_step(&mut self, gpu: &GpuCx<'_>, programs: usize) -> Result<bool, Error> {
        if self
            .pending_warmup
            .as_ref()
            .is_none_or(|pending| pending.next == pending.order.len())
        {
            return Ok(false);
        }
        self.warm_batch(gpu, programs, false)?;
        Ok(true)
    }

    fn warm_batch(
        &mut self,
        gpu: &GpuCx<'_>,
        programs: usize,
        wait: bool,
    ) -> Result<Option<WarmupProgress>, Error> {
        amper_client_core::heap_scope!(Render);
        let Some(pending) = &self.pending_warmup else {
            return Ok(None);
        };
        let total = pending.order.len();
        if pending.next == total {
            return Ok(None);
        }
        let done = pending.next.saturating_add(programs.max(1)).min(total);
        let chosen = pending.order[pending.next..done].to_vec();
        let programs: BTreeSet<usize> = chosen.iter().copied().collect();
        self.resolve_programs(gpu, &programs);
        #[cfg(not(target_arch = "wasm32"))]
        self.finish_debug_views(gpu, &programs);
        let draws = self.draw_warm_batch(gpu, self.output, &chosen, wait)?;
        let pending = self.pending_warmup.as_mut().expect("pending warmup");
        pending.next = done;
        pending.draws += draws;
        if done < total {
            return Ok(Some(WarmupProgress { done, total }));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if pending.later.len() > 0 {
            return Ok(None);
        }
        let pending = self.pending_warmup.take().expect("pending warmup");
        self.warmup = Some((pending.draws, pending.started.elapsed()));
        Ok(None)
    }

    /// How many steps of the start-up warm-up are left: in a browser the pipelines
    /// [`prepare_pack_pipelines`](Self::prepare_pack_pipelines) waits for, elsewhere the
    /// material programs the first scene of a [`Warmup::Batched`] renderer waits for.
    pub fn warmup_waiting(&self) -> usize {
        if cfg!(target_arch = "wasm32") {
            self.startup_materials.len()
        } else {
            self.pending_warmup
                .as_ref()
                .map_or(0, |pending| pending.order.len() - pending.next)
        }
    }

    /// Compile declared main-view pipelines while the page keeps drawing, or in bounded batches
    /// where the browser cannot. True when they are all ready. Each individual call can exceed budget.
    pub fn prepare_pack_pipelines(&mut self, limit: usize, budget: std::time::Duration) -> bool {
        if self.compiles_aside {
            self.startup_materials.retain(|pipeline| !pipeline.poll());
        } else if cfg!(target_arch = "wasm32") {
            // Start them all, then collect each as the driver finishes it. Without background
            // compiling, asking for one creates it, so the budget still applies.
            let started = Instant::now();
            self.startup_materials.retain(|pipeline| {
                started.elapsed() >= budget || !(pipeline.drawable() || pipeline.failed())
            });
        } else {
            prepare_batch(&mut self.startup_materials, limit, budget);
        }
        self.startup_materials.is_empty()
    }

    /// Builds up to `max_pipelines` main-view material pipelines after the first present, for
    /// models that are uploaded but not drawn yet. The driver compiles them one at a time while
    /// frames go on, with a pause after each, where it can. Elsewhere one pipeline can exceed
    /// the budget by itself. Preview and diagnostic variants are built on demand.
    pub fn prepare_background_pipelines(
        &mut self,
        max_pipelines: usize,
        budget: std::time::Duration,
    ) {
        if !self.on_demand || !self.collector.startup_stats().first_presented {
            return;
        }
        let started = Instant::now();
        if self.background_after.is_some_and(|after| started < after) {
            return;
        }
        let mut pause = std::time::Duration::ZERO;
        if let Some((pipeline, since)) = &self.compiling_material {
            let compiling = since.elapsed();
            if !pipeline.poll() && compiling < COMPILING_LIMIT {
                return;
            }
            // Compiling slows the browser's drawing too. Leave it alone for a while after each.
            pause = compiling * BACKGROUND_PAUSE;
            self.compiling_material = None;
        }
        if self.deferred_generation != Some(self.models.generation) {
            self.deferred_generation = Some(self.models.generation);
            let used: BTreeSet<usize> = self
                .models
                .values()
                .flat_map(|(_, model)| &model.meshes)
                .flat_map(|mesh| &mesh.primitives)
                .map(|part| part.program)
                .collect();
            self.deferred_materials = used
                .into_iter()
                .flat_map(|program| &self.programs[program].pipelines)
                .map(|pipeline| &pipeline.gpu)
                .filter(|gpu| !gpu.is_ready())
                .cloned()
                .collect();
        }
        if self.compiles_aside {
            // The browser's own threads compile these, so there is nothing to wait for.
            let mut compiling = 0;
            self.deferred_materials.retain(|pipeline| {
                if compiling == COMPILING_ASIDE {
                    return true;
                }
                let busy = !pipeline.poll();
                compiling += usize::from(busy);
                busy
            });
            return;
        }
        if pause.is_zero() {
            for _ in 0..max_pipelines {
                if started.elapsed() >= budget {
                    break;
                }
                let Some(pipeline) = self.deferred_materials.pop_front() else {
                    break;
                };
                if !pipeline.poll() {
                    self.compiling_material = Some((pipeline, started));
                    return;
                }
            }
            // Without background compiling, the driver made this thread wait instead.
            let spent = started.elapsed();
            if spent > budget * 4 {
                pause = spent * BACKGROUND_PAUSE;
            }
        }
        self.background_after = (!pause.is_zero()).then(|| Instant::now() + pause);
    }

    /// Override main-view resolution independently of the preset. Pass None to restore
    /// the normal frame and preset limits. The caller must respect device texture limits.
    pub fn set_main_view_scale(&mut self, scale: Option<f32>) {
        self.manual_scale = scale.filter(|v| (0.5..=2.0).contains(v));
    }

    fn view_scale(&self, frame: &FrameGpu<'_>) -> f32 {
        self.manual_scale.unwrap_or_else(|| {
            let preset = self.format.preset;
            // Mobile's limit is meant for one sample. A game that asked for four picks the size.
            let limit = if preset == Preset::Mobile && self.format.samples > 1 {
                1.0
            } else {
                preset.scale()
            };
            frame.render_scale.min(limit).clamp(0.5, 1.0)
        })
    }

    /// Number of distinct built-in/material pipelines drawn and elapsed warmup time.
    pub fn pipeline_warmup(&self) -> Option<(usize, std::time::Duration)> {
        self.warmup
    }

    /// Pipeline and shader module creations attributed to this renderer's collector.
    pub fn pipeline_counts(&self) -> crate::pipeline_stats::PipelineCounts {
        self.collector.counts()
    }

    /// This renderer's collector, shared with the UI, VFX and shell paths that create
    /// its pipelines.
    pub fn pipeline_collector(&self) -> &crate::pipeline_stats::PipelineCollector {
        &self.collector
    }

    fn warm_loaded_pipelines(
        &mut self,
        gpu: &GpuCx<'_>,
        output: TextureFormat,
        programs: std::ops::Range<usize>,
    ) -> Result<usize, Error> {
        self.draw_warm_batch(gpu, output, &programs.collect::<Vec<_>>(), true)
    }

    fn draw_warm_batch(
        &mut self,
        gpu: &GpuCx<'_>,
        output: TextureFormat,
        programs: &[usize],
        wait: bool,
    ) -> Result<usize, Error> {
        let output = target(
            gpu.device,
            "pipeline warmup",
            [64; 2],
            output,
            1,
            TextureUsages::empty(),
        );
        let dummy = warmup_triangle();
        let mut scene = crate::Scene::default();
        let mut poses = amper_client_core::PaletteArena::new(1, 1);
        poses.rig_mut(RigId(0)).expect("warmup pose");
        let mut available_ids = (0..=u32::MAX)
            .rev()
            .filter(|id| !self.models.contains_key(id));
        let ids: Vec<_> = available_ids.by_ref().take(programs.len()).collect();
        let uploads = AssetUploads::new(gpu, &self.asset_upload_budget);
        let generation = self.models.generation;
        for (&program, &id) in programs.iter().zip(&ids) {
            let model = GpuModel::upload(
                &uploads,
                &dummy,
                ModelStyle {
                    program: Some(program),
                    stylised: Some(Default::default()),
                    ..Default::default()
                },
                &self.programs,
                &self.defaults,
            )?;
            self.models.insert(id, u64::MAX, model);
            let look = crate::Look::default();
            scene.skinned_at(
                ModelId(id),
                crate::Lod::Lod0,
                RigId(0),
                glam::Affine3A::IDENTITY,
                &look,
                [[1.0; 4], [1.0, 0.0, 0.0, 0.0]],
            );
        }
        // Keep the baked light the scene in view has uploaded.
        scene.baked_gi = (self.uniforms.bake.as_ref()).and_then(std::sync::Weak::upgrade);
        let time = FrameTime::default();
        let mut encoder = amper_client_core::heap_scope!(
            Wgpu,
            gpu.device
                .create_command_encoder(&CommandEncoderDescriptor {
                    label: Some("pipeline warmup"),
                })
        );
        let (draws, target_draws) = self.during_warmup(|renderer| {
            let frame = FrameGpu {
                time,
                size: [if renderer.format.preset.reduced() {
                    75
                } else {
                    64
                }; 2],
                scene: &scene,
                palettes: &poses,
                view_projection: Mat4::IDENTITY,
                view: None,
                eye: None,
                render_scale: 1.0,
            };
            let draws = renderer.encode(
                gpu,
                &mut encoder,
                &output,
                &frame,
                &Assets::default(),
                SceneOverlays::default(),
            );
            scene.baked_gi = None;
            // Preview targets use their own opaque variants and post pipeline. Draw the same
            // scene into a small target in this submission so the first preview compiles nothing.
            let target_draws = draws.is_ok().then(|| {
                let mut preview = renderer.create_target(gpu, [64; 2])?;
                renderer.encode_target_view(
                    gpu,
                    &mut encoder,
                    &mut preview,
                    (
                        &TargetFrame {
                            view: TargetView {
                                view: Mat4::IDENTITY,
                                projection: Mat4::IDENTITY,
                                eye: Vec3::ZERO,
                                clear: Color::TRANSPARENT,
                                lighting: None,
                            },
                            time,
                            scene: &scene,
                            palettes: &poses,
                        },
                        &Assets::default(),
                    ),
                    true,
                    &mut FrameStats::default(),
                )
            });
            (draws, target_draws)
        });
        for id in ids {
            self.models.edit().remove(&id);
        }
        // The models are the ones they were, so what was resolved from them still holds.
        self.models.generation = generation;
        let draws = draws?;
        target_draws.transpose()?;
        // The warmup uses exactly two bloom levels, which exercise both pipelines once.
        let count = draws;
        let submission = amper_client_core::heap_scope!(Wgpu, gpu.queue.submit([encoder.finish()]));
        #[cfg(not(target_arch = "wasm32"))]
        if wait {
            self.collector
                .wait_for_warmup(gpu.device, submission, programs.len())?;
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (submission, wait);
        Ok(count)
    }

    /// Last camera's CPU occlusion buffer as width, height and grayscale pixels.
    pub fn occlusion_view(&self) -> (usize, usize, Vec<u8>) {
        self.occlusion.debug_view()
    }

    /// Last completed GI compute pass, when GPU timestamps are enabled.
    pub fn gi_update_ns(&self) -> Option<u32> {
        self.gi
            .iter()
            .flatten()
            .filter_map(crate::gi::Gi::last_update_ns)
            .reduce(u32::saturating_add)
    }

    /// The preset this renderer runs at. It is Medium on an adapter without storage
    /// buffers (WebGL2 and GL fallbacks) whatever was asked for.
    pub fn preset(&self) -> Preset {
        self.format.preset
    }

    /// The shadow settings in use: the game's for [`preset`](Self::preset), or the preset
    /// defaults, after the adapter clamp, the window quality and any captured reference.
    /// The renderer fits, fades and samples with exactly these.
    pub fn shadow_settings(&self) -> ShadowSettings {
        self.settings
    }

    /// The main-view distance past which instances are culled, or `None` to draw to the
    /// camera's far plane: the game's [`RenderSetup::draw_distance`] override, or the preset's.
    /// The preset's own does not apply to an orthographic camera.
    pub fn draw_distance(&self) -> Option<f32> {
        self.draw_distance
    }

    /// Replace a High preset LUT in place. A different edge requires a new setup.
    pub fn update_grade_lut(&self, queue: &Queue, lut: &crate::GradeLut) -> Result<(), Error> {
        self.post.update_lut(queue, lut)
    }

    /// Replaces the renderer’s frame overrides after checking the game uniform.
    /// # Errors
    /// Rejects byte counts exceeding the allocated size or not divisible by four, leaving previous
    /// inputs intact.
    pub fn set_frame_inputs(&mut self, inputs: FrameInputs) -> Result<(), Error> {
        amper_client_core::heap_scope!(Render);
        if inputs.game_uniform.len() > self.uniforms.game_size
            || !inputs.game_uniform.len().is_multiple_of(4)
        {
            return Err("invalid game uniform update size or alignment".into());
        }
        self.inputs = inputs;
        Ok(())
    }

    /// Applies the worlds a frame built or replaced. The runtime calls this before
    /// encoding, so a world a frame sets in its present hook draws that same frame. A caller
    /// driving a [`Renderer`] directly does the same before [`encode`](Self::encode).
    pub fn apply_worlds(&mut self, worlds: &mut StaticWorlds) {
        amper_client_core::heap_scope!(Render);
        if worlds.commands.is_empty() {
            return;
        }
        let commands = core::mem::take(&mut worlds.commands);
        for command in commands {
            let index = command.id().0 as usize;
            self.next_world = self.next_world.max(index + 1);
            match command {
                crate::WorldCommand::Build(_) | crate::WorldCommand::Replace(_) => {
                    if let Some(desc) = worlds.descs.get(&index) {
                        self.worlds.insert(index, desc.clone());
                        let revision = self.world_revisions.entry(index).or_default();
                        *revision = revision.wrapping_add(1);
                    }
                }
                crate::WorldCommand::Drop(_) => {
                    self.worlds.remove(&index);
                    self.world_revisions.remove(&index);
                }
            }
        }
    }

    /// Uploads models during loading. Asset revisions are also picked up at frame boundaries.
    /// Prepares a drawable model and queues a reload request if its pixels were released.
    /// Model ids and revisions are only meaningful for the same `Assets` store that produced them.
    pub fn prepare_model(
        &mut self,
        gpu: &GpuCx<'_>,
        assets: &Assets,
        id: ModelId,
    ) -> Result<bool, Error> {
        amper_client_core::heap_scope!(Render);
        let revision = assets.revision(id);
        if self.models.current(assets, id, revision).is_some() {
            return Ok(true);
        }
        let Some((revision, model)) = revision.zip(assets.model(id)) else {
            return Ok(false);
        };
        let half = self.half_model.as_ref();
        if half.is_some_and(|half| (half.id, half.revision) == (id, revision)) {
            // Somebody needs all of it now, so the rest goes at once.
            self.upload_in_steps(gpu, assets, id, usize::MAX);
            if self.models.current(assets, id, Some(revision)).is_some() {
                return Ok(true);
            }
        }
        if !assets.model_complete(id) || self.failed_models.get(&id.0) == Some(&revision) {
            return Ok(false);
        }
        if assets.pixels_released(id) {
            // Its streamed data waits for a turn. A second download would only bring it again.
            if self.stream_queued(id, revision) {
                return Ok(false);
            }
            // One request per released revision; a failure clears it so the model is retried.
            if self.requested_reloads.get(&id.0) == Some(&revision) {
                return Ok(false);
            }
            let attempts = self.reload_attempts.entry(id.0).or_insert((revision, 0));
            if attempts.0 != revision {
                *attempts = (revision, 0);
            }
            if attempts.1 >= MAX_RELOAD_ATTEMPTS {
                return Ok(false);
            }
            attempts.1 += 1;
            self.requested_reloads.insert(id.0, revision);
            self.reload_requests.push(id);
            return Ok(false);
        }
        let bytes = upload_bytes(model, self.texture_caps);
        let started = Instant::now();
        let model = GpuModel::upload(
            &AssetUploads::new(gpu, &self.asset_upload_budget),
            model,
            self.custom.get(&id.0).cloned().unwrap_or_default(),
            &self.programs,
            &self.defaults,
        );
        self.model_upload_ms += started.elapsed().as_secs_f64() * 1_000.0;
        self.model_upload_bytes += bytes;
        Ok(self.end_upload(id, revision, model))
    }

    /// Takes a finished upload in. False if it failed.
    fn end_upload(&mut self, id: ModelId, revision: u64, model: Result<GpuModel, Error>) -> bool {
        match model {
            Ok(model) => {
                self.failed_models.remove(&id.0);
                self.requested_reloads.remove(&id.0);
                self.reload_attempts.remove(&id.0);
                self.models.insert(id.0, revision, model);
                self.model_uploads += 1;
                self.uploads.push((id, revision));
                true
            }
            Err(error) => {
                log::warn!("model {} revision {revision}: {error}", id.0);
                self.failed_models.insert(id.0, revision);
                self.note_failed_upload(id, revision, error.to_string());
                self.models.edit().remove(&id.0);
                false
            }
        }
    }

    /// Keeps only the last failure of a model, for a host that never takes them.
    fn note_failed_upload(&mut self, id: ModelId, revision: u64, error: String) {
        self.failed_uploads.retain(|(other, ..)| *other != id);
        self.failed_uploads.push((id, revision, error));
    }

    /// Whether this model is uploaded over several frames: it is above the budget, or began so.
    /// One of up to 4 MiB, a single step, always goes whole. So does a new version of a model
    /// that is already drawn, which must not vanish, and a restarted model.
    fn goes_in_steps(&self, assets: &Assets, id: ModelId, budget: usize) -> bool {
        if self.models.contains_key(&id.0)
            || self.restarted.contains(&id)
            || assets.revision(id).as_ref() == self.failed_models.get(&id.0)
        {
            return false;
        }
        self.half_model.as_ref().is_some_and(|half| half.id == id)
            || !assets.pixels_released(id)
                && assets.model(id).is_some_and(|model| {
                    upload_bytes(model, self.texture_caps)
                        > budget.max(AssetUploads::MAX_STAGING_BYTES)
                })
    }

    /// Goes on with the upload over several frames until this frame uploaded about `budget`
    /// bytes. Begins that of `id` if there is none; an earlier one ends first. The meshes go
    /// last, in one piece. True once `id` needs no more steps: it is uploaded, it failed, or
    /// what was left of it is gone from memory and has to load again.
    fn upload_in_steps(
        &mut self,
        gpu: &GpuCx<'_>,
        assets: &Assets,
        id: ModelId,
        budget: usize,
    ) -> bool {
        let half = self.half_model.take().or_else(|| {
            Some(HalfModel {
                id,
                revision: assets.revision(id)?,
                upload: ModelUpload::new(assets.model(id)?),
                budget,
            })
        });
        let Some(mut half) = half else {
            return true;
        };
        half.budget = budget;
        let own = half.id == id;
        let current = assets.revision(half.id) == Some(half.revision);
        let Some(model) = assets.model(half.id).filter(|_| current) else {
            // Replaced or unloaded. The next call begins anew.
            return false;
        };
        let uploads = AssetUploads::new(gpu, &self.asset_upload_budget);
        let started = Instant::now();
        let ended = loop {
            if !half.upload.can_go_on(model) {
                return own;
            }
            let meshes = half.upload.has_textures(model).then(|| mesh_bytes(model));
            let spent = self.model_upload_bytes;
            if spent > 0 && (spent >= budget || meshes.is_some_and(|bytes| spent + bytes > budget))
            {
                self.half_model = Some(half);
                break None;
            }
            if let Some(bytes) = meshes {
                self.model_upload_bytes += bytes;
                let style = self.custom.get(&half.id.0).cloned().unwrap_or_default();
                let HalfModel {
                    id,
                    revision,
                    upload,
                    ..
                } = half;
                let model = upload.finish(&uploads, model, style, &self.programs, &self.defaults);
                break Some((id, revision, model));
            }
            match half.upload.step(&uploads, model) {
                Ok((bytes, done)) => {
                    self.model_upload_bytes += bytes;
                    if let Some(texture) = done {
                        let lit = crate::gi::reads(model, texture);
                        self.texture_uploads
                            .push((half.id, half.revision, texture, lit));
                    }
                }
                Err(error) => break Some((half.id, half.revision, Err(error))),
            }
        };
        self.model_upload_ms += started.elapsed().as_secs_f64() * 1_000.0;
        let Some((id, revision, model)) = ended else {
            return false;
        };
        self.end_upload(id, revision, model);
        own
    }

    /// Goes on with a half-uploaded model before anything else of this frame uploads. Otherwise
    /// small uploads in every frame could keep its meshes, which need room in one frame, and all
    /// models behind it waiting without end. It also ends the upload of a model that nothing
    /// asks for any more. Without one, a model that was put off has its turn, for the same reason.
    fn continue_half_model(&mut self, gpu: &GpuCx<'_>, assets: &Assets) {
        if let Some(half) = &self.half_model {
            let (id, budget) = (half.id, half.budget);
            let budget = self.draw_upload_budget.unwrap_or(budget);
            self.upload_in_steps(gpu, assets, id, budget);
        } else if let Some(id) = self.put_off.take()
            && let Err(error) = self.prepare_model(gpu, assets, id)
        {
            log::warn!("model {}: {error}", id.0);
        }
    }

    /// Uploads models from the front of `queue` that nothing has drawn yet, until about `budget`
    /// bytes were uploaded, counting those the last encode uploaded for its draws. A model above
    /// the budget goes over several calls: its textures in steps of up to 4 MiB, then its meshes
    /// in one piece. Another one without room goes first in the next encode. Models still loading
    /// stay queued. Uploaded, failed and unloaded ones leave.
    pub fn upload_ahead(
        &mut self,
        gpu: &GpuCx<'_>,
        assets: &Assets,
        queue: &mut std::collections::VecDeque<ModelId>,
        budget: usize,
    ) -> Result<(), Error> {
        self.discard_unloaded(assets);
        for _ in 0..queue.len() {
            let id = queue.pop_front().expect("counted above");
            let revision = assets.revision(id);
            if self.models.current(assets, id, revision).is_some()
                || assets.requested_revision(id).is_none()
                || revision.is_some_and(|revision| {
                    self.failed_models.get(&id.0) == Some(&revision)
                        || self.gave_up(assets, id, revision)
                })
                || (revision.is_none() && assets.error(id).is_some())
            {
                continue;
            }
            let Some(model) = assets.model(id).filter(|_| assets.model_complete(id)) else {
                queue.push_back(id);
                continue;
            };
            if self.goes_in_steps(assets, id, budget) {
                let ended = self.upload_in_steps(gpu, assets, id, budget);
                // Without a frame to go with, nothing else would free the waiting copies.
                gpu.queue.submit([]);
                if !ended {
                    queue.push_front(id);
                    break;
                }
            } else if self.over_upload_budget(model, budget) {
                self.put_off.get_or_insert(id);
                queue.push_front(id);
                break;
            }
            if !self.prepare_model(gpu, assets, id)? {
                // Its pixels were released and are loading again, or it just failed.
                queue.push_back(id);
            }
        }
        // A minimized window calls this again without encoding a frame.
        self.model_upload_bytes = 0;
        Ok(())
    }

    /// Limits the bytes of models that the main view's draws upload in one frame. A draw whose
    /// model no longer fits is left out until a later frame has room. A model above the limit and
    /// above 4 MiB uploads over several frames and is drawn once it is complete. Without a limit,
    /// the default, a frame uploads everything it draws. A model published again before all of it
    /// was uploaded goes at once too.
    ///
    /// Static worlds, render targets and new revisions of a model that is already drawn upload
    /// at once: a target can be drawn a single time, and a drawn model must not vanish. With a
    /// limit, the main view shows the models that arrive for a static world every 100 ms, and at
    /// once when none is missing any more.
    pub fn set_draw_upload_budget(&mut self, bytes: Option<usize>) {
        self.draw_upload_budget = bytes;
    }

    fn over_upload_budget(&self, model: &amper_assets::Model, budget: usize) -> bool {
        let spent = self.model_upload_bytes;
        spent > 0 && (spent >= budget || spent + upload_bytes(model, self.texture_caps) > budget)
    }

    /// Whether a draw of this model waits for a later frame to upload it. One that goes over
    /// several frames goes on here.
    fn upload_waits(&mut self, gpu: &GpuCx<'_>, assets: &Assets, id: ModelId) -> bool {
        let Some(budget) = self.draw_upload_budget.filter(|_| !self.warming) else {
            return false;
        };
        if self.models.contains_key(&id.0) || !assets.model_complete(id) {
            return false;
        }
        if self.goes_in_steps(assets, id, budget) {
            return !self.upload_in_steps(gpu, assets, id, budget);
        }
        // One that failed gets no turn: it would hold up those that can upload.
        let waits = !assets.pixels_released(id)
            && assets.revision(id).as_ref() != self.failed_models.get(&id.0)
            && assets
                .model(id)
                .is_some_and(|model| self.over_upload_budget(model, budget));
        if waits {
            self.put_off.get_or_insert(id);
        }
        waits
    }

    /// Updates material layers on every primitive of a resident model, ignoring unknown IDs.
    #[doc(hidden)]
    pub fn preview_layers(&mut self, queue: &Queue, id: ModelId, m: &amper_assets::Material) {
        if let Some((_, model)) = self.models.map.get_mut(&id.0) {
            for mesh in &mut model.meshes {
                for part in &mut mesh.primitives {
                    part.preview_layers(queue, m);
                }
            }
        }
    }

    /// Consumes streamed data at the asset boundary. An existing complete model
    /// stays visible while its replacement downloads.
    ///
    /// Events wait in order while a frame's upload or decode budget is spent; [`encode`](Self::encode)
    /// and [`encode_with_targets`](Self::encode_with_targets) pump the queue.
    pub fn asset_event(&mut self, gpu: &GpuCx<'_>, event: AssetEvent) -> Result<(), Error> {
        amper_client_core::heap_scope!(TextureStream);
        if !self.stream_deferred.is_empty() {
            self.stream_deferred.push_back(event);
            return Ok(());
        }
        if matches!(event, AssetEvent::MipReady { .. }) && self.stream_budget_spent() {
            self.stream_deferred.push_back(event);
            return Ok(());
        }
        self.apply_asset_event(gpu, event)
    }

    /// Whether the resident upload stays when the geometry of `revision` arrives.
    fn keeps_upload(&self, id: ModelId, revision: u64) -> bool {
        self.models
            .get(&id.0)
            .is_some_and(|(old, model)| *old >= revision || !model.is_streaming())
    }

    /// Whether an event that still waits in the queue begins the upload of this revision.
    /// Every frame drains the queue, so the answer turns false even if that upload fails.
    fn stream_queued(&self, id: ModelId, revision: u64) -> bool {
        !self.keeps_upload(id, revision)
            && self.stream_deferred.iter().any(|event| {
                matches!(event, AssetEvent::GeometryReady { id: queued, revision: of, .. }
                    if *queued == id && *of == revision)
            })
    }

    fn stream_budget_spent(&self) -> bool {
        self.stream_decoded >= self.stream_decode_budget
            || self.stream_uploaded >= STREAM_UPLOAD_BUDGET
    }

    fn apply_asset_event(&mut self, gpu: &GpuCx<'_>, event: AssetEvent) -> Result<(), Error> {
        amper_client_core::heap_scope!(TextureStream);
        match event {
            AssetEvent::GeometryReady {
                id,
                revision,
                model,
            } => {
                if self.keeps_upload(id, revision) {
                    return Ok(());
                }
                let model = GpuModel::begin_stream(
                    &AssetUploads::new(gpu, &self.asset_upload_budget),
                    &model,
                    self.custom.get(&id.0).cloned().unwrap_or_default(),
                    &self.programs,
                    &self.defaults,
                )
                .map_err(|error| format!("model {} geometry: {error}", id.0))?;
                self.models.insert(id.0, revision, model);
            }
            AssetEvent::MipReady {
                id,
                revision,
                texture,
                level,
                layout,
                mip,
                lease: _lease,
            } => {
                let Some((_, model)) = self
                    .models
                    .map
                    .get_mut(&id.0)
                    .filter(|(rev, _)| *rev == revision)
                else {
                    return Ok(());
                };
                match model.upload_mip(
                    &AssetUploads::new(gpu, &self.asset_upload_budget),
                    texture,
                    level,
                    layout,
                    mip,
                ) {
                    Ok(Some((uploaded, decoded))) => {
                        model.rebind(gpu, &self.programs, &self.defaults, Some(texture));
                        self.stream_uploaded += uploaded;
                        self.stream_decoded += decoded;
                    }
                    Ok(None) => (),
                    Err(error) => {
                        self.models.edit().remove(&id.0);
                        return Err(format!(
                            "model {} texture {texture} level {level}: {error}",
                            id.0
                        )
                        .into());
                    }
                }
            }
            AssetEvent::Ready { id, revision } => {
                // Warm before drawing the replacement. prepare_model can run mid-encode,
                // when a nested warm-up draw would overwrite the frame's shared inputs.
                if self
                    .models
                    .get(&id.0)
                    .is_some_and(|(old, _)| *old < revision)
                {
                    let programs =
                        model_programs(self.custom.get(&id.0), self.stock_programs, |i| {
                            self.programs[i].variants
                        });
                    if self.warmup.is_some() {
                        self.warm_loaded_pipelines(gpu, self.output, programs)?;
                    } else if self.staged_models.contains(&id) {
                        // Startup polling has finished by the time a pack is replaced.
                        for program in &self.programs[programs] {
                            for pipeline in &program.pipelines {
                                pipeline.gpu.get();
                            }
                        }
                    }
                }
                if let Some((_, model)) = self
                    .models
                    .map
                    .get_mut(&id.0)
                    .filter(|(rev, _)| *rev == revision)
                {
                    model.finish_stream();
                    self.requested_reloads.remove(&id.0);
                    self.reload_attempts.remove(&id.0);
                    self.uploads.push((id, revision));
                }
            }
            AssetEvent::Failed { id, .. } => {
                // A failed reload (including one already in flight) must not keep the model hidden.
                self.reload_failed(id);
                if let std::collections::btree_map::Entry::Occupied(entry) =
                    self.models.edit().entry(id.0)
                    && entry.get().1.is_streaming()
                {
                    entry.remove();
                }
            }
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            AssetEvent::FileChanged(path) => {
                self.shader_changed(&path);
                for (file, source, view) in &self.live_textures {
                    if file == &path {
                        crate::geometry::refresh_view(
                            &AssetUploads::new(gpu, &self.asset_upload_budget),
                            &source.decode()?,
                            view,
                        )?;
                    }
                }
            }
            // Asset watcher events exist only when amper_assets/dev is unified.
            #[allow(unreachable_patterns)]
            _ => (),
        }
        Ok(())
    }

    /// Builds the pipelines the pending programs in `chosen` are checked with side by side, and
    /// with `loaded` those of the other programs there too.
    #[cfg(not(target_arch = "wasm32"))]
    fn build_pipelines(&mut self, gpu: &GpuCx<'_>, chosen: &BTreeSet<usize>, loaded: bool) {
        let gpu = &GpuCx {
            collector: self.collector.clone(),
            device: gpu.device,
            queue: gpu.queue,
            cache: gpu.cache,
            token: gpu.token,
        };
        let mut pending: Vec<_> = self
            .pending_programs
            .iter_mut()
            .filter(|pending| chosen.contains(&pending.index))
            .collect();
        // A pending program's place still holds its stock program, which may never be drawn.
        let waiting: BTreeSet<usize> = pending.iter().map(|pending| pending.index).collect();
        let programs = &self.programs;
        let loaded: Vec<&Program> = chosen
            .iter()
            .filter(|index| loaded && !waiting.contains(index))
            .map(|&index| &programs[index])
            .collect();
        crate::geometry::prepare_programs(
            gpu,
            &self.format,
            &mut pending,
            &loaded,
            self.variants_on_use,
            crate::pipeline_stats::warmup_threads(gpu.device),
        );
    }

    fn resolve_programs(&mut self, gpu: &GpuCx<'_>, chosen: &BTreeSet<usize>) {
        if !self.pending_programs.is_empty() {
            #[cfg(not(target_arch = "wasm32"))]
            self.build_pipelines(gpu, chosen, false);
            use std::task::{Context, Poll, Waker};
            let gpu = &GpuCx {
                collector: self.collector.clone(),
                device: gpu.device,
                queue: gpu.queue,
                cache: gpu.cache,
                token: gpu.token,
            };
            let mut changed = BTreeSet::new();
            // The browser compiles variants after this check, so keep stock for one it rejects.
            let keep_stock = crate::compile::browser_webgpu(gpu.device);
            for mut pending in std::mem::take(&mut self.pending_programs) {
                if !chosen.contains(&pending.index) {
                    self.pending_programs.push(pending);
                    continue;
                }
                if self.eager_jobs && !pending.compiled() {
                    self.pending_programs.push(pending);
                    continue;
                }
                if !(self.eager_jobs && pending.failed()) {
                    pending.prepare(gpu, &self.format);
                }
                match pending
                    .check
                    .get_mut()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                {
                    Poll::Pending => self.pending_programs.push(pending),
                    Poll::Ready(Some(error)) => self.material_errors.report(
                        &pending.label,
                        format_args!(
                            "material {} ({:?}): {error}, keeping stock material",
                            pending.label, self.format.preset
                        ),
                    ),
                    Poll::Ready(None) if pending.failed() => self.material_errors.report(
                        &pending.label,
                        format_args!(
                            "material {} ({:?}): a shared shader or a pipeline was rejected, keeping stock material",
                            pending.label, self.format.preset
                        ),
                    ),
                    Poll::Ready(None) => {
                        pending.program.variants = self.programs[pending.index].variants;
                        pending.program.emissive = self.programs[pending.index].emissive;
                        std::mem::swap(&mut self.programs[pending.index], &mut pending.program);
                        if keep_stock {
                            self.fallback_programs.push((
                                pending.index,
                                pending.program,
                                pending.label,
                            ));
                        }
                        changed.insert(pending.index);
                    }
                }
            }
            self.rebind_models(gpu, &changed);
        }
    }

    /// Binds the materials of every model that draws with one of these programs again.
    fn rebind_models(&mut self, gpu: &GpuCx<'_>, programs: &BTreeSet<usize>) {
        let models: Vec<u32> = self
            .models
            .iter()
            .filter(|(_, (_, model))| {
                (model.meshes.iter().flat_map(|mesh| &mesh.primitives))
                    .any(|part| programs.contains(&part.program))
            })
            .map(|(&id, _)| id)
            .collect();
        if models.is_empty() {
            return;
        }
        self.variant_bindings
            .retain(|(id, _), _| models.binary_search(id).is_err());
        self.models.generation += 1;
        for id in &models {
            if let Some((_, model)) = self.models.map.get_mut(id) {
                model.world_generation = self.models.generation;
                model.rebind(gpu, &self.programs, &self.defaults, None);
            }
        }
    }

    /// Gives a material the device rejected on first use its stock program. Its draws were
    /// skipped in the frame that found out.
    fn replace_failed_programs(&mut self, gpu: &GpuCx<'_>) {
        let programs = &mut self.programs;
        let mut changed = BTreeSet::new();
        self.fallback_programs.retain_mut(|(index, stock, label)| {
            let program = &mut programs[*index];
            if !program.failed() {
                return true;
            }
            self.material_errors.report(
                label,
                format_args!(
                    "material {label} ({:?}): pipeline rejected on first use, using stock material",
                    self.format.preset
                ),
            );
            stock.variants = program.variants;
            stock.emissive = program.emissive;
            std::mem::swap(program, stock);
            changed.insert(*index);
            false
        });
        if !changed.is_empty() {
            self.rebind_models(gpu, &changed);
        }
    }

    fn resolve_materials(&mut self, gpu: &GpuCx<'_>) {
        // Behind a warm-up `prepare_later` and `finish_drawn` do this.
        let waits = cfg!(not(target_arch = "wasm32")) && self.pending_warmup.is_some();
        if !waits && !self.pending_programs.is_empty() {
            self.resolve_programs(gpu, &(0..self.programs.len()).collect());
        }
        self.replace_failed_programs(gpu);
    }

    /// Applies queued streamed events until the frame's upload or decode budget is spent.
    /// The next mip can cross the budget, which lets large authored mips make progress.
    fn pump_stream(&mut self, gpu: &GpuCx<'_>, assets: &Assets) {
        self.resolve_materials(gpu);
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        self.poll_shaders(gpu);
        while let Some(event) = self.stream_deferred.front() {
            // Generated geometry can replace a stream without an unload. Even at zero
            // decode budget, its old mips must let later geometry through.
            if let Some((id, revision)) = stream_revision(event)
                && assets
                    .revision(id)
                    .is_some_and(|current| current > revision)
            {
                self.stream_deferred.pop_front();
                continue;
            }
            if matches!(event, AssetEvent::MipReady { .. }) && self.stream_budget_spent() {
                break;
            }
            let event = self
                .stream_deferred
                .pop_front()
                .expect("the front event was just checked");
            if let Err(error) = self.apply_asset_event(gpu, event) {
                log::warn!("could not upload streamed asset: {error}");
            }
        }
    }

    /// Sets the CPU-decoded streamed texture bytes allowed per main-view submission.
    pub fn set_stream_decode_budget(&mut self, bytes: usize) {
        self.stream_decode_budget = bytes;
    }

    /// Number of streamed asset events waiting for a later frame.
    pub fn deferred_stream_events(&self) -> usize {
        self.stream_deferred.len()
    }

    /// Moves all asset uploads from a renderer built on the same device and setup.
    /// The revisions and texture views carry over, and materials bind to the new layouts.
    /// Both renderers must serve the same `Assets` store, because uploads key only by model id.
    pub fn take_models(&mut self, gpu: &GpuCx<'_>, previous: &mut Self) {
        // The same setup assigns custom programs the same indices in both renderers.
        for (id, (revision, mut model)) in
            previous.models.edit().extract_if(.., |id, (revision, _)| {
                *revision != u64::MAX || previous.model_copies.contains(id)
            })
        {
            let copy = previous.model_copies.contains(&id);
            let streaming = model.is_streaming();
            model.rebind(gpu, &self.programs, &self.defaults, None);
            self.models.insert(id, revision, model);
            // The rebuilt renderer holds this upload too; streaming models report their own Ready.
            if !streaming && !copy {
                self.uploads.push((ModelId(id), revision));
            }
        }
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        self.take_edits(previous);
        self.model_copies.append(&mut previous.model_copies);
        self.failed_models.append(&mut previous.failed_models);
        self.reload_requests.append(&mut previous.reload_requests);
        self.requested_reloads
            .append(&mut previous.requested_reloads);
        self.reload_attempts.append(&mut previous.reload_attempts);
        self.uploads.append(&mut previous.uploads);
        self.failed_uploads.append(&mut previous.failed_uploads);
        self.texture_uploads.append(&mut previous.texture_uploads);
        if self.half_model.is_none() {
            self.half_model = previous.half_model.take();
        }
        self.restarted.append(&mut previous.restarted);
        // Queued events keep their order; the revision filters drop any that are now stale.
        for event in previous.stream_deferred.drain(..).rev() {
            self.stream_deferred.push_front(event);
        }
    }

    /// Drops the main view's buffers and the shadow atlas of the local lights, for a system
    /// that is short of memory. Models, their textures and pipelines stay. The next encode
    /// makes the buffers again, and only effects that build up over frames, such as temporal
    /// anti-aliasing, start over. Records and submits nothing. Call it between frames.
    pub fn release_view_memory(&mut self, device: &Device) {
        let before = self.view_textures();
        self.targets = None;
        self.replace_view(before);
        if self.local_depth.texture().width() > 1 {
            let empty = local_shadow_atlas(device, [1; 2], self.format.shadow);
            let atlas = std::mem::replace(&mut self.local_depth, empty);
            self.replace(|| vec![atlas.texture().clone()]);
        }
    }

    fn discard_unloaded(&mut self, assets: &Assets) {
        self.restarted.retain(|&id| assets.revision(id).is_some());
        let replaced = |half: &mut HalfModel| assets.revision(half.id) != Some(half.revision);
        if let Some(half) = self.half_model.take_if(replaced)
            && assets.revision(half.id).is_some()
        {
            self.restarted.push(half.id);
        }
        let epoch = assets.unload_epoch();
        if self.asset_unload_epoch == epoch {
            return;
        }
        self.asset_unload_epoch = epoch;
        let unloaded = |id, revision| assets.revision_unloaded(ModelId(id), revision);
        self.models
            .edit()
            .retain(|&id, (revision, _)| !unloaded(id, *revision));
        self.variant_bindings.retain(|&(model, variant), bindings| {
            !unloaded(model, bindings.revisions.0)
                && self.variants[variant.index()]
                    .textures
                    .zip(bindings.revisions.1)
                    .is_none_or(|(id, revision)| !unloaded(id.0, revision))
        });
        self.failed_models
            .retain(|&id, revision| !unloaded(id, *revision));
        self.reload_attempts
            .retain(|&id, (revision, _)| !unloaded(id, *revision));
        self.requested_reloads
            .retain(|&id, revision| !unloaded(id, *revision));
        self.reload_requests
            .retain(|id| self.requested_reloads.contains_key(&id.0));
        self.stream_deferred.retain(|event| {
            stream_revision(event).is_none_or(|(id, revision)| !unloaded(id.0, revision))
        });
    }

    fn prepare_variant(
        &mut self,
        gpu: &GpuCx<'_>,
        assets: &Assets,
        model: ModelId,
        id: MaterialVariantId,
    ) -> Result<Option<MaterialVariantId>, Error> {
        let Some(variant) = self.variants.get(id.index()) else {
            return Ok(None);
        };
        let source_id = variant.textures;
        let (revision, base) = &self.models[&model.0];
        if base.is_streaming() {
            return Ok(None);
        }
        let revision = *revision;
        let source = if let Some(asset) = source_id {
            let Some(metadata) = assets.model(asset).filter(|model| model.meshes.is_empty()) else {
                return Ok(None);
            };
            if !assets.model_complete(asset) || !self.prepare_model(gpu, assets, asset)? {
                return Ok(None);
            }
            let (revision, data) = &self.models[&asset.0];
            if data.is_streaming() {
                return Ok(None);
            }
            Some((*revision, data, metadata))
        } else {
            None
        };
        let revisions = (revision, source.map(|(revision, _, _)| revision));
        let key = (model.0, id);
        if self
            .variant_bindings
            .get(&key)
            .is_none_or(|bindings| bindings.revisions != revisions)
        {
            let groups = self.models[&model.0].1.variant_bindings(
                gpu,
                &self.programs,
                &self.defaults,
                &self.variants[id.index()],
                source.map(|(_, data, metadata)| (data, metadata)),
            );
            self.variant_bindings
                .insert(key, VariantBindings { revisions, groups });
        }
        Ok(Some(id))
    }

    /// Whether the released pixels of this revision could not be loaded again, however often
    /// they were asked for.
    fn gave_up(&self, assets: &Assets, id: ModelId, revision: u64) -> bool {
        assets.pixels_released(id)
            && self.reload_attempts.get(&id.0) == Some(&(revision, MAX_RELOAD_ATTEMPTS))
            && !self.requested_reloads.contains_key(&id.0)
            && !self.stream_queued(id, revision)
    }

    /// Clears a reload request that failed so the released model is asked for again.
    /// After a few failures the model stays hidden instead of reloading forever.
    pub fn reload_failed(&mut self, id: ModelId) {
        let Some(revision) = self.requested_reloads.remove(&id.0) else {
            return;
        };
        if self
            .reload_attempts
            .get(&id.0)
            .is_some_and(|(_, attempts)| *attempts >= MAX_RELOAD_ATTEMPTS)
        {
            let error = format!(
                "released texture pixels could not be restored after {MAX_RELOAD_ATTEMPTS} attempts"
            );
            log::warn!("model {}: {error}", id.0);
            self.note_failed_upload(id, revision, error);
        }
    }

    /// Models that reached a finished upload or streamed in since the last call, with their revisions.
    /// Drained in place so the queue keeps its capacity between frames.
    pub fn take_uploads(&mut self) -> std::vec::Drain<'_, (ModelId, u64)> {
        self.uploads.drain(..)
    }

    /// Models whose upload failed since the last call, with their revisions and the reasons.
    /// Such a model is not drawn until it is published again.
    pub fn take_failed_uploads(&mut self) -> std::vec::Drain<'_, (ModelId, u64, String)> {
        self.failed_uploads.drain(..)
    }

    /// Textures, by model, revision and index, that an upload over several frames has completed
    /// since the last call. Their pixels can go before the rest of the model is uploaded:
    /// [`Assets::release_texture`]. Those that real-time lighting reads are left out while it is
    /// on, so they stay until the model is complete.
    pub fn take_texture_uploads(&mut self) -> impl Iterator<Item = (ModelId, u64, u32)> + '_ {
        let lighting = self.gi.iter().any(Option::is_some);
        self.texture_uploads
            .drain(..)
            .filter(move |&(.., lit)| !(lighting && lit))
            .map(|(id, revision, texture, _)| (id, revision, texture))
    }

    /// Released models this renderer could not upload, collected while preparing
    /// frames. The host answers each request with `Assets::reload_released`.
    pub fn take_reload_requests(&mut self) -> Vec<ModelId> {
        let mut requests = std::mem::take(&mut self.reload_requests);
        // A startup replay can finish the streamed upload after prewarm requested recovery.
        requests.retain(|id| self.requested_reloads.contains_key(&id.0));
        requests
    }

    /// Creates a target at the requested physical size using the renderer's preset.
    /// Its attachment is uninitialised until the first [`encode_target`](Self::encode_target).
    pub fn create_target(
        &mut self,
        gpu: &GpuCx<'_>,
        size: [u32; 2],
    ) -> Result<RenderTarget, Error> {
        amper_client_core::heap_scope!(Render);
        validate_target_size(gpu.device, size)?;
        let pass = self.target_pass.get_or_insert_with(|| {
            let shadow = target(
                gpu.device,
                "preview shadow placeholder",
                [1; 2],
                self.format.shadow,
                1,
                TextureUsages::TEXTURE_BINDING,
            );
            let samples = gpu.device.create_bind_group(&BindGroupDescriptor {
                label: Some("preview sample inputs"),
                layout: &self.layouts.samples,
                entries: &[
                    view_entry(3, &shadow),
                    view_entry(0, &shadow),
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Sampler(&self.shadow_sampler),
                    },
                ][usize::from(self.format.texture_palette)..],
            });
            TargetPass {
                shadow,
                samples,
                post: self
                    .post
                    .target_pipeline(gpu.device, &self.collector, gpu.cache),
            }
        });
        let uniforms = FrameUniforms::new(
            gpu.device,
            self.uniforms.game_size as u64,
            self.uniforms.grid.usages.clone(),
        );
        Ok(RenderTarget {
            owner: pass.shadow.clone(),
            attachments: PreviewAttachments::new(gpu.device, self, size),
            uniforms,
            groups: None,
            shared_epoch: None,
            sky: None,
            palette: None,
            world_jobs: WorldJobs::default(),
            world_instances: buffer(
                gpu.device,
                "preview world instances",
                size_of::<Instance>() as u64,
                BufferUsages::VERTEX,
            ),
            scatter: Vec::new(),
            instances: buffer(
                gpu.device,
                "preview instances",
                64 * size_of::<Instance>() as u64,
                BufferUsages::VERTEX,
            ),
        })
    }

    /// Replaces the attachments when the target's physical size changes.
    ///
    /// The new attachment becomes sampleable only after the next
    /// [`encode_target`](Self::encode_target); [`color`](RenderTarget::color) returns a
    /// different view from then on.
    pub fn resize_target(
        &mut self,
        gpu: &GpuCx<'_>,
        target: &mut RenderTarget,
        size: [u32; 2],
    ) -> Result<(), Error> {
        amper_client_core::heap_scope!(Render);
        self.target_pass(target)?;
        validate_target_size(gpu.device, size)?;
        if target.size() != size {
            self.rest_target(target);
            target.attachments = PreviewAttachments::new(gpu.device, self, size);
        }
        Ok(())
    }

    /// Encodes opaque and masked draws and grades the result for sampling.
    ///
    /// The call is self-contained: it uploads the palettes this view needs and can be
    /// submitted without the main view. Encode each target at most once per queue
    /// submission. Use [`encode_with_targets`](Self::encode_with_targets) to share one upload
    /// between several targets.
    pub fn encode_target(
        &mut self,
        gpu: &GpuCx<'_>,
        encoder: &mut CommandEncoder,
        target: &mut RenderTarget,
        frame: &TargetFrame<'_>,
        assets: &Assets,
    ) -> Result<usize, Error> {
        amper_client_core::heap_scope!(Render);
        self.model_uploads = 0;
        self.model_upload_bytes = 0;
        self.discard_unloaded(assets);
        self.resolve_materials(gpu);
        let mut stats = FrameStats::default();
        let result =
            self.encode_target_view(gpu, encoder, target, (frame, assets), false, &mut stats);
        self.finish_stats(stats);
        result
    }

    /// Encodes a shared-palette batch and the main view into one command stream.
    ///
    /// The targets and the main view all use `frame.palettes`, so the palette storage is
    /// sized and uploaded once. Independently encoded targets use [`encode_target`](Self::encode_target)
    /// and their own palette storage.
    ///
    /// The caller submits the encoder: later frames keep the lamp shadows it draws.
    ///
    /// A renderer encodes at most one main view per queue submission: calling this again
    /// before submitting overwrites shared GPU inputs such as frame uniforms and palettes.
    pub fn encode_with_targets<'a>(
        &mut self,
        gpu: &GpuCx<'_>,
        encoder: &mut CommandEncoder,
        main: MainView<'_>,
        targets: impl IntoIterator<Item = TargetBatchItem<'a>>,
    ) -> Result<usize, Error> {
        amper_client_core::heap_scope!(Render);
        self.model_uploads = 0;
        self.model_upload_bytes = 0;
        let mut stats = FrameStats::default();
        let prep = Instant::now();
        if !self.warming {
            self.discard_unloaded(main.assets);
            self.continue_half_model(gpu, main.assets);
            self.pump_stream(gpu, main.assets);
        }
        self.palette_upload_bytes = self.upload_shared_palette(gpu, main.frame.palettes);
        stats.record_cpu(FrameStage::Prep, prep.elapsed());
        let result: Result<usize, Error> = (|| {
            let mut draws = 0;
            for item in targets {
                draws += self.encode_target_view(
                    gpu,
                    encoder,
                    item.target,
                    (
                        &TargetFrame {
                            view: item.view,
                            time: main.frame.time,
                            scene: item.scene,
                            palettes: main.frame.palettes,
                        },
                        main.assets,
                    ),
                    true,
                    &mut stats,
                )?;
            }
            draws += self.encode_main(
                gpu,
                encoder,
                (main.output, main.frame, main.assets),
                main.overlays,
                &mut stats,
            )?;
            Ok(draws)
        })();
        self.keep_local_shadows(&result);
        self.finish_stats(stats);
        if !self.warming {
            self.stream_decoded = 0;
            self.stream_uploaded = 0;
        }
        result
    }

    fn encode_target_view(
        &mut self,
        gpu: &GpuCx<'_>,
        encoder: &mut CommandEncoder,
        target: &mut RenderTarget,
        (frame, assets): (&TargetFrame<'_>, &Assets),
        shared_palette: bool,
        stats: &mut FrameStats,
    ) -> Result<usize, Error> {
        let prep = Instant::now();
        self.target_pass(target)?;
        #[cfg(not(target_arch = "wasm32"))]
        self.finish_drawn(gpu, frame.scene);
        let view = &frame.view;
        let frame = FrameGpu {
            time: frame.time,
            size: target.size(),
            scene: frame.scene,
            palettes: frame.palettes,
            view_projection: view.projection * view.view,
            view: Some(view.view),
            eye: Some(view.eye),
            render_scale: 1.0,
        };
        let game = Self::game_uniform(&self.inputs, self.uniforms.game_size, frame.scene)?;
        let resized = target
            .uniforms
            .grid
            .upload_parameters(gpu, &frame.scene.graph_values)?;
        if target
            .uniforms
            .sync_bake(gpu, frame.scene, &mut self.bake_atlases)
            || resized
        {
            target.groups = None;
        }
        target.uniforms.set_game(game);
        let (mut uniform, _) = self.frame_uniform(&frame, frame.size, Some(view));
        if let Some(source) = &frame.scene.sky {
            let preset = self.preset();
            let (cube, sky) = target.sky.get_or_insert_with(|| {
                let cube = crate::sky::cube(gpu, preset);
                let pass = crate::sky::Pass::new(
                    gpu,
                    (preset, self.format.samples),
                    self.format.depth,
                    &cube,
                );
                (cube, pass)
            });
            sky.target = true;
            sky.update(
                gpu,
                cube,
                source,
                self.view_lighting(frame.scene, Some(view)).sun,
                frame.view_projection.inverse(),
                &mut self.panoramas,
            );
            let energy = frame.scene.environment.unwrap_or_default().ambient_energy;
            uniform.sh = sky.sh.map(|v| (v * energy).extend(0.).to_array());
            if self.defaults.sky_slot() && gpu.device.adapter_info().backend != Backend::Gl {
                if self.main_sky.is_none() {
                    let main = crate::sky::cube(gpu, preset);
                    if self.sky.is_some() {
                        // Save the last complete bake before the main view can queue a
                        // newer one. Queue writes precede copies in the frame encoder.
                        let mut save = gpu.device.create_command_encoder(&Default::default());
                        crate::sky::copy_cube(&mut save, self.defaults.sky(), &main);
                        gpu.queue.submit([save.finish()]);
                    }
                    self.main_sky = Some(main);
                }
                crate::sky::copy_cube(encoder, cube, self.defaults.sky());
                uniform.sh[0][3] = sky.lod;
            }
        }
        if frame
            .scene
            .environment
            .is_some_and(|effects| !effects.reflected_light)
        {
            uniform.sh[0][3] = -1.;
        }
        target.uniforms.grid.upload(
            gpu.queue,
            &frame.scene.decals,
            frame.view_projection,
            self.preset(),
            Vec3::from_slice(&uniform.eye),
        );
        target.uniforms.set_frame(0, &uniform);
        amper_client_core::heap_scope!(Wgpu, target.uniforms.upload(gpu.queue));

        if shared_palette {
            if target.shared_epoch != Some(self.palette_epoch) || target.groups.is_none() {
                target.groups = Some(frame_groups(
                    gpu.device,
                    &self.layouts,
                    &target.uniforms,
                    &self.palette,
                ));
                target.shared_epoch = Some(self.palette_epoch);
            }
        } else {
            // Standalone views own their palette so they never depend on the main view's
            // upload. Allocate it and its bind groups on first use.
            let palette = target
                .palette
                .get_or_insert_with(|| Palette::new(gpu.device, self.format.texture_palette, 256));
            // A bake or graph resize can drop the groups before this mode switch.
            let was_shared = target.shared_epoch.take().is_some();
            if target.groups.is_none() || was_shared {
                target.groups = Some(palette.bind(gpu.device, &self.layouts, &target.uniforms));
            }
            self.palette_upload_bytes = palette.upload_frame(
                gpu,
                &self.layouts,
                &target.uniforms,
                target.groups.as_mut().expect("target bind groups"),
                frame.palettes,
            );
        }
        // Keep persistent streams with their view. Restore the main cache even
        // when preparing a target fails.
        target.swap_streams(self);
        let prepared = self.prepare_instances(
            gpu,
            &frame,
            assets,
            Some(view),
            stats,
            frame.view_projection,
        );
        target.swap_streams(self);
        prepared?;
        self.cut_instances(gpu.device);
        stats.record_uploads(FrameUploads {
            uniform_bytes: target.uniforms.uploaded,
            instance_bytes: upload_instances(gpu, &mut target.instances, &self.instance_data),
        });
        stats.record_cpu(FrameStage::Prep, prep.elapsed());
        if target.attachments.work.is_none() {
            let work = PreviewWork::new(gpu.device, self, target.size());
            target.attachments.work = Some(work);
        }
        let pass = self.target_pass(target)?;
        let work = target.attachments.work.as_ref().expect("allocated above");
        let clear = view.clear;
        let alpha = clear.a.clamp(0.0, 1.0);
        let clear = Color {
            r: clear.r * alpha,
            g: clear.g * alpha,
            b: clear.b * alpha,
            a: 1.0 - alpha,
        };
        let groups = target.groups.as_ref().expect("target bind groups");
        let draws = {
            let desc = RenderPassDescriptor {
                label: Some("target opaque"),
                color_attachments: &[attachment(
                    work.msaa.as_ref().unwrap_or(&work.scene_color),
                    work.msaa.as_ref().map(|_| &work.scene_color),
                    LoadOp::Clear(clear),
                )],
                depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                    view: &work.depth,
                    depth_ops: Some(Operations {
                        load: LoadOp::Clear(1.0),
                        store: StoreOp::Discard,
                    }),
                    stencil_ops: self
                        .format
                        .depth
                        .has_stencil_aspect()
                        .then_some(Operations {
                            load: LoadOp::Clear(0),
                            store: StoreOp::Discard,
                        }),
                }),
                ..Default::default()
            };
            let mut render = stats.begin_pass(encoder, &desc, FrameStage::Opaque);
            let sky = target
                .sky
                .as_ref()
                .filter(|_| frame.scene.sky.is_some())
                .map(|(_, sky)| sky);
            let sky_last = self.sky_last();
            if !sky_last && let Some(sky) = sky {
                sky.draw(&mut render);
            }
            render.set_bind_group(0, &groups[0], &[]);
            render.set_bind_group(2, &pass.samples, &[]);
            let draws = self.draw_view(
                &mut render,
                MaterialPhase::Opaque,
                &target.instances,
                DrawView::Target(gpu.device, target),
                gpu.cache,
            );
            if sky_last && let Some(sky) = sky {
                sky.draw(&mut render);
            }
            draws
        };
        self.post
            .target_environment(gpu.queue, &work.post_params, frame.scene.environment);
        blit(
            encoder,
            "target post",
            &target.attachments.color,
            &pass.post,
            &work.post,
            None,
            (stats, FrameStage::Post),
        );
        Ok(draws + 1 + usize::from(frame.scene.sky.is_some()))
    }

    fn target_pass(&self, target: &RenderTarget) -> Result<&TargetPass, Error> {
        self.target_pass
            .as_ref()
            .filter(|pass| pass.shadow == target.owner)
            .ok_or_else(|| "render target belongs to another renderer".into())
    }

    /// Grows the shared palette when the frame publishes more joints than it can hold.
    /// Callers do this before recording, so bind groups never point at stale storage.
    fn prepare_shared_palette(&mut self, device: &Device, palettes: &PaletteArena) {
        if self.palette.ensure_capacity(device, palettes) {
            self.palette_epoch = self.palette_epoch.wrapping_add(1);
            self.frame_groups = self.palette.bind(device, &self.layouts, &self.uniforms);
        }
    }

    /// Uploads the frame's published palettes once; every view binds this copy read-only.
    fn upload_shared_palette(&mut self, gpu: &GpuCx<'_>, palettes: &PaletteArena) -> usize {
        self.prepare_shared_palette(gpu.device, palettes);
        self.palette.upload_ranges(gpu.queue, palettes)
    }

    // Keep synthetic draws out of the live view's temporal history and statistics,
    // including when encoding returns an error.
    fn during_warmup<T>(&mut self, encode: impl FnOnce(&mut Self) -> T) -> T {
        let targets = self.targets.take();
        let fog = self.fog.take();
        let gi = std::mem::take(&mut self.gi);
        let timings = self.timings.take();
        let ao_previous = self.ao_previous;
        let shadow_owners = self.local.owners;
        let stats = (
            self.frame_stats,
            self.counted_pipelines,
            self.model_upload_ms,
            self.model_uploads,
            self.model_upload_bytes,
            self.palette_upload_bytes,
        );
        self.warming = true;
        let result = encode(self);
        self.warming = false;
        self.targets = targets;
        self.fog = fog;
        self.gi = gi;
        self.timings = timings;
        self.ao_previous = ao_previous;
        self.local.owners = shadow_owners;
        // The synthetic scene may have drawn over the tiles.
        self.local_marks = [None; 12];
        (
            self.frame_stats,
            self.counted_pipelines,
            self.model_upload_ms,
            self.model_uploads,
            self.model_upload_bytes,
            self.palette_upload_bytes,
        ) = stats;
        result
    }

    /// Exercise a synthetic scene without metering it as a game frame.
    #[doc(hidden)]
    pub fn encode_warmup(
        &mut self,
        gpu: &GpuCx<'_>,
        encoder: &mut CommandEncoder,
        output: &TextureView,
        frame: &FrameGpu<'_>,
        overlays: SceneOverlays<'_>,
    ) -> Result<usize, Error> {
        self.during_warmup(|renderer| {
            renderer.encode(gpu, encoder, output, frame, &Assets::default(), overlays)
        })
    }

    /// Encodes the complete scene and final overlay.
    ///
    /// The caller submits the encoder: later frames keep the lamp shadows it draws.
    ///
    /// A renderer encodes at most one main view per queue submission: calling this again
    /// before submitting overwrites shared GPU inputs such as frame uniforms and palettes.
    pub fn encode(
        &mut self,
        gpu: &GpuCx<'_>,
        encoder: &mut CommandEncoder,
        output: &TextureView,
        frame: &FrameGpu<'_>,
        assets: &Assets,
        overlays: SceneOverlays<'_>,
    ) -> Result<usize, Error> {
        amper_client_core::heap_scope!(Render);
        self.model_uploads = 0;
        self.model_upload_bytes = 0;
        let mut stats = FrameStats::default();
        let prep = Instant::now();
        if !self.warming {
            self.discard_unloaded(assets);
            self.continue_half_model(gpu, assets);
            self.pump_stream(gpu, assets);
        }
        self.palette_upload_bytes = self.upload_shared_palette(gpu, frame.palettes);
        stats.record_cpu(FrameStage::Prep, prep.elapsed());
        let result = self.encode_main(gpu, encoder, (output, frame, assets), overlays, &mut stats);
        self.keep_local_shadows(&result);
        self.finish_stats(stats);
        if !self.warming {
            self.stream_decoded = 0;
            self.stream_uploaded = 0;
        }
        result
    }

    /// Whether the last main view had all its supported environment passes ready.
    /// Keep submitting frames while a newly requested pipeline compiles.
    /// A failed optional pass stays off until the selection changes.
    pub fn environment_ready(&self) -> bool {
        self.environment.ready
    }

    fn switch_environment(&mut self, gpu: &GpuCx<'_>, scene: &Scene, size: [u32; 2]) {
        let want =
            self.environment
                .select(scene, self.contact_cap > 0., self.settings.contact_length);
        let old = self.environment.active;
        if old == want && self.environment.idle() {
            return;
        }
        let device = gpu.device;
        let (next, passes) = self.environment.update(
            &GpuCx {
                device,
                queue: gpu.queue,
                collector: self.collector.clone(),
                cache: gpu.cache,
                token: gpu.token,
            },
            want,
        );
        if next == old {
            return;
        }
        let before = self.view_textures();
        self.environment.active = next;
        if next.ao != old.ao || next.grid != old.grid {
            self.reset_camera_history();
        }
        // On a resize Targets::new below will bind everything at the new size.
        let mut targets = self.targets.as_mut().filter(|t| t.size == size);
        if next.bloom != old.bloom {
            self.bloom = passes.bloom;
            if let Some(t) = &mut targets {
                t.bloom = self
                    .bloom
                    .as_ref()
                    .map(|b| b.targets(device, &t.color, size, false));
            }
        }
        if next.exposure != old.exposure {
            self.post.set_exposure(gpu.queue, passes.exposure);
            if let Some(t) = &mut targets {
                t.meter = self
                    .post
                    .exposure
                    .as_ref()
                    .map(|e| e.bind(device, &t.color));
            }
        }
        if (next.bloom != old.bloom || next.exposure != old.exposure)
            && let Some(t) = &mut targets
        {
            t.post = self
                .post
                .bind(device, &t.color, t.bloom.as_ref().map(|b| &b.result));
        }
        if next.grid != old.grid {
            self.fog = passes.fog;
            if let Some(t) = &mut targets {
                t.fog = self.fog.as_ref().map(|fog| {
                    fog.bind(
                        device,
                        size,
                        self.uniforms
                            .bind(self.uniforms.frame_offset(0), size_of::<Uniforms>()),
                        &t.scene_depth,
                        &self.shadow,
                        &self.shadow_sampler,
                    )
                });
            }
        }
        if next.ao != old.ao {
            self.ao_previous.2 = 0;
            let reuse = passes.ao.is_none();
            if let Some(mode) = next.ao {
                self.ssao_settings = mode.sampling.then_some(self.environment.sampling);
                self.ssao_normals = mode.normals;
                if let Some(ao) = passes.ao {
                    self.ssao = Some(ao);
                } else if let Some(ao) = &mut self.ssao {
                    ao.horizon = mode.horizon;
                }
            } else {
                self.ssao = None;
                self.ssao_settings = None;
            }
            if let Some(t) = targets {
                // Diffusion reads the opaque resolve when SSIL owns it.
                if let Some(diffusion) = &mut t.diffusion
                    && (t.ssao.as_ref().and_then(Ssao::resolve).is_some()
                        || next.ao.and_then(|m| m.horizon).is_some_and(|h| h.ssgi))
                {
                    diffusion.inputs = None;
                }
                t.ssao = self.ssao.as_ref().map(|ao| {
                    if reuse && let Some(previous) = t.ssao.take() {
                        if ao.horizon.is_none() {
                            return previous;
                        }
                        return ao.switch_bounce(
                            device,
                            previous,
                            &t.color,
                            self.uniforms.effects_binding(),
                        );
                    }
                    ao.targets(
                        device,
                        size,
                        &t.scene_depth,
                        &t.color,
                        self.format.shadow,
                        self.uniforms.effects_binding(),
                    )
                });
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(timings) = &mut self.timings {
            timings.active[7] = next.bloom;
            timings.active[8] = next.ao.is_some_and(|m| m.normals == SsaoNormals::Prepass);
            timings.active[9] = next.ao.is_some();
            timings.active[10] = next.ao.is_some();
        }
        self.replace_view(before);
    }

    fn encode_main(
        &mut self,
        gpu: &GpuCx<'_>,
        encoder: &mut CommandEncoder,
        (output, frame, assets): (&TextureView, &FrameGpu<'_>, &Assets),
        overlays: SceneOverlays<'_>,
        stats: &mut FrameStats,
    ) -> Result<usize, Error> {
        let prep = Instant::now();
        #[cfg(not(target_arch = "wasm32"))]
        self.finish_drawn(gpu, frame.scene);
        let resized = self
            .uniforms
            .grid
            .upload_parameters(gpu, &frame.scene.graph_values)?;
        if self
            .uniforms
            .sync_bake(gpu, frame.scene, &mut self.bake_atlases)
            || resized
        {
            self.frame_groups = self.palette.bind(gpu.device, &self.layouts, &self.uniforms);
        }
        let SceneOverlays { mut vfx, ui } = overlays;
        let debug = frame.scene.debug_view;
        let normal_frame = debug == DebugView::Off;
        let cascade = debug.cascade();
        let multiply = frame.scene.multiply;
        if normal_frame {
            self.multiply.validate(multiply)?;
        }
        let preset = self.format.preset;
        let scale = self.view_scale(frame);
        let size = frame
            .size
            .map(|edge| (edge as f32 * scale).round().max(1.0) as u32);
        if cascade.is_none() && !self.warming {
            self.switch_environment(gpu, frame.scene, size);
        }
        if cascade.is_none()
            && self
                .targets
                .as_ref()
                .is_none_or(|targets| targets.size != size)
        {
            if let Some(fog) = &mut self.fog {
                fog.reset();
            }
            let before = self.view_textures();
            self.targets = Some(Targets::new(gpu.device, self, size));
            self.replace_view(before);
            self.ao_previous.2 = 0;
        }

        self.local.update(
            frame.scene,
            if self.warming { 0 } else { self.point_lights },
            frame.view_projection,
        );
        self.allocate_local_shadows(gpu.device);
        if normal_frame
            && let Some(effects) = frame.scene.camera_effects
            && effects != self.camera_effects
        {
            self.set_camera_effects(effects);
        }
        if !self.warming && frame.scene.camera_cut {
            self.reset_camera_history();
        }
        let effects = self.camera_effects.effective();
        let active = normal_frame && !self.warming && effects != Default::default();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(timings) = &mut self.timings {
            timings.active[12] = active;
        }
        let stable_projection = frame.view_projection;
        let mut resolved = frame.with_camera(&self.inputs);
        if active && effects.taa && !velocity::GL {
            let targets = self.targets.as_ref().unwrap();
            let jitter = velocity::jitter(
                targets.lens.lock().unwrap().as_ref().map_or(0, |l| l.index),
                size,
            );
            resolved.view_projection = jitter * stable_projection;
        }
        let frame = &resolved;
        self.prepare_instances(gpu, frame, assets, None, stats, stable_projection)?;
        let sun = self.view_lighting(frame.scene, None).sun;
        let mut vfx_prep = std::time::Duration::ZERO;
        if normal_frame {
            let targets = self.targets.as_ref().expect("targets allocated above");
            if let Some(vfx) = vfx.as_deref_mut() {
                let start = Instant::now();
                let mut lights = [crate::PointLight {
                    position: Vec3::ZERO,
                    color: [0.; 3],
                    intensity: 0.,
                    radius: 1.,
                }; 32];
                let points = &mut lights[..self.point_lights.min(frame.scene.lights.len())];
                let mut cones = [([0.; 4], 0.); 32];
                for (i, &source) in self.local.selected.iter().take(points.len()).enumerate() {
                    points[i] = frame.scene.lights[source];
                    points[i].intensity *= self.local.strengths[i];
                    cones[i] = (frame.scene.cones[source], frame.scene.cone_widths[source]);
                }
                let uploads = vfx.prepare_scene_counted(
                    gpu,
                    frame,
                    &SceneGpu {
                        sun,
                        points,
                        cones: &cones[..points.len()],
                        preset,
                        samples: self.format.samples,
                        depth_format: self.format.depth,
                        scene_depth: &targets.scene_depth,
                        vfx_capture_depth: self.format.capture_vfx.then_some(self.format.shadow),
                        size,
                        view: frame.view,
                    },
                );
                vfx_prep = start.elapsed();
                stats.record_uploads(uploads);
                stats.record_cpu(FrameStage::Vfx, vfx_prep);
            }
            self.prepare_transparents(
                vfx.as_deref(),
                frame
                    .scene
                    .scene_multiply
                    .filter(|effect| effect.strength > 0.0)
                    .map(|effect| effect.queue),
            );
        }
        let vfx = vfx.as_deref();
        if !normal_frame || self.warming {
            self.ao_previous.2 = 0;
        }
        if let Some(source) = &frame.scene.sky {
            let cube = self.main_sky.as_ref().unwrap_or(self.defaults.sky());
            let sky = self.sky.get_or_insert_with(|| {
                crate::sky::Pass::new(gpu, (preset, self.format.samples), self.format.depth, cube)
            });
            sky.update(
                gpu,
                cube,
                source,
                sun,
                frame.view_projection.inverse(),
                &mut self.panoramas,
            );
            if let Some(cube) = &self.main_sky {
                crate::sky::copy_cube(encoder, cube, self.defaults.sky());
            }
        }
        self.cut_instances(gpu.device);
        let gi_view = self.write_uniforms(gpu.queue, frame, size, stats)?;
        stats.record_uploads(FrameUploads {
            uniform_bytes: self.uniforms.uploaded,
            instance_bytes: upload_instances(gpu, &mut self.instances, &self.instance_data),
        });
        let preset = self.preset();
        let gi_offset = (self.uniforms.frame_offset(0) + std::mem::offset_of!(Uniforms, gi)) as u64;
        if (preset == Preset::Mobile || cfg!(all(target_arch = "wasm32", feature = "webgl2")))
            && let Some(bake) = &frame.scene.gi_bake
        {
            bake.upload(gpu.queue, &self.uniforms.buffer, gi_offset);
        }
        // Scene input the grids cannot use is left out. It must not end the frame.
        let grids = crate::gi::grids(frame.scene);
        let solids = crate::gi::usable_solids(&frame.scene.gi_solids);
        let left_out = frame.scene.gi_solids.len() - solids.len();
        if grids[0].is_some() && left_out > 0 && !std::mem::replace(&mut self.gi_warned[1], true) {
            log::warn!(
                "{left_out} GI boxes are left out: expected up to {} finite ones with positive \
                 extents and linear albedo in 0..1",
                crate::gi::MAX_SOLIDS
            );
        }
        let mut primary_encoded = false;
        for (slot, settings) in grids.into_iter().enumerate() {
            if let Some((wanted, debug)) = settings.filter(|(v, _)| v.budget_us > 0) {
                let mut capture = frame.scene.gi_capture.as_ref().filter(|_| slot == 0);
                let mut far = slot == 1 && frame.scene.gi_secondary.is_none();
                if let Err(error) = wanted.validate() {
                    // The cached volume keeps its role in the lighting blend.
                    far = self.gi[slot].as_ref().is_some_and(|gi| gi.far);
                    if !std::mem::replace(&mut self.gi_warned[0], true) {
                        log::warn!("{error}, the last valid one stays: {wanted:?}");
                    }
                    // A bake of another region than the one asked for would mislead.
                    if let Some(request) = capture.take() {
                        let _ = request.set(Err(error));
                    }
                }
                let before = self.gi[slot].as_ref().map(|gi| gi.volume);
                let Some(volume) = crate::gi::usable_volume(wanted, before) else {
                    continue;
                };
                let high_gi = preset == Preset::High;
                if self.gi[slot].is_none() {
                    self.gi[slot] = crate::gi::Gi::new(gpu, preset, volume, &solids)?;
                }
                if let Some(gi) = &mut self.gi[slot] {
                    gi.secondary = slot == 1;
                    gi.far = far;
                    gi.volume = volume;
                    // Explicit bakes cover every slot even at the smallest live budget.
                    if capture.is_some() {
                        gi.volume.budget_us = u32::MAX;
                    }
                    gi.sky = frame.scene.gi_sky;
                    gi.rays = match frame.scene.gi_rays {
                        0 if high_gi => 64,
                        0 => 32,
                        r => r,
                    };
                    gi.set_solids(&solids)?;
                    gi.debug = debug;
                    gi.sync(frame.scene, assets, gi_view.eye, gpu.queue);
                    // Match the selected order of the cone and penumbra uniforms.
                    let count = self.point_lights.min(frame.scene.lights.len()).min(8);
                    let mut lights = [crate::PointLight {
                        position: Vec3::ZERO,
                        color: [0.; 3],
                        intensity: 0.,
                        radius: 1.,
                    }; 8];
                    for (i, light) in lights[..count].iter_mut().enumerate() {
                        *light = frame.scene.lights[self.local.selected[i]];
                        light.intensity *= self.local.strengths[i];
                    }
                    let encoded = gi.encode(
                        gpu.queue,
                        encoder,
                        &gi_view,
                        &lights[..count],
                        (&self.uniforms.buffer, gi_offset),
                        primary_encoded,
                    );
                    if slot == 0 {
                        primary_encoded = encoded;
                    }
                    if let Some(request) = capture {
                        gi.capture(gpu.device, encoder, request.clone());
                    }
                } else if let Some(request) = capture {
                    let _ = request.set(Err("Bake on a compute-capable preview".into()));
                }
            } else {
                if slot == 0
                    && let Some(request) = &frame.scene.gi_capture
                {
                    let _ = request.set(Err("Enable GI updates before baking".into()));
                }
                self.gi[slot] = None;
            }
        }
        stats.record_cpu(FrameStage::Prep, prep.elapsed().saturating_sub(vfx_prep));

        // Both debug paths return before the capture pass, but can reuse its targets.
        if let Some(mask) = self
            .targets
            .as_mut()
            .and_then(|targets| targets.mask.as_mut())
        {
            mask.valid = normal_frame;
        }
        let recording = amper_debug::active() && normal_frame && !self.warming;
        if !recording && !self.explicit_timings {
            self.timings = None;
        }
        if recording && self.timings.is_none() {
            self.timings = Timings::new(gpu.device, false, false, false, false);
        }
        // A pass timer covers a whole pass, so while passes are timed each step keeps its own.
        let separate = recording || self.explicit_timings;
        let outlined = self.draws.iter().any(|draw| {
            matches!(
                draw.phase,
                MaterialPhase::Outline | MaterialPhase::Silhouette
            )
        });
        if let Some(t) = &mut self.timings {
            // A debug view leaves the last times as they are.
            if normal_frame {
                *t.used.get_mut() = 0;
            }
            t.limit = match preset {
                Preset::Mobile => 2,
                Preset::Medium => 3,
                Preset::High => 4,
            };
            t.live = recording;
        }
        // CPU encoding and GPU execution measure different work. Record both when available.
        let labels = recording.then(|| self.pass_labels());
        let last = std::cell::Cell::new(None::<(usize, Instant)>);
        let mark = |next: Option<usize>| {
            if let Some(labels) = &labels
                && let Some((index, start)) = last.replace(next.map(|i| (i, Instant::now())))
            {
                amper_debug::pass(
                    amper_debug::frame_id(),
                    labels[index],
                    start.elapsed().as_secs_f64() * 1000.,
                    false,
                );
            }
        };
        let timing = |index| {
            mark(Some(index as usize));
            self.timings
                .as_ref()
                .filter(|_| normal_frame)
                .map(|timing| timing.pass(index))
        };
        let mut total_draws = 0;
        {
            let desc = RenderPassDescriptor {
                label: Some("shadow"),
                depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                    view: &self.shadow,
                    depth_ops: Some(Operations {
                        load: LoadOp::Clear(1.0),
                        store: StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: timing(0),
                ..Default::default()
            };
            let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Shadow);
            let tile = self.settings.tile();
            let cascades = if self.warming { 1 } else { self.settings.count };
            for i in 0..cascades {
                pass.set_viewport(
                    (i as u32 * tile) as f32,
                    0.0,
                    tile as f32,
                    tile as f32,
                    0.0,
                    1.0,
                );
                pass.set_scissor_rect(i as u32 * tile, 0, tile, tile);
                pass.set_bind_group(0, &self.frame_groups[i + 1], &[]);
                total_draws += self.draw_cascade(gpu.cache, &mut pass, i);
            }
        }
        let ctx = PipelineCtx::with_cache(gpu.device, &self.collector, gpu.cache);
        let marks = self.mark_local_shadows();
        let owned = self.local.owners.map(|owner| owner.is_some());
        let stale: [bool; 12] = std::array::from_fn(|i| {
            owned[i] && (marks[i].is_none() || marks[i] != self.local_marks[i])
        });
        if stale.contains(&true) {
            // Clearing the whole atlas costs least, so it is the way unless a tile stays.
            let keep = stale != owned;
            if keep && self.clear_tile.is_none() {
                self.clear_tile = Some(tile_clear(ctx, self.format.shadow));
            }
            let clear = self.clear_tile.as_ref().filter(|_| keep);
            let desc = RenderPassDescriptor {
                label: Some("local shadow atlas"),
                depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                    view: &self.local_depth,
                    depth_ops: Some(Operations {
                        load: if keep {
                            LoadOp::Load
                        } else {
                            LoadOp::Clear(1.)
                        },
                        store: StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            };
            let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Shadow);
            let tile = self.local.tile;
            let mut view = self.settings.count;
            for (i, (&owned, &stale)) in owned.iter().zip(&stale).enumerate() {
                if !owned {
                    continue;
                }
                if !stale {
                    view += 1;
                    continue;
                }
                let x = i as u32 % 4 * tile;
                let y = i as u32 / 4 * tile;
                pass.set_viewport(x as f32, y as f32, tile as f32, tile as f32, 0., 1.);
                pass.set_scissor_rect(x, y, tile, tile);
                if let Some(clear) = clear {
                    pass.set_pipeline(clear);
                    pass.draw(0..3, 0..1);
                    total_draws += 1;
                }
                pass.set_bind_group(0, &self.frame_groups[5 + i], &[]);
                total_draws += self.draw_cascade(gpu.cache, &mut pass, view);
                view += 1;
            }
            self.local_marks = marks;
        }
        if let Some(cascade) = cascade {
            let desc = RenderPassDescriptor {
                label: Some("shadow debug view"),
                color_attachments: &[attachment(output, None, LoadOp::Clear(Color::BLACK))],
                ..Default::default()
            };
            let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Post);
            if cascade < self.settings.count {
                let shadow_debug = self.shadow_debug.get_or_insert_with(|| {
                    ShadowDebug::new(ctx, self.output, &self.shadow, self.settings)
                });
                let [width, height] = frame.size.map(|edge| edge as f32);
                let edge = width.min(height);
                pass.set_viewport(
                    (width - edge) * 0.5,
                    (height - edge) * 0.5,
                    edge,
                    edge,
                    0.0,
                    1.0,
                );
                pass.set_pipeline(&shadow_debug.pipeline);
                pass.set_bind_group(0, &shadow_debug.cascades[cascade], &[]);
                pass.draw(0..3, 0..1);
                total_draws += 1;
            }
            return Ok(total_draws);
        }
        let clip_scene = |pass: &mut crate::pipeline_stats::FramePass<'_, '_>, size: [u32; 2]| {
            if frame.scene.viewport_clip.is_some() {
                let [x, y, width, height] = clip_rect(frame.scene.viewport_clip, size);
                pass.set_scissor_rect(x, y, width, height);
            }
        };
        // Reuse MSAA colour and depth before the opaque clear. Only the resolved
        // diffuse lighting and linear depth need to survive until presentation.
        let diffuse = normal_frame
            && self.format.preset.is_high()
            && !self.format.texture_palette
            && self.draws.iter().any(|draw| {
                if draw.phase != MaterialPhase::Opaque {
                    return false;
                }
                let (id, mesh, index, ..) = draw.key;
                let part = &self.models[&id].1.meshes[mesh].primitives[index];
                part.scatters()
            });
        let targets = self.targets.as_mut().expect("targets allocated above");
        if diffuse && targets.diffusion.is_none() {
            // Reflections, like the preset, stay as the renderer was built.
            let pipelines = self.diffusion_pipelines.get_or_insert_with(|| {
                let preserve_tags = self.reflections.as_ref().is_some_and(|r| r.samples_msaa());
                crate::post::DiffusionPipelines::new(ctx, preserve_tags)
            });
            targets.diffusion = Some(crate::post::Diffusion::new(ctx.device, size, pipelines));
        }
        if let Some(idle) = targets.diffusion.take_if(|sss| !sss.in_use(diffuse))
            && let Some(replaced) = &mut self.replaced
        {
            replaced.extend(idle.views().map(|view| view.texture().clone()));
        }
        if diffuse
            && let Some(sss) = &mut targets.diffusion
            && sss.inputs.is_none()
        {
            let color = targets
                .ssao
                .as_ref()
                .and_then(Ssao::resolve)
                .unwrap_or(&targets.color);
            sss.bind(
                gpu.device,
                color,
                targets.msaa.as_ref().unwrap_or(&targets.color),
                &targets.depth.texture().create_view(&TextureViewDescriptor {
                    aspect: TextureAspect::DepthOnly,
                    ..Default::default()
                }),
                self.uniforms
                    .bind(self.uniforms.frame_offset(0), size_of::<Uniforms>()),
            );
        }
        if !normal_frame && targets.debug.is_none() {
            let present = self
                .debug_present
                .get_or_insert_with(|| DebugPresent::new(ctx, self.output));
            targets.debug = Some(present.bind(gpu.device, &targets.color));
        }
        let targets = self.targets.as_ref().expect("targets allocated above");
        let diffusion = targets.diffusion.as_ref().filter(|_| diffuse);
        if let Some(sss) = diffusion {
            let desc = RenderPassDescriptor {
                label: Some("subsurface diffuse"),
                color_attachments: &[attachment(
                    targets.draw_color(),
                    Some(&sss.view),
                    LoadOp::Clear(Color::TRANSPARENT),
                )],
                depth_stencil_attachment: Some(targets.depth(true)),
                ..Default::default()
            };
            let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Opaque);
            clip_scene(&mut pass, size);
            pass.set_bind_group(0, &self.frame_groups[0], &[]);
            pass.set_bind_group(2, &targets.samples, &[]);
            total_draws += self.draw_view(
                &mut pass,
                MaterialPhase::Opaque,
                &self.instances,
                DrawView::Diffusion(gpu.device),
                gpu.cache,
            );
        }
        let ao = self
            .ssao
            .as_ref()
            .zip(targets.ssao.as_ref())
            .filter(|_| normal_frame || debug == DebugView::Ao);
        if let Some(prepass) = ao.and_then(|(_, targets)| targets.prepass.as_ref()) {
            let desc = RenderPassDescriptor {
                label: Some("depth normals"),
                color_attachments: &[attachment(
                    &prepass.normals,
                    None,
                    LoadOp::Clear(Color::BLACK),
                )],
                depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                    view: &prepass.depth,
                    depth_ops: Some(Operations {
                        load: LoadOp::Clear(1.0),
                        store: StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: timing(8),
                ..Default::default()
            };
            let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Opaque);
            clip_scene(&mut pass, size);
            pass.set_bind_group(0, &self.frame_groups[0], &[]);
            total_draws += self.draw(gpu.cache, &mut pass, MaterialPhase::DepthNormals);
        }
        let bloom = self.bloom.as_ref().zip(targets.bloom.as_ref());
        // Bloom reads the picture without the last jobs.
        let split = self
            .post
            .highlights
            .overlay_queue
            .filter(|_| bloom.is_some())
            .map_or(self.transparent.len(), |queue| {
                self.transparent.partition_point(|job| job.queue < queue)
            });
        let (early, late) = self.transparent.split_at(split);
        let mut snapshot = vfx
            .filter(|_| normal_frame)
            .and_then(|contributor| contributor.opaque_snapshot());
        let foggy = !self.warming
            && !self.environment.skip_fog(frame.scene)
            && self.fog.is_some()
            && targets.fog.is_some();
        // The copy costs a pass, and it keeps outlines and transparent parts out of the opaque one.
        // A debug view has no jobs of its own: the list is that of an older frame's draws.
        let depth_read = normal_frame
            && (self.warming
                || foggy
                || ao.is_some()
                || self.reflections.is_some()
                || active
                || targets.mask.is_some()
                || vfx.is_some_and(|contributor| contributor.reads_scene_depth())
                || ui.is_some_and(|contributor| contributor.reads_scene_depth())
                || self
                    .transparent
                    .iter()
                    .any(|job| self.reads_scene_depth(job)));
        // With nothing in between, the opaque pass draws the scene to its end and resolves it.
        let finished = !separate
            && normal_frame
            && ao.is_none()
            && diffusion.is_none()
            && self.reflections.is_none()
            && snapshot.is_none()
            && !foggy
            && (!depth_read || (!outlined && early.is_empty()));
        let encoded = finished && !depth_read;
        if encoded && let Some(contributor) = vfx {
            contributor.before_transparents(encoder);
        }
        {
            let mut color = attachment(
                targets.draw_color(),
                targets
                    .msaa
                    .as_ref()
                    .and_then(|_| ao.and_then(|(_, t)| Ssao::resolve(t)))
                    .or_else(|| diffusion.map(|_| &targets.color))
                    .or_else(|| targets.resolve().filter(|_| finished)),
                LoadOp::Clear(if normal_frame {
                    frame.scene.clear_override.unwrap_or(self.clear)
                } else {
                    Color::BLACK
                }),
            );
            let mut depth = targets.depth(true);
            if finished && late.is_empty() {
                if targets.msaa.is_some()
                    && let Some(color) = &mut color
                {
                    color.ops.store = StoreOp::Discard;
                }
                // Dropping only one of the two costs a pass that clears it again.
                if !depth_read {
                    if let Some(ops) = &mut depth.depth_ops {
                        ops.store = StoreOp::Discard;
                    }
                    if let Some(ops) = &mut depth.stencil_ops {
                        ops.store = StoreOp::Discard;
                    }
                }
            }
            let desc = RenderPassDescriptor {
                label: Some("opaque"),
                color_attachments: &[color],
                depth_stencil_attachment: Some(depth),
                timestamp_writes: timing(1),
                ..Default::default()
            };
            let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Opaque);
            clip_scene(&mut pass, size);
            let sky = self.sky.as_ref().filter(|_| {
                normal_frame && frame.scene.sky.is_some() && !frame.scene.sky_reflections_only
            });
            total_draws += usize::from(sky.is_some());
            let sky_last = self.sky_last();
            if !sky_last && let Some(sky) = sky {
                sky.draw(&mut pass);
            }
            pass.set_bind_group(0, &self.frame_groups[0], &[]);
            pass.set_bind_group(2, &targets.samples, &[]);
            total_draws += self.draw_view(
                &mut pass,
                MaterialPhase::Opaque,
                &self.instances,
                if normal_frame {
                    DrawView::Main
                } else {
                    DrawView::Debug(gpu.device)
                },
                gpu.cache,
            );
            if sky_last && let Some(sky) = sky {
                sky.draw(&mut pass);
            }
            if finished && outlined {
                total_draws += self.draw_outlines(&mut pass, targets, gpu.cache);
            }
            if finished {
                total_draws += self.draw_transparents(early, &mut pass, targets, vfx, gpu.cache);
            }
        }
        if let Some(sss) = diffusion {
            let [bind, vertical_bind] = sss.inputs.as_ref().expect("diffusion inputs");
            {
                let desc = RenderPassDescriptor {
                    label: Some("horizontal scattering"),
                    color_attachments: &[attachment(
                        &sss.temp,
                        None,
                        LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    )],
                    ..Default::default()
                };
                let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Opaque);
                clip_scene(&mut pass, size);
                pass.set_pipeline(&sss.pipelines.horizontal);
                pass.set_bind_group(0, bind, &[]);
                pass.draw(0..3, 0..1);
                total_draws += 1;
            }
            let desc = RenderPassDescriptor {
                label: Some("diffuse scattering"),
                color_attachments: &[attachment(targets.draw_color(), None, LoadOp::Load)],
                ..Default::default()
            };
            let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Opaque);
            clip_scene(&mut pass, size);
            pass.set_pipeline(&sss.pipelines.vertical);
            pass.set_bind_group(0, vertical_bind, &[]);
            pass.draw(0..3, 0..1);
            total_draws += 1;
        }
        if (normal_frame && depth_read) || ao.is_some() {
            blit(
                encoder,
                "scene depth copy",
                &targets.scene_depth,
                &self.depth_copy.pipeline,
                &targets.depth_copy,
                timing(2),
                (stats, FrameStage::Opaque),
            );
            total_draws += 1;
            if normal_frame
                && let Some((r, inputs)) =
                    self.reflections.as_ref().zip(targets.reflections.as_ref())
            {
                let lit = (frame.scene.environment).is_none_or(|effects| effects.reflected_light);
                total_draws += r.draw(encoder, inputs, targets.draw_color(), lit, stats);
            }
            if let Some((ssao, ao_targets)) = ao {
                ssao.estimate(encoder, ao_targets, targets.draw_color(), timing(9), stats);
                if normal_frame && !self.warming && ssao.horizon.is_some() {
                    self.ao_previous = (
                        frame.view_projection,
                        frame.view_projection.inverse(),
                        self.ao_previous.2.wrapping_add(1),
                    );
                }
                total_draws += ssao.draws();
            }
        }
        if !normal_frame {
            if let Some((ssao, ao_targets)) = ao {
                let desc = RenderPassDescriptor {
                    label: Some("debug view occlusion"),
                    color_attachments: &[attachment(targets.draw_color(), None, LoadOp::Load)],
                    depth_stencil_attachment: Some(targets.unread_depth()),
                    ..Default::default()
                };
                let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Post);
                ssao.draw(&mut pass, ao_targets);
            }
            if let Some(resolve) = targets.resolve() {
                stats.begin_pass(
                    encoder,
                    &RenderPassDescriptor {
                        label: Some("debug view resolve"),
                        color_attachments: &[attachment(
                            targets.draw_color(),
                            Some(resolve),
                            LoadOp::Load,
                        )],
                        ..Default::default()
                    },
                    FrameStage::Post,
                );
            }
            blit(
                encoder,
                "debug view present",
                output,
                &self
                    .debug_present
                    .as_ref()
                    .expect("debug pipeline prepared")
                    .pipeline,
                targets.debug.as_ref().expect("debug inputs prepared"),
                None,
                (stats, FrameStage::Post),
            );
            return Ok(total_draws + 1);
        }
        if foggy && let Some((fog, inputs)) = self.fog.as_mut().zip(targets.fog.as_ref()) {
            let hazy = frame.scene.sky.is_some() && !frame.scene.sky_reflections_only;
            let previous = self
                .environment
                .fog_override(frame.scene)
                .or_else(|| hazy.then(|| fog.medium()))
                .map(|(density, ambient)| {
                    if hazy && let Some(sky) = &self.sky {
                        let air = 0.003;
                        let color = (Vec3::from(ambient) * density + sky.sh[0] * air)
                            / (density + air).max(1e-6);
                        fog.swap_medium((density + air, color.to_array()))
                    } else {
                        fog.swap_medium((density, ambient))
                    }
                });
            fog.prepare(gpu.queue, encoder, inputs, frame.view_projection);
            if let Some(medium) = previous {
                fog.swap_medium(medium);
            }
        }
        // What is drawn over the opaque picture shares a pass. Transparent parts need their own
        // when something copies the picture without them.
        let steps =
            [ao.is_some(), outlined, foggy, !early.is_empty()].map(|step| step && !finished);
        let ends: &[usize] = if separate {
            &[1, 2, 3, 4]
        } else if snapshot.is_some() {
            &[3, 4]
        } else {
            &[4]
        };
        let mut start = 0;
        for &end in ends {
            let covers = |step: usize| (start..end).contains(&step) && steps[step];
            let [occlusion, outlines, fog, jobs] = [0, 1, 2, 3].map(covers);
            start = end;
            let last = end == steps.len();
            if last {
                if let Some(snapshot) = snapshot.take() {
                    if let Some(msaa) = targets.msaa.as_ref() {
                        let desc = RenderPassDescriptor {
                            label: Some("resolve opaque colour for refraction"),
                            color_attachments: &[attachment(msaa, Some(snapshot), LoadOp::Load)],
                            timestamp_writes: timing(14),
                            ..Default::default()
                        };
                        drop(stats.begin_pass(encoder, &desc, FrameStage::Opaque));
                    } else {
                        encoder.copy_texture_to_texture(
                            targets.color.texture().as_image_copy(),
                            snapshot.texture().as_image_copy(),
                            Extent3d {
                                width: size[0],
                                height: size[1],
                                depth_or_array_layers: 1,
                            },
                        );
                    }
                }
                if !encoded && let Some(contributor) = vfx {
                    contributor.before_transparents(encoder);
                }
            }
            let drawn = occlusion || outlines || fog || jobs;
            // Without anything to draw a pass is there only to resolve the samples.
            if !drawn && (!last || finished || targets.msaa.is_none()) {
                continue;
            }
            let resolve = if last {
                targets.resolve()
            } else if end == 3 && targets.msaa.is_some() {
                snapshot.take()
            } else {
                None
            };
            let mut color = attachment(targets.draw_color(), resolve, LoadOp::Load);
            let mut depth = if outlines || jobs {
                targets.depth(false)
            } else {
                targets.unread_depth()
            };
            // Later passes read the resolved colour and the encoded depth, so the last use of
            // the attachments themselves need not write them back to memory.
            if last && late.is_empty() {
                targets.drop_samples(&mut color, &mut depth);
            }
            let (stage, slot) = match [occlusion, outlines, fog] {
                [true, ..] => (FrameStage::Post, 10),
                [_, true, _] => (FrameStage::Opaque, 3),
                [_, _, true] => (FrameStage::Post, 13),
                _ => (FrameStage::Transparent, 4),
            };
            let desc = RenderPassDescriptor {
                label: Some(match (separate, stage) {
                    (false, _) => "effects, transparents and resolve",
                    (_, FrameStage::Transparent) => "transparents and resolve",
                    (_, FrameStage::Opaque) => "outline and silhouette",
                    _ if occlusion => "occlusion",
                    _ => "fog",
                }),
                color_attachments: &[color],
                depth_stencil_attachment: drawn.then_some(depth),
                timestamp_writes: timing(slot),
                ..Default::default()
            };
            let mut pass = stats.begin_pass(encoder, &desc, stage);
            // Occlusion and fog cover the whole target, the scene keeps to its viewport.
            let whole = |pass: &mut crate::pipeline_stats::FramePass<'_, '_>| {
                if frame.scene.viewport_clip.is_some() {
                    pass.set_scissor_rect(0, 0, size[0], size[1]);
                }
            };
            if occlusion && let Some((ssao, ao_targets)) = ao {
                ssao.draw(&mut pass, ao_targets);
            }
            if outlines {
                pass.stage(FrameStage::Opaque);
                clip_scene(&mut pass, size);
                total_draws += self.draw_outlines(&mut pass, targets, gpu.cache);
                whole(&mut pass);
            }
            if fog && let Some((fog, inputs)) = self.fog.as_ref().zip(targets.fog.as_ref()) {
                pass.stage(FrameStage::Post);
                fog.draw(&mut pass, inputs);
                total_draws += 1;
            }
            if jobs {
                clip_scene(&mut pass, size);
                total_draws += self.draw_transparents(early, &mut pass, targets, vfx, gpu.cache);
            }
        }
        if let Some((filter, inputs)) = bloom {
            total_draws += filter.encode(encoder, inputs, timing(7), stats);
        }
        if !late.is_empty() {
            let mut color = attachment(targets.draw_color(), targets.resolve(), LoadOp::Load);
            let mut depth = targets.depth(false);
            targets.drop_samples(&mut color, &mut depth);
            let desc = RenderPassDescriptor {
                label: Some("transparents after bloom"),
                color_attachments: &[color],
                depth_stencil_attachment: Some(depth),
                // Timed as the transparent pass if no pass before bloom was.
                timestamp_writes: (early.is_empty() && targets.msaa.is_none())
                    .then(|| timing(4))
                    .flatten(),
                ..Default::default()
            };
            let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Transparent);
            clip_scene(&mut pass, size);
            total_draws += self.draw_transparents(late, &mut pass, targets, vfx, gpu.cache);
        }
        self.post.area(gpu.queue, frame.scene.arena_ev);
        // Only the visible part of the scene counts. An empty clip keeps the last reading.
        let area = clip_rect(frame.scene.viewport_clip, targets.size);
        if !self.warming
            && area[2] > 0
            && area[3] > 0
            && let Some((meter, inputs)) = self.post.exposure.as_mut().zip(targets.meter.as_ref())
        {
            total_draws += meter.encode(encoder, gpu.queue, (inputs, area), frame.time.now, stats);
        }
        let mut lens = targets.lens.lock().unwrap();
        let camera_post = if active {
            if lens.as_ref().is_none_or(|l| l.output != frame.size) {
                let next = velocity::Lens::new(self, gpu, targets, frame.size, effects);
                if let (Some(old), Some(replaced)) = (lens.replace(next), &mut self.replaced) {
                    replaced.extend(old.textures());
                }
            }
            let (group, draws, poses) = lens
                .as_mut()
                .unwrap()
                .encode(self, gpu, encoder, targets, frame, stats);
            if let (Some(old), Some(replaced)) = (poses, &mut self.replaced) {
                replaced.push(old);
            }
            total_draws += draws;
            Some(group)
        } else {
            None
        };
        self.post.environment(
            gpu.queue,
            frame.scene.environment,
            self.environment.bloom_pending,
        );
        self.post.update_grain(gpu.queue, frame.time.now);
        let post_group = camera_post.as_ref().unwrap_or(&targets.post);
        // The picture and the overlays share a pass: a phone's GPU would otherwise write the
        // whole window to memory in between and read it back.
        let post_time = timing(5);
        if separate {
            blit(
                encoder,
                "post",
                output,
                &self.post.pipeline,
                post_group,
                post_time,
                (stats, FrameStage::Post),
            );
        }
        {
            let desc = RenderPassDescriptor {
                label: Some(if separate {
                    "overlays"
                } else {
                    "post and overlays"
                }),
                color_attachments: &[attachment(
                    output,
                    None,
                    if separate {
                        LoadOp::Load
                    } else {
                        LoadOp::Clear(Color::BLACK)
                    },
                )],
                timestamp_writes: separate.then(|| timing(6)).flatten(),
                ..Default::default()
            };
            let stage = if separate {
                FrameStage::Vfx
            } else {
                FrameStage::Post
            };
            let mut pass = stats.begin_pass(encoder, &desc, stage);
            if !separate {
                pass.set_pipeline(&self.post.pipeline);
                pass.set_bind_group(0, post_group, &[]);
                pass.draw(0..3, 0..1);
                timing(6);
            }
            pass.stage(FrameStage::Vfx);
            clip_scene(&mut pass, frame.size);
            if let Some(vfx) = vfx {
                vfx.draw_counted(PassId::Ground, &mut pass);
                vfx.draw_counted(PassId::Vfx, &mut pass);
            }
            if multiply.alpha > 0.0 {
                pass.stage(FrameStage::Post);
                let [width, height] = frame.size;
                pass.set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
                pass.set_scissor_rect(0, 0, width, height);
                self.multiply.draw(&mut pass, multiply.mask);
                total_draws += 1;
            }
            if let Some(ui) = ui {
                pass.stage(FrameStage::Ui);
                if frame.scene.viewport_clip.is_some() {
                    pass.set_scissor_rect(0, 0, frame.size[0], frame.size[1]);
                }
                ui.draw_world_ui_counted(&mut pass, &targets.world_ui_depth);
                ui.draw_counted(PassId::Ui, &mut pass);
            }
        }
        if let Some(mask) = &targets.mask {
            let desc = RenderPassDescriptor {
                label: Some("capture classes"),
                color_attachments: &[attachment(&mask.view, None, LoadOp::Clear(Color::BLACK))],
                depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                    view: &mask.depth,
                    depth_ops: Some(Operations {
                        load: LoadOp::Clear(1.0),
                        store: StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: timing(11),
                ..Default::default()
            };
            let mut pass = stats.begin_pass(encoder, &desc, FrameStage::Opaque);
            clip_scene(&mut pass, size);
            pass.set_bind_group(0, &self.frame_groups[0], &[]);
            total_draws += self.draw(gpu.cache, &mut pass, MaterialPhase::CaptureMask);
            if self.format.capture_vfx {
                pass.set_bind_group(2, &targets.transparent_samples, &[]);
                pass.stage(FrameStage::Vfx);
                total_draws += self.draw(gpu.cache, &mut pass, MaterialPhase::VfxCoverage);
                if let Some(vfx) = vfx {
                    vfx.draw_counted(PassId::Capture, &mut pass);
                }
            }
        }
        mark(None);
        if let Some(timings) = &self.timings {
            timings.resolve(encoder);
        }
        Ok(total_draws + 1)
    }

    /// Nobody submits a frame that failed, so the atlas does not show what it recorded.
    fn keep_local_shadows(&mut self, encoded: &Result<usize, Error>) {
        if encoded.is_err() {
            self.local_marks = [None; 12];
        }
    }

    /// Allocates the local shadow atlas once a light has tiles in it. Most scenes never do, and
    /// without tiles the shaders do not read the texture.
    fn allocate_local_shadows(&mut self, device: &Device) {
        let extent = self.local.extent();
        if self.local.owners.iter().all(Option::is_none)
            || self.local_depth.texture().width() == extent[0]
        {
            return;
        }
        self.local_depth = local_shadow_atlas(device, extent, self.format.shadow);
        if let Some(mut targets) = self.targets.take() {
            (targets.samples, targets.transparent_samples) =
                sample_groups(device, self, &targets.scene_depth);
            self.targets = Some(targets);
        }
    }

    fn game_uniform<'a>(
        setup: &'a FrameInputs,
        size: usize,
        scene: &'a Scene,
    ) -> Result<&'a [u8], Error> {
        let game_uniform = if scene.has_game_uniform {
            &scene.frame_inputs.game_uniform
        } else {
            &setup.game_uniform
        };
        if game_uniform.len() > size || !game_uniform.len().is_multiple_of(4) {
            return Err("invalid game uniform update size or alignment".into());
        }
        Ok(game_uniform)
    }

    fn view_lighting(&self, scene: &Scene, target: Option<&TargetView>) -> LightingFrame {
        target
            .and_then(|view| view.lighting)
            .or(scene.frame_inputs.lighting)
            .or(self.inputs.lighting)
            .unwrap_or(self.lighting)
    }

    /// The main view's shadow cascades.
    fn fitted_shadows(&self, frame: &FrameGpu<'_>) -> ShadowFrame {
        let inputs = &frame.scene.frame_inputs;
        // Cascades fitted for more tiles than this renderer draws (a High fit on a
        // renderer forced to Medium) would leave the far ones unsampled, so refit.
        inputs
            .shadows
            .or(self.inputs.shadows)
            .filter(|shadows| shadows.count() <= self.settings.count)
            .unwrap_or_else(|| {
                let sun = self.view_lighting(frame.scene, None).sun;
                let light = sun.direction.try_normalize().unwrap_or(Vec3::Y);
                match self.settings.world_box {
                    Some([a, b]) if self.settings.world_box_in_view => {
                        let view = frame.view_projection;
                        ShadowFrame::fit_box_in_view(a, b, light, self.settings, view)
                    }
                    Some([a, b]) => ShadowFrame::fit_box(a, b, light, self.settings),
                    None => {
                        let view = frame.view.expect("resolved camera");
                        ShadowFrame::fit(frame.view_projection, view, light, self.settings)
                    }
                }
            })
    }

    fn frame_uniform(
        &self,
        frame: &FrameGpu<'_>,
        size: [u32; 2],
        target: Option<&TargetView>,
    ) -> (Uniforms, ShadowFrame) {
        let inputs = &frame.scene.frame_inputs;
        let view = frame.view.expect("resolved camera");
        let eye = frame.eye.expect("resolved camera");
        let (shader_time, vfx_clock, split) = match inputs.clocks.or(self.inputs.clocks) {
            Some([shader, vfx]) => (shader, vfx, split_clock(f64::from(shader))),
            None => {
                let now = shader_seconds(frame.time.now);
                (now, now, split_clock(frame.time.now))
            }
        };
        let lighting = self.view_lighting(frame.scene, target);
        let light = lighting.sun.direction.try_normalize().unwrap_or(Vec3::Y);
        let shadow = if target.is_some() {
            ShadowFrame::default()
        } else {
            self.fitted_shadows(frame)
        };
        let settings = self.settings;
        let mut uniform = Uniforms {
            view_projection: frame.view_projection,
            inverse_view_projection: frame.view_projection.inverse(),
            view,
            eye: eye.extend(1.0).to_array(),
            size_time: [size[0] as f32, size[1] as f32, shader_time, vfx_clock],
            sun_direction: light.extend(0.0).to_array(),
            sun_color: lighting.sun.color.extend(0.0).to_array(),
            extra_direction: lighting
                .additional
                .map(|light| light.direction.extend(0.0).to_array()),
            extra_color: lighting
                .additional
                .map(|light| light.color.extend(0.0).to_array()),
            sh: lighting
                .sh
                .map(|coefficient| coefficient.extend(0.0).to_array()),
            shadow_clip: shadow.cascades.map(|cascade| cascade.clip),
            shadow_spheres: shadow.cascades.map(|cascade| cascade.sphere.to_array()),
            shadow_filter: settings.filter_parameters(),
            penumbra_scale: shadow.cascades.map(|cascade| {
                // Depth units per world metre times metres per tile texel.
                let dz = cascade.clip.row(2).truncate().length() * cascade.texel_size;
                if dz > 0.0 {
                    settings.sun_radius / dz
                } else {
                    0.0
                }
            }),
            shadow_settings: if target.is_some() {
                [0.0; 4]
            } else {
                [
                    self.shadow_parameters[0],
                    self.shadow_parameters[2],
                    self.shadow_parameters[3],
                    settings.count as f32,
                ]
            },
            point_meta: [0, frame.scene.debug_view as u32, split[0], split[1]],
            point_geometry: [[0.0; 4]; 32],
            point_color: [[0.0; 4]; 32],
            cones: [[0.; 4]; 32],
            local_clip: self.local.clips,
            cone_widths: [0.; 32],
            local_bounds: [[0.; 4]; 2],
            caster_bias: [
                0.0,
                0.0,
                1.0 / settings.atlas_size as f32,
                f32::from(settings.soft),
            ],
            shadow_offsets: self.shadow_offsets,
            gi: [[0.; 4]; 12],
            gi_tail: [[[0.; 4]; 32]; 23],
            gi_end: [[0.; 4]; 20],
            decals: [
                frame.scene.decals.len() as u32,
                u32::from(cfg!(all(target_arch = "wasm32", feature = "webgl2"))),
                0,
                0,
            ],
        };
        let budget = self.point_lights;
        // Previews have their own frustum and no resident shadow tiles.
        let selected = target.map(|_| {
            let camera = (frame.scene.lights.len() > budget).then_some(frame.view_projection);
            crate::shadows::rank_lights(frame.scene, camera, &[])
        });
        let strengths = match &selected {
            Some(lights) => crate::shadows::light_strengths(lights, budget),
            None => self.local.strengths,
        };
        for index in 0..budget.min(frame.scene.lights.len()) {
            let source = if let Some(lights) = &selected {
                lights[index].index
            } else {
                self.local.selected[index]
            };
            let light = frame.scene.lights[source];
            uniform.cones[index] = frame.scene.cones[source];
            uniform.cone_widths[index] = frame.scene.cone_widths[source];
            uniform.point_meta[0] += 1;
            uniform.point_geometry[index] = light.position.extend(light.radius).to_array();
            uniform.point_color[index] = (Vec3::from_array(light.color)
                * (light.intensity * strengths[index]))
                .extend(if target.is_some() {
                    0.
                } else {
                    self.local.slots[source] as f32
                })
                .to_array();
        }
        let effects = frame.scene.effect_light_stats;
        if effects.winners != 0 || effects.retiring != 0 {
            // Include lamps and retiring lights, in exactly the view's selected set.
            uniform.local_bounds =
                local_bounds(&uniform.point_geometry[..uniform.point_meta[0] as usize]);
        }
        (uniform, shadow)
    }

    fn write_uniforms(
        &mut self,
        queue: &Queue,
        frame: &FrameGpu<'_>,
        size: [u32; 2],
        stats: &mut FrameStats,
    ) -> Result<crate::gi::View, Error> {
        let game = Self::game_uniform(&self.inputs, self.uniforms.game_size, frame.scene)?;
        self.uniforms.set_game(game);
        let (mut uniform, shadow) = self.frame_uniform(frame, size, None);
        stats.effect_lights = frame.scene.effect_light_stats;
        stats.local_lights = uniform.point_meta[0];
        if frame.scene.sky.is_some()
            && let Some(sky) = &self.sky
        {
            let effects = frame.scene.environment.unwrap_or_default();
            if !frame.scene.sky_reflections_only {
                uniform.sh = sky
                    .sh
                    .map(|v| (v * effects.ambient_energy).extend(0.).to_array());
            }
            if effects.reflected_light && self.defaults.sky_slot() {
                uniform.sh[0][3] = sky.lod;
            }
        }
        if frame
            .scene
            .environment
            .is_some_and(|effects| !effects.reflected_light)
        {
            uniform.sh[0][3] = -1.;
        }
        let settings = self.settings;
        self.uniforms.grid.upload(
            queue,
            &frame.scene.decals,
            frame.view_projection,
            self.preset(),
            Vec3::from_slice(&uniform.eye),
        );
        self.uniforms.set_frame(0, &uniform);
        for (i, key) in self.local.owners.iter().enumerate() {
            if key.is_some() {
                uniform.view_projection = self.local.clips[i];
                self.uniforms.set_frame(5 + i, &uniform);
            }
        }
        let soft = match (settings.soft, settings.round_edges) {
            (true, _) => 2.5,
            (false, true) => 1.5,
            (false, false) => 1.0,
        };
        for (index, cascade) in shadow.cascades.iter().take(settings.count).enumerate() {
            uniform.view_projection = cascade.clip;
            uniform.caster_bias[0] = -settings.depth_bias * soft * cascade.texel_size;
            uniform.caster_bias[1] = -settings.normal_bias * soft * cascade.texel_size;
            self.uniforms.set_frame(index + 1, &uniform);
        }
        let ssao =
            self.ssao_settings
                .map_or([settings.contact_length, 0.0, 0.0, 0.0], |settings| {
                    [
                        settings.radius.max(0.001),
                        settings.intensity,
                        settings.falloff.max(0.001),
                        settings.samples.clamp(1, 32) as f32,
                    ]
                });
        let multiply = frame.scene.multiply;
        let mut scene_focus_rim = [0.0; 4];
        let mut scene_tint_strength = [0.0; 4];
        let mut scene_multiply_params = [0.0; 4];
        if let Some(effect) = frame.scene.scene_multiply {
            let [x, y] = effect.focus;
            let inner = effect.rim[0].max(0.0);
            scene_focus_rim = [x, y, inner, effect.rim[1].max(inner + f32::EPSILON)];
            let [r, g, b] = effect.tint;
            scene_tint_strength = [r, g, b, effect.strength.clamp(0.0, 1.0)];
            scene_multiply_params = [
                effect.center_weight.clamp(0.0, 1.0),
                size[0] as f32 / size[1] as f32,
                0.0,
                0.0,
            ];
        }
        self.uniforms.set_effects(&EffectUniforms {
            view_projection: frame.view_projection,
            inverse_view_projection: uniform.inverse_view_projection,
            eye: uniform.eye,
            ssao,
            contact: [
                uniform.sun_direction[0],
                uniform.sun_direction[1],
                uniform.sun_direction[2],
                if uniform.sun_color[..3].iter().any(|&c| c > 0.0) {
                    settings.contact_length
                } else {
                    0.0
                },
            ],
            contact_fade: [
                self.shadow_parameters[0],
                self.shadow_parameters[2],
                self.shadow_parameters[3],
                self.contact_cap,
            ],
            ao_flags: [
                self.ssao_normals.quality(),
                u32::from(self.format.preset.reduced()),
                self.ao_previous.2,
                u32::from(
                    frame.scene.debug_view == DebugView::Off
                        && self
                            .ssao
                            .as_ref()
                            .and_then(|ao| ao.horizon)
                            .is_some_and(|h| h.ssgi),
                ),
            ],
            multiply: [
                multiply.color[0],
                multiply.color[1],
                multiply.color[2],
                multiply.alpha,
            ],
            mask_uv: multiply.mask_uv,
            scene_focus_rim,
            scene_tint_strength,
            scene_multiply_params,
            previous_vp: self.ao_previous.0,
            previous_inverse: self.ao_previous.1,
        });
        amper_client_core::heap_scope!(Wgpu, self.uniforms.upload(queue));
        Ok(crate::gi::View {
            eye: Vec3::from_slice(&uniform.eye),
            sun_direction: uniform.sun_direction,
            sun_color: uniform.sun_color,
            cones: std::array::from_fn(|i| uniform.cones[i]),
            widths: std::array::from_fn(|i| uniform.cone_widths[i]),
        })
    }

    /// CPU copies of draw and instance data, model draw metadata, and deferred asset events.
    pub fn presentation_copy_bytes(&self) -> usize {
        use amper_client_core::vec_bytes;

        self.worlds.len() * size_of::<(usize, StaticWorldDesc)>()
            + self.world_revisions.len() * size_of::<(usize, u64)>()
            + self
                .worlds
                .values()
                .map(|world| vec_bytes(&world.meshes))
                .sum::<usize>()
            + self
                .models
                .values()
                .map(|(_, model)| model.cpu_draw_bytes())
                .sum::<usize>()
            + vec_bytes(&self.inputs.game_uniform)
            + vec_bytes(&self.variants)
            + self
                .variants
                .iter()
                .map(|variant| vec_bytes(&variant.extra_textures))
                .sum::<usize>()
            + self
                .variant_bindings
                .values()
                .map(|variant| {
                    vec_bytes(&variant.groups) + variant.groups.iter().map(vec_bytes).sum::<usize>()
                })
                .sum::<usize>()
            + vec_bytes(&self.uniforms.bytes)
            + vec_bytes(&self.dynamic_jobs)
            + vec_bytes(&self.dynamic_order)
            + self.lod_history.heap_bytes()
            + vec_bytes(&self.world_lod_history)
            + vec_bytes(&self.scatter_ranges)
            + vec_bytes(&self.pose_spheres)
            + vec_bytes(&self.world_jobs.models)
            + vec_bytes(&self.world_jobs.slots)
            + vec_bytes(&self.world_jobs.jobs)
            + vec_bytes(&self.world_jobs.instances)
            + self.world_jobs.chunks.heap_bytes()
            + vec_bytes(&self.jobs)
            + vec_bytes(&self.selectors)
            + vec_bytes(&self.world_runs)
            + vec_bytes(&self.picks)
            + vec_bytes(&self.instance_data)
            + vec_bytes(&self.draws)
            + vec_bytes(&self.transparent)
            + self.stream_deferred.capacity() * size_of::<AssetEvent>()
            + self
                .stream_deferred
                .iter()
                .map(|event| match event {
                    AssetEvent::GeometryReady { model, .. } => {
                        size_of_val(model.as_ref()) + model.heap_bytes()
                    }
                    AssetEvent::MipReady { mip, .. } => mip.bytes.capacity(),
                    AssetEvent::Failed { error, .. } => error.capacity(),
                    _ => 0,
                })
                .sum::<usize>()
    }

    fn finish_stats(&mut self, mut stats: FrameStats) {
        stats.model_upload_ms = std::mem::take(&mut self.model_upload_ms);
        let now = self.collector.in_frames();
        let before = std::mem::replace(&mut self.counted_pipelines, now);
        stats.pipelines = now.0 - before.0;
        stats.pipeline_ms = (now.1 - before.1).max(0.0);
        self.frame_stats = stats;
    }

    /// Joint matrix bytes written by the last encoded frame.
    pub fn frame_stats(&self) -> FrameStats {
        self.frame_stats
    }

    /// Bytes of published skin matrices uploaded in the last encode.
    pub fn palette_upload_bytes(&self) -> usize {
        self.palette_upload_bytes
    }

    /// Asset models uploaded while encoding the last frame.
    pub fn model_uploads(&self) -> usize {
        self.model_uploads
    }

    fn prepare_instances(
        &mut self,
        gpu: &GpuCx<'_>,
        frame: &FrameGpu<'_>,
        assets: &Assets,
        target: Option<&TargetView>,
        stats: &mut FrameStats,
        stable_projection: Mat4,
    ) -> Result<(), Error> {
        self.dynamic_jobs.clear();
        self.pose_spheres.clear();
        self.nears_far_plane = false;
        let far = crate::sky::FarPlane::new(frame.view_projection);
        // A preview target has its own camera and no shadows, and warmup draws every pipeline.
        let mut visibility = (!self.warming).then(|| {
            self.occlusion
                .rasterize(&frame.scene.occluders, frame.view_projection, self.preset());
            if target.is_some() {
                let mut settings = self.settings;
                settings.count = 0;
                return Visibility::new(
                    frame.view_projection,
                    &ShadowFrame::default(),
                    settings,
                    frame.eye,
                    None,
                );
            }
            let shadow = self.fitted_shadows(frame);
            Visibility::new(
                frame.view_projection,
                &shadow,
                self.settings,
                frame.eye,
                // How far an orthographic camera stands says nothing about what it shows.
                self.draw_distance.filter(|_| {
                    self.draw_distance_chosen || crate::is_perspective(frame.view_projection)
                }),
            )
        });
        let mut cascades = if target.is_some() {
            0
        } else {
            self.settings.count
        };
        if target.is_none()
            && let Some(v) = &mut visibility
        {
            for (slot, key) in self.local.owners.iter().enumerate() {
                if key.is_some() {
                    v.local[v.faces] = crate::shadows::frustum(self.local.clips[slot]);
                    v.faces += 1;
                }
            }
            cascades += v.faces;
        }
        let depth_axis = crate::TransparentDraw::depth_axis(frame.view_projection, frame.view);
        let depth_of = |center: Vec3| depth_axis.dot(center.extend(1.));
        // Billboards turn to the camera of the view being prepared: a preview target's own.
        let camera = crate::CameraFrame::new(
            frame.view_projection,
            frame.view.expect("resolved camera"),
            frame.eye,
        );
        // Every job takes the next order, built or not, so an order never depends on the view.
        let mut orders = 0;
        for (submission_slot, &submission) in frame.scene.instances.iter().enumerate() {
            if submission.occlusion == crate::OcclusionMode::OccluderOnly {
                continue;
            }
            // Reuse the residency lookup for mesh access. Preparing a variant can
            // mutate the model map, so take a fresh reference in that case.
            let resident = submission
                .variant
                .is_none()
                .then(|| {
                    self.models
                        .current(assets, submission.model, assets.revision(submission.model))
                })
                .flatten();
            let (model, variant) = match resident {
                Some(model) => (model, None),
                None => {
                    if target.is_none() && self.upload_waits(gpu, assets, submission.model) {
                        continue;
                    }
                    if !self.prepare_model(gpu, assets, submission.model)? {
                        continue;
                    }
                    let variant = match submission.variant {
                        Some(id) => self.prepare_variant(gpu, assets, submission.model, id)?,
                        None => None,
                    };
                    (&self.models[&submission.model.0].1, variant)
                }
            };
            let root = match submission.billboard {
                Some(mode) => camera.place(mode, submission.root),
                None => submission.root,
            };
            let Some(lod) = nearest_lod(model, submission.lod) else {
                continue;
            };
            // Where this instance's skinned meshes can be once posed, found on first need.
            let mut posed = None;
            let (mut skinned_primitives, mut skinned_kept) = (0, 0);
            for (mesh_index, mesh) in model
                .meshes
                .iter()
                .enumerate()
                .filter(|(_, mesh)| mesh.lod == lod)
            {
                if !submission.parts.includes(mesh.part) {
                    continue;
                }
                let rig = submission.rig.filter(|_| mesh.skinned);
                let joints = rig.and_then(|rig| frame.palettes.published_joints(rig));
                if rig.is_some() && joints.is_none() {
                    continue;
                }
                let palette = joints.map(|(base, _, space)| (base, space));
                let transform = match palette {
                    Some((_, PaletteSpace::World)) => Mat4::IDENTITY,
                    Some((_, PaletteSpace::Model)) => Mat4::from(root),
                    None => Mat4::from(root) * mesh.transform,
                };
                let joint = palette.map(|(base, _)| frame.palettes.matrices()[base]);
                if let (Some((base, joints, _)), None) = (joints, posed)
                    && (visibility.is_some()
                        || mesh.primitives.iter().any(|p| !p.levels.is_empty()))
                {
                    // Instances that share a pose share its sphere; each places it.
                    let key = (submission.model.0, lod, base);
                    let at = self
                        .pose_spheres
                        .binary_search_by_key(&key, |&(key, _)| key);
                    let sphere = match at {
                        Ok(at) => self.pose_spheres[at].1,
                        Err(at) => {
                            let sphere = posed_sphere(joints, bind_sphere(model, lod));
                            self.pose_spheres.insert(at, (key, sphere));
                            sphere
                        }
                    };
                    posed = Some(placed(transform, sphere));
                }
                // Defer payload packing and GI sampling until a primitive reaches a view.
                let mut packed = None;
                for (primitive_index, primitive) in mesh.primitives.iter().enumerate() {
                    let order = orders;
                    orders += 1;
                    if let Some((_, pose, _)) = joints
                        && pose.len() < primitive.required_joints()
                    {
                        if !self.warned_short_palette {
                            self.warned_short_palette = true;
                            log::warn!(
                                "skipping model {} mesh {mesh_index} primitive {primitive_index}: needs {} joints, palette has {}",
                                submission.model.0,
                                primitive.required_joints(),
                                pose.len()
                            );
                        }
                        continue;
                    }
                    let program = &self.programs[primitive.program];
                    skinned_primitives += usize::from(rig.is_some());
                    // A posed mesh leaves its bind bounds: a skinned primitive is tested
                    // with the sphere its joints can carry the LOD's bounds to.
                    let clearance = match &visibility {
                        Some(visibility) => {
                            let (center, radius) = match (rig, posed) {
                                (Some(_), Some(posed)) => posed,
                                _ => placed_sphere(transform, primitive),
                            };
                            let mut clearance = visibility.clearance(center, radius);
                            if rig.is_none()
                                && submission.occlusion != crate::OcclusionMode::Ignore
                                && program.can_occlude
                                && clearance[0] >= 0.
                                && self
                                    .occlusion
                                    .hides_instance(center, radius, program.reach[0])
                            {
                                clearance[0] = f32::NEG_INFINITY;
                            }
                            if !reaches_a_view(&clearance, program.reach, cascades) {
                                continue;
                            }
                            if !self.nears_far_plane {
                                self.nears_far_plane = clearance[0] + program.reach[0] >= 0.
                                    && far.touches_sphere(center, radius + program.reach[0])
                                    && program.draws_opaque();
                            }
                            clearance
                        }
                        None => [f32::INFINITY; VIEWS],
                    };
                    let (instance, rigid_mirror) = *packed.get_or_insert_with(|| {
                        let rgb = self
                            .capture_classes
                            .get(&submission.model.0)
                            .copied()
                            .unwrap_or([0; 3]);
                        let mut instance = Instance::new(
                            transform,
                            palette.map(|(base, _)| base),
                            submission.payload,
                            rgb,
                        );
                        instance.capture_class[3] = submission.decal_mask;
                        if let Some(gi) = &frame.scene.baked_gi {
                            if submission.lightmapped && gi.layout().side > 0 {
                                instance.lightmapped = 1;
                            } else {
                                let p = joint.map_or(Vec3::ZERO, |j| {
                                    j.transform_point3(model.first_bind_position)
                                });
                                instance.sh = gi.packed_sample(transform.transform_point3(p));
                            }
                        }
                        (instance, rig.is_none() && mirrored(&transform))
                    });
                    // The instance root is identity for world-space palettes.
                    let mirrored = joints.map_or(rigid_mirror, |(_, pose, _)| {
                        primitive.skinned_mirror(transform, pose)
                    });
                    skinned_kept += usize::from(rig.is_some());
                    let depth = if target.is_none() && program.has_transparent {
                        depth_of(
                            joint
                                .map_or(transform, |joint| transform * joint)
                                .transform_point3(primitive.center),
                        )
                    } else {
                        0.0
                    };
                    self.dynamic_jobs.push(Job {
                        submission_slot,
                        key: (
                            submission.model.0,
                            mesh_index,
                            primitive_index,
                            variant,
                            0,
                            mirrored,
                        ),
                        instance,
                        lod_pose: rig.and(posed),
                        static_index: Job::DYNAMIC,
                        depth,
                        clearance,
                        order,
                    });
                }
            }
            stats.culled_skinned += usize::from(skinned_primitives > 0 && skinned_kept == 0);
        }
        // Sort indices so the merge copies each large Job only once. The previous
        // permutation is still valid at equal length if it orders this frame's keys.
        // Jobs were pushed in strictly increasing submission order, even after culling.
        let indices = &mut self.dynamic_order;
        if indices.len() != self.dynamic_jobs.len() {
            indices.clear();
            indices.extend(0..self.dynamic_jobs.len());
        }
        let key = |&i: &usize| (without_winding(self.dynamic_jobs[i].key), i);
        if !indices.is_sorted_by_key(key) {
            indices.sort_unstable_by_key(key);
        }

        // The world's jobs are kept in batch order: merging the survivors leaves `jobs` sorted.
        self.jobs.clear();
        let world = frame.scene.world.map(|id| id.0 as usize);
        let world = match world {
            Some(world) if self.worlds.contains_key(&world) => Some(world),
            Some(world) => {
                if self.warned_worlds.len() < 64 && self.warned_worlds.insert(world as u32) {
                    if world < self.next_world {
                        log::warn!(
                            "the scene uses static world {world}, which was dropped; nothing is drawn"
                        );
                    } else {
                        log::warn!(
                            "the scene uses static world {world}, which was never built; nothing is drawn"
                        );
                    }
                }
                None
            }
            None => None,
        };
        // Release this view's buffers before a smaller world can inherit them.
        if let Some(last) = self.world_jobs.world
            && !self.worlds.contains_key(&last)
        {
            self.world_jobs = WorldJobs::default();
            self.world_instances = buffer(
                gpu.device,
                "world instances",
                size_of::<Instance>() as u64,
                BufferUsages::VERTEX,
            );
        }
        if let Some(world) = world {
            // A target can be drawn a single time, and a renderer without a budget draws everything
            // it has: neither waits for more models.
            let may_wait = target.is_none() && self.draw_upload_budget.is_some();
            self.resolve_world(gpu, assets, world, may_wait, stats)?;
        }
        let mut dynamic = self
            .dynamic_order
            .iter()
            .map(|&i| &self.dynamic_jobs[i])
            .peekable();
        if world.is_some() {
            let looks = &frame.scene.world_looks;
            let kept = &mut self.world_jobs;
            kept.chunks.mark(visibility.as_ref(), cascades);
            for index in kept.chunks.marked() {
                let job = &kept.jobs[index];
                let mode = frame
                    .scene
                    .world_modes
                    .get(job.mesh)
                    .copied()
                    .unwrap_or_default();
                if mode == crate::OcclusionMode::OccluderOnly {
                    continue;
                }
                let clearance = match &visibility {
                    Some(visibility) => {
                        let mut clearance = visibility.clearance(job.center, job.radius);
                        if mode != crate::OcclusionMode::Ignore
                            && job.can_occlude
                            && clearance[0] >= 0.
                            && self
                                .occlusion
                                .hides_instance(job.center, job.radius, job.reach[0])
                        {
                            clearance[0] = f32::NEG_INFINITY;
                        }
                        if !reaches_a_view(&clearance, job.reach, cascades) {
                            continue;
                        }
                        if !self.nears_far_plane
                            && clearance[0] + job.reach[0] >= 0.
                            && far.touches_sphere(job.center, job.radius + job.reach[0])
                        {
                            let (model, mesh, primitive, ..) = job.key;
                            let mesh = &self.models[&model].1.meshes[mesh];
                            let program = &self.programs[mesh.primitives[primitive].program];
                            self.nears_far_plane = program.draws_opaque();
                        }
                        clearance
                    }
                    None => [f32::INFINITY; VIEWS],
                };
                // The frame's own instances were submitted first, so they lead an equal key.
                while let Some(dynamic) = dynamic
                    .next_if(|dynamic| without_winding(dynamic.key) <= without_winding(job.key))
                {
                    self.jobs.push(*dynamic);
                }
                let mut instance = job.instance;
                let mut static_index = index as u32;
                if let Some(&mask) = frame.scene.world_decal_masks.get(&job.mesh) {
                    instance.capture_class[3] = mask;
                    static_index = Job::DYNAMIC;
                }
                if !looks.is_empty()
                    && let Ok(at) = looks.binary_search_by_key(&job.mesh, |&(mesh, _)| mesh)
                {
                    instance.payload = looks[at].1.payload();
                    // A per-frame look is the one instance the uploaded world cannot carry.
                    static_index = Job::DYNAMIC;
                }
                self.jobs.push(Job {
                    submission_slot: usize::MAX,
                    key: job.key,
                    instance,
                    lod_pose: None,
                    static_index,
                    depth: if target.is_none() && job.transparent {
                        depth_of(job.center)
                    } else {
                        0.0
                    },
                    clearance,
                    order: orders + job.order,
                });
            }
            orders += self.world_jobs.jobs.len();
        }
        self.jobs.extend(dynamic);
        // Only split batches with different index ranges. Keep the uploaded
        // static instance buffer for runs that remain contiguous.
        let scale = if target.is_some() {
            1.
        } else {
            self.view_scale(frame)
        };
        let size = frame
            .size
            .map(|edge| (edge as f32 * scale).round().max(1.) as u32);
        let lod_view = crate::lod::View::new(frame.view_projection, size, self.format.preset);
        let world_count = world.map_or(0, |_| self.world_jobs.jobs.len());
        let dynamic_count = orders - world_count;
        let remember = target.is_none() && !self.warming;
        if remember {
            self.lod_history.begin(dynamic_count);
            self.world_lod_history.resize(world_count, None);
        }
        for group in self
            .jobs
            .chunk_by_mut(|a, b| without_winding(a.key) == without_winding(b.key))
        {
            let (id, mesh, primitive, ..) = group[0].key;
            let mesh = &self.models[&id].1.meshes[mesh];
            let part = &mesh.primitives[primitive];
            if part.levels.is_empty() && frame.scene.debug_view != DebugView::Lod {
                continue;
            }
            for job in group.iter_mut() {
                if !part.levels.is_empty() {
                    let dynamic = job.order < dynamic_count;
                    let owner = (remember && dynamic).then(|| DrawOwner::of(job, frame.scene));
                    let identity = without_winding(job.key);
                    let previous = match owner {
                        Some(owner) => self.lod_history.level(job.order, identity, owner),
                        None if remember => self.world_lod_history[job.order - dynamic_count]
                            .filter(|(key, _)| *key == identity)
                            .map_or(0, |(_, level)| level),
                        None => 0,
                    };
                    // World palettes have an identity instance transform. Use the
                    // same posed bound as culling, including shared model poses.
                    let (transform, center, half) = match job.lod_pose {
                        Some((position, radius)) if part.radius > 0. => (
                            Mat4::from_translation(position)
                                * Mat4::from_scale(Vec3::splat(radius / part.radius)),
                            Vec3::ZERO,
                            Vec3::splat(part.radius),
                        ),
                        _ => (job.instance.transform(), part.center, part.half_extents),
                    };
                    let level = lod_view.select(transform, center, half, &part.levels, previous);
                    if let Some(owner) = owner {
                        self.lod_history.keep(job.order, identity, owner, level);
                    } else if remember {
                        self.world_lod_history[job.order - dynamic_count] = Some((identity, level));
                    }
                    job.key.4 = level;
                }
                if frame.scene.debug_view == DebugView::Lod {
                    job.instance.capture_class[..3]
                        .copy_from_slice(&crate::lod::color(mesh.lod.max(job.key.4)));
                    job.static_index = Job::DYNAMIC;
                }
            }
            if !group.is_sorted_by_key(|job| job.key.4) {
                // World jobs stay in the order of the uploaded instances, which draws them in runs.
                group.sort_unstable_by_key(|job| {
                    (job.key.4, job.is_static(), job.static_index, job.order)
                });
            }
        }
        if !frame.scene.world_looks.is_empty() || !frame.scene.world_decal_masks.is_empty() {
            self.group_jobs_by_source();
        }
        self.job_orders = orders;
        stats.jobs += self.jobs.len();
        self.instance_data.clear();
        self.draws.clear();
        let mut warmed = Vec::new();
        let programs = &self.programs;
        let mut batch = |jobs: &[Job], program: usize, grouped: Option<bool>, order: usize| {
            let key = jobs[0].key;
            let static_batch = jobs[0].is_static();
            let material = &programs[program];
            let drawn = material
                .pipelines
                .iter()
                .enumerate()
                .filter(|(_, pipeline)| {
                    let state = &pipeline.state;
                    (target.is_none() || state.phase == MaterialPhase::Opaque)
                        && grouped.is_none_or(|only| group_shadow(material, state) == only)
                });
            let draw = |pipeline: usize, state: &MaterialPass| Draw {
                key,
                program,
                pipeline,
                nearest_wins: nearest_wins(state),
                phase: state.phase,
                queue: state.queue,
                depth: jobs[0].depth,
                scatter: None,
                instance: 0,
                count: 0,
                static_instance: false,
                order,
                view: u8::from(state.phase == MaterialPhase::Shadow),
            };
            if self.warming {
                let mut first = None;
                for (pipeline, program) in drawn {
                    // Passes that share a main pipeline can still own separate target variants.
                    if target.is_some() || !warmed.contains(&&program.gpu) {
                        warmed.push(&program.gpu);
                        let instance = *first.get_or_insert_with(|| {
                            self.instance_data.push(jobs[0].instance);
                            self.instance_data.len() as u32 - 1
                        });
                        self.draws.push(Draw {
                            instance,
                            count: 1,
                            ..draw(pipeline, &program.state)
                        });
                    }
                }
                return;
            }

            // The distinct selections the batch's passes make, and which jobs each one takes.
            self.selectors.clear();
            self.world_runs.clear();
            for (_, program) in drawn.clone() {
                for view in pass_views(&program.state, cascades) {
                    let selector = Selector::new(view, &program.state);
                    if !self.selectors.iter().any(|known| known.same(&selector)) {
                        self.selectors.push(selector);
                    }
                }
            }
            self.picks.clear();
            for job in jobs {
                let mut mask = 0;
                for (index, selector) in self.selectors.iter_mut().enumerate() {
                    if selector.selects(job) {
                        selector.count += 1;
                        mask |= Selector::bit(index);
                    }
                }
                self.picks.push(Pick { mask, group: 0 });
            }

            // A blended pass draws each instance by its place in the batch, so the batch is
            // written whole and in submission order. So is one whose passes each take all of it.
            let all = jobs.len() as u32;
            let each = self
                .selectors
                .iter()
                .any(|selector| selector.reads == Reads::Each && selector.count > 0);
            if static_batch && !each {
                // The world's instances are already uploaded: a selector whose instances lie in
                // a few runs draws those, and only a view that leaves many gaps copies its
                // survivors into the frame's data. A shader that reads the instance index
                // counts through one draw. No pass of a grouped shadow does.
                let one_draw = grouped != Some(true) && material.reads_instance_index;
                for index in 0..self.selectors.len() {
                    let selector = self.selectors[index];
                    let most = if one_draw { 1 } else { selector.most_runs() };
                    let first = self.world_runs.len();
                    self.selectors[index].start = self.instance_data.len() as u32;
                    self.selectors[index].static_instance = place_world_selector(
                        &mut self.instance_data,
                        &mut self.world_runs,
                        jobs,
                        &self.picks,
                        index,
                        &selector,
                        most,
                    );
                    self.selectors[index].runs = (first, self.world_runs.len());
                }
            } else {
                let flat = each
                    || self
                        .selectors
                        .iter()
                        .all(|selector| selector.count == 0 || selector.count == all);
                let mut sizes = [0; GROUPS];
                if flat {
                    sizes[0] = all;
                    for selector in &mut self.selectors {
                        selector.groups[0] = selector.count;
                    }
                } else {
                    lay_out(&mut self.selectors, &mut self.picks, &mut sizes);
                }
                let mut written = [each, false, false, false];
                for selector in &mut self.selectors {
                    selector.span = selector.span(&sizes);
                    if let Some((first, last)) = selector.span {
                        written[first..=last].fill(true);
                    }
                }
                let mut starts = [0; GROUPS - 1];
                for (group, start) in starts.iter_mut().enumerate() {
                    *start = self.instance_data.len() as u32;
                    if written[group] && sizes[group] > 0 {
                        self.instance_data.extend(
                            jobs.iter()
                                .zip(&self.picks)
                                .filter(|(_, pick)| usize::from(pick.group) == group)
                                .map(|(job, _)| job.instance),
                        );
                    }
                }
                for index in 0..self.selectors.len() {
                    let selector = &mut self.selectors[index];
                    selector.start = match selector.span {
                        Some((first, _)) => starts[first],
                        None if selector.reads == Reads::Each => starts[0],
                        // No shared run holds exactly these instances: they get their own copy.
                        None => {
                            let start = self.instance_data.len() as u32;
                            if selector.count > 0 {
                                let selector = *selector;
                                self.instance_data.extend(
                                    jobs.iter()
                                        .zip(&self.picks)
                                        .filter(|(job, pick)| selector.picked(index, pick, job))
                                        .map(|(job, _)| job.instance),
                                );
                            }
                            start
                        }
                    };
                }
            }

            for (pipeline, program) in drawn {
                let state = &program.state;
                for view in pass_views(state, cascades) {
                    let wanted = Selector::new(view, state);
                    let index = self
                        .selectors
                        .iter()
                        .position(|known| known.same(&wanted))
                        .expect("every pass's selector was collected");
                    let selector = self.selectors[index];
                    if selector.count == 0 {
                        continue;
                    }
                    let draw = Draw {
                        view: view as u8,
                        instance: selector.start,
                        count: selector.count,
                        static_instance: selector.static_instance,
                        ..draw(pipeline, state)
                    };
                    if selector.reads == Reads::Each {
                        let picked = jobs.iter().zip(&self.picks).enumerate();
                        self.draws.extend(picked.filter_map(|(i, (job, pick))| {
                            selector.picked(index, pick, job).then_some(Draw {
                                instance: selector.start + i as u32,
                                count: 1,
                                depth: job.depth,
                                order: job.order,
                                ..draw
                            })
                        }));
                    } else if selector.static_instance {
                        let runs = &self.world_runs[selector.runs.0..selector.runs.1];
                        self.draws
                            .extend(runs.iter().map(|&(instance, count)| Draw {
                                instance,
                                count,
                                ..draw
                            }));
                    } else {
                        self.draws.push(draw);
                    }
                }
            }
        };

        // Number runs in batch order. After spatial sorting, the first job's submission
        // order could put a run behind the next one and reverse a tie at their boundary.
        // Transparent draws still carry each job's original order.
        let mut order = 0;
        for group in self.jobs.chunk_by(|a, b| {
            without_winding(a.key) == without_winding(b.key) && a.is_static() == b.is_static()
        }) {
            let (model, mesh, primitive, ..) = group[0].key;
            let program = self.models[&model].1.meshes[mesh].primitives[primitive].program;
            let material = &programs[program];
            let runs = || group.chunk_by(|a, b| a.key.5 == b.key.5);
            // A third run repeats a winding. Only then is it worth packing
            // separate instances for depth passes whose order cannot show.
            let split = cascades > 0
                && !self.warming
                && runs().nth(2).is_some()
                && material
                    .pipelines
                    .iter()
                    .any(|p| group_shadow(material, &p.state));
            let first = order;
            for run in runs() {
                batch(run, program, split.then_some(false), order);
                order += run.len();
            }
            if split {
                // The merge has finished with this storage.
                let scratch = &mut self.dynamic_jobs;
                for mirrored in [false, true] {
                    scratch.clear();
                    scratch.extend(group.iter().filter(|job| job.key.5 == mirrored));
                    batch(scratch, program, Some(true), first);
                }
            }
        }
        if !self.warming {
            // Depth tiles were built before temporal jitter. Keep their exact
            // camera check while still drawing with the jittered frame uniforms.
            let stable = FrameGpu {
                view_projection: stable_projection,
                ..*frame
            };
            self.prepare_scatter(
                gpu,
                &stable,
                assets,
                stats,
                visibility.as_ref().filter(|_| target.is_none()),
            )?;
        }
        if self.on_demand && target.is_none() {
            // Hand the driver every pipeline this frame lacks before waiting for the first.
            for draw in &self.draws {
                let (model, mesh, primitive, ..) = draw.key;
                let part = &self.models[&model].1.meshes[mesh].primitives[primitive];
                let gpu = &self.programs[part.program].pipelines[draw.pipeline]
                    .facing(draw.key.5)
                    .gpu;
                if cfg!(target_arch = "wasm32") {
                    gpu.drawable();
                } else if !gpu.is_ready() {
                    gpu.poll();
                }
            }
        }
        sort_draws(&mut self.draws);
        Ok(())
    }

    /// Brings the kept world jobs up to date with the world, the uploaded models and the assets.
    /// If it `may_wait`, models that arrive one after the other are shown together, see
    /// [`WorldJobs::waits`].
    fn resolve_world(
        &mut self,
        gpu: &GpuCx<'_>,
        assets: &Assets,
        world: usize,
        may_wait: bool,
        stats: &mut FrameStats,
    ) -> Result<(), Error> {
        let Some(revision) = self.world_revisions.get(&world).copied() else {
            return Ok(());
        };
        if !self.worlds.contains_key(&world) {
            return Ok(());
        }
        let kept = &mut self.world_jobs;
        let mut stale = !kept.resolved;
        kept.resolved = false;
        if kept.world != Some(world) || kept.revision != revision {
            kept.world = Some(world);
            kept.revision = revision;
            kept.models.clear();
            kept.slots.clear();
            if let Some(desc) = self.worlds.get(&world) {
                for (model, ..) in &desc.meshes {
                    let slot = kept
                        .models
                        .iter()
                        .position(|(known, _)| known == model)
                        .unwrap_or_else(|| {
                            kept.models.push((*model, None));
                            kept.models.len() - 1
                        });
                    kept.slots.push(slot as u32);
                }
            }
            stale = true;
        }
        // Each model is prepared once, in the order the meshes first name it.
        for slot in 0..self.world_jobs.models.len() {
            let (model, previous) = self.world_jobs.models[slot];
            let now = self
                .prepare_model(gpu, assets, model)?
                .then(|| self.models[&model.0].1.world_generation);
            stale |= previous.is_some() && now != previous;
            self.world_jobs.arrived |= previous.is_none() && now.is_some();
            self.world_jobs.models[slot].1 = now;
        }
        let kept = &self.world_jobs;
        stale |= kept.arrived && !(may_wait && kept.waits(kept.now()));
        if stale {
            let Some(desc) = self.worlds.get(&world) else {
                return Ok(());
            };
            let kept = &mut self.world_jobs;
            kept.jobs.clear();
            let meshes = desc.meshes.iter().zip(&kept.slots);
            for (at, ((id, root, look), &slot)) in meshes.enumerate() {
                if kept.models[slot as usize].1.is_none() {
                    continue;
                }
                let model = &self.models[&id.0].1;
                let Some(lod) = nearest_lod(model, crate::Lod::Lod0) else {
                    continue;
                };
                let rgb = self.capture_classes.get(&id.0).copied().unwrap_or([0; 3]);
                for (mesh_index, mesh) in model
                    .meshes
                    .iter()
                    .enumerate()
                    .filter(|(_, mesh)| mesh.lod == lod)
                {
                    let transform = Mat4::from(*root) * mesh.transform;
                    let instance = Instance::new(transform, None, look.payload(), rgb);
                    let mirrored = mirrored(&transform);
                    for (primitive_index, primitive) in mesh.primitives.iter().enumerate() {
                        let (center, radius) = placed_sphere(transform, primitive);
                        let program = &self.programs[primitive.program];
                        kept.jobs.push(WorldJob {
                            key: (id.0, mesh_index, primitive_index, None, 0, mirrored),
                            instance,
                            mesh: at,
                            center,
                            radius,
                            reach: program.reach,
                            can_occlude: program.can_occlude,
                            transparent: program.has_transparent,
                            order: kept.jobs.len(),
                        });
                    }
                }
            }
            // Before the sort: the orders of what is left have to run without a gap.
            let limit = instance_limit(gpu.device);
            if kept.jobs.len() > limit {
                kept.jobs.truncate(limit);
                if !std::mem::replace(&mut self.warned_instances, true) {
                    log::warn!("{}", too_many_instances(limit));
                }
            }
            // Neighbours lie together where the order cannot show, so that the instances a view
            // sees form few runs. Copies in one place keep the order they were built in.
            let place = placer(&kept.jobs);
            kept.jobs.sort_by_cached_key(|job| {
                let (model, mesh, primitive, ..) = job.key;
                let part = &self.models[&model].1.meshes[mesh].primitives[primitive];
                let program = &self.programs[part.program];
                let movable = !program.reads_instance_index
                    && program
                        .pipelines
                        .iter()
                        .all(|pass| settles_by_depth(&pass.state));
                (
                    without_winding(job.key),
                    if movable { place(job.center) } else { 0 },
                    job.order,
                )
            });
            kept.chunks.rebuild(&kept.jobs);
            kept.instances.clear();
            kept.instances
                .extend(kept.jobs.iter().map(|job| job.instance));
            let uploaded = upload_instances(gpu, &mut self.world_instances, &kept.instances);
            stats.record_uploads(FrameUploads {
                instance_bytes: uploaded,
                ..FrameUploads::default()
            });
            stats.static_resolved += kept.jobs.len();
            kept.arrived = false;
            kept.at = Some(kept.now());
        }
        self.world_jobs.resolved = true;
        Ok(())
    }

    // Overrides use the frame's instance buffer. Group them with the dynamic
    // jobs without reordering windings within either source.
    fn group_jobs_by_source(&mut self) {
        // The merge has finished with this storage.
        let scratch = &mut self.dynamic_jobs;
        for group in self
            .jobs
            .chunk_by_mut(|a, b| without_winding(a.key) == without_winding(b.key))
        {
            if group.is_sorted_by_key(Job::is_static) {
                continue;
            }
            scratch.clear();
            scratch.extend(group.iter().filter(|job| !job.is_static()));
            scratch.extend(group.iter().filter(|job| job.is_static()));
            group.copy_from_slice(scratch);
        }
    }

    fn prepare_transparents(
        &mut self,
        contributor: Option<&dyn PassContributor>,
        multiply_queue: Option<i32>,
    ) {
        self.transparent.clear();
        if let Some(queue) = multiply_queue {
            self.transparent.push(TransparentJob {
                queue,
                depth: f32::INFINITY,
                order: 0,
                source: TransparentSource::SceneMultiply,
            });
        }
        let start = self
            .draws
            .partition_point(|draw| draw.phase < MaterialPhase::Transparent);
        for (i, draw) in self.draws.iter().enumerate().skip(start) {
            self.transparent.push(TransparentJob {
                queue: draw.queue,
                depth: draw.depth,
                order: draw.order,
                source: TransparentSource::Material(i),
            });
        }
        if let Some(contributor) = contributor {
            let base_order = self.job_orders;
            for (index, draw) in contributor.transparent_draws().iter().enumerate() {
                self.transparent.push(TransparentJob {
                    queue: draw.queue,
                    depth: draw.depth,
                    order: base_order + index,
                    source: TransparentSource::Contributor(index),
                });
            }
        }
        self.transparent.sort_unstable_by(|a, b| {
            a.queue
                .cmp(&b.queue)
                .then_with(|| b.depth.total_cmp(&a.depth))
                .then_with(|| a.order.cmp(&b.order))
                .then_with(|| a.source.cmp(&b.source))
        });

        // Blend in the established draw order. Only neighbors in that order can
        // share an instanced draw, including when their instances must be repacked.
        let mut next = 0;
        let mut kept = 0;
        while next < self.transparent.len() {
            let first = self.transparent[next];
            let start = next;
            next += 1;
            if let TransparentSource::Material(index) = first.source {
                let draw = &self.draws[index];
                while let Some(job) = self.transparent.get(next) {
                    let TransparentSource::Material(other) = job.source else {
                        break;
                    };
                    let other = &self.draws[other];
                    // Persistent placements cannot be repacked in instance_data.
                    // Transparent scatter emits one placement per sorted job.
                    if other.key != draw.key
                        || other.pipeline != draw.pipeline
                        || other.scatter != draw.scatter
                        || (draw.scatter.is_some()
                            && other.instance != draw.instance + (next - start) as u32)
                    {
                        break;
                    }
                    next += 1;
                }
                if next > start + 1 {
                    let selected = self.transparent[start..next]
                        .iter()
                        .filter_map(|job| match job.source {
                            TransparentSource::Material(index) => {
                                Some(self.draws[index].instance as usize)
                            }
                            _ => None,
                        });
                    let (instance, count) = batch_filtered(&mut self.instance_data, selected)
                        .expect("transparent batch is nonempty");
                    self.draws[index].instance = instance as u32;
                    self.draws[index].count = count as u32;
                }
            }
            self.transparent[kept] = first;
            kept += 1;
        }
        self.transparent.truncate(kept);
    }

    fn draw(
        &self,
        cache: Option<&PipelineCache>,
        pass: &mut FramePass<'_, '_>,
        phase: MaterialPhase,
    ) -> usize {
        self.draw_view(pass, phase, &self.instances, DrawView::Main, cache)
    }

    fn draw_outlines(
        &self,
        pass: &mut FramePass<'_, '_>,
        targets: &Targets,
        cache: Option<&PipelineCache>,
    ) -> usize {
        pass.set_bind_group(0, &self.frame_groups[0], &[]);
        pass.set_bind_group(2, &targets.samples, &[]);
        self.draw(cache, pass, MaterialPhase::Outline)
            + self.draw(cache, pass, MaterialPhase::Silhouette)
    }

    fn reads_scene_depth(&self, job: &TransparentJob) -> bool {
        let TransparentSource::Material(index) = job.source else {
            return false;
        };
        let (model, mesh, primitive, ..) = self.draws[index].key;
        let part = &self.models[&model].1.meshes[mesh].primitives[primitive];
        self.programs[part.program].reads_scene_depth
    }

    /// Draws the transparent jobs in their order and returns how many there were.
    fn draw_transparents<'p>(
        &self,
        jobs: &[TransparentJob],
        pass: &mut FramePass<'_, 'p>,
        targets: &Targets,
        vfx: Option<&'p dyn PassContributor>,
        cache: Option<&PipelineCache>,
    ) -> usize {
        if !jobs.is_empty() && self.format.depth.has_stencil_aspect() {
            // A new pass starts at zero, and a contributor counts on it. Here opaque parts and
            // outlines may have been drawn before.
            pass.set_stencil_reference(0);
        }
        for job in jobs {
            pass.stage(match job.source {
                TransparentSource::Contributor(_) => FrameStage::Vfx,
                _ => FrameStage::Transparent,
            });
            match job.source {
                TransparentSource::SceneMultiply => self.scene_multiply.draw(pass),
                TransparentSource::Material(index) => {
                    pass.set_bind_group(0, &self.frame_groups[0], &[]);
                    pass.set_bind_group(2, &targets.transparent_samples, &[]);
                    self.encode_draw(
                        pass,
                        &self.draws[index],
                        &self.instances,
                        DrawView::Main,
                        cache,
                    );
                }
                TransparentSource::Contributor(index) => {
                    if let Some(vfx) = vfx {
                        vfx.draw_transparent_counted(index, pass);
                    }
                }
            }
        }
        jobs.len()
    }

    /// Shadow draws carry the cascade whose bounds their instances passed.
    fn draw_cascade(
        &self,
        cache: Option<&PipelineCache>,
        pass: &mut FramePass<'_, '_>,
        cascade: usize,
    ) -> usize {
        self.shadow_draws()
            .iter()
            .filter(|draw| usize::from(draw.view) == 1 + cascade)
            .filter(|draw| self.encode_draw(pass, draw, &self.instances, DrawView::Main, cache))
            .count()
    }

    fn shadow_draws(&self) -> &[Draw] {
        let phase = MaterialPhase::Shadow;
        let start = self.draws.partition_point(|draw| draw.phase < phase);
        let stop = self.draws.partition_point(|draw| draw.phase <= phase);
        &self.draws[start..stop]
    }

    /// What the frame's draws put in each tile of the local shadow atlas, or `None` where that
    /// can differ from one frame to the next without a sign.
    ///
    /// Marks hold the identity of the atlas, of the pipelines, which carry the bias, and of the
    /// buffers. Nothing writes to a mesh buffer after its upload: a new pose or a reload makes
    /// another. So whatever replaces one of these changes the mark by itself.
    fn mark_local_shadows(&self) -> [Option<crate::shadows::Mark>; 12] {
        use std::hash::{Hash, Hasher};
        let mut marks = [None; 12];
        // Views number the tiles in use, in their order.
        let mut tiles = [0; 12];
        let mut count = 0;
        for (tile, owner) in self.local.owners.iter().enumerate() {
            if owner.is_some() {
                let mut mark = crate::shadows::Mark::default();
                self.local_depth.hash(&mut mark);
                mark.write(bytemuck::bytes_of(&self.local.clips[tile]));
                marks[tile] = Some(mark);
                tiles[count] = tile;
                count += 1;
            }
        }
        if count == 0 {
            return marks;
        }
        // The draws of one caster in several views follow each other.
        let mut last = None;
        for draw in self.shadow_draws() {
            let Some(&tile) = usize::from(draw.view)
                .checked_sub(1 + self.settings.count)
                .and_then(|view| tiles[..count].get(view))
            else {
                continue;
            };
            let Some(mark) = marks[tile] else {
                continue;
            };
            let id = (draw.key, draw.pipeline, draw.scatter);
            let caster = match last {
                Some((known, caster)) if known == id => caster,
                _ => self.mark_caster(draw),
            };
            last = Some((id, caster));
            let instances = if draw.static_instance {
                &self.world_jobs.instances
            } else {
                &self.instance_data
            };
            let start = draw.instance as usize;
            marks[tile] = caster.and_then(|caster| {
                let mut drawn = instances[start..start + draw.count as usize].iter();
                drawn.try_fold(mark, |mark, instance| {
                    let mut placed = caster;
                    placed.write(bytemuck::bytes_of(instance.rigid_root()?));
                    Some(mark.with(placed))
                })
            });
        }
        marks
    }

    /// What a shadow draw is apart from its instances, or `None` if that does not tell what it
    /// puts in the shadow map.
    fn mark_caster(&self, draw: &Draw) -> Option<crate::shadows::Mark> {
        use std::hash::Hash;
        // Instance groups can move in the wind. Marks leave out the order of the draws, so it
        // must not show either.
        if draw.scatter.is_some() || !draw.nearest_wins {
            return None;
        }
        let (model, mesh, primitive, _, level, mirrored) = draw.key;
        let part = &self.models[&model].1.meshes[mesh].primitives[primitive];
        let program = &self.programs[part.program];
        let pipeline = &program.pipelines[draw.pipeline];
        let gpu = &pipeline.facing(mirrored).gpu;
        if !program.casts_plainly(&pipeline.state) || !gpu.is_ready() || gpu.failed() {
            return None;
        }
        let indices = if level == 0 {
            0..part.count
        } else {
            part.levels[level as usize - 1].indices.clone()
        };
        let mut mark = crate::shadows::Mark::default();
        gpu.get().hash(&mut mark);
        part.vertices.hash(&mut mark);
        part.normals.hash(&mut mark);
        part.indices.hash(&mut mark);
        part.index_format.hash(&mut mark);
        indices.hash(&mut mark);
        Some(mark)
    }

    /// The fragment entry points that draw a model's opaque parts, one for each part and pass.
    #[doc(hidden)]
    pub fn opaque_fragments(&self, id: ModelId) -> Vec<&'static str> {
        (self.models.get(&id.0).into_iter())
            .flat_map(|(_, model)| &model.meshes)
            .flat_map(|mesh| &mesh.primitives)
            .flat_map(|part| &self.programs[part.program].pipelines)
            .filter(|pipeline| pipeline.state.phase == MaterialPhase::Opaque)
            .filter_map(|pipeline| pipeline.state.fragment)
            .collect()
    }

    /// Whether a sky of the last frame waited for the opaque parts.
    #[doc(hidden)]
    pub fn drew_sky_last(&self) -> bool {
        self.sky_last()
    }

    /// Whether the sky can wait until the opaque parts are drawn, and then fill only what they
    /// left free. The picture is the same as with the sky below them.
    fn sky_last(&self) -> bool {
        let start = self
            .draws
            .partition_point(|d| d.phase < MaterialPhase::Opaque);
        let stop = self
            .draws
            .partition_point(|d| d.phase <= MaterialPhase::Opaque);
        let mut opaque = self.draws[start..stop].iter();
        !self.nears_far_plane && opaque.all(|draw| self.programs[draw.program].hides_sky)
    }

    /// A frame with more instances than the device can hold in a buffer loses the last ones,
    /// not the device.
    fn cut_instances(&mut self, device: &Device) {
        let limit = instance_limit(device);
        if self.instance_data.len() > limit {
            if !std::mem::replace(&mut self.warned_instances, true) {
                log::warn!("{}", too_many_instances(limit));
            }
            self.instance_data.truncate(limit);
            fit_instances(&mut self.draws, limit);
        }
    }

    fn draw_view(
        &self,
        pass: &mut FramePass<'_, '_>,
        phase: MaterialPhase,
        instances: &Buffer,
        view: DrawView<'_>,
        cache: Option<&PipelineCache>,
    ) -> usize {
        let start = self.draws.partition_point(|draw| draw.phase < phase);
        let stop = self.draws.partition_point(|draw| draw.phase <= phase);
        self.draws[start..stop]
            .iter()
            .filter(|draw| self.encode_draw(pass, draw, instances, view, cache))
            .count()
    }

    fn encode_draw(
        &self,
        pass: &mut FramePass<'_, '_>,
        draw: &Draw,
        instances: &Buffer,
        view: DrawView<'_>,
        cache: Option<&PipelineCache>,
    ) -> bool {
        let instances = if let Some(slot) = draw.scatter {
            let streams = match view {
                DrawView::Target(_, target) => &target.scatter,
                _ => &self.scatter,
            };
            &streams[slot].buffer
        } else if draw.static_instance {
            match view {
                DrawView::Target(_, target) => &target.world_instances,
                _ => &self.world_instances,
            }
        } else {
            instances
        };
        if draw.count == 0 {
            return false;
        }
        let (model, mesh, primitive, variant, level, mirrored) = draw.key;
        let part = &self.models[&model].1.meshes[mesh].primitives[primitive];
        let program = &self.programs[part.program];
        let pipeline = &program.pipelines[draw.pipeline];
        let drawn = pipeline.facing(mirrored);
        let gpu = match view {
            DrawView::Main => {
                if !drawn.gpu.drawable() {
                    return false;
                }
                drawn.gpu.get()
            }
            DrawView::Diffusion(device) => {
                if !part.scatters() && pipeline.state.fragment != Some("studio_forward") {
                    return false;
                }
                let Some(gpu) = drawn.diffusion(
                    PipelineCtx::with_cache(device, &self.collector, cache),
                    &self.format,
                ) else {
                    return false;
                };
                gpu
            }
            DrawView::Debug(device) => drawn.debug(
                PipelineCtx::with_cache(device, &self.collector, cache),
                &self.format,
            ),
            DrawView::Target(device, _) => {
                let Some(gpu) = drawn.target(device, &self.format, &self.collector, cache) else {
                    return false;
                };
                gpu
            }
        };
        // Checked on first use: the next frame draws this material with its stock program.
        if drawn.gpu.failed() {
            return false;
        }
        pass.set_pipeline(gpu);
        if self.format.depth.has_stencil_aspect()
            && !matches!(
                draw.phase,
                MaterialPhase::Shadow | MaterialPhase::DepthNormals
            )
        {
            pass.set_stencil_reference(pipeline.state.stencil_reference);
        }
        let material = variant.map_or(&part.material, |id| {
            &self.variant_bindings[&(model, id)].groups[mesh][primitive]
        });
        pass.set_bind_group(1, material, &[]);
        pass.set_vertex_buffer(0, part.vertices.slice(..));
        let reads_index = reads_instance_index(program, &pipeline.state);
        let (offset, first) = if self.first_instance && !reads_index {
            (0, draw.instance)
        } else {
            let offset = u64::from(draw.instance) * size_of::<Instance>() as u64;
            (offset, 0)
        };
        pass.set_vertex_buffer(1, instances.slice(offset..));
        pass.set_vertex_buffer(2, part.normals.slice(..));
        pass.set_index_buffer(part.indices.slice(..), part.index_format);
        let indices = if level == 0 {
            0..part.count
        } else {
            part.levels[level as usize - 1].indices.clone()
        };
        pass.draw_indexed(indices, 0, first..first + draw.count);
        true
    }

    /// Class mask for the last submitted frame, at internal scene resolution.
    pub fn capture_mask(&self) -> Option<&Texture> {
        let mask = self.targets.as_ref()?.mask.as_ref()?;
        mask.valid.then_some(&mask.image)
    }

    fn pass_labels(&self) -> [&'static str; PASS_NAMES.len()] {
        let mut labels = PASS_NAMES;
        if self.ssao.as_ref().is_some_and(|ao| ao.horizon.is_some()) {
            labels[9] = "GTAO estimate";
            labels[10] = "GTAO composite";
        }
        labels
    }

    /// Call once after submission. A busy readback pool drops samples instead of waiting.
    pub fn profile_submitted(&mut self, gpu: &GpuCx<'_>) {
        let labels = self.pass_labels();
        let Some(t) = self.timings.as_mut() else {
            return;
        };
        let frame = amper_debug::frame_id();
        if frame == 0 || !std::mem::take(&mut t.live) {
            return;
        }
        let spare = t.pool.lock().unwrap().pop();
        let next = match spare {
            Some(b) => b,
            None if t.allocated < t.limit => {
                t.allocated += 1;
                buffer(
                    gpu.device,
                    "live timestamps",
                    u64::from(t.count) * 8,
                    BufferUsages::MAP_READ,
                )
            }
            None => return,
        };
        let staging = std::mem::replace(&mut t.staging, next);
        let mapped = staging.clone();
        let pool = t.pool.clone();
        let used = t.uses();
        let period = f64::from(gpu.queue.get_timestamp_period());
        staging.slice(..).map_async(MapMode::Read, move |result| {
            if result.is_ok() {
                if let Ok(data) = mapped.slice(..).get_mapped_range() {
                    for (index, (name, pair)) in labels
                        .into_iter()
                        .zip(bytemuck::cast_slice::<_, u64>(&data).as_chunks::<2>().0)
                        .enumerate()
                    {
                        if pair[1] != 0 && pair[0] != 0 && used & (1u32 << index) != 0 {
                            amper_debug::pass(
                                frame,
                                name,
                                pair[1].saturating_sub(pair[0]) as f64 * period / 1e6,
                                true,
                            );
                        }
                    }
                }
                mapped.unmap();
            }
            pool.lock().unwrap().push(mapped);
        });
    }

    /// Reads the last submitted GPU timestamps, in milliseconds. GL has no timestamp queries.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn read_timings(&self, gpu: &GpuCx<'_>) -> Result<Vec<(&'static str, f64)>, Error> {
        self.timings.as_ref().map_or_else(
            || Ok(Vec::new()),
            |timings| {
                timings.read(
                    gpu,
                    self.ssao.as_ref().is_some_and(|ao| ao.horizon.is_some()),
                )
            },
        )
    }
}

/// Optional contributors drawn alongside the scene.
#[derive(Default)]
pub struct SceneOverlays<'a> {
    /// Mutable effects contributor prepared for the current view.
    pub vfx: Option<&'a mut dyn PassContributor>,
    /// Interface contributor for world and screen UI.
    pub ui: Option<&'a dyn PassContributor>,
}

/// Seconds before `frame.size_time.z` returns to zero: 4 h 33 min 4 s.
///
/// An f32 cannot hold an unbounded clock, and no single wrap is continuous for
/// `fract(time * rate)` or `sin(time * k)` at arbitrary rates. This period is the longest
/// whose f32 step stays under a millisecond (0.49 ms below 8192 s, 0.98 ms above), so a
/// three-hour session never wraps. Shaders that must never jump use `frame_phase` and
/// `frame_angle` from the material prelude, which read the split clock instead.
pub const SHADER_CLOCK_PERIOD: f64 = 16384.0;

fn shader_seconds(seconds: f64) -> f32 {
    seconds.rem_euclid(SHADER_CLOCK_PERIOD) as f32
}

/// Whole seconds, wrapping at 2^32, and the fraction of the second in units of 2^-24 s.
/// `frame_phase` multiplies the whole part in exact integer arithmetic.
fn split_clock(seconds: f64) -> [u32; 2] {
    let whole = seconds.floor();
    [
        whole.rem_euclid(4_294_967_296.0) as u32,
        ((seconds - whole) * 16_777_216.0) as u32,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f64 = 1.0 / 240.0;

    /// `frame_phase` from the material prelude, in the same f32 and u32 operations.
    fn frame_phase(seconds: f64, rate: f32) -> f32 {
        let [whole, fraction] = split_clock(seconds);
        let steps = (rate.abs() * 65536.0 + 0.5) as u32;
        let whole = (whole.wrapping_mul(steps) & 0xffff) as f32 / 65536.0;
        let phase = (whole + fraction as f32 / 16_777_216.0 * (steps as f32 / 65536.0)).fract();
        if rate < 0.0 {
            (1.0 - phase).fract()
        } else {
            phase
        }
    }

    /// Largest change of a wrapping phase between consecutive 240 Hz frames around `at`.
    fn largest_step(at: f64, phase: impl Fn(f64) -> f32) -> f32 {
        (-480..480)
            .map(|frame| {
                let now = at + f64::from(frame) * FRAME;
                let step = (phase(now + FRAME) - phase(now)).rem_euclid(1.0);
                step.min(1.0 - step)
            })
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_posed_sphere_holds_every_vertex_its_joints_can_blend_to() {
        // A repeatable 0..1 value.
        let noise = |index: u32| (index.wrapping_mul(0x9E37_79B1) >> 8) as f32 / 16_777_216.0;
        let signed = |index: u32| noise(index) * 2.0 - 1.0;
        let bind = (Vec3::new(0.2, 0.9, -0.1), 1.1);
        // Joints turned, moved and scaled apart, as a stretched and thrown pose has them.
        let joints: Vec<Mat4> = (0..24)
            .map(|joint| {
                let seed = joint * 16;
                Mat4::from_scale_rotation_translation(
                    Vec3::splat(0.7 + noise(seed)),
                    glam::Quat::from_euler(
                        glam::EulerRot::XYZ,
                        signed(seed + 1) * 3.0,
                        signed(seed + 2) * 3.0,
                        signed(seed + 3) * 3.0,
                    ),
                    Vec3::new(signed(seed + 4), signed(seed + 5), signed(seed + 6)) * 4.0,
                )
            })
            .collect();
        let (center, radius) = posed_sphere(&joints, bind);
        for vertex in 0..2000_u32 {
            let seed = 1000 + vertex * 16;
            let offset = Vec3::new(signed(seed), signed(seed + 1), signed(seed + 2));
            let position = bind.0 + offset.normalize_or_zero() * bind.1 * noise(seed + 3);
            // Four joints with weights that sum to one, as the vertex stage blends them.
            let picks: [usize; 4] = std::array::from_fn(|i| (seed as usize + i * 7) % 24);
            let weights: [f32; 4] = std::array::from_fn(|i| noise(seed + 4 + i as u32) + 0.01);
            let total: f32 = weights.iter().sum();
            let skinned: Vec3 = (0..4)
                .map(|i| joints[picks[i]].transform_point3(position) * (weights[i] / total))
                .sum();
            assert!(
                skinned.distance(center) <= radius * 1.0001,
                "vertex {vertex} at {skinned} leaves {center} ± {radius}"
            );
        }
        // One sphere placed by an instance's root is the sphere of that instance.
        let root = Mat4::from_scale_rotation_translation(
            Vec3::splat(2.0),
            glam::Quat::from_rotation_y(1.0),
            Vec3::new(10.0, 0.0, -3.0),
        );
        let (moved, grown) = placed(root, (center, radius));
        assert_eq!(moved, root.transform_point3(center));
        assert!((grown - radius * 2.0).abs() < 1e-3);
    }

    #[test]
    fn clearance_is_the_distance_a_sphere_has_left_inside_each_view() {
        use glam::camera::rh::proj::directx::orthographic;

        // The camera looks down -Z from the origin at a 2 m wide box, 10 m deep. The cascade is
        // 4 m wide along the same axis.
        let mut shadow = ShadowFrame::default();
        shadow.cascades[0].clip = orthographic(-2.0, 2.0, -2.0, 2.0, 0.0, 10.0);
        shadow.cascades[0].texel_size = 0.01;
        let settings = ShadowSettings::for_preset(Preset::High);
        let visibility = Visibility::new(
            orthographic(-1.0, 1.0, -1.0, 1.0, 0.0, 10.0),
            &shadow,
            settings,
            None,
            None,
        );
        let bias = (settings.depth_bias + settings.normal_bias) * 2.5 * 0.01;
        let close = |a: f32, b: f32| (a - b).abs() < 1e-4;

        let [main, cascade, ..] = visibility.clearance(Vec3::new(0.0, 0.0, -5.0), 0.5);
        assert!(
            close(main, 1.5) && close(cascade, 2.5 + bias),
            "{main} {cascade}"
        );

        // Two metres past the right edge of the view, one past the cascade's.
        let [main, cascade, ..] = visibility.clearance(Vec3::new(3.0, 0.0, -5.0), 0.5);
        assert!(
            close(main, -1.5) && close(cascade, -0.5 + bias),
            "{main} {cascade}"
        );

        // Behind the camera, and for the cascade between the light and its volume: only the view drops it.
        let [main, cascade, ..] = visibility.clearance(Vec3::new(0.0, 0.0, 50.0), 0.5);
        assert!(
            close(main, -49.5) && close(cascade, 2.5 + bias),
            "{main} {cascade}"
        );

        assert_eq!(
            visibility.clearance(Vec3::NAN, 0.5),
            [f32::INFINITY; VIEWS],
            "a bound that is not a number is drawn"
        );
    }

    fn combined<'a>(
        scene: &'a Scene,
        palettes: &'a PaletteArena,
        view_projection: Mat4,
    ) -> FrameGpu<'a> {
        FrameGpu {
            time: FrameTime::default(),
            size: [800, 600],
            scene,
            palettes,
            view_projection,
            view: None,
            eye: None,
            render_scale: 1.0,
        }
    }

    #[test]
    fn orthographic_shadows_and_focus_keep_the_origin_or_use_the_given_eye() {
        use glam::camera::rh;
        let settings = ShadowSettings::for_preset(Preset::High);
        let projection = rh::proj::directx::orthographic(-8.0, 8.0, -5.0, 5.0, -50.0, 50.0);
        let palettes = PaletteArena::new(0, 0);
        for (eye, ahead) in [
            (None, Vec3::NEG_Z),
            (None, Vec3::X),
            (Some(Vec3::new(7.0, 3.0, -12.0)), Vec3::X),
        ] {
            let mut scene = Scene::default();
            scene.set_frame_inputs(FrameInputs {
                eye,
                ..Default::default()
            });
            let at = eye.unwrap_or(Vec3::ZERO);
            let view = rh::view::look_at_mat4(at, at + ahead, Vec3::Y);
            let vp = projection * view;
            let frame = combined(&scene, &palettes, vp).with_camera(&FrameInputs::default());
            let receiver = at + ahead * 5.0;
            let derived = frame.view.unwrap();
            assert_eq!(derived, view);
            assert_eq!(derived.transform_point3(receiver).z, -5.0);
            assert!(receiver.distance(frame.eye.unwrap()) < settings.distance);
            let shadows = ShadowFrame::fit(vp, derived, Vec3::Y, settings);
            assert!(
                shadows
                    .cascades
                    .iter()
                    .any(|c| receiver.distance(c.sphere.truncate()) < c.sphere.w)
            );
        }
    }

    #[test]
    fn a_combined_perspective_view_obeys_the_mobile_draw_distance() {
        use glam::camera::rh::proj::directx::perspective;
        let scene = Scene::default();
        let palettes = PaletteArena::new(0, 0);
        let eye = Vec3::new(0.0, 0.0, 40.0);
        let vp = perspective(1.0, 1.6, 0.1, 200.0) * Mat4::from_translation(-eye);
        let frame = combined(&scene, &palettes, vp).with_camera(&FrameInputs::default());
        let visibility = Visibility::new(
            vp,
            &ShadowFrame::default(),
            ShadowSettings::for_preset(Preset::Mobile),
            frame.eye,
            Preset::Mobile.draw_distance(),
        );
        assert!(visibility.clearance(eye - Vec3::Z * 50.0, 1.0)[0] >= 0.0);
        assert!(visibility.clearance(eye - Vec3::Z * 80.0, 1.0)[0] < 0.0);
    }

    #[test]
    fn off_centre_views_share_their_particle_axes_and_billboard_eye() {
        use glam::camera::rh::proj::directx::perspective;
        let scene = Scene::default();
        let palettes = PaletteArena::new(0, 0);
        let eye = Vec3::new(2.0, 0.0, 0.0);
        let view = Mat4::from_translation(-eye);
        let root = glam::Affine3A::from_translation(Vec3::NEG_Z * 4.0);
        for shift in [-0.3, 0.3] {
            let mut projection = perspective(1.0, 1.6, 0.1, 100.0);
            projection.z_axis.x = shift;
            let vp = projection * view;
            let frame = combined(&scene, &palettes, vp).with_camera(&FrameInputs::default());
            let basis = frame.view.unwrap();
            // Particle quads take the first two rows of the view passed to the scene.
            assert!(basis.row(0).truncate().distance(Vec3::X) < 1e-5);
            assert!(basis.row(1).truncate().distance(Vec3::Y) < 1e-5);
            let camera = crate::CameraFrame::new(vp, basis, frame.eye);
            let facing = camera.place(crate::Billboard::Facing, root);
            assert_eq!(Vec3::from(facing.matrix3.z_axis), Vec3::Z);
            let axis = camera.place(crate::Billboard::Axis, root);
            let toward = (eye + Vec3::Z * 4.0).normalize();
            assert!(Vec3::from(axis.matrix3.z_axis).distance(toward) < 1e-5);
        }
    }

    #[test]
    fn a_supplied_camera_keeps_its_bits_and_overrides_the_setup_eye() {
        let mut scene = Scene::default();
        let palettes = PaletteArena::new(0, 0);
        let view = Mat4::from_rotation_y(0.7) * Mat4::from_translation(Vec3::new(3.0, -8.0, 2.0));
        let eye = view.inverse().w_axis.truncate();
        let vp = glam::camera::rh::proj::directx::perspective(1.0, 1.6, 0.1, 100.0) * view;
        let defaults = FrameInputs {
            eye: Some(Vec3::Y),
            ..Default::default()
        };
        let frame = FrameGpu {
            view: Some(view),
            eye: Some(eye),
            ..combined(&scene, &palettes, vp)
        };
        let resolved = frame.with_camera(&defaults);
        assert_eq!(
            resolved.view.unwrap().to_cols_array().map(f32::to_bits),
            view.to_cols_array().map(f32::to_bits)
        );
        assert_eq!(
            resolved.eye.unwrap().to_array().map(f32::to_bits),
            eye.to_array().map(f32::to_bits)
        );
        scene.set_frame_inputs(FrameInputs {
            view: Some(Mat4::IDENTITY),
            ..Default::default()
        });
        let overridden = FrameGpu {
            view: Some(view),
            eye: Some(eye),
            ..combined(&scene, &palettes, vp)
        };
        assert_eq!(overridden.with_camera(&defaults).eye, Some(Vec3::ZERO));
    }

    #[test]
    fn a_draw_distance_empties_the_main_view_and_keeps_the_shadows() {
        use glam::camera::rh::proj::directx::orthographic;

        let mut shadow = ShadowFrame::default();
        shadow.cascades[0].clip = orthographic(-4.0, 4.0, -4.0, 4.0, 0.0, 20.0);
        shadow.cascades[0].texel_size = 0.01;
        let settings = ShadowSettings::for_preset(Preset::High);
        // The eye sits at the origin, looking down -Z, with a frustum 20 m deep.
        let view = orthographic(-2.0, 2.0, -2.0, 2.0, 0.0, 20.0);
        let inside =
            |distance| Visibility::new(view, &shadow, settings, Some(Vec3::ZERO), Some(distance));

        let near = inside(10.0).clearance(Vec3::new(0.0, 0.0, -5.0), 0.5);
        assert!(near[0] >= 0.0, "5 m from the eye is inside a 10 m distance");
        let far = inside(10.0).clearance(Vec3::new(0.0, 0.0, -15.0), 0.5);
        assert!(
            far[0] < 0.0,
            "15 m from the eye is outside a 10 m distance: {far:?}"
        );
        assert!(
            far[1] >= 0.0,
            "the cascade still sees a caster past the draw distance: {far:?}"
        );
        // An instance whose radius reaches back inside the distance is drawn.
        let radius = inside(10.0).clearance(Vec3::new(0.0, 0.0, -12.0), 3.0);
        assert!(radius[0] >= 0.0, "a 3 m sphere at 12 m reaches 10 m");
        // No distance or no eye leaves the far plane in charge.
        assert!(
            Visibility::new(view, &shadow, settings, Some(Vec3::ZERO), None)
                .clearance(Vec3::new(0.0, 0.0, -15.0), 0.5)[0]
                >= 0.0
        );
        assert!(
            Visibility::new(view, &shadow, settings, None, Some(1.0))
                .clearance(Vec3::new(0.0, 0.0, -15.0), 0.5)[0]
                >= 0.0
        );
    }

    /// Lays out a batch with two jobs for every mask in `present`, for one ordered selector
    /// and `free` order-free ones.
    fn laid_out(free: usize, present: &[u32]) -> (Vec<Selector>, Vec<Pick>, [u32; GROUPS]) {
        let ordered = MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", None);
        let shadow = MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None);
        let mut selectors = vec![Selector::new(0, &ordered)];
        selectors.extend((0..free).map(|view| Selector::new(1 + view, &shadow)));
        let mut picks = Vec::new();
        for &mask in present {
            picks.extend([Pick { mask, group: 0 }; 2]);
            for (index, selector) in selectors.iter_mut().enumerate() {
                selector.count += 2 * (mask >> index & 1);
            }
        }
        let mut sizes = [0; GROUPS];
        lay_out(&mut selectors, &mut picks, &mut sizes);
        (selectors, picks, sizes)
    }

    #[test]
    fn a_layout_gives_every_selector_it_can_one_run_of_exactly_its_instances() {
        for free in 2..=3 {
            let masks = 1u32 << (1 + free);
            // Every way of having, or not having, instances with each combination of selectors.
            for present in 1u32..1 << (masks - 1) {
                let present: Vec<u32> = (1..masks)
                    .filter(|mask| present >> (mask - 1) & 1 == 1)
                    .collect();
                let (selectors, picks, sizes) = laid_out(free, &present);
                let in_order = present.iter().filter(|&&mask| mask & 1 == 1).count() as u32;
                for (index, selector) in selectors.iter().enumerate() {
                    let bit = 1 << index;
                    let span = selector.span(&sizes);
                    if let Some((first, last)) = span {
                        for pick in &picks {
                            let inside = (first..=last).contains(&usize::from(pick.group));
                            assert_eq!(inside, pick.mask & bit != 0, "{present:?} {index}");
                        }
                    }
                    let with_ordered = present
                        .iter()
                        .filter(|&&mask| mask & 1 == 1 && mask & bit != 0)
                        .count() as u32;
                    let splits = with_ordered != 0 && with_ordered != in_order;
                    let whole = selector.count == picks.len() as u32;
                    if selector.count == 0 || splits {
                        assert!(span.is_none(), "{present:?} {index}");
                    } else if index == 0 || whole || free == 2 {
                        assert!(span.is_some(), "{present:?} {index}");
                    }
                }
                // The ordered passes read their instances in the order they were submitted.
                assert!(
                    picks
                        .iter()
                        .filter(|pick| pick.mask & 1 == 1)
                        .all(|pick| pick.group
                            == picks.iter().find(|pick| pick.mask & 1 == 1).unwrap().group)
                );
            }
        }
    }

    #[test]
    fn a_world_selector_draws_a_few_runs_and_copies_beyond_them() {
        let mut selector = Selector::new(
            0,
            &MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", None),
        );
        let jobs: Vec<_> = (10..20)
            .map(|index| Job {
                lod_pose: None,
                submission_slot: usize::MAX,
                key: (0, 0, 0, None, 0, false),
                instance: Instance::new(Mat4::IDENTITY, None, Default::default(), [0; 3]),
                static_index: index,
                depth: 0.0,
                clearance: [0.0; VIEWS],
                order: index as usize,
            })
            .collect();
        // Runs of two, three and one with gaps between them.
        let picks: Vec<_> = [1, 1, 0, 1, 1, 1, 0, 0, 1, 0]
            .map(|mask| Pick { mask, group: 0 })
            .into();
        selector.count = 6;
        for most in 1..=4 {
            let (mut data, mut runs) = (Vec::new(), vec![(7, 7)]);
            let kept =
                place_world_selector(&mut data, &mut runs, &jobs, &picks, 0, &selector, most);
            assert_eq!(kept, most >= 3);
            if kept {
                assert_eq!(runs, [(7, 7), (10, 2), (13, 3), (18, 1)]);
                assert!(data.is_empty());
            } else {
                assert_eq!((runs.len(), data.len()), (1, 6), "one copy, no runs");
            }
        }
        let most = |count| Selector { count, ..selector }.most_runs();
        assert_eq!([0, 31, 32, 96, 10_000].map(most), [1, 1, 2, 4, 8]);
    }

    #[test]
    fn a_world_waits_for_missing_models_only_while_it_shows_some() {
        // wall-clock: epoch for the times this test passes in
        let at = Instant::now();
        let job = || WorldJob {
            key: (0, 0, 0, None, 0, false),
            instance: Instance::new(
                Mat4::IDENTITY,
                None,
                crate::Look::default().payload(),
                [0; 3],
            ),
            mesh: 0,
            center: Vec3::ZERO,
            radius: 1.,
            reach: [0.; 2],
            can_occlude: true,
            transparent: false,
            order: 0,
        };
        let world = |jobs: usize, last: Option<u64>| WorldJobs {
            models: vec![(ModelId(0), Some(1)), (ModelId(1), last)],
            at: Some(at),
            jobs: (0..jobs).map(|_| job()).collect(),
            ..Default::default()
        };
        let soon = at + WORLD_PAUSE / 2;
        assert!(world(1, None).waits(soon));
        assert!(!world(1, None).waits(at + WORLD_PAUSE), "the pause is over");
        assert!(!world(1, Some(2)).waits(soon), "nothing is missing");
        assert!(!world(0, None).waits(soon), "nothing is on screen yet");
    }

    #[test]
    fn world_instances_move_together_only_where_depth_settles_the_picture() {
        let opaque = MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", None);
        let shadow = MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None);
        assert!(settles_by_depth(&opaque) && settles_by_depth(&shadow));
        let mut stencil = StencilState {
            write_mask: 0xff,
            ..StencilState::default()
        };
        stencil.front.pass_op = StencilOperation::Replace;
        for shows in [
            MaterialPass::new(MaterialPhase::Transparent, "mesh_vertex", None),
            MaterialPass {
                blend: Some(BlendState::ALPHA_BLENDING),
                ..opaque.clone()
            },
            MaterialPass {
                depth_write: false,
                ..opaque.clone()
            },
            MaterialPass {
                depth_compare: CompareFunction::Always,
                ..shadow
            },
            MaterialPass { stencil, ..opaque },
        ] {
            assert!(!settles_by_depth(&shows));
        }
    }

    #[test]
    fn only_a_depth_only_pass_that_keeps_the_nearer_sample_may_reorder_its_instances() {
        let shadow = MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None);
        assert!(Reads::of(&shadow) == Reads::AnyOrder);
        let last_wins = MaterialPass {
            depth_compare: CompareFunction::Always,
            ..shadow.clone()
        };
        assert!(Reads::of(&last_wins) == Reads::InOrder);
        let stencilled = MaterialPass {
            stencil: StencilState {
                front: StencilFaceState {
                    pass_op: StencilOperation::IncrementClamp,
                    ..StencilFaceState::IGNORE
                },
                write_mask: 0xff,
                ..StencilState::default()
            },
            ..shadow
        };
        assert!(Reads::of(&stencilled) == Reads::InOrder);
        for phase in [MaterialPhase::DepthNormals, MaterialPhase::Opaque] {
            let pass = MaterialPass::new(phase, "mesh_vertex", None);
            assert!(Reads::of(&pass) == Reads::InOrder);
        }
        let blended = MaterialPass::new(MaterialPhase::Transparent, "mesh_vertex", None);
        assert!(Reads::of(&blended) == Reads::Each);
    }

    #[test]
    fn shadows_change_pipeline_once_each_and_other_passes_keep_their_order() {
        // Four models that take turns between two programs, in two passes.
        let draws = |nearest_wins: bool| {
            let mut draws = Vec::new();
            for model in 0..4 {
                for phase in [MaterialPhase::Shadow, MaterialPhase::Opaque] {
                    draws.push(Draw {
                        scatter: None,
                        key: (model, 0, 0, None, 0, false),
                        program: model as usize % 2,
                        pipeline: 0,
                        nearest_wins: nearest_wins && phase == MaterialPhase::Shadow,
                        phase,
                        queue: 0,
                        depth: 0.0,
                        instance: model,
                        count: 1,
                        static_instance: false,
                        order: 0,
                        view: u8::from(phase == MaterialPhase::Shadow),
                    });
                }
            }
            sort_draws(&mut draws);
            let models = |phase| {
                let of_phase = draws.iter().filter(|draw| draw.phase == phase);
                of_phase.map(|draw| draw.key.0).collect::<Vec<_>>()
            };
            [models(MaterialPhase::Shadow), models(MaterialPhase::Opaque)]
        };
        assert_eq!(draws(true), [vec![0, 2, 1, 3], vec![0, 1, 2, 3]]);
        // One shadow whose order can show keeps the old order for all of them.
        assert_eq!(draws(false), [vec![0, 1, 2, 3], vec![0, 1, 2, 3]]);

        let shadow = MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None);
        assert!(nearest_wins(&shadow));
        for depth_compare in [CompareFunction::Always, CompareFunction::Greater] {
            assert!(!nearest_wins(&MaterialPass {
                depth_compare,
                ..shadow.clone()
            }));
        }
    }

    fn lod_draw_named(name: u32) -> (DrawKey, DrawOwner) {
        // Few keys and transforms, so that some draws are equal.
        let root = Mat4::from_translation(Vec3::X * (name / 3) as f32);
        let owner = if name.is_multiple_of(7) {
            DrawOwner::Named(u64::from(name / 14), 0)
        } else {
            DrawOwner::Stands(None, root.to_cols_array().map(f32::to_bits))
        };
        ((name % 2, 0, 0, None, 0, false), owner)
    }

    /// The history written plainly: a copy each frame and a search through all of it.
    #[derive(Default)]
    struct PlainHistory {
        levels: Vec<Option<LodEntry>>,
        before: Vec<Option<LodEntry>>,
    }

    impl PlainHistory {
        fn begin(&mut self, orders: usize) {
            self.before.clone_from(&self.levels);
            self.levels.resize(orders, None);
        }

        fn level(&mut self, order: usize, key: DrawKey, owner: DrawOwner) -> u8 {
            let here = self.before.get(order).copied().flatten();
            let here = here.filter(|entry| entry.0 == key);
            if let Some((_, was, level)) = here
                && was == owner
            {
                return level;
            }
            let same =
                |entry: &Option<LodEntry>| entry.is_some_and(|(k, o, _)| k == key && o == owner);
            if let Some(at) = self.before.iter().position(same) {
                if self.levels.get(at) == Some(&self.before[at]) {
                    self.levels[at] = None;
                }
                return self.before[at].unwrap().2;
            }
            match (owner, here) {
                (DrawOwner::Stands(..), Some((_, _, level))) => level,
                _ => 0,
            }
        }
    }

    #[test]
    fn detail_history_answers_like_a_search_through_the_last_frame() {
        let mut seed = 1u32;
        let mut random = |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % below
        };
        let mut history = LodHistory::default();
        let mut plain = PlainHistory::default();
        let mut scene: Vec<u32> = (0..40).collect();
        let mut found = 0;
        for frame in 0..600 {
            for _ in 0..random(4) {
                let at = random(scene.len() as u32 + 1) as usize;
                match random(4) {
                    0 => scene.insert(at, random(90)),
                    1 if scene.len() > 1 => {
                        scene.remove(at.min(scene.len() - 1));
                    }
                    2 if frame % 50 == 0 => scene.truncate(at.max(1)),
                    _ => {
                        let at = at.min(scene.len() - 1);
                        scene[at] = random(90);
                    }
                }
            }
            history.begin(scene.len());
            plain.begin(scene.len());
            for (order, &name) in scene.iter().enumerate() {
                // A culled draw is neither asked about nor kept.
                if random(5) == 0 {
                    continue;
                }
                let (key, owner) = lod_draw_named(name);
                let level = history.level(order, key, owner);
                assert_eq!(level, plain.level(order, key, owner), "{frame} {order}");
                found += u32::from(level > 0);
                let next = if random(6) == 0 {
                    random(4) as u8
                } else {
                    level
                };
                history.keep(order, key, owner, next);
                plain.levels[order] = Some((key, owner, next));
            }
            let kept = history.levels.len();
            assert!(history.levels == plain.levels[..kept]);
            assert!(plain.levels[kept..].iter().all(Option::is_none));
        }
        assert!(found > 1000, "levels are remembered: {found}");
    }

    #[test]
    fn detail_history_only_touches_the_draws_that_moved() {
        let mut history = LodHistory::default();
        history.begin(2000);
        assert_eq!(history.heap_bytes(), 0, "no draw has detail levels");
        let mut frame = |mover: f32| {
            history.begin(2000);
            for order in 0..2000 {
                let x = if order == 700 { mover } else { order as f32 };
                let root = Mat4::from_translation(Vec3::new(x, 1.0, 0.0));
                let owner = DrawOwner::Stands(None, root.to_cols_array().map(f32::to_bits));
                let key = lod_draw_named(0).0;
                let level = history.level(order, key, owner);
                history.keep(order, key, owner, level.max(1));
            }
            history.changed.len()
        };
        assert_eq!(frame(0.25), 2000, "every draw is new");
        assert_eq!(frame(0.25), 0, "nothing moved");
        assert_eq!(frame(0.5), 1, "one draw moved");
        assert_eq!(frame(0.75), 1);
        assert_eq!(frame(0.75), 0);
    }

    #[test]
    fn shader_clock_keeps_millisecond_steps_for_three_hours() {
        for now in [1_000.0, 3_600.0, 10_800.0] {
            let step = shader_seconds(now + 0.001) - shader_seconds(now);
            assert!((step - 0.001).abs() <= 0.0005, "{now} s: {step}");
        }
    }

    /// The game's shaders read the raw clock: a mote's life is `fract(time * rate + seed)`
    /// and wind is `sin(time * 0.85)`. Neither may jump at the old 1024 s wrap or anywhere
    /// else in a three-hour session.
    #[test]
    fn raw_shader_clock_is_continuous_across_the_old_wrap() {
        for at in [1_024.0, 2_048.0, 8_192.0, 10_800.0] {
            for rate in [
                0.14_f32,
                0.29,
                0.85 / std::f32::consts::TAU,
                11.1 / std::f32::consts::TAU,
            ] {
                let step = largest_step(at, |now| (shader_seconds(now) * rate).fract());
                let expected = rate * FRAME as f32;
                assert!(
                    step < 2.0 * expected + 0.004,
                    "{rate} Hz jumped {step} cycles in one frame at {at} s"
                );
            }
        }
    }

    /// The split clock has no wrap to cross, including the raw clock's own at 16384 s
    /// and the whole-second counter's at 2^32 s.
    #[test]
    fn frame_phase_never_jumps_and_agrees_with_the_raw_clock() {
        for at in [1_024.0, SHADER_CLOCK_PERIOD, 65_536.0, 4_294_967_296.0] {
            for rate in [0.14_f32, 0.29, -0.85, 5.1, 11.1] {
                let step = largest_step(at, |now| frame_phase(now, rate));
                let expected = rate.abs() * FRAME as f32;
                assert!(
                    (step - expected).abs() < 1e-4,
                    "{rate} Hz stepped {step} cycles in one frame at {at} s, expected {expected}"
                );
            }
        }
        // Early in a session, where f32 `time * rate` is still exact enough to compare.
        for rate in [0.14_f32, 0.29, 5.1] {
            let now = 100.25;
            let raw = (now as f32 * rate).fract();
            let error = (frame_phase(now, rate) - raw).rem_euclid(1.0);
            assert!(error.min(1.0 - error) < 0.002, "{rate} Hz: {error}");
        }
    }
}

fn warmup_triangle() -> amper_assets::Model {
    use amper_assets::{Bounds, Indices, Mesh, Model, Primitive, Vertex};
    let positions = [[-0.7, -0.7, 0.5], [0.7, -0.7, 0.5], [0.0, 0.7, 0.5]];
    let vertices = positions
        .into_iter()
        .zip([[0, 0], [65535, 0], [0, 65535]])
        .map(|(position, uv)| Vertex {
            position,
            normal: [0, 0],
            tangent: [32766, 0],
            uv,
            joints: [0; 4],
            weights: [255, 0, 0, 0],
        })
        .collect();
    Model {
        meshes: vec![Mesh {
            name: "pipeline warmup".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: true,
            primitives: vec![Primitive {
                material: None,
                bounds: Bounds {
                    min: Vec3::new(-0.7, -0.7, 0.5),
                    max: Vec3::new(0.7, 0.7, 0.5),
                },
                vertices,
                indices: Indices::U16(vec![0, 1, 2, 2, 1, 0]),
                uv_scale: [1.0; 2],
                uv_offset: [0.0; 2],
                uv1: None,
                colors: vec![],
            }],
        }],
        ..Default::default()
    }
}

struct VariantBindings {
    revisions: (u64, Option<u64>),
    groups: Vec<Vec<BindGroup>>,
}

/// Model, mesh, primitive, material variant, detail level, and whether the instances are mirrored:
/// those need pipelines whose front faces wind the other way.
type DrawKey = (u32, usize, usize, Option<MaterialVariantId>, u8, bool);

// Winding selects a pipeline but does not identify a different primitive.
fn without_winding(mut key: DrawKey) -> DrawKey {
    key.5 = false;
    key
}

/// Who a draw is from one frame to the next, as far as its submission tells.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DrawOwner {
    /// A motion ID and the draw's place in it.
    Named(u64, usize),
    /// Where the draw stands and the rig that poses it.
    Stands(Option<RigId>, [u32; 16]),
}

impl DrawOwner {
    fn of(job: &Job, scene: &crate::Scene) -> Self {
        if let Some(&(id, slot)) = scene.motion_ids.get(&job.submission_slot) {
            return Self::Named(id, slot);
        }
        let (root, _) = job.instance.motion_transform();
        Self::Stands(
            scene.instances[job.submission_slot].rig,
            root.to_cols_array().map(f32::to_bits),
        )
    }
}

/// A draw and the detail level it had.
type LodEntry = (DrawKey, DrawOwner, u8);

/// The detail level each draw had, so that one between two thresholds keeps its own when others
/// join or leave in front of it.
#[derive(Default)]
struct LodHistory {
    /// By job order. Culled draws leave their entry as it was.
    levels: Vec<Option<LodEntry>>,
    /// `levels` as the frame found them.
    before: Vec<Option<LodEntry>>,
    /// The filled places of `before`, sorted by draw and then by place.
    sorted: Vec<u32>,
    /// The places where `levels` may differ from `before`.
    changed: Vec<u32>,
}

/// The draw an entry stands for, without its level.
fn lod_draw(entries: &[Option<LodEntry>], at: u32) -> Option<(&DrawKey, &DrawOwner)> {
    entries[at as usize]
        .as_ref()
        .map(|(key, owner, _)| (key, owner))
}

impl LodHistory {
    /// Brings `before` and `sorted` up to date with what the last frame changed. A frame in
    /// which every draw kept its place and level costs nothing here.
    fn begin(&mut self, orders: usize) {
        let Self {
            levels,
            before,
            sorted,
            changed,
        } = self;
        if before.len() > levels.len() {
            before.truncate(levels.len());
            sorted.retain(|&at| (at as usize) < levels.len());
        }
        before.resize(levels.len(), None);
        changed.sort_unstable();
        changed.dedup();
        // A new level alone leaves the draw where it is in `sorted`.
        changed.retain(|&at| {
            let Some(now) = levels.get(at as usize) else {
                return false;
            };
            let moved = lod_draw(before, at) != lod_draw(levels, at);
            before[at as usize] = *now;
            moved
        });
        if !changed.is_empty() {
            sorted.retain(|at| changed.binary_search(at).is_err());
            changed.retain(|&at| before[at as usize].is_some());
            changed
                .sort_unstable_by(|&a, &b| (lod_draw(before, a), a).cmp(&(lod_draw(before, b), b)));
            // Merge from the back, so that each kept index moves once.
            let mut end = sorted.len();
            sorted.resize(end + changed.len(), 0);
            for (left, &at) in changed.iter().enumerate().rev() {
                let from = sorted[..end].partition_point(|&other| {
                    (lod_draw(before, other), other) < (lod_draw(before, at), at)
                });
                sorted.copy_within(from..end, from + left + 1);
                sorted[from + left] = at;
                end = from;
            }
            changed.clear();
        }
        levels.truncate(orders);
    }

    /// The level this draw had. One that moved and has no motion ID is taken for the draw of the
    /// same primitive at its place in the list.
    fn level(&mut self, order: usize, key: DrawKey, owner: DrawOwner) -> u8 {
        let here = self
            .before
            .get(order)
            .copied()
            .flatten()
            .filter(|entry| entry.0 == key);
        if let Some((_, was, level)) = here
            && was == owner
        {
            return level;
        }
        let wanted = Some((&key, &owner));
        let first = self
            .sorted
            .partition_point(|&at| lod_draw(&self.before, at) < wanted);
        if let Some(&place) = self.sorted.get(first)
            && lod_draw(&self.before, place) == wanted
        {
            let at = place as usize;
            // Its old place must not answer for it later, unless another draw took that place.
            if self
                .levels
                .get(at)
                .is_some_and(|entry| *entry == self.before[at])
            {
                self.levels[at] = None;
                self.changed.push(place);
            }
            return self.before[at].map_or(0, |(_, _, level)| level);
        }
        match (owner, here) {
            (DrawOwner::Stands(..), Some((_, _, level))) => level,
            _ => 0,
        }
    }

    fn keep(&mut self, order: usize, key: DrawKey, owner: DrawOwner, level: u8) {
        // Grown on demand: a scene without detail levels keeps no history.
        if self.levels.len() <= order {
            self.levels.resize(order + 1, None);
        }
        let entry = Some((key, owner, level));
        if self.levels[order] != entry {
            self.levels[order] = entry;
            self.changed.push(order as u32);
        }
    }

    fn heap_bytes(&self) -> usize {
        use amper_client_core::vec_bytes;
        vec_bytes(&self.levels)
            + vec_bytes(&self.before)
            + vec_bytes(&self.sorted)
            + vec_bytes(&self.changed)
    }
}

/// Uploaded models by id. Structural edits invalidate the pipeline list. Mip and
/// vertex data updates keep the same programs, topology and conservative bounds.
struct Models {
    map: BTreeMap<u32, (u64, GpuModel)>,
    generation: u64,
}

impl Models {
    fn current(&self, assets: &Assets, id: ModelId, revision: Option<u64>) -> Option<&GpuModel> {
        let (uploaded, model) = self.get(&id.0)?;
        (*uploaded == u64::MAX
            || Some(*uploaded) == revision
            || model.is_streaming()
                && revision.is_none()
                && !assets.revision_unloaded(id, *uploaded))
        .then_some(model)
    }

    fn new(map: BTreeMap<u32, (u64, GpuModel)>) -> Self {
        Self { map, generation: 0 }
    }

    fn insert(&mut self, id: u32, revision: u64, mut model: GpuModel) {
        self.generation += 1;
        model.world_generation = self.generation;
        self.map.insert(id, (revision, model));
    }

    fn edit(&mut self) -> &mut BTreeMap<u32, (u64, GpuModel)> {
        self.generation += 1;
        &mut self.map
    }
}

impl std::ops::Deref for Models {
    type Target = BTreeMap<u32, (u64, GpuModel)>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

/// How long the models that arrive for a static world on screen are collected, while others are
/// still missing. Each time, all its primitives are sorted and uploaded again.
const WORLD_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

/// The static world's primitives, resolved once and kept in batch order. A frame tests the
/// bounds of those in the chunks a view can see and appends the ones that reach one.
#[derive(Default)]
struct WorldJobs {
    /// Unset while a resolve is unfinished.
    resolved: bool,
    world: Option<usize>,
    /// The world's revision when `jobs` was resolved.
    revision: u64,
    /// Generation of each model the world uses, or None while unavailable.
    models: Vec<(ModelId, Option<u64>)>,
    /// A model became available that `jobs` does not have yet.
    arrived: bool,
    /// When `jobs` was resolved.
    at: Option<Instant>,
    #[cfg(test)]
    test_time: Option<Instant>,
    /// The index into `models` of each world mesh.
    slots: Vec<u32>,
    jobs: Vec<WorldJob>,
    /// Which of `jobs` a frame has to test.
    chunks: world_chunks::WorldChunks,
    /// `jobs`' instance data, in the same order, uploaded once when the world resolves.
    instances: Vec<Instance>,
}

impl WorldJobs {
    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.test_time {
            return now;
        }
        Instant::now()
    }

    /// Whether the models that arrived wait for others: something of the world is on screen,
    /// models are still missing, and the last resolve is less than [`WORLD_PAUSE`] ago.
    fn waits(&self, now: Instant) -> bool {
        !self.jobs.is_empty()
            && self.models.iter().any(|(_, model)| model.is_none())
            && self
                .at
                .is_some_and(|at| now.saturating_duration_since(at) < WORLD_PAUSE)
    }
}

struct WorldJob {
    key: DrawKey,
    /// Carries the look the world was built with.
    instance: Instance,
    /// The world mesh, which a frame's look override names.
    mesh: usize,
    /// The primitive's bounding sphere in the world.
    center: Vec3,
    radius: f32,
    /// See [`Program::reach`].
    reach: [f32; 2],
    can_occlude: bool,
    transparent: bool,
    /// Position in the order the world's meshes expand in.
    order: usize,
}

/// The LOD a model has that is nearest the one asked for, the finer on a tie.
fn nearest_lod(model: &GpuModel, lod: crate::Lod) -> Option<u8> {
    let requested = lod as u8;
    model
        .meshes
        .iter()
        .map(|mesh| mesh.lod)
        .min_by_key(|lod| (lod.abs_diff(requested), *lod))
}

/// A sphere holding the bind-pose bounds of every skinned primitive of one LOD of a model.
fn bind_sphere(model: &GpuModel, lod: u8) -> (Vec3, f32) {
    let mut low = Vec3::splat(f32::INFINITY);
    let mut high = Vec3::splat(f32::NEG_INFINITY);
    let skinned = model
        .meshes
        .iter()
        .filter(|mesh| mesh.skinned && mesh.lod == lod);
    for primitive in skinned.flat_map(|mesh| &mesh.primitives) {
        low = low.min(primitive.center - primitive.radius);
        high = high.max(primitive.center + primitive.radius);
    }
    ((low + high) * 0.5, low.distance(high) * 0.5)
}

/// A sphere that holds a skinned mesh wherever its pose puts it. A skinned vertex is a
/// weighted mean of the places each joint would carry it to, so it lies within the spheres
/// the joints carry the bind bounds to; this is one sphere around all of those. `transform`
/// The sphere is in the palette's space: the world, or the model for a shared pose.
fn posed_sphere(joints: &[Mat4], bind: (Vec3, f32)) -> (Vec3, f32) {
    let mut low = Vec3::splat(f32::INFINITY);
    let mut high = Vec3::splat(f32::NEG_INFINITY);
    let mut scale = 0.0_f32;
    for joint in joints {
        let center = joint.transform_point3(bind.0);
        low = low.min(center);
        high = high.max(center);
        scale = scale.max(stretch_squared(joint));
    }
    (
        (low + high) * 0.5,
        low.distance(high) * 0.5 + bind.1 * scale.sqrt(),
    )
}

/// Bound squared stretch by the largest absolute row sum of AᵀA.
/// This includes shear and is exact for orthogonal columns.
pub(crate) fn stretch_squared(matrix: &Mat4) -> f32 {
    let x = matrix.x_axis.truncate();
    let y = matrix.y_axis.truncate();
    let z = matrix.z_axis.truncate();
    let xy = x.dot(y).abs();
    let xz = x.dot(z).abs();
    let yz = y.dot(z).abs();
    (x.length_squared() + xy + xz)
        .max(y.length_squared() + xy + yz)
        .max(z.length_squared() + xz + yz)
}

/// A sphere once `transform` places it.
fn placed(transform: Mat4, (center, radius): (Vec3, f32)) -> (Vec3, f32) {
    (
        transform.transform_point3(center),
        radius * stretch_squared(&transform).sqrt(),
    )
}

/// The sphere around a rigid primitive's bounds once `transform` places it.
fn placed_sphere(transform: Mat4, primitive: &GpuPrimitive) -> (Vec3, f32) {
    placed(transform, (primitive.center, primitive.radius))
}

/// Whether any pass of a program with this reach draws a sphere with this clearance.
fn reaches_a_view(clearance: &[f32; VIEWS], reach: [f32; 2], cascades: usize) -> bool {
    clearance[0] + reach[0] >= 0.0
        || clearance[1..=cascades]
            .iter()
            .any(|clearance| clearance + reach[1] >= 0.0)
}

#[derive(Clone, Copy)]
struct Job {
    lod_pose: Option<(Vec3, f32)>,
    // Stable when earlier submissions change LOD, parts or availability.
    submission_slot: usize,
    key: DrawKey,
    instance: Instance,
    /// Index in the active world's uploaded instance data, or [`Job::DYNAMIC`] when this
    /// instance must be written into the frame's own instance buffer.
    static_index: u32,
    depth: f32,
    /// See [`Visibility::clearance`].
    clearance: [f32; VIEWS],
    order: usize,
}

impl Job {
    /// A job the frame's own instance data holds.
    const DYNAMIC: u32 = u32::MAX;

    fn is_static(&self) -> bool {
        self.static_index != Self::DYNAMIC
    }
}

/// The main view, then one view per shadow cascade.
const VIEWS: usize = 1 + 4 + 12; // Camera, sun cascades and local faces.

// World space keeps this rejection conservative across camera projections,
// including spheres crossing the near plane. Zero w leaves ordinary views alone.
fn local_bounds(lights: &[[f32; 4]]) -> [[f32; 4]; 2] {
    if lights.is_empty() {
        return [[0.; 4]; 2];
    }
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for &[x, y, z, r] in lights {
        let center = Vec3::new(x, y, z);
        lo = lo.min(center - Vec3::splat(r));
        hi = hi.max(center + Vec3::splat(r));
    }
    [lo.extend(1.).to_array(), hi.extend(1.).to_array()]
}

#[test]
fn local_bounds_include_every_selected_sphere() {
    assert_eq!(local_bounds(&[]), [[0.; 4]; 2]);
    assert_eq!(
        local_bounds(&[[-2., 3., 4., 1.], [2., -1., 1., 2.]]),
        [[-3., -3., -1., 1.], [4., 4., 5., 1.]]
    );
}

#[test]
fn decal_gpu_uniform_budget() {
    // Include dynamic-offset padding and every cascade copy in the GPU cost.
    let bytes = size_of::<Uniforms>();
    assert_eq!(size_of::<[u32; 4]>(), 16);
    let original = bytes - size_of::<[u32; 4]>();
    let stride = |n: usize| n.next_multiple_of(256);
    let delta = (stride(bytes) - stride(original)) * FrameUniforms::FRAME_RANGES;
    assert!(delta <= 12 * 1024, "{delta} added bytes per camera");
    assert!(bytes <= 16 * 1024, "WebGL2 uniform block limit");
}

/// Bounding planes of the frame's views, normals pointing inward and of unit length.
struct Visibility {
    main: [glam::Vec4; 6],
    /// The sides of each cascade. A caster between the light and the cascade still shadows it,
    /// and the caster pass clamps it onto the near plane, so depth is not tested.
    cascades: [[glam::Vec4; 4]; 4],
    count: usize,
    /// The shadow vertex stage moves casters by its bias: at most this far, per cascade.
    cascade_slack: [f32; 4],
    local: [[glam::Vec4; 6]; 12],
    faces: usize,
    /// The main view's eye, for the draw-distance test.
    eye: Option<Vec3>,
    /// The main view's draw distance in metres, or `None` to draw to the far plane.
    draw_distance: Option<f32>,
}

impl Visibility {
    fn new(
        view_projection: Mat4,
        shadow: &ShadowFrame,
        settings: ShadowSettings,
        eye: Option<Vec3>,
        draw_distance: Option<f32>,
    ) -> Self {
        let sides = |clip: Mat4| {
            let (x, y, w) = (clip.row(0), clip.row(1), clip.row(3));
            [w + x, w - x, w + y, w - y].map(unit_plane)
        };
        let [left, right, bottom, top] = sides(view_projection);
        let (z, w) = (view_projection.row(2), view_projection.row(3));
        // An infinite far plane has no direction. Leave out a depth plane too weak to trust.
        let floor = 1e-4 * (w + view_projection.row(0)).truncate().length();
        let depth = |plane: glam::Vec4| {
            if plane.truncate().length() > floor {
                unit_plane(plane)
            } else {
                ALWAYS_INSIDE
            }
        };
        Self {
            main: [left, right, bottom, top, depth(z), depth(w - z)],
            count: settings.count,
            local: [[glam::Vec4::ZERO; 6]; 12],
            faces: 0,
            cascades: std::array::from_fn(|i| sides(shadow.cascades[i].clip)),
            cascade_slack: std::array::from_fn(|i| {
                // The larger of the two caster bias factors `write_uniforms` can apply.
                (settings.depth_bias.abs() + settings.normal_bias.abs())
                    * 2.5
                    * shadow.cascades[i].texel_size.abs()
            }),
            eye: eye.filter(|eye| eye.is_finite()),
            draw_distance,
        }
    }

    /// How far a sphere is from leaving each view: negative when it lies wholly outside,
    /// by that distance. A pass draws the instance when its slack covers the shortfall.
    fn clearance(&self, center: Vec3, radius: f32) -> [f32; VIEWS] {
        let view_center = center.extend(1.0);
        self.each_view(
            |plane| plane.dot(view_center),
            radius,
            |eye| center.distance(eye),
        )
    }

    /// The clearance of something `radius` thick, from how far it is inside a plane and how
    /// far it is from the eye.
    #[inline(always)]
    fn each_view(
        &self,
        inside_plane: impl Fn(glam::Vec4) -> f32,
        radius: f32,
        eye_distance: impl Fn(Vec3) -> f32,
    ) -> [f32; VIEWS] {
        let inside = |planes: &[glam::Vec4]| {
            planes
                .iter()
                .map(|&plane| inside_plane(plane))
                .fold(f32::INFINITY, f32::min)
        };
        // A sphere past the draw distance leaves the main view even inside its frustum.
        let main = match (self.eye, self.draw_distance) {
            (Some(eye), Some(distance)) => {
                (inside(&self.main) + radius).min(distance - (eye_distance(eye) - radius))
            }
            _ => inside(&self.main) + radius,
        };
        let mut clearance = [main; VIEWS];
        for (i, value) in clearance[1..].iter_mut().take(self.count).enumerate() {
            *value = inside(&self.cascades[i]) + radius + self.cascade_slack[i];
        }
        for (i, planes) in self.local[..self.faces].iter().enumerate() {
            clearance[self.count + 1 + i] = inside(planes) + radius;
        }
        // A bound that is not a number must never hide anything.
        clearance.map(|value| if value.is_nan() { f32::INFINITY } else { value })
    }
}

const ALWAYS_INSIDE: glam::Vec4 = glam::Vec4::new(0.0, 0.0, 0.0, f32::MAX);

fn unit_plane(plane: glam::Vec4) -> glam::Vec4 {
    let length = plane.truncate().length();
    if length > 0.0 && length.is_finite() {
        plane / length
    } else {
        ALWAYS_INSIDE
    }
}

/// How a pass reads the instances it selects from a batch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reads {
    /// One draw whose result does not depend on the order of its instances.
    AnyOrder,
    /// One draw that must see its instances in the order of the batch.
    InOrder,
    /// One draw per instance, found by its place in the batch.
    Each,
}

impl Reads {
    /// A shadow pass has no colour target, and a depth test that keeps the nearer sample, or
    /// the farther, ends on the same depth in any order. Every other pass can show the order
    /// where two instances tie in depth, blend or write stencil.
    fn of(state: &MaterialPass) -> Self {
        use CompareFunction::{Greater, GreaterEqual, Less, LessEqual};
        let settles = !state.depth_write
            || matches!(
                state.depth_compare,
                Less | LessEqual | Greater | GreaterEqual
            );
        match state.phase {
            MaterialPhase::Transparent => Self::Each,
            MaterialPhase::Shadow if settles && !state.stencil.is_enabled() => Self::AnyOrder,
            _ => Self::InOrder,
        }
    }
}

// The stock entry points take only vertex attributes, even in a module
// that also defines a custom entry point with an instance index.
fn reads_instance_index(program: &Program, state: &MaterialPass) -> bool {
    program.reads_instance_index && !matches!(state.vertex, "mesh_vertex" | "shadow_vertex")
}

fn group_shadow(program: &Program, state: &MaterialPass) -> bool {
    Reads::of(state) == Reads::AnyOrder && !reads_instance_index(program, state)
}

/// Whether a pass only keeps the nearest depth. Passes like this give the same depth whatever
/// order they draw in, also among each other.
fn nearest_wins(state: &MaterialPass) -> bool {
    Reads::of(state) == Reads::AnyOrder
        && matches!(
            state.depth_compare,
            CompareFunction::Less | CompareFunction::LessEqual
        )
}

/// Orders the frame's draws by pass, then by model. Shadows go by pipeline first when their
/// order cannot show: changing the pipeline costs more than anything else in a draw.
fn sort_draws(draws: &mut [Draw]) {
    let by_pipeline = draws
        .iter()
        .all(|draw| draw.phase != MaterialPhase::Shadow || draw.nearest_wins);
    draws.sort_unstable_by_key(|draw| {
        let group = if by_pipeline && draw.phase == MaterialPhase::Shadow {
            (draw.program, draw.pipeline, draw.key.5)
        } else {
            (0, 0, false)
        };
        (
            draw.phase,
            group,
            without_winding(draw.key),
            draw.pipeline,
            draw.view,
            draw.order,
            draw.instance,
        )
    });
}

/// A shadow pass draws once per cascade; every other pass draws the main view.
fn pass_views(state: &MaterialPass, cascades: usize) -> std::ops::Range<usize> {
    if state.phase == MaterialPhase::Shadow {
        1..1 + cascades
    } else {
        0..1
    }
}

/// The groups a batch's instances are written in, then the group of the ones no shared run holds.
const GROUPS: usize = 5;
const UNPLACED: usize = GROUPS - 1;

/// The selectors that take a job, and the group the job is written in.
#[derive(Clone, Copy)]
struct Pick {
    mask: u32,
    group: u8,
}

/// The instances of a batch that its passes draw in one view with one filter and one slack.
#[derive(Clone, Copy)]
struct Selector {
    view: usize,
    filter: Option<InstanceFilter>,
    slack: f32,
    reads: Reads,
    count: u32,
    /// How many of its instances each group holds.
    groups: [u32; GROUPS],
    /// The written groups that hold exactly its instances, first and last.
    span: Option<(usize, usize)>,
    /// Where its instances start in the frame's instance data.
    start: u32,
    /// Whether it draws `runs` of the uploaded world instances instead of the frame's data.
    static_instance: bool,
    /// Its first entry in the batch's world runs, and one past its last.
    runs: (usize, usize),
}

impl Selector {
    fn new(view: usize, state: &MaterialPass) -> Self {
        Self {
            view,
            filter: state.instance_filter,
            slack: cull_slack(state.vertex_slack),
            reads: Reads::of(state),
            count: 0,
            groups: [0; GROUPS],
            span: None,
            start: 0,
            static_instance: false,
            runs: (0, 0),
        }
    }

    /// How many runs of the uploaded world are worth drawing before a copy costs less. Copying
    /// and uploading an instance takes some 30 ns, one more draw 0.3 to 1 µs in each pass that
    /// shares the selector, so a further run has to save at least 32 instances. The limit of
    /// eight bounds what every later walk over the frame's draws reads.
    fn most_runs(&self) -> usize {
        (1 + self.count as usize / 32).min(8)
    }

    fn same(&self, other: &Self) -> bool {
        self.view == other.view
            && self.filter == other.filter
            && self.slack.to_bits() == other.slack.to_bits()
            && self.reads == other.reads
    }

    fn selects(&self, job: &Job) -> bool {
        self.filter
            .is_none_or(|filter| filter.matches(job.instance.payload))
            && job.clearance[self.view] + self.slack >= 0.0
    }

    /// The selector's bit in a pick. A batch with more selectors than bits tests the rest again.
    fn bit(index: usize) -> u32 {
        1u32.checked_shl(index as u32).unwrap_or(0)
    }

    fn picked(&self, index: usize, pick: &Pick, job: &Job) -> bool {
        match Self::bit(index) {
            0 => self.selects(job),
            bit => pick.mask & bit != 0,
        }
    }

    /// The groups this selector's instances fill, when they fill whole groups with nothing
    /// else between them.
    fn span(&self, sizes: &[u32; GROUPS]) -> Option<(usize, usize)> {
        let held: u32 = self.groups[..UNPLACED].iter().sum();
        if self.count == 0 || held != self.count {
            return None;
        }
        let first = self.groups.iter().position(|&held| held > 0)?;
        let last = self.groups[..UNPLACED].iter().rposition(|&held| held > 0)?;
        (first..=last)
            .all(|group| self.groups[group] == sizes[group])
            .then_some((first, last))
    }
}

/// Groups a batch so that the instances of as many selectors as possible lie in one run each,
/// and are uploaded once. The instances the ordered passes draw form one group, kept in
/// submission order. Up to two order-free selectors that take all of that group or none of it
/// have their other instances placed beside it or apart from it.
fn lay_out(selectors: &mut [Selector], picks: &mut [Pick], sizes: &mut [u32; GROUPS]) {
    let bits = |reads| {
        let selectors = selectors.iter().enumerate();
        selectors
            .filter(|(_, selector)| selector.reads == reads)
            .fold(0, |bits, (index, _)| bits | Selector::bit(index))
    };
    let (ordered, free) = (bits(Reads::InOrder), bits(Reads::AnyOrder));
    let mut middle = 0;
    let mut inside = [0u32; 32];
    for pick in picks.iter().filter(|pick| pick.mask & ordered != 0) {
        middle += 1;
        let mut mask = pick.mask & free;
        while mask != 0 {
            inside[mask.trailing_zeros() as usize] += 1;
            mask &= mask - 1;
        }
    }
    // The two largest are placed, so a selector that takes the whole batch always is.
    let mut placed = [(0u32, false, 0u32); 2];
    for (index, selector) in selectors.iter().enumerate().take(32) {
        let attached = middle > 0 && inside[index] == middle;
        if free & Selector::bit(index) == 0 || inside[index] != 0 && !attached {
            continue;
        }
        let mut entry = (Selector::bit(index), attached, selector.count);
        for slot in &mut placed {
            if entry.2 > slot.2 {
                std::mem::swap(&mut entry, slot);
            }
        }
    }
    let [(a, a_attached, _), (b, b_attached, _)] = placed;
    // Group of: only the first selector, both, only the second, the ordered passes.
    let [a_only, both, b_only, ordered_group] = match (a_attached, b_attached) {
        (true, true) => [0, 1, 3, 2],
        (true, false) => [2, 1, 0, 3],
        (false, true) => [0, 1, 2, 3],
        (false, false) => [1, 2, 3, 0],
    };
    for pick in picks.iter_mut() {
        pick.group = if pick.mask & ordered != 0 {
            ordered_group
        } else {
            match (pick.mask & a != 0, pick.mask & b != 0) {
                (true, false) => a_only,
                (true, true) => both,
                (false, true) => b_only,
                (false, false) => UNPLACED as u8,
            }
        };
        let group = usize::from(pick.group);
        sizes[group] += 1;
        let mut mask = pick.mask;
        while mask != 0 {
            selectors[mask.trailing_zeros() as usize].groups[group] += 1;
            mask &= mask - 1;
        }
    }
}

/// Places one selector's instances for a static world batch. Up to `most` runs of the uploaded
/// instances are added to `runs`, in ascending order. Otherwise the instances are copied into
/// the frame's own data, and the result is false.
fn place_world_selector(
    instance_data: &mut Vec<Instance>,
    runs: &mut Vec<(u32, u32)>,
    jobs: &[Job],
    picks: &[Pick],
    index: usize,
    selector: &Selector,
    most: usize,
) -> bool {
    let picked = || {
        jobs.iter()
            .zip(picks)
            .filter(|(job, pick)| selector.picked(index, pick, job))
            .map(|(job, _)| job)
    };
    let first = runs.len();
    for job in picked() {
        if let Some((start, count)) = runs[first..].last_mut()
            && *start + *count == job.static_index
        {
            *count += 1;
            continue;
        }
        if runs.len() - first == most {
            runs.truncate(first);
            instance_data.extend(picked().map(|job| job.instance));
            return false;
        }
        runs.push((job.static_index, 1));
    }
    true
}

/// Whether a pass ends on the same picture in any order, except where parts of two instances
/// tie in depth: it keeps the nearer or the farther sample, and neither blends nor counts.
fn settles_by_depth(state: &MaterialPass) -> bool {
    use CompareFunction::{Greater, GreaterEqual, Less, LessEqual};
    state.phase != MaterialPhase::Transparent
        && state.depth_write
        && state.blend.is_none()
        && !state.stencil.is_enabled()
        && matches!(
            state.depth_compare,
            Less | LessEqual | Greater | GreaterEqual
        )
}

/// Numbers places so that near ones mostly get near numbers: the bits of the three coordinates
/// take turns, 1024 steps along the longest side of the box around `jobs`.
fn placer(jobs: &[WorldJob]) -> impl Fn(Vec3) -> u32 + use<> {
    let (mut low, mut high) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
    for job in jobs.iter().filter(|job| job.center.is_finite()) {
        low = low.min(job.center);
        high = high.max(job.center);
    }
    let steps = 1024.0 / (high - low).max_element().max(f32::MIN_POSITIVE);
    move |center| {
        // The cast sends what is not a number to zero and clamps the rest.
        let cells = ((center - low) * steps).to_array();
        let cells = cells.map(|cell| (cell as u32).min(1023));
        let mut place = 0u32;
        for bit in (0..10u32).rev() {
            for cell in cells {
                place = (place << 1) | ((cell >> bit) & 1);
            }
        }
        place
    }
}

struct Draw {
    scatter: Option<usize>,
    key: DrawKey,
    program: usize,
    pipeline: usize,
    /// See [`nearest_wins`].
    nearest_wins: bool,
    phase: MaterialPhase,
    queue: i32,
    depth: f32,
    instance: u32,
    count: u32,
    /// Whether `instance` indexes the uploaded world instances instead of the frame's data.
    static_instance: bool,
    order: usize,
    /// Index into a job's clearance: the main view, or one plus the shadow cascade.
    view: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TransparentSource {
    SceneMultiply,
    Material(usize),
    Contributor(usize),
}

#[derive(Clone, Copy)]
struct TransparentJob {
    queue: i32,
    depth: f32,
    order: usize,
    source: TransparentSource,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    view_projection: Mat4,
    inverse_view_projection: Mat4,
    view: Mat4,
    eye: [f32; 4],
    size_time: [f32; 4],
    sun_direction: [f32; 4],
    sun_color: [f32; 4],
    extra_direction: [[f32; 4]; 4],
    extra_color: [[f32; 4]; 4],
    sh: [[f32; 4]; 9],
    shadow_clip: [Mat4; 4],
    shadow_spheres: [[f32; 4]; 4],
    shadow_filter: [f32; 4],
    penumbra_scale: [f32; 4],
    shadow_settings: [f32; 4],
    caster_bias: [f32; 4],
    point_meta: [u32; 4],
    point_geometry: [[f32; 4]; 32],
    point_color: [[f32; 4]; 32],
    cones: [[f32; 4]; 32],
    shadow_offsets: [[f32; 4]; 2],
    decals: [u32; 4],
    local_clip: [Mat4; 12],
    cone_widths: [f32; 32],
    local_bounds: [[f32; 4]; 2],
    gi: [[f32; 4]; 12],
    gi_tail: [[[f32; 4]; 32]; 23],
    gi_end: [[f32; 4]; 20],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct EffectUniforms {
    view_projection: Mat4,
    inverse_view_projection: Mat4,
    eye: [f32; 4],
    ssao: [f32; 4],
    contact: [f32; 4],
    contact_fade: [f32; 4],
    ao_flags: [u32; 4],
    multiply: [f32; 4],
    mask_uv: [f32; 4],
    scene_focus_rim: [f32; 4],
    scene_tint_strength: [f32; 4],
    scene_multiply_params: [f32; 4],
    previous_vp: Mat4,
    previous_inverse: Mat4,
}

/// The atlases of baked light in use, for the views that draw with the same bake. They belong
/// to those views: the last one to go frees the texture.
type BakeAtlases = Vec<(
    std::sync::Weak<amper_assets::bake::BakedGi>,
    std::sync::Weak<TextureView>,
)>;

/// Frame, shadow cascade, and game uniforms share one buffer. Each bind
/// group still sees an independently aligned frame range and the same game range.
struct FrameUniforms {
    grid: crate::decal::Grid,
    bake: Option<std::sync::Weak<amper_assets::bake::BakedGi>>,
    atlas: Arc<TextureView>,
    buffer: Buffer,
    bytes: Vec<u8>,
    stride: usize,
    game_size: usize,
    effects_offset: usize,
    pending_shadows: u32,
    uploaded: usize,
}

#[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
impl FrameUniforms {
    const FRAME_RANGES: usize = 5 + 12;

    fn atlas(device: &Device, side: u32) -> Texture {
        device.create_texture(&TextureDescriptor {
            label: Some("RGBM diffuse atlas"),
            size: Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    fn sync_bake(&mut self, gpu: &GpuCx<'_>, scene: &Scene, shared: &mut BakeAtlases) -> bool {
        let next = scene.baked_gi.as_ref().filter(|gi| gi.layout().side > 0);
        match (&self.bake, next) {
            (None, None) => return false,
            (Some(old), Some(current)) if old.as_ptr() == Arc::as_ptr(current) => return false,
            _ => {}
        }
        self.bake = next.map(Arc::downgrade);
        shared.retain(|(bake, atlas)| bake.strong_count() > 0 && atlas.strong_count() > 0);
        let known = next.and_then(|gi| {
            let (_, atlas) = shared
                .iter()
                .find(|(bake, _)| bake.as_ptr() == Arc::as_ptr(gi))?;
            atlas.upgrade()
        });
        if let Some(atlas) = known {
            self.atlas = atlas;
            return true;
        }
        let side = next.map_or(1, |gi| gi.layout().side as u32);
        let texture = Self::atlas(gpu.device, side);
        if let Some(gi) = next {
            gpu.queue.write_texture(
                texture.as_image_copy(),
                gi.atlas(),
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(side * 4),
                    rows_per_image: None,
                },
                texture.size(),
            );
        }
        self.atlas = Arc::new(texture.create_view(&Default::default()));
        if let Some(gi) = next {
            shared.push((Arc::downgrade(gi), Arc::downgrade(&self.atlas)));
        }
        true
    }

    fn new(device: &Device, game_size: u64, usages: Vec<amper_assets::TextureUsage>) -> Self {
        let alignment = device.limits().min_uniform_buffer_offset_alignment as usize;
        let stride = size_of::<Uniforms>().div_ceil(alignment) * alignment;
        let effects_offset =
            Self::FRAME_RANGES * stride + (game_size as usize).div_ceil(alignment) * alignment;
        let total = effects_offset + size_of::<EffectUniforms>();
        Self {
            grid: crate::decal::Grid::new(device, usages),
            bake: None,
            atlas: Arc::new(Self::atlas(device, 1).create_view(&Default::default())),
            buffer: buffer(
                device,
                "scene uniforms",
                total as u64,
                BufferUsages::UNIFORM,
            ),
            bytes: vec![0; total],
            stride,
            game_size: game_size as usize,
            effects_offset,
            pending_shadows: 0,
            uploaded: 0,
        }
    }

    // Pack the main view next to game and effect data for one contiguous write.
    fn frame_offset(&self, index: usize) -> usize {
        (Self::FRAME_RANGES - 1 - index) * self.stride
    }

    fn upload(&mut self, queue: &Queue) {
        // A single queue write avoids per-face staging allocations for
        // small shadow sets. Split only when padding would exceed budget.
        let last = (u32::BITS - self.pending_shadows.leading_zeros()).saturating_sub(1);
        let start = self.frame_offset(last as usize);
        if self.bytes.len() - start < 128 * 1024 {
            queue.write_buffer(&self.buffer, start as u64, &self.bytes[start..]);
            self.uploaded = self.bytes.len() - start;
            self.pending_shadows = 0;
            return;
        }
        let main = self.frame_offset(0);
        queue.write_buffer(&self.buffer, main as u64, &self.bytes[main..]);
        self.uploaded = self.bytes.len() - main;
        // Each shadow binding reserves a complete frame, but its probe
        // storage stays zero. Skip inactive faces and the large GI tail.
        let len = std::mem::offset_of!(Uniforms, gi_tail);
        for index in 1..Self::FRAME_RANGES {
            if self.pending_shadows & (1 << index) != 0 {
                let start = self.frame_offset(index);
                queue.write_buffer(&self.buffer, start as u64, &self.bytes[start..start + len]);
                self.uploaded += len;
            }
        }
        self.pending_shadows = 0;
    }

    fn set_frame(&mut self, index: usize, uniform: &Uniforms) {
        let start = self.frame_offset(index);
        if index != 0 {
            self.pending_shadows |= 1 << index;
        }
        // The GPU fills the probe array after this upload.
        let len = std::mem::offset_of!(Uniforms, gi_tail);
        self.bytes[start..start + len].copy_from_slice(&bytemuck::bytes_of(uniform)[..len]);
    }

    fn set_game(&mut self, bytes: &[u8]) {
        let start = Self::FRAME_RANGES * self.stride;
        self.bytes[start..start + bytes.len()].copy_from_slice(bytes);
        self.bytes[start + bytes.len()..start + self.game_size].fill(0);
    }

    fn set_effects(&mut self, effects: &EffectUniforms) {
        self.bytes[self.effects_offset..].copy_from_slice(bytemuck::bytes_of(effects));
    }

    fn effects_binding(&self) -> BindingResource<'_> {
        self.bind(self.effects_offset, size_of::<EffectUniforms>())
    }

    fn bind(&self, offset: usize, size: usize) -> BindingResource<'_> {
        BindingResource::Buffer(BufferBinding {
            buffer: &self.buffer,
            offset: offset as u64,
            size: BufferSize::new(size as u64),
        })
    }
}

enum Palette {
    Buffer(Buffer),
    Texture(Texture, TextureView),
}

impl Palette {
    fn new(device: &Device, texture: bool, capacity: usize) -> Self {
        if texture {
            let palette = amper_client_core::heap_scope!(
                Wgpu,
                device.create_texture(&TextureDescriptor {
                    label: Some("joint palette"),
                    size: extent([1024, capacity.div_ceil(256) as u32]),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format: TextureFormat::Rgba32Float,
                    usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                    view_formats: &[],
                })
            );
            let view = palette.create_view(&Default::default());
            Self::Texture(palette, view)
        } else {
            Self::Buffer(buffer(
                device,
                "joint palette",
                (capacity * size_of::<Mat4>()) as u64,
                BufferUsages::STORAGE,
            ))
        }
    }

    fn capacity(&self) -> usize {
        match self {
            Self::Buffer(buffer) => buffer.size() as usize / size_of::<Mat4>(),
            Self::Texture(texture, _) => texture.height() as usize * 256,
        }
    }

    fn bind(
        &self,
        device: &Device,
        layouts: &Layouts,
        uniforms: &FrameUniforms,
    ) -> [BindGroup; FrameUniforms::FRAME_RANGES] {
        frame_groups(device, layouts, uniforms, self)
    }

    /// Grows the palette when the frame publishes more joints than it can hold.
    fn ensure_capacity(&mut self, device: &Device, palettes: &PaletteArena) -> bool {
        let end = published_end(palettes);
        if end <= self.capacity() {
            return false;
        }
        let texture = matches!(self, Self::Texture(..));
        let capacity = grown_palette_capacity(self.capacity(), end, palettes.matrices().len());
        *self = Self::new(device, texture, capacity);
        true
    }

    fn upload_frame(
        &mut self,
        gpu: &GpuCx<'_>,
        layouts: &Layouts,
        uniforms: &FrameUniforms,
        groups: &mut [BindGroup; FrameUniforms::FRAME_RANGES],
        palettes: &PaletteArena,
    ) -> usize {
        if self.ensure_capacity(gpu.device, palettes) {
            *groups = self.bind(gpu.device, layouts, uniforms);
        }
        self.upload_ranges(gpu.queue, palettes)
    }

    fn upload_ranges(&self, queue: &Queue, palettes: &PaletteArena) -> usize {
        palettes
            .published_ranges()
            .map(|(base, joints)| {
                self.upload(queue, base, joints);
                size_of_val(joints)
            })
            .sum()
    }

    fn upload(&self, queue: &Queue, mut base: usize, mut matrices: &[Mat4]) {
        match self {
            Self::Buffer(buffer) => amper_client_core::heap_scope!(
                Wgpu,
                queue.write_buffer(
                    buffer,
                    (base * size_of::<Mat4>()) as u64,
                    bytemuck::cast_slice(matrices),
                )
            ),
            Self::Texture(image, _) => {
                while !matrices.is_empty() {
                    let column = base % 256;
                    let count = if column == 0 && matrices.len() >= 256 {
                        matrices.len() / 256 * 256
                    } else {
                        matrices.len().min(256 - column)
                    };
                    let width = count.min(256) as u32 * 4;
                    let height = count.div_ceil(256) as u32;
                    amper_client_core::heap_scope!(
                        Wgpu,
                        queue.write_texture(
                            TexelCopyTextureInfo {
                                texture: image,
                                mip_level: 0,
                                origin: Origin3d {
                                    x: column as u32 * 4,
                                    y: (base / 256) as u32,
                                    z: 0,
                                },
                                aspect: TextureAspect::All,
                            },
                            bytemuck::cast_slice(&matrices[..count]),
                            TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(width * 16),
                                rows_per_image: Some(height),
                            },
                            extent([width, height]),
                        )
                    );
                    base += count;
                    matrices = &matrices[count..];
                }
            }
        }
    }
}

/// The joint capacity for a palette that must hold `end` joints. Units publish into higher
/// arena slots one at a time as a match fills, and every growth recreates the palette and
/// the bind groups that read it. Doubling bounds that to a few times per arena; the arena's
/// own size is the most a palette can ever need.
fn grown_palette_capacity(current: usize, end: usize, arena: usize) -> usize {
    end.max(current.saturating_mul(2).min(arena))
}

#[cfg(test)]
#[test]
fn the_joint_palette_grows_a_few_times_as_an_arena_fills() {
    // 512 rigs of 64 joints, published one rig at a time.
    let arena = 512 * 64;
    let mut capacity = 256;
    let mut growths = 0;
    for rigs in 1..=512 {
        let end = rigs * 64;
        if end > capacity {
            capacity = grown_palette_capacity(capacity, end, arena);
            growths += 1;
            assert!(capacity >= end);
            assert!(capacity <= arena);
        }
    }
    assert_eq!(capacity, arena);
    assert!(growths <= 8, "{growths} growths");
    // A frame that jumps past double gets what it needs, even past a stale arena size.
    assert_eq!(grown_palette_capacity(256, 4096, 32_768), 4096);
    assert_eq!(grown_palette_capacity(256, 600, 512), 600);
}

fn published_end(palettes: &PaletteArena) -> usize {
    palettes
        .published_ranges()
        .map(|(base, joints)| base + joints.len())
        .last()
        .unwrap_or(0)
}

/// Builds the per-view frame bind groups with `palette` as the read-only joint storage.
fn frame_groups(
    device: &Device,
    layouts: &Layouts,
    uniforms: &FrameUniforms,
    palette: &Palette,
) -> [BindGroup; FrameUniforms::FRAME_RANGES] {
    std::array::from_fn(|index| {
        device.create_bind_group(&BindGroupDescriptor {
            label: Some("frame inputs"),
            layout: &layouts.frame,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: uniforms.bind(uniforms.frame_offset(index), size_of::<Uniforms>()),
                },
                view_entry(3, &uniforms.atlas),
                view_entry(4, &uniforms.grid.view),
                match palette {
                    Palette::Buffer(buf) => BindGroupEntry {
                        binding: 1,
                        resource: buf.as_entire_binding(),
                    },
                    Palette::Texture(_, view) => view_entry(1, view),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: uniforms.bind(
                        FrameUniforms::FRAME_RANGES * uniforms.stride,
                        uniforms.game_size,
                    ),
                },
            ],
        })
    })
}

struct PreviewAttachments {
    size: [u32; 2],
    color: TextureView,
    // None after `RenderTarget::rest`. The next encode allocates it again.
    work: Option<PreviewWork>,
}

/// What a target needs only while it is being drawn.
struct PreviewWork {
    scene_color: TextureView,
    msaa: Option<TextureView>,
    depth: TextureView,
    post: BindGroup,
    post_params: Buffer,
}

impl PreviewAttachments {
    fn new(device: &Device, renderer: &Renderer, size: [u32; 2]) -> Self {
        Self {
            size,
            color: target(
                device,
                "preview output",
                size,
                TextureFormat::Rgba8UnormSrgb,
                1,
                TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_SRC,
            ),
            work: Some(PreviewWork::new(device, renderer, size)),
        }
    }
}

impl PreviewWork {
    fn textures(&self) -> Vec<Texture> {
        [&self.scene_color, &self.depth]
            .into_iter()
            .chain(&self.msaa)
            .map(|view| view.texture().clone())
            .collect()
    }

    fn new(device: &Device, renderer: &Renderer, size: [u32; 2]) -> Self {
        let preset = renderer.format.preset;
        let scene_color = target(
            device,
            "preview scene colour",
            size,
            preset.color_format(),
            1,
            TextureUsages::TEXTURE_BINDING,
        );
        let msaa = (renderer.format.samples > 1).then(|| {
            target(
                device,
                "preview MSAA colour",
                size,
                preset.color_format(),
                renderer.format.samples,
                TextureUsages::empty(),
            )
        });
        let depth = target(
            device,
            "preview depth",
            size,
            renderer.format.depth,
            renderer.format.samples,
            TextureUsages::empty(),
        );
        let (post, post_params) = renderer.post.bind_target(device, &scene_color);
        Self {
            scene_color,
            msaa,
            depth,
            post,
            post_params,
        }
    }
}

/// The pixels of [`Scene::viewport_clip`] as left, top, width and height, all of them
/// without a clip.
fn clip_rect(clip: Option<[f32; 4]>, [w, h]: [u32; 2]) -> [u32; 4] {
    let Some([l, t, r, b]) = clip else {
        return [0, 0, w, h];
    };
    let edge = |v: f32, n: u32| (v.clamp(0., 1.) * n as f32).round() as u32;
    let (x, y) = (edge(l, w), edge(t, h));
    [
        x,
        y,
        edge(r, w).saturating_sub(x),
        edge(b, h).saturating_sub(y),
    ]
}

/// The largest side of a texture or shadow atlas a game's content may use. GL devices allow
/// larger render targets, for large windows, but content keeps to WebGL2's portable size.
pub(crate) fn content_limit(device: &Device) -> u32 {
    content_edge(
        device.adapter_info().backend,
        device.limits().max_texture_dimension_2d,
    )
}

fn content_edge(backend: Backend, limit: u32) -> u32 {
    if backend == Backend::Gl {
        limit.min(2048)
    } else {
        limit
    }
}

#[cfg(test)]
#[test]
fn larger_gl_targets_do_not_enlarge_content() {
    assert_eq!(content_edge(Backend::Gl, 16384), 2048);
    assert_eq!(content_edge(Backend::Gl, 1024), 1024);
    assert_eq!(content_edge(Backend::Vulkan, 16384), 16384);
}

/// Checks that a target size is representable by the device's textures.
pub fn validate_target_size(device: &Device, size: [u32; 2]) -> Result<(), Error> {
    let limit = device.limits().max_texture_dimension_2d;
    if !size.into_iter().all(|edge| (1..=limit).contains(&edge)) {
        return Err(
            format!("render target size {size:?} must be within 1..={limit} pixels").into(),
        );
    }
    Ok(())
}

// A contiguous selection already has vertex storage. On the first gap, copy the
// selected prefix and pack the remaining instances in their original order.
fn batch_filtered(
    data: &mut Vec<Instance>,
    mut selected: impl Iterator<Item = usize>,
) -> Option<(usize, usize)> {
    let first = selected.next()?;
    let mut end = first + 1;
    for index in selected.by_ref() {
        if index != end {
            let packed = data.len();
            data.extend_from_within(first..end);
            data.push(data[index]);
            for index in selected {
                data.push(data[index]);
            }
            return Some((packed, data.len() - packed));
        }
        end += 1;
    }
    Some((first, end - first))
}

/// How many instances one buffer of this device can hold.
fn instance_limit(device: &Device) -> usize {
    (device.limits().max_buffer_size / size_of::<Instance>() as u64) as usize
}

fn too_many_instances(limit: usize) -> String {
    format!(
        "a frame needs more than the {limit} instances this device can hold: the rest is not drawn"
    )
}

/// Cuts the draws of a frame down to the first `limit` instances. A cut draw may draw nothing.
fn fit_instances(draws: &mut [Draw], limit: usize) {
    let limit = u32::try_from(limit).unwrap_or(u32::MAX);
    for draw in draws {
        if draw.scatter.is_none() && !draw.static_instance {
            draw.count = draw.count.min(limit.saturating_sub(draw.instance));
            if draw.count == 0 {
                draw.instance = 0;
            }
        }
    }
}

/// Writes the instances, of which those past the limit of the device are left out.
fn upload_instances(gpu: &GpuCx<'_>, instances: &mut Buffer, data: &[Instance]) -> usize {
    let limit = gpu.device.limits().max_buffer_size;
    let bytes = bytemuck::cast_slice(&data[..data.len().min(instance_limit(gpu.device))]);
    if bytes.len() as u64 > instances.size() {
        *instances = buffer(
            gpu.device,
            "instances",
            (bytes.len() as u64).next_power_of_two().min(limit),
            BufferUsages::VERTEX,
        );
    }
    if !bytes.is_empty() {
        amper_client_core::heap_scope!(Wgpu, gpu.queue.write_buffer(instances, 0, bytes));
    }
    bytes.len()
}

#[derive(Clone, Copy)]
enum DrawView<'a> {
    Main,
    Debug(&'a Device),
    Diffusion(&'a Device),
    Target(&'a Device, &'a RenderTarget),
}

struct Targets {
    lens: Mutex<Option<velocity::Lens>>,
    reflections: Option<crate::reflections::Inputs>,
    fog: Option<crate::fog::Inputs>,
    size: [u32; 2],
    color: TextureView,
    msaa: Option<TextureView>,
    depth: TextureView,
    diffusion: Option<crate::post::Diffusion>,
    scene_depth: TextureView,
    world_ui_depth: WorldUiDepth,
    samples: BindGroup,
    transparent_samples: BindGroup,
    depth_copy: BindGroup,
    post: BindGroup,
    debug: Option<BindGroup>,
    bloom: Option<BloomTargets>,
    meter: Option<crate::exposure::MeterInputs>,
    ssao: Option<SsaoTargets>,
    mask: Option<MaskTarget>,
}

struct MaskTarget {
    valid: bool,
    image: Texture,
    view: TextureView,
    depth: TextureView,
}

impl MaskTarget {
    fn new(device: &Device, size: [u32; 2], depth: TextureFormat) -> Self {
        let image = amper_client_core::heap_scope!(
            Wgpu,
            device.create_texture(&TextureDescriptor {
                label: Some("capture classes"),
                size: extent(size),
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        );
        Self {
            valid: false,
            view: image.create_view(&Default::default()),
            depth: target(device, "mask depth", size, depth, 1, TextureUsages::empty()),
            image,
        }
    }
}

/// Sets the depth inside the viewport to the far end. A pass can only clear its whole target.
fn tile_clear(ctx: PipelineCtx<'_>, depth: TextureFormat) -> RenderPipeline {
    let module = ctx.create_shader_module(ShaderModuleDescriptor {
        label: Some("clear shadow tile"),
        source: ShaderSource::Wgsl(
            "@vertex fn clear_tile(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
                let corner = vec2(f32((i << 1u) & 2u), f32(i & 2u));
                return vec4(corner * 2.0 - 1.0, 1.0, 1.0);
            }"
            .into(),
        ),
    });
    ctx.create_render_pipeline(
        crate::pipeline_stats::PipelineOrigin::Post,
        &RenderPipelineDescriptor {
            label: Some("clear shadow tile"),
            layout: None,
            vertex: VertexState {
                module: &module,
                entry_point: Some("clear_tile"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: None,
            primitive: PrimitiveState::default(),
            depth_stencil: Some(DepthStencilState {
                format: depth,
                depth_write_enabled: Some(true),
                depth_compare: Some(CompareFunction::Always),
                stencil: StencilState::default(),
                bias: DepthBiasState::default(),
            }),
            multisample: MultisampleState::default(),
            multiview_mask: None,
            cache: ctx.cache,
        },
    )
}

fn local_shadow_atlas(device: &Device, extent: [u32; 2], format: TextureFormat) -> TextureView {
    target(
        device,
        "local shadows",
        extent,
        format,
        1,
        TextureUsages::TEXTURE_BINDING,
    )
}

/// The shadow maps the scene's materials read, then the same with the scene depth.
fn sample_groups(
    device: &Device,
    renderer: &Renderer,
    scene_depth: &TextureView,
) -> (BindGroup, BindGroup) {
    let entries = [
        view_entry(3, &renderer.local_depth),
        view_entry(0, &renderer.shadow),
        BindGroupEntry {
            binding: 1,
            resource: BindingResource::Sampler(&renderer.shadow_sampler),
        },
        view_entry(2, scene_depth),
    ];
    let group = |layout, entries| {
        device.create_bind_group(&BindGroupDescriptor {
            label: Some("scene sample inputs"),
            layout,
            entries,
        })
    };
    let first = usize::from(renderer.format.texture_palette);
    (
        group(&renderer.layouts.samples, &entries[first..3]),
        group(&renderer.layouts.transparent_samples, &entries[first..]),
    )
}

impl Targets {
    /// Every texture of the main view. Some may be in the list twice.
    fn textures(&self) -> Vec<Texture> {
        let lens = self.lens.lock().unwrap();
        let mask = self.mask.iter().flat_map(|mask| [&mask.view, &mask.depth]);
        [&self.color, &self.depth, &self.scene_depth]
            .into_iter()
            .chain(&self.msaa)
            .chain(self.diffusion.iter().flat_map(|sss| sss.views()))
            .chain(self.reflections.iter().flat_map(|inputs| inputs.views()))
            .chain(self.fog.iter().flat_map(|inputs| inputs.views()))
            .chain(self.bloom.iter().flat_map(|bloom| bloom.views()))
            .chain(self.meter.iter().flat_map(|meter| meter.views()))
            .chain(self.ssao.iter().flat_map(|ssao| ssao.views()))
            .chain(mask)
            .map(|view| view.texture().clone())
            .chain(lens.iter().flat_map(|lens| lens.textures()))
            .collect()
    }

    fn new(device: &Device, renderer: &Renderer, size: [u32; 2]) -> Self {
        let preset = renderer.format.preset;
        let samples = renderer.format.samples;
        let color = target(
            device,
            "scene color",
            size,
            preset.color_format(),
            1,
            TextureUsages::COPY_SRC | TextureUsages::TEXTURE_BINDING,
        );
        let msaa = (samples > 1).then(|| {
            target(
                device,
                "MSAA color",
                size,
                preset.color_format(),
                samples,
                if preset.is_high()
                    || renderer
                        .reflections
                        .as_ref()
                        .is_some_and(|r| r.samples_msaa())
                {
                    TextureUsages::TEXTURE_BINDING
                } else {
                    TextureUsages::empty()
                },
            )
        });
        let depth = amper_client_core::heap_scope!(
            Wgpu,
            device.create_texture(&TextureDescriptor {
                label: Some("depth stencil"),
                size: extent(size),
                mip_level_count: 1,
                sample_count: samples,
                dimension: TextureDimension::D2,
                format: renderer.format.depth,
                usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        );
        let scene_depth = target(
            device,
            "resolved scene depth",
            size,
            renderer.format.preset.scene_depth_format(),
            1,
            TextureUsages::COPY_SRC | TextureUsages::TEXTURE_BINDING,
        );
        let (samples, transparent_samples) = sample_groups(device, renderer, &scene_depth);
        let depth_copy = renderer.depth_copy.bind(
            device,
            &depth.create_view(&TextureViewDescriptor {
                aspect: TextureAspect::DepthOnly,
                ..Default::default()
            }),
        );
        let bloom = renderer
            .bloom
            .as_ref()
            .map(|bloom| bloom.targets(device, &color, size, renderer.warming));
        let ssao = renderer.ssao.as_ref().map(|ssao| {
            ssao.targets(
                device,
                size,
                &scene_depth,
                &color,
                renderer.format.shadow,
                renderer.uniforms.effects_binding(),
            )
        });
        let post = renderer
            .post
            .bind(device, &color, bloom.as_ref().map(|bloom| &bloom.result));
        Self {
            size,
            lens: Default::default(),
            reflections: renderer.reflections.as_ref().map(|r| {
                r.bind(
                    device,
                    size,
                    &scene_depth,
                    &depth,
                    msaa.as_ref(),
                    renderer.uniforms.effects_binding(),
                )
            }),
            fog: renderer.fog.as_ref().map(|fog| {
                fog.bind(
                    device,
                    size,
                    renderer
                        .uniforms
                        .bind(renderer.uniforms.frame_offset(0), size_of::<Uniforms>()),
                    &scene_depth,
                    &renderer.shadow,
                    &renderer.shadow_sampler,
                )
            }),
            meter: renderer
                .post
                .exposure
                .as_ref()
                .map(|e| e.bind(device, &color)),
            color,
            msaa,
            depth: depth.create_view(&Default::default()),
            world_ui_depth: WorldUiDepth::new(
                device,
                &renderer.world_ui_depth_layout,
                &scene_depth,
            ),
            diffusion: None,
            scene_depth,
            samples,
            transparent_samples,
            depth_copy,
            post,
            debug: None,
            bloom,
            ssao,
            mask: renderer
                .format
                .capture_mask
                .then(|| MaskTarget::new(device, size, renderer.format.shadow)),
        }
    }

    fn draw_color(&self) -> &TextureView {
        self.msaa.as_ref().unwrap_or(&self.color)
    }

    fn resolve(&self) -> Option<&TextureView> {
        self.msaa.as_ref().map(|_| &self.color)
    }

    /// Depth for a pass that neither tests nor changes it. It keeps its contents.
    fn unread_depth(&self) -> RenderPassDepthStencilAttachment<'_> {
        RenderPassDepthStencilAttachment {
            view: &self.depth,
            depth_ops: None,
            stencil_ops: None,
        }
    }

    /// For the last pass over the scene: its samples and depth stay in the tiles.
    fn drop_samples(
        &self,
        color: &mut Option<RenderPassColorAttachment<'_>>,
        depth: &mut RenderPassDepthStencilAttachment<'_>,
    ) {
        if self.msaa.is_some()
            && let Some(color) = color
        {
            color.ops.store = StoreOp::Discard;
        }
        // Without operations nothing in the pass looks at what the attachment holds, and a clear
        // is the only load that costs nothing.
        let unread = depth.depth_ops.is_none();
        depth.depth_ops = Some(Operations {
            load: if unread {
                LoadOp::Clear(1.0)
            } else {
                LoadOp::Load
            },
            store: StoreOp::Discard,
        });
        depth.stencil_ops =
            (self.depth.texture().format().has_stencil_aspect()).then_some(Operations {
                load: if unread {
                    LoadOp::Clear(0)
                } else {
                    LoadOp::Load
                },
                store: StoreOp::Discard,
            });
    }

    fn depth(&self, clear: bool) -> RenderPassDepthStencilAttachment<'_> {
        RenderPassDepthStencilAttachment {
            view: &self.depth,
            depth_ops: Some(Operations {
                load: if clear {
                    LoadOp::Clear(1.0)
                } else {
                    LoadOp::Load
                },
                store: StoreOp::Store,
            }),
            stencil_ops: self
                .depth
                .texture()
                .format()
                .has_stencil_aspect()
                .then_some(Operations {
                    load: if clear {
                        LoadOp::Clear(0)
                    } else {
                        LoadOp::Load
                    },
                    store: StoreOp::Store,
                }),
        }
    }
}

pub(crate) fn extent([width, height]: [u32; 2]) -> Extent3d {
    Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

pub(crate) fn target(
    device: &Device,
    label: &str,
    size: [u32; 2],
    format: TextureFormat,
    samples: u32,
    usage: TextureUsages,
) -> TextureView {
    amper_client_core::heap_scope!(
        Wgpu,
        device.create_texture(&TextureDescriptor {
            label: Some(label),
            size: extent(size),
            mip_level_count: 1,
            sample_count: samples,
            dimension: TextureDimension::D2,
            format,
            usage: usage | TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
    )
    .create_view(&Default::default())
}

fn buffer(device: &Device, label: &str, size: u64, usage: BufferUsages) -> Buffer {
    amper_client_core::heap_scope!(
        Wgpu,
        device.create_buffer(&BufferDescriptor {
            label: Some(label),
            size,
            usage: usage | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    )
}

pub(crate) fn attachment<'a>(
    view: &'a TextureView,
    resolve_target: Option<&'a TextureView>,
    load: LoadOp<Color>,
) -> Option<RenderPassColorAttachment<'a>> {
    Some(RenderPassColorAttachment {
        view,
        depth_slice: None,
        resolve_target,
        ops: Operations {
            load,
            store: StoreOp::Store,
        },
    })
}

pub(crate) fn blit(
    encoder: &mut CommandEncoder,
    label: &str,
    output: &TextureView,
    pipeline: &RenderPipeline,
    group: &BindGroup,
    timestamp_writes: Option<RenderPassTimestampWrites<'_>>,
    (stats, stage): (&mut FrameStats, FrameStage),
) {
    let mut pass = stats.begin_pass(
        encoder,
        &RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[attachment(output, None, LoadOp::Clear(Color::BLACK))],
            timestamp_writes,
            ..Default::default()
        },
        stage,
    );
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, group, &[]);
    pass.draw(0..3, 0..1);
}

const PASS_NAMES: [&str; 15] = [
    "Shadow",
    "Opaque",
    "Scene depth",
    "Outline/silhouette",
    "Transparent/resolve",
    "Post",
    "UI",
    "Bloom",
    "Depth normals",
    "SSAO estimate",
    "SSAO composite",
    "Capture mask",
    "Camera effects",
    "Fog",
    "Opaque snapshot",
];

struct Timings {
    pool: Arc<Mutex<Vec<Buffer>>>,
    allocated: usize,
    limit: usize,
    live: bool,
    /// The slots this frame has a pass for, one bit each. The others keep an older frame's times.
    used: std::sync::atomic::AtomicU32,
    query: QuerySet,
    buffer: Buffer,
    staging: Buffer,
    count: u32,
    #[cfg(not(target_arch = "wasm32"))]
    active: [bool; PASS_NAMES.len()],
}

impl Timings {
    fn new(
        device: &Device,
        _bloom: bool,
        _ssao: bool,
        _depth_normals: bool,
        _mask: bool,
    ) -> Option<Self> {
        let count = 2 * PASS_NAMES.len() as u32;
        #[cfg(not(target_arch = "wasm32"))]
        let active = [
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            _bloom,
            _depth_normals,
            _ssao,
            _ssao,
            _mask,
            false,
            true,
            true,
        ];
        let bytes = u64::from(count) * 8;
        device
            .features()
            .contains(Features::TIMESTAMP_QUERY)
            .then(|| Self {
                pool: Default::default(),
                allocated: 1,
                limit: 4,
                live: false,
                used: Default::default(),
                query: device.create_query_set(&QuerySetDescriptor {
                    label: Some("scene pass timestamps"),
                    ty: QueryType::Timestamp,
                    count,
                }),
                buffer: buffer(
                    device,
                    "resolved timestamps",
                    bytes,
                    BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC,
                ),
                staging: buffer(device, "timestamp staging", bytes, BufferUsages::MAP_READ),
                count,
                #[cfg(not(target_arch = "wasm32"))]
                active,
            })
    }

    fn uses(&self) -> u32 {
        self.used.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn pass(&self, index: u32) -> RenderPassTimestampWrites<'_> {
        self.used
            .fetch_or(1 << index, std::sync::atomic::Ordering::Relaxed);
        RenderPassTimestampWrites {
            query_set: &self.query,
            beginning_of_pass_write_index: Some(index * 2),
            end_of_pass_write_index: Some(index * 2 + 1),
        }
    }

    fn resolve(&self, encoder: &mut CommandEncoder) {
        // Inactive slots read back as zero; the active flags keep them out of the report.
        encoder.resolve_query_set(&self.query, 0..self.count, &self.buffer, 0);
        encoder.copy_buffer_to_buffer(&self.buffer, 0, &self.staging, 0, u64::from(self.count) * 8);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn read(&self, gpu: &GpuCx<'_>, gtao: bool) -> Result<Vec<(&'static str, f64)>, Error> {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let slice = self.staging.slice(..);
        slice.map_async(MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        gpu.device.poll(PollType::wait_indefinitely())?;
        receiver.recv()??;
        let mapped = slice.get_mapped_range()?;
        let query: &[u64] = bytemuck::cast_slice(&mapped);
        let period = f64::from(gpu.queue.get_timestamp_period());
        let mut names = PASS_NAMES;
        if gtao {
            names[9] = "GTAO estimate";
            names[10] = "GTAO composite";
        }
        let used = self.uses();
        let result = names
            .into_iter()
            .zip(query.as_chunks::<2>().0)
            .zip(self.active)
            .enumerate()
            .filter(|(index, (_, enabled))| *enabled && used & (1u32 << *index) != 0)
            .map(|(_, ((label, times), _))| {
                (
                    label,
                    times[1].saturating_sub(times[0]) as f64 * period / 1_000_000.0,
                )
            })
            .collect();
        drop(mapped);
        self.staging.unmap();
        Ok(result)
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod shared_texture_tests {
    use std::sync::Arc;

    use amper_client_core::Error;

    use super::*;
    use crate::{
        MaterialModule, MaterialPass, MaterialPhase, ModelId, Preset, RenderSetup, wgpu,
        wgpu::TextureView,
    };

    pub(crate) fn device() -> Result<(wgpu::Device, wgpu::Queue), Error> {
        device_with(wgpu::Limits::downlevel_defaults())
    }

    fn device_with(required_limits: wgpu::Limits) -> Result<(wgpu::Device, wgpu::Queue), Error> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        descriptor.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        }))?;
        Ok(pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                required_limits,
                ..Default::default()
            },
        ))?)
    }

    /// Draws and submits a 64 pixel view of the origin from four metres in front.
    pub(crate) fn draw_test_view(
        gpu: &GpuCx<'_>,
        renderer: &mut Renderer,
        scene: &crate::Scene,
    ) -> Result<(), Error> {
        draw_sized_view(gpu, renderer, scene, [64; 2])
    }

    /// As [`draw_test_view`], with loaded models.
    pub(crate) fn draw_test_view_of(
        gpu: &GpuCx<'_>,
        renderer: &mut Renderer,
        scene: &crate::Scene,
        assets: &Assets,
    ) -> Result<(), Error> {
        let palettes = PaletteArena::new(0, 0);
        draw_with_palettes(gpu, renderer, scene, [64; 2], &palettes, assets)
    }

    fn draw_sized_view(
        gpu: &GpuCx<'_>,
        renderer: &mut Renderer,
        scene: &crate::Scene,
        size: [u32; 2],
    ) -> Result<(), Error> {
        draw_with_palettes(
            gpu,
            renderer,
            scene,
            size,
            &PaletteArena::new(0, 0),
            &Assets::default(),
        )
    }

    /// Draws and submits a test view with the given joint palettes.
    pub(super) fn draw_with_palettes(
        gpu: &GpuCx<'_>,
        renderer: &mut Renderer,
        scene: &crate::Scene,
        size: [u32; 2],
        palettes: &PaletteArena,
        assets: &Assets,
    ) -> Result<(), Error> {
        use glam::camera::rh;
        let output = target(
            gpu.device,
            "test view",
            size,
            TextureFormat::Rgba8Unorm,
            1,
            TextureUsages::empty(),
        );
        let eye = Vec3::Z * 4.;
        let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
        let projection = rh::proj::directx::orthographic(-1., 1., -1., 1., 0.1, 10.);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.encode(
            gpu,
            &mut encoder,
            &output,
            &FrameGpu {
                time: FrameTime::default(),
                size,
                scene,
                palettes,
                view_projection: projection * view,
                view: Some(view),
                eye: Some(eye),
                render_scale: 1.,
            },
            assets,
            Default::default(),
        )?;
        gpu.queue.submit([encoder.finish()]);
        Ok(())
    }

    /// The bytes of all buffers and textures, once the device has finished its work.
    fn allocated(device: &wgpu::Device) -> Result<u64, Error> {
        device.poll(wgpu::PollType::wait_indefinitely())?;
        Ok(device
            .generate_allocator_report()
            .expect("Vulkan reports its memory")
            .total_allocated_bytes)
    }

    /// Small buffers come and go. One main view of these tests takes several times this.
    const SLACK: u64 = 64 << 10;

    fn blurred() -> crate::CameraEffects {
        crate::CameraEffects {
            shutter_angle: 180.,
            ..Default::default()
        }
    }

    #[test]
    fn quality_changes_back_and_forth_keep_no_view_memory() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let (setup, scene) = (RenderSetup::default(), crate::Scene::default());
        let build = |preset| -> Result<Renderer, Error> {
            let mut renderer = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, preset, &setup)?;
            renderer.collect_replaced();
            renderer.set_camera_effects(blurred());
            Ok(renderer)
        };
        // A browser holds on to dropped handles until it collects garbage, as this does.
        let mut held = Vec::new();
        let mut used = Vec::new();
        let mut renderer = build(Preset::High)?;
        draw_test_view(&gpu, &mut renderer, &scene)?;
        for _ in 0..4 {
            for preset in [Preset::Medium, Preset::High] {
                held.extend(renderer.view_textures());
                held.push(renderer.shadow.texture().clone());
                let old = std::mem::replace(&mut renderer, build(preset)?);
                old.retire(&device);
                draw_test_view(&gpu, &mut renderer, &scene)?;
            }
            used.push(allocated(&device)?);
        }
        assert!(used[3] < used[0] + SLACK, "{used:?}");
        assert!(held.len() > 8 * 4);
        Ok(())
    }

    #[test]
    fn new_sizes_and_effects_keep_no_view_memory() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let scene = crate::Scene::default();
        let format = TextureFormat::Rgba8Unorm;
        let mut renderer = Renderer::new(&gpu, format, Preset::High, &RenderSetup::default())?;
        renderer.collect_replaced();
        let mut target = renderer.create_target(&gpu, [64; 2])?;
        let mut held = Vec::new();
        let mut used = Vec::new();
        for _ in 0..4 {
            for (size, effects) in [
                ([64, 64], blurred()),
                ([64, 64], Default::default()),
                ([96, 48], blurred()),
            ] {
                held.extend(renderer.view_textures());
                if let Some(work) = &target.attachments.work {
                    held.extend(work.textures());
                }
                renderer.set_camera_effects(effects);
                renderer.resize_target(&gpu, &mut target, size)?;
                draw_sized_view(&gpu, &mut renderer, &scene, size)?;
                renderer.destroy_replaced();
                // Nothing the next frame draws with was destroyed.
                draw_sized_view(&gpu, &mut renderer, &scene, size)?;
            }
            used.push(allocated(&device)?);
        }
        assert!(used[3] < used[0] + SLACK, "{used:?}");
        Ok(())
    }

    #[test]
    fn models_that_arrive_one_by_one_do_not_resolve_the_world_each_time() -> Result<(), Error> {
        const MODELS: u32 = 40;
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let id = |i: u32| ModelId(0x5000 + i);
        let mut setup = RenderSetup::default();
        setup.register_model(id(0), quad());
        let desc = StaticWorldDesc {
            meshes: (0..=MODELS)
                .map(|i| (id(i), glam::Affine3A::IDENTITY, crate::Look::default()))
                .collect(),
        };
        let mut scene = Scene::default();
        scene.set_world(setup.build_static_world(&desc));
        let mut renderer = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        renderer.set_draw_upload_budget(Some(usize::MAX));
        // wall-clock: epoch for the times this test passes in
        let start = Instant::now();
        renderer.world_jobs.test_time = Some(start);
        draw_test_view(&gpu, &mut renderer, &scene)?;
        assert_eq!(renderer.frame_stats().static_resolved, 1);

        for i in 0..MODELS {
            renderer.asset_event(
                &gpu,
                AssetEvent::GeometryReady {
                    id: id(i + 1),
                    revision: 1,
                    model: Arc::new(quad()),
                },
            )?;
            // Arrivals at 0, 11, ..., 99 ms in each 100 ms interval.
            let ms = 100 * (i / 10) + 11 * (i % 10);
            renderer.world_jobs.test_time =
                Some(start + std::time::Duration::from_millis(u64::from(ms)));
            draw_test_view(&gpu, &mut renderer, &scene)?;
            let expected = match ms {
                100 => 12,
                200 => 22,
                300 => 32,
                399 => 41, // The last model completes the world before the next interval.
                _ => 0,
            };
            assert_eq!(renderer.frame_stats().static_resolved, expected, "{ms} ms");
        }
        Ok(())
    }

    #[test]
    fn instances_past_the_device_limit_are_left_out() -> Result<(), Error> {
        let limit = 256 << 10;
        let (device, queue) = device_with(wgpu::Limits {
            max_buffer_size: limit,
            ..wgpu::Limits::downlevel_defaults()
        })?;
        let gpu = GpuCx::new(&device, &queue);
        let mut instances = buffer(&device, "small", 1024, BufferUsages::VERTEX);
        let instance = Instance::new(
            Mat4::IDENTITY,
            None,
            crate::Look::default().payload(),
            [0; 3],
        );
        let count = limit as usize / size_of::<Instance>() + 1;
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let uploaded = upload_instances(&gpu, &mut instances, &vec![instance; count]);
        let error = pollster::block_on(scope.pop());
        assert!(error.is_none(), "{error:?}");
        assert_eq!(uploaded, (count - 1) * size_of::<Instance>());
        Ok(())
    }

    /// Large enough for the renderer's own buffers.
    const SMALL_BUFFER: u64 = 1 << 20;

    #[test]
    fn a_static_world_past_the_device_limit_keeps_its_first_instances() -> Result<(), Error> {
        let (device, queue) = device_with(wgpu::Limits {
            max_buffer_size: SMALL_BUFFER,
            ..wgpu::Limits::downlevel_defaults()
        })?;
        let gpu = GpuCx::new(&device, &queue);
        let limit = instance_limit(&device);
        // The last one is drawn first, because its model has the smaller number.
        let [last, many] = [ModelId(0x5000), ModelId(0x5001)];
        let mut setup = RenderSetup::default();
        setup.register_model(last, quad());
        setup.register_model(many, quad());
        let desc = StaticWorldDesc {
            meshes: (0..=limit)
                .map(|i| {
                    let id = if i + 1 < limit { many } else { last };
                    (id, glam::Affine3A::IDENTITY, crate::Look::default())
                })
                .collect(),
        };
        let mut scene = Scene::default();
        scene.set_world(setup.build_static_world(&desc));
        let mut renderer = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        draw_test_view(&gpu, &mut renderer, &scene)?;
        // Its detail is remembered by the place it was submitted in.
        let part = &mut renderer.models.map.get_mut(&last.0).unwrap().1.meshes[0].primitives[0];
        part.levels = vec![crate::lod::Level {
            indices: 0..part.count,
            error: 0.,
        }];
        draw_test_view(&gpu, &mut renderer, &scene)?;
        let mut orders: Vec<_> = (renderer.world_jobs.jobs.iter())
            .map(|job| job.order)
            .collect();
        orders.sort_unstable();
        assert!(orders.into_iter().eq(0..limit));
        Ok(())
    }

    #[test]
    fn motion_past_the_device_limit_is_left_out() -> Result<(), Error> {
        let (device, queue) = device_with(wgpu::Limits {
            max_buffer_size: SMALL_BUFFER,
            ..wgpu::Limits::downlevel_defaults()
        })?;
        let gpu = GpuCx::new(&device, &queue);
        let id = ModelId(0x5000);
        let mut setup = RenderSetup::default();
        setup.register_model(id, quad());
        let mut renderer = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        renderer.set_camera_effects(blurred());
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        // More than fit in a power of two, and then more than fit at all.
        for (count, step) in [
            (4_200, 0.),
            (4_200, 0.1),
            (instance_limit(&device), 0.2),
            (instance_limit(&device), 0.3),
        ] {
            let mut scene = Scene::default();
            for _ in 0..count {
                scene.mesh(
                    id,
                    glam::Affine3A::from_translation(glam::Vec3::X * step),
                    &crate::Look::default(),
                );
            }
            draw_test_view(&gpu, &mut renderer, &scene)?;
        }
        let error = pollster::block_on(scope.pop());
        assert!(error.is_none(), "{error:?}");
        Ok(())
    }

    #[test]
    fn a_host_that_never_asks_keeps_one_failure_for_each_model() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let setup = RenderSetup::default();
        let mut renderer = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        for revision in 1..=3 {
            let failed = Err(Error::from("broken"));
            renderer.end_upload(ModelId(1), revision, failed);
        }
        renderer.end_upload(ModelId(2), 1, Err(Error::from("broken too")));
        let kept: Vec<_> = (renderer.take_failed_uploads())
            .map(|(id, revision, _)| (id.0, revision))
            .collect();
        assert_eq!(kept, [(1, 3), (2, 1)]);
        Ok(())
    }

    #[test]
    fn a_draw_past_the_last_instance_is_cut() {
        let draw = |instance, count, static_instance| Draw {
            scatter: None,
            key: (0, 0, 0, None, 0, false),
            program: 0,
            pipeline: 0,
            nearest_wins: false,
            phase: MaterialPhase::Opaque,
            queue: 0,
            depth: 0.,
            instance,
            count,
            static_instance,
            order: 0,
            view: 0,
        };
        let mut draws = [
            draw(0, 4, false),
            draw(4, 4, false),
            draw(9, 4, false),
            draw(9, 4, true),
        ];
        fit_instances(&mut draws, 6);
        let cut = draws.map(|draw| (draw.instance, draw.count));
        assert_eq!(cut, [(0, 4), (4, 2), (0, 0), (9, 4)]);
    }

    #[test]
    fn invalid_materials_still_draw_across_presets() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let output = TextureFormat::Rgba8Unorm;
        for preset in [Preset::Mobile, Preset::Medium, Preset::High] {
            let mut setup = RenderSetup::default();
            let mut syntax = MaterialModule::stock_opaque();
            syntax.source = "invalid WGSL".into();
            setup.set_material_module(ModelId(6), syntax);
            let mut missing = crate::primitives::unlit_material([1.; 3]);
            missing.passes[0].fragment = Some("missing_entry");
            setup.register_static_model(ModelId(7), warmup_triangle(), missing, Vec::new());
            let mut renderer = Renderer::new(&gpu, output, preset, &setup)?;
            for id in [6, 7] {
                let index = renderer.custom[&id].program.unwrap();
                assert!(
                    renderer.programs[index]
                        .pipelines
                        .iter()
                        .any(|p| p.state.phase == MaterialPhase::Opaque
                            && p.state.fragment == Some("forward"))
                );
                assert!(renderer.warm_loaded_pipelines(&gpu, output, index..index + 1)? > 0);
            }
        }
        Ok(())
    }

    #[test]
    fn pack_warms_the_static_models_outline_program() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let id = ModelId(7);
        let mut setup = RenderSetup::default();
        setup.register_static_model(
            id,
            crate::primitives::sphere(8, 4),
            MaterialModule::stock_opaque().with_screen_outline(2., [0.; 3]),
            Vec::new(),
        );
        setup.warm_pack_pipelines(&[id]);
        let renderer = Renderer::new(
            &gpu,
            wgpu::TextureFormat::Rgba8Unorm,
            Preset::Medium,
            &setup,
        )?;
        let drawn = renderer.models[&id.0].1.meshes[0].primitives[0].program;
        let selected = pack_programs(
            &setup.pack_pipelines,
            &renderer.custom,
            renderer.stock_programs,
            |i| renderer.programs[i].variants,
        );
        assert_eq!(selected, BTreeSet::from([drawn]));
        Ok(())
    }

    #[test]
    fn reloaded_model_keeps_character_shading_and_outline() -> Result<(), Error> {
        use amper_assets::{RustBlockEncoder, write_zpak};
        use amper_client_core::DataPath;
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut assets = Assets::default();
        let bytes = write_zpak(&crate::primitives::sphere(8, 4), 4, &RustBlockEncoder)?;
        let id = assets.request_path(DataPath::from_bytes("actor.zpak", bytes, 0), None, false)?;
        let mut setup = RenderSetup::default();
        setup.set_character_shading(id, 0.25, 0.75);
        setup.set_material_module(
            id,
            crate::primitives::unlit_material([1.; 3]).with_screen_outline(3., [0., 1., 0.]),
        );
        setup.prewarm(&[]);
        let mut renderer = Renderer::new(
            &gpu,
            wgpu::TextureFormat::Rgba8Unorm,
            Preset::Medium,
            &setup,
        )?;
        let program = renderer.custom[&id.0].program.unwrap();
        for revision in 1..=2 {
            if revision == 2 {
                assets.reload(id)?;
            }
            // wall-clock: hang guard for the asynchronous decoder.
            let start = Instant::now();
            while assets.revision(id) != Some(revision) {
                assets.poll(|event| renderer.asset_event(&gpu, event).unwrap());
                assert_eq!(assets.error(id), None);
                assert!(start.elapsed().as_secs() < 60);
                std::thread::yield_now();
            }
            assert!(renderer.prepare_model(&gpu, &assets, id)?);
            let (uploaded, model) = &renderer.models[&id.0];
            assert_eq!(*uploaded, revision);
            let primitive = &model.meshes[0].primitives[0];
            assert_eq!(primitive.program, program);
            assert_eq!(primitive.edge_strengths(), [0.25, 0.75]);
            assert!(
                renderer.programs[primitive.program]
                    .pipelines
                    .iter()
                    .any(|pass| pass.state.phase == MaterialPhase::Outline)
            );
        }
        Ok(())
    }

    #[test]
    fn setup_presentation_copy_bytes_deduplicate_shared_textures() {
        let mut setup = RenderSetup::default();
        let before = setup.presentation_copy_bytes();
        let mut pixels = texture();
        pixels.mips[0].bytes.reserve_exact(64 * 1024);
        let shared = Arc::new(pixels);
        setup.set_material_module_with_textures(
            ModelId(1),
            sampled_module(),
            vec![Arc::clone(&shared)],
        );
        let first = setup.presentation_copy_bytes();
        assert!(first >= before + 64 * 1024);
        setup.register_static_model(ModelId(2), quad(), sampled_module(), vec![shared]);
        let second = setup.presentation_copy_bytes();
        assert!(second > first);
        assert!(second < first + 64 * 1024);
    }

    #[test]
    fn presentation_copy_bytes_include_deferred_stream_backing() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx {
            device: &device,
            queue: &queue,
            collector: Default::default(),
            cache: None,
            token: None,
        };
        let mut renderer = Renderer::new(
            &gpu,
            TextureFormat::Rgba8Unorm,
            Preset::Medium,
            &RenderSetup::default(),
        )?;
        renderer.set_stream_decode_budget(0);
        let before = renderer.presentation_copy_bytes();
        let mut bytes = Vec::with_capacity(8192);
        bytes.resize(4, 255);
        renderer.asset_event(
            &gpu,
            AssetEvent::MipReady {
                id: ModelId(0),
                revision: 1,
                texture: 0,
                level: 0,
                layout: amper_assets::TextureLayout {
                    width: 1,
                    height: 1,
                    levels: 1,
                    format: amper_assets::TextureFormat::Rgba8,
                },
                mip: amper_assets::Mip {
                    width: 1,
                    height: 1,
                    bytes,
                },
                lease: None,
            },
        )?;
        assert!(renderer.presentation_copy_bytes() >= before + 8192);
        Ok(())
    }

    #[test]
    fn a_replaced_stream_cannot_hold_up_other_geometry_at_zero_budget() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut renderer = Renderer::new(
            &gpu,
            TextureFormat::Rgba8Unorm,
            Preset::Medium,
            &RenderSetup::default(),
        )?;
        let mut assets = Assets::default();
        let page = assets.reserve_terrain()?;
        let other = assets.reserve_terrain()?;
        assets.publish_terrain(page, quad());
        let revision = assets.revision(page).unwrap();
        let geometry = |id| AssetEvent::GeometryReady {
            id,
            revision,
            model: Arc::new(quad()),
        };
        renderer.asset_event(&gpu, geometry(page))?;
        renderer.set_stream_decode_budget(0);
        renderer.asset_event(
            &gpu,
            AssetEvent::MipReady {
                id: page,
                revision,
                texture: 0,
                level: 0,
                layout: amper_assets::TextureLayout {
                    width: 2,
                    height: 2,
                    levels: 1,
                    format: amper_assets::TextureFormat::Rgba8,
                },
                mip: texture().mips.pop().unwrap(),
                lease: None,
            },
        )?;
        renderer.asset_event(&gpu, geometry(other))?;
        renderer.pump_stream(&gpu, &assets);
        assert_eq!(renderer.deferred_stream_events(), 2);
        assert!(!renderer.models.contains_key(&other.0));

        assets.publish_terrain(page, quad());
        renderer.pump_stream(&gpu, &assets);
        assert_eq!(renderer.deferred_stream_events(), 0);
        assert_eq!(renderer.models[&other.0].0, revision);
        Ok(())
    }

    fn texture() -> amper_assets::Texture {
        amper_assets::Texture {
            name: "shared".into(),
            usage: amper_assets::TextureUsage::Color,
            format: amper_assets::TextureFormat::Rgba8,
            mips: vec![amper_assets::Mip {
                width: 2,
                height: 2,
                bytes: vec![255; 2 * 2 * 4],
            }],
        }
    }

    fn quad() -> amper_assets::Model {
        use amper_assets::{Bounds, Indices, Mesh, Model, Primitive, Vertex};
        let vertices = [
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
        ]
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
                name: "quad".into(),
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
                    indices: Indices::U16(vec![0, 1, 2, 0, 2, 3]),
                    uv_scale: [1.0; 2],
                    uv_offset: [0.0; 2],
                    uv1: None,
                    colors: vec![],
                }],
            }],
            ..Default::default()
        }
    }

    fn sampled_module() -> MaterialModule {
        MaterialModule {
            label: "shared sampler".into(),
            source: r#"
                @group(1) @binding(6) var shared_map: texture_2d<f32>;
                @fragment fn shade(v: Fragment) -> @location(0) vec4<f32> {
                    return textureSample(shared_map, surface_sampler, v.uv);
                }
            "#
            .into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("shade"),
            )],
            textures: vec![],
        }
    }

    /// Every program with extra textures, in creation order: two modules then the static model.
    fn extra_views(renderer: &Renderer) -> Vec<TextureView> {
        renderer
            .programs
            .iter()
            .filter_map(|program| program.extra().first().cloned())
            .collect()
    }

    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    #[test]
    fn saved_module_texture_updates_the_bound_gpu_image_and_keeps_it_on_error() -> Result<(), Error>
    {
        use crate::{ModuleTexture, TextureSource};
        use amper_assets::TextureUsage;
        use amper_client_core::DataPath;
        // A 4×4 RGBA PNG whose every byte is 9.
        const PNG: [u8; 72] = [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 4, 0, 0, 0, 4,
            8, 6, 0, 0, 0, 169, 241, 158, 126, 0, 0, 0, 15, 73, 68, 65, 84, 120, 218, 99, 224, 68,
            3, 12, 164, 11, 0, 0, 76, 196, 2, 65, 73, 195, 61, 116, 0, 0, 0, 0, 73, 69, 78, 68,
            174, 66, 96, 130,
        ];
        let path = std::env::temp_dir().join(format!("module-{}.png", std::process::id()));
        std::fs::write(&path, PNG)?;
        let source = TextureSource::file(DataPath::new(&path), TextureUsage::Data);
        let mut initial = source.decode()?;
        initial.mips[0].bytes.fill(77);
        let mut setup = RenderSetup::default();
        setup.register_model(ModelId(10), quad());
        setup.set_material_module(
            ModelId(10),
            MaterialModule {
                textures: vec![ModuleTexture::with_source(initial, source)],
                ..sampled_module()
            },
        );
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut renderer =
            Renderer::new(&gpu, wgpu::TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        let view = extra_views(&renderer).remove(0);
        let pixel = || -> Result<u8, Error> {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 4,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(
                view.texture().as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: Default::default(),
                },
                extent([1, 1]),
            );
            queue.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::channel();
            let slice = buffer.slice(..);
            slice.map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
            device.poll(wgpu::PollType::wait_indefinitely())?;
            rx.recv()??;
            Ok(slice.get_mapped_range()?[0])
        };
        assert_eq!(pixel()?, 77);
        renderer.asset_event(&gpu, AssetEvent::FileChanged(path.clone()))?;
        assert_eq!(pixel()?, 9);
        std::fs::write(&path, b"broken")?;
        assert!(
            renderer
                .asset_event(&gpu, AssetEvent::FileChanged(path.clone()))
                .is_err()
        );
        assert_eq!(pixel()?, 9);
        std::fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn shared_textures_upload_once_and_survive_a_rebuild() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let shared = Arc::new(texture());

        let mut setup = RenderSetup {
            preset: Preset::High,
            post: crate::PostProcess {
                ssao: None,
                ..Default::default()
            },
            ..Default::default()
        };
        setup.register_model(ModelId(0xff61), quad());
        setup.register_model(ModelId(0xff62), quad());
        setup.set_material_module_with_textures(
            ModelId(0xff61),
            sampled_module(),
            vec![Arc::clone(&shared)],
        );
        setup.set_material_module_with_textures(
            ModelId(0xff62),
            sampled_module(),
            vec![Arc::clone(&shared)],
        );
        setup.register_static_model(
            ModelId(0xff63),
            quad(),
            sampled_module(),
            vec![Arc::clone(&shared)],
        );

        let first = Renderer::new(&gpu, wgpu::TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        let first_views = extra_views(&first);
        assert_eq!(
            first_views.len(),
            3,
            "two modules and one static model each bind the shared texture"
        );
        assert_eq!(
            first_views[1], first_views[0],
            "the modules share one upload"
        );
        assert_eq!(
            first_views[2], first_views[0],
            "the static model reuses the same GPU texture on the first build"
        );

        let rebuilt = Renderer::new(&gpu, wgpu::TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        let rebuilt_views = extra_views(&rebuilt);
        assert_eq!(
            rebuilt_views, first_views,
            "a same-device rebuild reuses the uploads instead of cloning the texture"
        );
        Ok(())
    }

    /// Two constructors on one setup must not both see a pending static model and upload
    /// separate copies of a shared texture.
    #[test]
    fn concurrent_builds_share_one_upload() -> Result<(), Error> {
        let (device, queue) = device()?;
        let shared = Arc::new(texture());

        let mut setup = RenderSetup {
            preset: Preset::High,
            post: crate::PostProcess {
                ssao: None,
                ..Default::default()
            },
            ..Default::default()
        };
        setup.register_model(ModelId(0xff71), quad());
        setup.register_model(ModelId(0xff72), quad());
        setup.set_material_module_with_textures(
            ModelId(0xff71),
            sampled_module(),
            vec![Arc::clone(&shared)],
        );
        setup.set_material_module_with_textures(
            ModelId(0xff72),
            sampled_module(),
            vec![Arc::clone(&shared)],
        );
        setup.register_static_model(
            ModelId(0xff73),
            quad(),
            sampled_module(),
            vec![Arc::clone(&shared)],
        );

        let barrier = std::sync::Barrier::new(2);
        let device = &device;
        let queue = &queue;
        let setup = &setup;
        let builds: Vec<Result<Vec<TextureView>, Error>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        let gpu = GpuCx::new(device, queue);
                        let renderer = Renderer::new(
                            &gpu,
                            wgpu::TextureFormat::Rgba8Unorm,
                            Preset::High,
                            setup,
                        )?;
                        Ok(extra_views(&renderer))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("renderer build thread"))
                .collect()
        });

        let first = builds[0].as_ref().expect("first renderer");
        let second = builds[1].as_ref().expect("second renderer");
        assert_eq!(
            first, second,
            "two constructors on one setup share one GPU texture per shared Arc"
        );
        Ok(())
    }

    #[test]
    fn an_invalid_room_keeps_automatic_far_lighting() -> Result<(), Error> {
        use crate::gi::{DebugView, Volume};
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut renderer = Renderer::new(
            &gpu,
            TextureFormat::Rgba8Unorm,
            Preset::High,
            &RenderSetup::default(),
        )?;
        let mut scene = Scene {
            gi_open_world: true,
            gi_volume: Some((Volume::default(), DebugView::Off)),
            ..Default::default()
        };
        draw_test_view(&gpu, &mut renderer, &scene)?;
        let far = renderer.gi[1].as_ref().unwrap();
        assert!(far.far);
        let spacing = far.volume.spacing;

        scene.gi_secondary = Some(Volume {
            spacing: 0.,
            ..Default::default()
        });
        draw_test_view(&gpu, &mut renderer, &scene)?;
        let kept = renderer.gi[1].as_ref().unwrap();
        assert_eq!(kept.volume.spacing, spacing);
        assert!(kept.far);

        scene.gi_secondary = Some(Volume::default());
        draw_test_view(&gpu, &mut renderer, &scene)?;
        assert!(!renderer.gi[1].as_ref().unwrap().far);
        Ok(())
    }

    #[test]
    fn the_local_shadow_atlas_waits_for_a_light_that_casts() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut renderer = Renderer::new(
            &gpu,
            wgpu::TextureFormat::Rgba8Unorm,
            Preset::High,
            &RenderSetup::default(),
        )?;
        let light = crate::PointLight {
            position: glam::Vec3::ZERO,
            color: [1.; 3],
            intensity: 1.,
            radius: 1.,
        };
        let mut edge = |scene: &crate::Scene| {
            renderer.local.update(scene, 32, glam::Mat4::IDENTITY);
            renderer.allocate_local_shadows(&device);
            let atlas = renderer.local_depth.texture();
            [atlas.width(), atlas.height()]
        };
        let mut scene = crate::Scene::default();
        scene.light(light);
        assert_eq!(edge(&scene), [1, 1], "a light without shadows needs none");
        scene.shadowed_point_light(1, light);
        assert_eq!(edge(&scene), [2048, 1536]);
        assert_eq!(edge(&crate::Scene::default()), [2048, 1536], "kept after");
        // Another atlas holds nothing of what the last one showed, whoever replaces it.
        edge(&scene);
        let before = renderer.mark_local_shadows();
        assert_eq!(before, renderer.mark_local_shadows());
        assert_eq!(before.iter().flatten().count(), 6);
        renderer.local_depth = local_shadow_atlas(&device, [1; 2], renderer.format.shadow);
        renderer.allocate_local_shadows(&device);
        let after = renderer.mark_local_shadows();
        assert!((before.iter().zip(&after)).all(|(a, b)| a.is_none() || a != b));
        Ok(())
    }

    #[test]
    fn views_with_one_bake_share_its_atlas_and_free_it() -> Result<(), Error> {
        use amper_assets::bake::{BakedGi, Layout};
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let layout = Layout {
            volumes: vec![amper_assets::bake::Volume {
                min: -Vec3::ONE,
                max: Vec3::ONE,
                spacing: 2.,
            }],
            side: 8,
            tile: 4,
            charts: [("plane".into(), [0, 2])].into(),
        };
        let bake = || -> Result<_, Error> {
            let probes = vec![[Vec3::ZERO; 4]; 8];
            let gi = BakedGi::new(layout.clone(), probes, vec![0; 64 * 4])?;
            Ok(Some(Arc::new(gi)))
        };
        let views = || FrameUniforms::new(&device, 0, Vec::new());
        let (mut first, mut second) = (views(), views());
        let mut shared = BakeAtlases::new();
        let mut scene = crate::Scene {
            baked_gi: bake()?,
            ..Default::default()
        };
        assert!(first.sync_bake(&gpu, &scene, &mut shared));
        assert!(second.sync_bake(&gpu, &scene, &mut shared));
        assert!(Arc::ptr_eq(&first.atlas, &second.atlas));
        assert!(!first.sync_bake(&gpu, &scene, &mut shared));

        let old = Arc::downgrade(&first.atlas);
        scene.baked_gi = bake()?;
        assert!(first.sync_bake(&gpu, &scene, &mut shared));
        assert!(!Arc::ptr_eq(&first.atlas, &second.atlas), "another bake");
        scene.baked_gi = None;
        assert!(second.sync_bake(&gpu, &scene, &mut shared));
        assert_eq!(old.strong_count(), 0, "the last view frees the atlas");
        Ok(())
    }

    #[test]
    fn retired_world_storage_in_the_renderer_is_bounded() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut renderer = Renderer::new(
            &gpu,
            wgpu::TextureFormat::Rgba8Unorm,
            Preset::High,
            &RenderSetup::default(),
        )?;
        let mut worlds = crate::StaticWorlds::default();
        for _ in 0..100_000 {
            let id = worlds.build(&StaticWorldDesc::default());
            renderer.apply_worlds(&mut worlds);
            assert!(worlds.drop(id));
            renderer.apply_worlds(&mut worlds);
            assert!(!worlds.is_live(id));
        }
        let mut scene = crate::Scene::default();
        for _ in 0..65 {
            let id = worlds.build(&StaticWorldDesc::default());
            renderer.apply_worlds(&mut worlds);
            scene.set_world(id);
            assert!(worlds.drop(id));
            renderer.apply_worlds(&mut worlds);
            draw_test_view(&gpu, &mut renderer, &scene)?;
        }
        assert!(renderer.warned_worlds.len() <= 64);
        assert!(renderer.worlds.len() <= 1);
        assert!(renderer.world_revisions.len() <= 1);
        Ok(())
    }

    #[test]
    fn scattering_targets_go_when_nothing_scatters_any_more() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut setup = RenderSetup::default();
        let mut model = crate::primitives::cuboid();
        model.materials = vec![amper_assets::Material {
            shading: amper_assets::Shading::Pbr,
            lobes: amper_assets::Lobes {
                scattering: 1.,
                ..Default::default()
            },
            ..Default::default()
        }];
        model.meshes[0].primitives[0].material = Some(0);
        let id = ModelId(7);
        setup.register_model(id, model);
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer = Renderer::new(&gpu, format, Preset::High, &setup)?;
        let mut skin = crate::Scene::default();
        skin.mesh(id, glam::Affine3A::IDENTITY, &Default::default());
        let empty = crate::Scene::default();
        draw_test_view(&gpu, &mut renderer, &skin)?;
        let counts = renderer.pipeline_counts();
        let kept = |r: &Renderer| r.targets.as_ref().unwrap().diffusion.is_some();
        assert!(kept(&renderer));
        for _ in 0..59 {
            draw_test_view(&gpu, &mut renderer, &empty)?;
        }
        assert!(kept(&renderer), "a short absence keeps them");
        draw_test_view(&gpu, &mut renderer, &empty)?;
        assert!(!kept(&renderer));
        draw_test_view(&gpu, &mut renderer, &skin)?;
        assert!(kept(&renderer));
        assert_eq!(renderer.pipeline_counts(), counts);
        Ok(())
    }

    #[test]
    fn the_decal_grid_writes_only_what_changed() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut grid = crate::decal::Grid::new(&device, Vec::new());
        let decals = [crate::Decal {
            albedo: Some(glam::Vec3::ONE),
            ..Default::default()
        }];
        let upload = |grid: &mut crate::decal::Grid, x: f32| {
            let clip = glam::Mat4::from_translation(glam::Vec3::X * x);
            grid.upload(&queue, &decals, clip, Preset::High, glam::Vec3::ZERO)
        };
        assert!(upload(&mut grid, 0.));
        assert!(!upload(&mut grid, 0.), "a still camera writes nothing");
        assert!(upload(&mut grid, 0.5));
        assert!(!upload(&mut grid, 0.5));
        // Graph parameters share the texture. A larger one starts empty.
        assert!(grid.upload_parameters(&gpu, &[[1.; 4]])?);
        assert!(!grid.upload_parameters(&gpu, &[[1.; 4]])?);
        assert!(upload(&mut grid, 0.5), "the new texture has no decals yet");
        Ok(())
    }

    /// A lost device is replaced by one from a fresh instance, whose wgpu id can repeat.
    #[test]
    fn static_models_rebuild_on_a_fresh_device_after_a_reload() -> Result<(), Error> {
        fn register(setup: &mut RenderSetup) {
            let shared = Arc::new(texture());
            setup.set_material_module_with_textures(
                ModelId(0xff81),
                sampled_module(),
                vec![Arc::clone(&shared)],
            );
            setup.register_static_model(ModelId(0xff82), quad(), sampled_module(), vec![shared]);
        }

        let mut setup = RenderSetup {
            preset: Preset::High,
            post: crate::PostProcess {
                ssao: None,
                ..Default::default()
            },
            ..Default::default()
        };
        setup.register_model(ModelId(0xff81), quad());
        register(&mut setup);

        let (device, queue) = device()?;
        let token = crate::DeviceToken::new();
        let gpu = GpuCx::new(&device, &queue).with_token(&token);
        let first = Renderer::new(&gpu, wgpu::TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        let first_views = extra_views(&first);
        assert_eq!(first_views.len(), 2);
        // The same token is the same device: a rebuild reuses the uploads.
        let again = Renderer::new(&gpu, wgpu::TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        assert_eq!(extra_views(&again), first_views);
        drop((first, again));
        device.destroy();

        let (fresh_device, fresh_queue) = self::device()?;
        let fresh_token = crate::DeviceToken::new();
        let fresh = GpuCx::new(&fresh_device, &fresh_queue).with_token(&fresh_token);
        // The CPU data is gone, so the setup cannot serve the new device yet. It says so
        // instead of binding the dead device's views, whatever ids wgpu gave the devices.
        let error = Renderer::new(
            &fresh,
            wgpu::TextureFormat::Rgba8Unorm,
            Preset::High,
            &setup,
        )
        .err()
        .expect("stale static model is refused");
        assert!(
            error.to_string().contains("reload_static_models"),
            "{error}"
        );
        assert!(!setup.reload_static_models()?, "no hook is set yet");

        setup.set_static_model_reload(|setup| {
            register(setup);
            Ok(())
        });
        assert!(setup.reload_static_models()?);
        let rebuilt = Renderer::new(
            &fresh,
            wgpu::TextureFormat::Rgba8Unorm,
            Preset::High,
            &setup,
        )?;
        let rebuilt_views = extra_views(&rebuilt);
        assert_eq!(rebuilt_views.len(), 2);
        assert_eq!(
            rebuilt_views[1], rebuilt_views[0],
            "the reloaded module and static model still share one upload"
        );
        // The hook stays set for the next loss.
        assert!(setup.reload_static_models()?);
        Ok(())
    }

    /// Textures known by source alone are read when they upload ahead, in time slices, and the
    /// renderer binds those uploads in the order the modules list them.
    #[test]
    fn textures_known_by_source_upload_ahead_and_bind_in_order() -> Result<(), Error> {
        use std::{
            sync::atomic::{AtomicUsize, Ordering},
            time::Duration,
        };

        use crate::{ModuleTexture, TextureSource};

        let reads = Arc::new(AtomicUsize::new(0));
        let sized = |name: &str, size: u32| {
            let reads = Arc::clone(&reads);
            let source = TextureSource::new(move || {
                reads.fetch_add(1, Ordering::Relaxed);
                let mut texture = texture();
                texture.mips[0] = amper_assets::Mip {
                    width: size,
                    height: size,
                    bytes: vec![255; (size * size * 4) as usize],
                };
                Ok(texture)
            });
            ModuleTexture::from_source(name, source)
        };
        let mut setup = RenderSetup::default();
        setup.register_model(ModelId(0xffa1), quad());
        setup.set_material_module(
            ModelId(0xffa1),
            MaterialModule {
                textures: vec![sized("first", 8), texture().into()],
                ..sampled_module()
            },
        );
        setup.register_static_model(
            ModelId(0xffa2),
            quad(),
            MaterialModule {
                textures: vec![texture().into(), sized("second", 16), sized("third", 32)],
                ..sampled_module()
            },
            vec![Arc::new(texture())],
        );

        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        assert!(!setup.upload_ahead(&gpu, Duration::ZERO)?);
        assert_eq!(reads.load(Ordering::Relaxed), 0);
        assert!(setup.has_textures_to_decode());
        assert!(setup.upload_ahead(&gpu, Duration::MAX)?);
        assert_eq!(reads.load(Ordering::Relaxed), 3);
        assert!(!setup.has_textures_to_decode());

        for _ in 0..2 {
            let renderer =
                Renderer::new(&gpu, wgpu::TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
            let widths = renderer
                .programs
                .iter()
                .map(|program| program.extra().iter().map(|view| view.texture().width()))
                .map(Iterator::collect::<Vec<u32>>)
                .filter(|widths| !widths.is_empty())
                .collect::<Vec<_>>();
            assert_eq!(widths, [vec![8, 2], vec![2, 16, 32, 2]]);
        }
        assert_eq!(
            reads.load(Ordering::Relaxed),
            3,
            "a renderer reads none again"
        );
        assert_eq!(
            Arc::strong_count(&reads),
            2,
            "the static model let go of its sources, the module keeps its own"
        );
        Ok(())
    }

    #[test]
    fn a_call_goes_on_behind_the_shared_textures_that_are_there() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let setup = || {
            let mut setup = RenderSetup::default();
            setup.register_static_model(
                ModelId(0xffa9),
                quad(),
                sampled_module(),
                (0..4).map(|_| Arc::new(texture())).collect(),
            );
            setup
        };
        let (stepped, short) = (setup(), setup());
        for call in 1..=4 {
            let left = std::cell::Cell::new(true);
            let done = stepped.upload_ahead_while(&gpu, || left.replace(false))?;
            assert_eq!(done, call == 4);
        }
        // However short the time, a call takes a step.
        let calls = (0..4)
            .map(|_| short.upload_ahead(&gpu, std::time::Duration::from_nanos(1)))
            .collect::<Result<Vec<_>, Error>>()?;
        assert!(calls.contains(&true));
        Ok(())
    }

    #[test]
    fn replacing_a_registration_keeps_only_live_uploads_ahead() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut setup = RenderSetup::default();
        let shared = Arc::new(texture());
        let key = Arc::as_ptr(&shared) as usize;
        setup.set_material_module_with_textures(ModelId(1), sampled_module(), vec![shared]);
        assert!(setup.upload_ahead(&gpu, std::time::Duration::MAX)?);
        let first = setup.ahead.lock().unwrap().as_ref().unwrap().textures[&key]
            .1
            .clone();

        for _ in 0..4 {
            setup.set_material_module_with_textures(
                ModelId(2),
                sampled_module(),
                vec![Arc::new(texture())],
            );
            // One step suffices for the replacement. The first view stays bound.
            let left = std::cell::Cell::new(true);
            assert!(setup.upload_ahead_while(&gpu, || left.replace(false))?);
            let ahead = setup.ahead.lock().unwrap();
            let textures = &ahead.as_ref().unwrap().textures;
            assert_eq!(textures.len(), 2);
            assert_eq!(textures[&key].1, first);
        }

        let held = |setup: &RenderSetup| {
            let ahead = setup.ahead.lock().unwrap();
            ahead.as_ref().unwrap().textures.len()
        };
        let kept = Arc::new(texture());
        for textures in [Arc::clone(&kept), Arc::new(texture())] {
            setup.set_material_module_with_textures(ModelId(2), sampled_module(), vec![textures]);
            assert!(setup.upload_ahead(&gpu, std::time::Duration::MAX)?);
        }
        assert_eq!(held(&setup), 3, "the game still holds the replaced texture");
        drop(kept);
        assert!(setup.upload_ahead(&gpu, std::time::Duration::MAX)?);
        assert_eq!(held(&setup), 2);
        Ok(())
    }

    #[test]
    fn a_material_registered_after_an_upload_ahead_is_uploaded_too() -> Result<(), Error> {
        use std::{
            sync::atomic::{AtomicUsize, Ordering},
            time::Duration,
        };

        use crate::{ModuleTexture, TextureSource};

        let reads = Arc::new(AtomicUsize::new(0));
        let module = || {
            let reads = Arc::clone(&reads);
            let source = TextureSource::new(move || {
                reads.fetch_add(1, Ordering::Relaxed);
                Ok(texture())
            });
            MaterialModule {
                textures: vec![ModuleTexture::from_source("mask", source)],
                ..sampled_module()
            }
        };
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut setup = RenderSetup::default();
        setup.set_material_module(ModelId(0xffa4), module());
        setup.register_static_model(ModelId(0xffa5), quad(), module(), Vec::new());
        assert!(setup.upload_ahead(&gpu, Duration::MAX)?);
        assert_eq!(reads.load(Ordering::Relaxed), 2);
        assert!(setup.upload_ahead(&gpu, Duration::ZERO)?, "none is left");

        // A new material under the first ID, then one more model.
        setup.set_material_module(ModelId(0xffa4), module());
        assert!(!setup.upload_ahead(&gpu, Duration::ZERO)?);
        assert!(setup.upload_ahead(&gpu, Duration::MAX)?);
        assert_eq!(reads.load(Ordering::Relaxed), 3);
        setup.register_static_model(ModelId(0xffa6), quad(), module(), Vec::new());
        assert!(!setup.upload_ahead(&gpu, Duration::ZERO)?);
        assert!(setup.upload_ahead(&gpu, Duration::MAX)?);
        assert_eq!(reads.load(Ordering::Relaxed), 4);
        Ok(())
    }

    /// Every level of `view`'s texture, tightly packed. Only these builds can copy from it.
    #[cfg(all(debug_assertions, feature = "dev"))]
    pub(crate) fn levels(gpu: &GpuCx<'_>, view: &TextureView) -> Result<Vec<Vec<u8>>, Error> {
        let texture = view.texture();
        let mut levels = Vec::new();
        for level in 0..texture.mip_level_count() {
            let [width, height] =
                [texture.width(), texture.height()].map(|side| (side >> level).max(1));
            let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: u64::from(stride * height),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    mip_level: level,
                    ..texture.as_image_copy()
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(stride),
                        rows_per_image: None,
                    },
                },
                extent([width, height]),
            );
            gpu.queue.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::channel();
            let slice = buffer.slice(..);
            slice.map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
            gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
            rx.recv()??;
            let bytes = slice.get_mapped_range()?;
            let rows = bytes.chunks(stride as usize);
            levels.push(
                rows.flat_map(|row| &row[..width as usize * 4])
                    .copied()
                    .collect(),
            );
        }
        Ok(levels)
    }

    #[cfg(all(debug_assertions, feature = "dev"))]
    #[test]
    fn a_texture_uploaded_a_step_a_call_equals_one_uploaded_at_once() -> Result<(), Error> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use amper_assets::{Texture, TextureDecoder, TextureUsage};

        use crate::{ModuleTexture, TextureSource};

        // Odd sides, and a first level above the 4 MiB one step uploads.
        let (width, height) = (1333, 801);
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, width, height);
        encoder.set_color(png::ColorType::Rgb);
        let pixels: Vec<u8> = (0..width * height * 3)
            .map(|i| (i.wrapping_mul(0x9E37_79B1) >> 24) as u8)
            .collect();
        encoder.write_header()?.write_image_data(&pixels)?;
        let png: Arc<[u8]> = png.into();

        let opened = Arc::new(AtomicUsize::new(0));
        let in_steps = {
            let (png, opened) = (Arc::clone(&png), Arc::clone(&opened));
            TextureSource::in_steps(move || {
                opened.fetch_add(1, Ordering::Relaxed);
                Ok(TextureDecoder::new(
                    "map",
                    TextureUsage::Color,
                    Arc::clone(&png),
                ))
            })
        };
        let decode = move || {
            let mut texture = Texture::from_bytes("map".into(), TextureUsage::Color, &png)?;
            texture.generate_mips();
            Ok::<_, Error>(texture)
        };
        let expected: Vec<Vec<u8>> = decode()?.mips.into_iter().map(|mip| mip.bytes).collect();
        let setup = |source| {
            let mut setup = RenderSetup::default();
            setup.register_model(ModelId(0xffa7), quad());
            setup.set_material_module(
                ModelId(0xffa7),
                MaterialModule {
                    textures: vec![ModuleTexture::from_source("map", source)],
                    ..sampled_module()
                },
            );
            setup
        };
        let view = |setup: &RenderSetup, gpu: &GpuCx<'_>| {
            setup
                .material_texture(gpu.device, ModelId(0xffa7), 0)
                .expect("uploaded")
        };

        let (device, queue) = device()?;
        let token = crate::DeviceToken::new();
        let gpu = GpuCx::new(&device, &queue).with_token(&token);
        let at_once = setup(TextureSource::new(decode));
        let output = wgpu::TextureFormat::Rgba8Unorm;
        let _renderer = Renderer::new(&gpu, output, Preset::High, &at_once)?;
        // Not assert_eq, which would print every pixel.
        assert!(levels(&gpu, &view(&at_once, &gpu))? == expected);

        let mut stepped = setup(in_steps);
        let step = |setup: &RenderSetup, gpu: &GpuCx<'_>| {
            let left = std::cell::Cell::new(true);
            setup.upload_ahead_while(gpu, || left.replace(false))
        };
        let mut calls = 1;
        while !step(&stepped, &gpu)? {
            calls += 1;
        }
        assert!(calls > 2 * expected.len(), "{calls} calls");
        assert_eq!(opened.load(Ordering::Relaxed), 1, "it went on each time");
        assert!(levels(&gpu, &view(&stepped, &gpu))? == expected);

        // Another device begins again, and so does a changed registration, half way through.
        let (other_device, other_queue) = self::device()?;
        let other_token = crate::DeviceToken::new();
        let other = GpuCx::new(&other_device, &other_queue).with_token(&other_token);
        for reads in [2, 3] {
            for _ in 0..calls / 2 {
                assert!(!step(&stepped, &other)?);
            }
            assert_eq!(opened.load(Ordering::Relaxed), reads);
            stepped.set_material_module(ModelId(0xffa8), sampled_module());
        }
        // A third device while the second one's texture is half done.
        for _ in 0..calls / 2 {
            assert!(!step(&stepped, &other)?);
        }
        assert_eq!(opened.load(Ordering::Relaxed), 4);
        let (last_device, last_queue) = self::device()?;
        let last_token = crate::DeviceToken::new();
        let last = GpuCx::new(&last_device, &last_queue).with_token(&last_token);
        while !step(&stepped, &last)? {}
        assert_eq!(opened.load(Ordering::Relaxed), 5);
        assert!(levels(&last, &view(&stepped, &last))? == expected);
        Ok(())
    }

    #[test]
    fn a_failed_source_is_an_error_ahead_and_in_the_constructor() -> Result<(), Error> {
        use crate::{ModuleTexture, TextureSource};

        let source = TextureSource::new(|| Err("the file is gone".into()));
        let mut setup = RenderSetup::default();
        setup.register_model(ModelId(0xffa3), quad());
        setup.set_material_module(
            ModelId(0xffa3),
            MaterialModule {
                textures: vec![ModuleTexture::from_source("structure mask", source)],
                ..sampled_module()
            },
        );
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let ahead = setup.upload_ahead(&gpu, std::time::Duration::MAX).err();
        let output = wgpu::TextureFormat::Rgba8Unorm;
        let built = Renderer::new(&gpu, output, Preset::High, &setup).err();
        for error in [ahead, built] {
            let error = error.expect("the source failed").to_string();
            assert!(
                error.contains("structure mask") && error.contains("gone"),
                "{error}"
            );
        }
        Ok(())
    }

    /// A module texture with a source leaves RAM at its first upload. A same-device rebuild binds
    /// that upload again; a renderer on a replacement device gets its pixels from the source.
    /// A texture without a source stays in RAM and in the report.
    #[test]
    fn module_textures_with_a_source_survive_rebuilds_and_a_lost_device() -> Result<(), Error> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::{ModuleTexture, TextureHold, TextureSource};

        let decoded = Arc::new(AtomicUsize::new(0));
        let source = {
            let decoded = Arc::clone(&decoded);
            TextureSource::new(move || {
                decoded.fetch_add(1, Ordering::Relaxed);
                Ok(texture())
            })
        };
        let mut mask = texture();
        mask.name = "structure mask".into();
        mask.mips[0].bytes.reserve_exact(64 * 1024);
        let mut kept = texture();
        kept.name = "raw pixels".into();
        let mut setup = RenderSetup {
            preset: Preset::High,
            post: crate::PostProcess {
                ssao: None,
                ..Default::default()
            },
            ..Default::default()
        };
        setup.register_model(ModelId(0xff91), quad());
        setup.register_model(ModelId(0xff92), quad());
        setup.set_material_module(
            ModelId(0xff91),
            MaterialModule {
                textures: vec![ModuleTexture::with_source(mask, source)],
                ..sampled_module()
            },
        );
        setup.set_material_module(
            ModelId(0xff92),
            MaterialModule {
                textures: vec![kept.into()],
                ..sampled_module()
            },
        );
        let holds = |setup: &RenderSetup| {
            setup
                .retained_textures()
                .into_iter()
                .map(|texture| (texture.name, texture.hold))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            holds(&setup),
            [
                ("structure mask".to_string(), TextureHold::UntilUpload),
                ("raw pixels".to_string(), TextureHold::ForRebuilds),
            ]
        );
        let registered = setup.presentation_copy_bytes();

        let (device, queue) = device()?;
        let token = crate::DeviceToken::new();
        let gpu = GpuCx::new(&device, &queue).with_token(&token);
        let first = Renderer::new(&gpu, wgpu::TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
        let first_views = extra_views(&first);
        assert_eq!(first_views.len(), 2);
        assert_eq!(
            holds(&setup),
            [("raw pixels".to_string(), TextureHold::ForRebuilds)],
            "the upload released the mask's pixels"
        );
        assert!(setup.presentation_copy_bytes() + 64 * 1024 <= registered);

        let again = Renderer::new(
            &gpu,
            wgpu::TextureFormat::Rgba8Unorm,
            Preset::Medium,
            &setup,
        )?;
        assert_eq!(
            extra_views(&again),
            first_views,
            "a same-device rebuild, at another preset, binds the first uploads"
        );
        assert_eq!(decoded.load(Ordering::Relaxed), 0);
        drop((first, again));
        device.destroy();

        let (fresh_device, fresh_queue) = self::device()?;
        let fresh_token = crate::DeviceToken::new();
        let fresh = GpuCx::new(&fresh_device, &fresh_queue).with_token(&fresh_token);
        let rebuilt = Renderer::new(
            &fresh,
            wgpu::TextureFormat::Rgba8Unorm,
            Preset::High,
            &setup,
        )?;
        let rebuilt_views = extra_views(&rebuilt);
        // wgpu ids repeat across instances, so the views cannot be compared with the dead
        // device's; the source call shows the mask was uploaded again.
        assert_eq!(rebuilt_views.len(), 2);
        assert_eq!(decoded.load(Ordering::Relaxed), 1, "the source ran once");
        assert_eq!(
            holds(&setup),
            [("raw pixels".to_string(), TextureHold::ForRebuilds)],
            "the decoded pixels were dropped after the new upload"
        );
        let next = Renderer::new(
            &fresh,
            wgpu::TextureFormat::Rgba8Unorm,
            Preset::High,
            &setup,
        )?;
        assert_eq!(extra_views(&next), rebuilt_views);
        assert_eq!(decoded.load(Ordering::Relaxed), 1);
        Ok(())
    }
}

#[test]
fn pack_programs_cover_stock_emissive_and_custom_without_duplicates() {
    let program = |i| ModelStyle {
        program: Some(i),
        ..Default::default()
    };
    let custom = BTreeMap::from([
        (2, program(6)),
        (3, program(12)),
        (4, program(13)),
        (
            5,
            ModelStyle {
                program: None,
                edge: [0.5, 0.0],
                ..Default::default()
            },
        ),
    ]);
    let select = |ids: &[ModelId]| pack_programs(ids, &custom, 6, |index| index == 6);
    assert!(select(&[]).is_empty());
    assert_eq!(select(&[ModelId(3), ModelId(3)]), BTreeSet::from([12]));
    assert_eq!(
        select(&[ModelId(1), ModelId(2), ModelId(3)]),
        (0..13).collect()
    );
    assert_eq!(select(&[ModelId(5)]), (0..6).collect());
}
