//! GPU scene rendering on `wgpu`, with game-supplied materials and shaders.
//!
//! The renderer draws what a [`Scene`] holds: skinned and rigid models, billboards, socket
//! attachments, a static world, point lights and post-processing, with cascaded shadows and
//! optional SSAO. A game registers models and material variants in [`RenderSetup`] once, then
//! submits a fresh scene each frame. [`Renderer`] owns the swapchain-facing targets and draws
//! the scene for the shell.
//!
//! # Main types
//!
//! - [`Scene`]: per-frame submissions, lights, debug view and post effects.
//! - [`RenderSetup`]: registered models, material variants, lighting and presets.
//! - [`Renderer`]: GPU state that draws scenes into a target or the window.
//! - [`Look`]: per-instance colour, flash, rim, dissolve, pulse and opacity.
//! - [`ModelId`], [`Lod`], [`RigId`]: what an instance draws.
//! - [`MaterialVariant`] and [`MaterialModule`]: texture and shader overrides on one model.
//! - [`RenderTarget`], [`TargetId`] and [`TargetView`]: off-screen scenes for UI images.
//! - [`Preset`] and [`Lighting`]: quality and directional-light defaults.
//! - [`DirectionalLight`], [`ShadowSettings`] and [`SsaoSettings`]: shadow and AO controls.
//! - [`DebugView`] and [`PostProcess`]: diagnostics and colour grading.
//! - [`primitives`]: built-in meshes such as a quad, box and sphere.
//! - [`wgpu`]: the underlying graphics API, re-exported so a game need not depend on it.
//!
//! # Features
//!
//! - `dev` refreshes file-backed module textures in native debug builds.
//! - `webgpu`: the browser WebGPU backend. Default for a `wasm32` build.
//! - `webgl2`: the browser WebGL2 fallback instead. Select exactly one on `wasm32`.
//! - `fxc`: exposes the D3D12 HLSL that a Windows shader compiler consumes, for offline checks.
//!
//! # Platform notes
//!
//! Native builds use Vulkan, D3D12 or Metal through `wgpu`. A `wasm32` build selects either
//! WebGPU or WebGL2; choosing both is a compile error. Native Vulkan can reuse a persistent
//! pipeline cache. Browser WebGL2 builds material pipelines when a frame first draws them.
//!
//! # Example
//!
//! Submitting a mesh and a light into one frame's scene:
//!
//! ```
//! use amper_client_core::glam::Affine3A;
//! use amper_render::{Look, ModelId, PointLight, Scene};
//!
//! let mut scene = Scene::with_capacity(64);
//! let look = Look::default();
//! scene.mesh(ModelId(0), Affine3A::IDENTITY, &look);
//! scene.light(PointLight {
//!     position: [0.0, 2.0, 0.0].into(),
//!     color: [1.0, 0.9, 0.8],
//!     intensity: 4.0,
//!     radius: 6.0,
//! });
//! assert_eq!(scene.instance_count(), 1);
//! ```
#![allow(clippy::disallowed_methods)]

#[cfg(all(target_arch = "wasm32", feature = "webgpu", feature = "webgl2"))]
compile_error!("select either WebGPU or WebGL2");

mod bloom;
mod compile;
#[doc(hidden)]
pub use compile::{compile_aside, compiled, compiling, reject, rejected};
mod decal;
pub use decal::Decal;
mod fog;
pub use fog::{FogSettings, FogShape, FogVolume};
mod exposure;
pub use exposure::AutoExposure;
// A tooling interface (capture input from an external editor's replay sidecar), not engine API: hidden
// from the docs and not covered by the release's API promises.
#[doc(hidden)]
pub mod bringup;
mod debug_view;
pub mod effect_lights;
#[cfg(feature = "fxc")]
pub mod fxc;
mod geometry;
pub mod gi;
/// Internal instance setup shared by engine crates, outside the stable API.
#[doc(hidden)]
pub mod instance;
mod lod;
mod module_texture;
pub mod multimesh;
pub mod occlusion;
mod outline;
pub mod pipeline_stats;
mod post;
pub mod primitives;
mod probe;
mod reflections;
pub mod terrain;
pub use reflections::Reflections;
mod renderer;
pub use probe::{ProbeBox, ReflectionProbe};
pub mod environment;
pub mod shader_graph;
mod shadows;
pub mod sky;
mod ssao;
mod stylised;
#[cfg(feature = "dev")]
pub mod thumbnail;
#[cfg(not(target_arch = "wasm32"))]
pub mod urgency;
#[cfg(test)]
mod webgpu_tests;

pub use amper_assets::{ModelId, PartMask};
use amper_client_core::{FrameTime, Observer, PaletteArena, Rgb, RigId, SocketId, Sockets};
pub use bloom::BloomSettings;
pub use debug_view::DebugView;
pub use geometry::{InstanceFilter, MaterialModule, MaterialPass, MaterialPhase, texture_support};
use glam::{Affine3A, Mat4, Vec3};
pub use module_texture::{ModuleTexture, RetainedTexture, TextureHold, TextureSource};
pub use post::{
    CameraEffects, DepthOfField, FilmGrain, GradeLut, MultiplyMaskId, PostInput, PostProcess,
    SceneMultiply, ScreenMultiply, Tonemapper, Vignette,
};
pub use renderer::{
    FrameInputs, MainView, RenderTarget, Renderer, SHADER_CLOCK_PERIOD, SceneOverlays,
    TargetBatchItem, TargetFrame, TargetId, TargetView, Warmup, WarmupProgress,
    validate_target_size,
};
pub use shadows::{Cascade, DirectionalLight, LightingFrame, ShadowFrame, ShadowSettings};
pub use ssao::{Ao, ContactSettings, SsaoNormals, SsaoSettings};
pub use stylised::{FaceShadow, Stylised};
pub use wgpu;

/// Handle to a registered static world, valid until that world is dropped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StaticWorldId(
    /// Index into the world store, never recycled after removal.
    pub u32,
);

/// Mesh detail level requested for a draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lod {
    /// Original, most detailed mesh.
    #[default]
    Lod0,
    /// First reduced mesh for intermediate distances.
    Lod1,
    /// Second reduced mesh for distant instances.
    Lod2,
}

/// Per-instance appearance. Colours are linear, not sRGB. The default draws the model as
/// authored; a game sets team colour, flash, rim, dissolve or opacity for status effects.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Linear RGB. Stock materials use this as the team tint on masked atlas
    /// regions only. White (the default) preserves the baked colours.
    pub color: Rgb,
    /// Flash strength in the first effect channel, zero by default.
    pub flash: f32,
    /// Flash tint for consumers of the full look. The standard payload omits it.
    pub flash_color: Rgb,
    /// Rim lighting strength in the second effect channel, zero by default.
    pub rim: f32,
    /// Rim tint for consumers of the full look. The standard payload omits it.
    pub rim_color: Rgb,
    /// Dissolve amount in the third effect channel, zero by default.
    pub dissolve: f32,
    /// Suggested edge tint for effects reading the full look. The standard payload omits it.
    pub dissolve_edge: Rgb,
    /// Pulse strength in the fourth effect channel, zero by default.
    pub pulse: f32,
    /// Alpha in the first payload vector, from transparent (0) to opaque (1).
    pub opacity: f32,
    /// Silhouette request for consumers of the full look. The standard payload omits it.
    pub silhouette: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            color: [1.0; 3],
            flash: 0.0,
            flash_color: [1.0; 3],
            rim: 0.0,
            rim_color: [1.0; 3],
            dissolve: 0.0,
            dissolve_edge: [1.0; 3],
            pulse: 0.0,
            opacity: 1.0,
            silhouette: false,
        }
    }
}

/// Local light with finite reach, submitted through [`Scene::light`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointLight {
    /// Light origin in world space.
    pub position: Vec3,
    /// Linear RGB tint before intensity scaling.
    pub color: Rgb,
    /// Positive brightness multiplier used to prioritize lights under budget.
    pub intensity: f32,
    /// Positive reach in world units.
    pub radius: f32,
}

/// How a [`Scene::billboard`] instance turns to the camera of each view it is drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Billboard {
    /// Faces the camera squarely: the transform's X, Y and Z axes are read along the
    /// camera's right, its up and the direction back to it. A rotation about Z in the
    /// transform rolls the instance on the screen.
    Facing,
    /// Keeps the transform's own Y axis and turns about it until Z points at the camera.
    /// Upright while that axis is world up (a banner, a floating number that never leans);
    /// a streak when it runs from tail to head.
    Axis,
}

/// The camera a view draws with, for turning billboards to it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CameraFrame {
    right: Vec3,
    up: Vec3,
    back: Vec3,
    /// Where a perspective view's rays meet. An orthographic view has none.
    eye: Option<Vec3>,
}

/// Whether a view narrows towards an eye. In an orthographic view nothing on screen changes with
/// the camera's distance.
pub(crate) fn is_perspective(view_projection: Mat4) -> bool {
    // Clip w varies with position at any nonzero scale of a perspective matrix.
    view_projection.row(3).truncate() != Vec3::ZERO
}

/// Whether a perspective view has its far plane at infinity: depth 1 is then no place.
pub(crate) fn is_endless(view_projection: Mat4) -> bool {
    let (z, w) = (view_projection.row(2), view_projection.row(3));
    is_perspective(view_projection) && z.truncate() == w.truncate()
}

/// Where a perspective view shows the point `ndc` once its clip W is `w`. W grows evenly with the
/// distance in front of the camera and is zero at the eye. It does not need a far plane.
pub(crate) fn point_at_w(view_projection: Mat4, ndc: glam::Vec2, w: f32) -> Vec3 {
    let rows = [0, 1, 3].map(|row| view_projection.row(row));
    let axes = rows.map(|row| row.truncate());
    let offset = Vec3::from_array(rows.map(|row| row.w));
    glam::Mat3::from_cols_array_2d(&axes.map(|axis| axis.to_array()))
        .transpose()
        .inverse()
        * (ndc.extend(1.0) * w - offset)
}

/// Use the supplied view unchanged or derive it from the combined matrix and any known eye.
/// Identity if the matrix has no inverse.
pub(crate) fn view_or_derived(
    given: Option<Mat4>,
    view_projection: Mat4,
    eye: Option<Vec3>,
) -> Mat4 {
    let derive = || {
        let across = view_projection.row(0).truncate();
        let perspective = is_perspective(view_projection);
        let forward = if perspective {
            view_projection.row(3).truncate().normalize()
        } else {
            let axis = across.cross(view_projection.row(1).truncate()).normalize();
            axis * axis.dot(view_projection.row(2).truncate()).signum()
        };
        let eye = eye.unwrap_or_else(|| {
            if perspective {
                return point_at_w(view_projection, glam::Vec2::ZERO, 0.0);
            }
            // Orthographic depth cannot distinguish a camera translation from a shift
            // of both clipping planes. Keep the origin when it lies on the centre ray.
            let origin = view_projection.w_axis;
            if origin.x == 0.0 && origin.y == 0.0 && (0.0..=origin.w).contains(&origin.z) {
                Vec3::ZERO
            } else {
                view_projection.inverse().project_point3(Vec3::ZERO)
            }
        });
        // A projection off the view axis adds some of the view direction to its first row.
        let right = (across - forward * forward.dot(across)).normalize();
        // A reflection reverses the cross product but preserves the projected up direction.
        let up = right.cross(forward);
        let up = up * up.dot(view_projection.row(1).truncate()).signum();
        let view = Mat4::from_cols(
            right.extend(-right.dot(eye)),
            up.extend(-up.dot(eye)),
            (-forward).extend(forward.dot(eye)),
            glam::Vec4::W,
        )
        .transpose();
        view.is_finite().then_some(view)
    };
    given.or_else(derive).unwrap_or(Mat4::IDENTITY)
}

impl CameraFrame {
    /// Parallel rays follow the view axes. Only perspective billboards turn towards the eye.
    pub(crate) fn new(view_projection: Mat4, view: Mat4, eye: Option<Vec3>) -> Self {
        let right = view.row(0).truncate().normalize_or(Vec3::X);
        let back = right.cross(view.row(1).truncate()).normalize_or(Vec3::Z);
        Self {
            right,
            up: back.cross(right),
            back,
            eye: eye.filter(|eye| is_perspective(view_projection) && eye.is_finite()),
        }
    }

    /// Where `root` stands once it has turned to this camera.
    pub(crate) fn place(&self, mode: Billboard, root: Affine3A) -> Affine3A {
        let matrix3 = match mode {
            Billboard::Facing => {
                glam::Mat3A::from_cols(self.right.into(), self.up.into(), self.back.into())
                    * root.matrix3
            }
            Billboard::Axis => {
                let axis = Vec3::from(root.matrix3.y_axis);
                let toward = self
                    .eye
                    .map_or(self.back, |eye| eye - Vec3::from(root.translation));
                // Seen end on, the axis leaves no side to turn to: lie across the screen.
                let across = axis
                    .cross(toward)
                    .try_normalize()
                    .or_else(|| self.up.cross(axis).try_normalize())
                    .unwrap_or(self.right);
                let facing = across.cross(axis).normalize_or(self.back);
                glam::Mat3A::from_cols(
                    (across * root.matrix3.x_axis.length()).into(),
                    axis.into(),
                    (facing * root.matrix3.z_axis.length()).into(),
                )
            }
        };
        Affine3A {
            matrix3,
            translation: root.translation,
        }
    }
}

/// Submission event delivered to a [`Scene`] observer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SceneCall {
    /// The look the caller passed and the payload the instance draws with: `look.payload()`
    /// unless the caller packed its own for a custom material.
    Skinned(
        /// Animated model selected for drawing.
        ModelId,
        /// Requested mesh detail.
        Lod,
        /// Palette supplying the pose.
        RigId,
        /// Appearance supplied by the caller.
        Look,
        /// Shader data for the animated instance.
        InstancePayload,
    ),
    /// As for `Skinned`: the look passed, and the payload drawn.
    Mesh(
        /// Rigid model selected for drawing.
        ModelId,
        /// Model-to-world transform.
        Affine3A,
        /// Appearance supplied by the caller.
        Look,
        /// Shader data for the rigid instance.
        InstancePayload,
    ),
    /// A rigid draw with static atlas coordinates in UV1.
    LightmappedMesh(
        /// Model with lightmap UVs.
        ModelId,
        /// Model-to-world transform.
        Affine3A,
        /// Appearance supplied by the caller.
        Look,
        /// Shader data for the lightmapped instance.
        InstancePayload,
    ),
    /// The transform is the one submitted, before the instance turns to a camera.
    Billboard(
        /// Model turned toward the camera.
        ModelId,
        /// Rule for orienting the model.
        Billboard,
        /// World transform before camera alignment.
        Affine3A,
        /// Appearance supplied by the caller.
        Look,
        /// Two vectors sent to the instance shader.
        InstancePayload,
    ),
    /// Selects the static geometry for the frame.
    SetWorld(
        /// World registered with the renderer.
        StaticWorldId,
    ),
    /// Reports a watch sphere submitted to the scene.
    Watch(
        /// Sphere centre in world space.
        Vec3,
        /// Sphere radius in world units.
        f32,
    ),
    /// Reports a submitted local light.
    Light(
        /// Position, tint, intensity and reach of the light.
        PointLight,
    ),
}

/// An appearance registered in `RenderSetup`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MaterialVariantId(std::num::NonZeroUsize);

impl MaterialVariantId {
    fn index(self) -> usize {
        self.0.get() - 1
    }
}

/// Material inputs for an instance. The model's shader, passes and geometry are reused.
#[derive(Clone, Debug)]
pub struct MaterialVariant {
    /// A reserved texture-only ZPAK. Its materials map to the base model's material indices.
    pub textures: Option<ModelId>,
    /// Linear RGBA multiplied into the base material's color.
    pub tint: [f32; 4],
    /// Texture indices in the pack, ordered from shader binding 6. Absent entries inherit.
    pub extra_textures: Vec<Option<u32>>,
}

impl Default for MaterialVariant {
    fn default() -> Self {
        Self {
            textures: None,
            tint: [1.0; 4],
            extra_textures: Vec::new(),
        }
    }
}

/// Animated draw that pairs a model with a pose and world placement.
#[derive(Clone, Copy, Debug)]
pub struct SkinnedInstance {
    /// Registered model containing the skinned mesh.
    pub model: ModelId,
    /// Requested mesh detail.
    pub lod: Lod,
    /// Pose to read from the frame palette arena.
    pub rig: RigId,
    /// Transform placing the posed model in world space.
    pub root: Affine3A,
    /// Material override, or the model’s original material when absent.
    pub variant: Option<MaterialVariantId>,
}

/// A rigid mesh placed at an animated socket, with an optional socket-local offset.
#[derive(Clone, Copy, Debug)]
pub struct SocketAttachment {
    /// Registered model to attach.
    pub model: ModelId,
    /// Requested detail of the attached mesh.
    pub lod: Lod,
    /// Rig supplying the socket pose.
    pub rig: RigId,
    /// Attachment point on the rig.
    pub socket: SocketId,
    /// Transform from model space into socket space.
    pub local: Affine3A,
    /// Material override for the attachment, if any.
    pub variant: Option<MaterialVariantId>,
}

/// Camera occlusion policy. Supply the proxy separately in Scene::occluders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OcclusionMode {
    /// Allow the renderer to reject hidden instances.
    #[default]
    Default,
    /// Bypass occlusion rejection for this instance.
    Ignore,
    /// Exclude this proxy from visible geometry.
    OccluderOnly,
}

#[derive(Clone, Copy)]
struct Submission {
    occlusion: OcclusionMode,
    decal_mask: u8,
    parts: PartMask,
    model: ModelId,
    lod: Lod,
    root: Affine3A,
    rig: Option<RigId>,
    payload: InstancePayload,
    variant: Option<MaterialVariantId>,
    lightmapped: bool,
    billboard: Option<Billboard>,
}

/// Two four-component vectors read by an instance shader. [`Look::payload`] supplies the standard
/// layout.
pub type InstancePayload = [[f32; 4]; 2];

impl Look {
    /// Packs the standard per-instance shader inputs. Custom shaders can supply their own payload.
    pub fn payload(self) -> InstancePayload {
        [
            [self.color[0], self.color[1], self.color[2], self.opacity],
            [self.flash, self.rim, self.dissolve, self.pulse],
        ]
    }
}

/// The most instances one [`Scene`] will hold. Past it, submissions are refused and counted
/// by [`Scene::dropped_instances`], which no real frame should reach: the scene grows to fit
/// instead. A debug build panics at the first refusal, and every build prints a line first.
pub const MAX_SCENE_INSTANCES: usize = 1 << 22;

/// What a [`Scene`] has held and refused, see [`Scene::stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneStats {
    /// The largest number of instances the scene has held at once since it was created. A
    /// scene `clear` does not reset it, so it stays the high-water mark for sizing the
    /// starting reservation.
    pub peak: usize,
    /// The starting reservation given to [`Scene::with_capacity`]. The scene grows past it.
    pub reserved: usize,
    /// The quality tier's soft instance budget, or `None` for no budget. The scene still
    /// grows past it; see [`Scene::set_instance_budget`].
    pub budget: Option<usize>,
    /// Submissions refused by [`MAX_SCENE_INSTANCES`]. Zero in a normal run.
    pub dropped: u64,
}

/// One frame's draw list, built fresh by the game each time. Submissions are recorded, not
/// drawn; the renderer resolves socket attachments after animation and then draws the scene.
/// A scene grows past its starting capacity instead of dropping instances, up to
/// [`MAX_SCENE_INSTANCES`].
pub struct Scene {
    /// World-space occluders for this frame. Cleared with the draw list.
    pub occluders: amper_assets::occlusion::Occluders,
    /// Submit each frame. Only the main camera updates the cache.
    pub gi_volume: Option<(gi::Volume, gi::DebugView)>,
    /// Request to capture indirect lighting for baking.
    pub gi_capture: Option<gi::BakeRequest>,
    /// Shared baked indirect lighting retained across frame clears.
    pub gi_bake: Option<std::sync::Arc<gi::Bake>>,
    /// Optional additional volume for indirect lighting.
    pub gi_secondary: Option<gi::Volume>,
    /// Static geometry to voxelize for indirect lighting.
    pub gi_meshes: Vec<gi::StaticMesh>,
    /// World-space triangles paired with their diffuse colour for GI voxelization.
    pub gi_terrain: Vec<([Vec3; 3], Vec3)>,
    /// Sky radiance used for indirect lighting.
    pub gi_sky: Vec3,
    /// Rays per probe update. Zero selects 32 or 64 by tier, and explicit counts round up
    /// to a power of two after clamping to 16 through 128.
    pub gi_rays: u32,
    /// Enable open-world GI volume placement.
    pub gi_open_world: bool,
    /// Box blockers for indirect lighting. The first [`gi::MAX_SOLIDS`] valid ones are used. The
    /// others are left out, and the log says so once.
    pub gi_solids: Vec<gi::Solid>,
    /// Normalized scene edges (left, top, right, bottom). UI stays full screen.
    pub viewport_clip: Option<[f32; 4]>,
    /// Optional diffuse lighting, retained across clear(). Set to None when leaving the world.
    pub baked_gi: Option<std::sync::Arc<amper_assets::bake::BakedGi>>,
    instances: Vec<Submission>,
    graph_values: Vec<[f32; 4]>,
    multimeshes: Vec<multimesh::Registered>,
    motion_ids: std::collections::BTreeMap<usize, (u64, usize)>,
    decals: Vec<Decal>,
    decal_mask: u8,
    attachments: Vec<(SocketAttachment, Look, InstancePayload, PartMask, u8)>,
    /// How many of `attachments`, from the front, are among `instances` already.
    resolved: usize,
    /// The last [`Scene::resolve_sockets`]: `resolved` before it, and the range it added to
    /// `instances`.
    last_resolve: (usize, core::ops::Range<usize>),
    world: Option<StaticWorldId>,
    world_modes: Vec<OcclusionMode>,
    world_looks: Vec<(usize, Look)>,
    world_decal_masks: std::collections::BTreeMap<usize, u8>,
    watches: Vec<(Vec3, f32)>,
    effect_light_stats: effect_lights::EffectLightStats,
    /// Brightest first. The three lists after it hold the rest of each light.
    lights: Vec<PointLight>,
    shadow_ids: Vec<Option<u64>>,
    cone_widths: Vec<f32>,
    cones: Vec<[f32; 4]>,
    frame_inputs: FrameInputs,
    has_game_uniform: bool,
    sky: Option<sky::Source>,
    sky_reflections_only: bool,
    environment: Option<environment::Effects>,
    camera_effects: Option<CameraEffects>,
    camera_cut: bool,
    clear_override: Option<wgpu::Color>,
    arena_ev: Option<[f32; 2]>,
    fog_override: Option<(f32, Rgb)>,
    environment_fog: Option<(f32, Rgb)>,
    environment_skip_fog: bool,
    skip_fog: bool,
    debug_view: DebugView,
    multiply: ScreenMultiply,
    scene_multiply: Option<SceneMultiply>,
    /// The reservation given to [`Scene::with_capacity`]; `instances` grows past it.
    reserved: usize,
    /// The largest [`Scene::instance_count`] reached since the scene was created.
    peak: usize,
    /// The quality tier's soft instance budget, or `None`.
    budget: Option<usize>,
    /// Set when the scene first passed `budget`, so the line is logged once.
    budget_reported: bool,
    dropped: u64,
    /// Receives [`SceneCall`] events as the game submits them, before visibility culling.
    pub observer: Observer<SceneCall>,
}

impl Default for Scene {
    fn default() -> Self {
        Self::with_capacity(1024)
    }
}

/// Controls exposure and highlight rolloff independently of bloom.
#[derive(Clone, Copy, Debug, Default)]
pub struct Highlights {
    /// Bounds on metered EV before manual compensation. Equal bounds pin it.
    pub arena_ev: Option<[f32; 2]>,
    /// Peak-channel shoulder strength from zero (original curve) to one.
    pub shoulder: f32,
    /// Extract linear bloom using opaque output alpha as weight and defer
    /// transparent queues at or above this value until after extraction.
    pub overlay_queue: Option<i32>,
}

impl Highlights {
    /// Opt-in defaults. Use linear post input and enable bloom separately.
    pub fn for_preset(preset: Preset) -> Self {
        Self {
            arena_ev: Some([0.; 2]),
            shoulder: 1.,
            overlay_queue: (preset != Preset::Mobile).then_some(3024),
        }
    }
    fn params(self, area: Option<[f32; 2]>) -> [f32; 4] {
        let [lo, hi] = area.or(self.arena_ev).unwrap_or([-16., 16.]);
        let lo = lo.clamp(-16., 16.);
        [lo, hi.clamp(lo, 16.), self.shoulder.clamp(0., 1.), 0.]
    }
}

impl Scene {
    /// Override metered EV bounds for this frame. Pass the same value twice to pin.
    pub fn set_arena_ev(&mut self, min: f32, max: f32) {
        self.arena_ev = Some([min, max]);
    }

    /// Makes a scene that reserves room for `instances` submissions. The reservation keeps
    /// steady-state frames allocation-free; a frame that submits more grows the scene instead
    /// of dropping anything.
    pub fn with_capacity(instances: usize) -> Self {
        amper_client_core::heap_scope!(Render);
        Self {
            viewport_clip: None,
            baked_gi: None,
            occluders: Default::default(),
            gi_volume: None,
            gi_capture: None,
            gi_bake: None,
            gi_secondary: None,
            gi_meshes: Vec::new(),
            gi_terrain: Vec::new(),
            gi_sky: Vec3::ZERO,
            gi_rays: 0,
            gi_open_world: false,
            gi_solids: Vec::new(),
            instances: Vec::with_capacity(instances),
            graph_values: Vec::new(),
            multimeshes: Vec::new(),
            motion_ids: Default::default(),
            attachments: Vec::new(),
            resolved: 0,
            last_resolve: Default::default(),
            decals: Vec::new(),
            decal_mask: 255,
            world: None,
            world_modes: Vec::new(),
            world_looks: Vec::new(),
            world_decal_masks: Default::default(),
            watches: Vec::with_capacity(6),
            effect_light_stats: Default::default(),
            lights: Vec::with_capacity(shadows::CANDIDATES),
            shadow_ids: Vec::with_capacity(shadows::CANDIDATES),
            cone_widths: Vec::with_capacity(shadows::CANDIDATES),
            cones: Vec::with_capacity(shadows::CANDIDATES),
            frame_inputs: FrameInputs::default(),
            has_game_uniform: false,
            sky: None,
            sky_reflections_only: false,
            environment: None,
            camera_effects: None,
            camera_cut: false,
            clear_override: None,
            arena_ev: None,
            fog_override: None,
            environment_fog: None,
            environment_skip_fog: false,
            skip_fog: false,
            debug_view: DebugView::Off,
            multiply: ScreenMultiply::default(),
            scene_multiply: None,
            reserved: instances,
            peak: 0,
            budget: None,
            budget_reported: false,
            dropped: 0,
            observer: Observer::default(),
        }
    }

    /// Whether one more submission fits under the safety maximum, counting a refused one.
    fn admit_instance(&mut self) -> bool {
        if self.instance_count() < MAX_SCENE_INSTANCES {
            return true;
        }
        if self.dropped == 0 {
            eprintln!(
                "amper: a scene is holding {MAX_SCENE_INSTANCES} instances, its safety maximum; \
                 further submissions are dropped. This is not a capacity setting to raise: \
                 the frame is submitting without bound."
            );
        }
        self.dropped += 1;
        #[cfg(debug_assertions)]
        panic!("amper: a scene exceeded its {MAX_SCENE_INSTANCES}-instance safety maximum");
        #[cfg(not(debug_assertions))]
        false
    }

    /// Records the current count in the high-water mark after a push. The quality tier's
    /// budget only reports: the scene keeps growing and logs once when it first passes it.
    fn note_instances(&mut self) {
        self.peak = self.peak.max(self.instance_count());
        if let Some(budget) = self.budget
            && !self.budget_reported
            && self.instance_count() > budget
        {
            self.budget_reported = true;
            log::info!(
                "amper: a scene holds {} instances, past its quality tier's {budget}-instance \
                 budget; it keeps growing. The budget only tells a game what the tier is sized for.",
                self.instance_count()
            );
        }
    }

    fn instance(&mut self, instance: Submission, call: SceneCall) {
        amper_client_core::heap_scope!(Render);
        if self.admit_instance() {
            self.instances.push(instance);
            self.note_instances();
        }
        self.observer.emit(call);
    }

    /// Submits a skinned model at the rig's own root. The palette is already in world space,
    /// so no instance transform is applied; this is [`skinned_at`](Self::skinned_at) with an
    /// identity root.
    pub fn skinned(&mut self, model: ModelId, lod: Lod, rig: RigId, look: &Look) {
        self.skinned_at(model, lod, rig, Affine3A::IDENTITY, look, look.payload());
    }

    /// Submits a skinned model posed by `rig`. `root` places the instance only when the rig
    /// publishes model-space joints, which is a `RigConfig::model_space` rig or one handed
    /// out by a `PosePool`: its palette is relative to the rig root, and `root` is the
    /// instance transform. A world-space rig's palette is already in world space, so `root`
    /// is ignored and the rig's own root (`RigMut::set_root`) is what places it. A skinned
    /// mesh's own model-space transform is not applied in either case.
    pub fn skinned_at(
        &mut self,
        model: ModelId,
        lod: Lod,
        rig: RigId,
        root: Affine3A,
        look: &Look,
        payload: InstancePayload,
    ) {
        self.skinned_instance(
            SkinnedInstance {
                model,
                lod,
                rig,
                root,
                variant: None,
            },
            look,
            payload,
        );
    }

    /// Submits a skinned model with an optional material variant.
    pub fn skinned_instance(
        &mut self,
        draw: SkinnedInstance,
        look: &Look,
        payload: InstancePayload,
    ) {
        self.skinned_parts(draw, look, payload, PartMask::ALL);
    }

    /// Submits a skinned instance with a mask resolved from its model.
    pub fn skinned_parts(
        &mut self,
        draw: SkinnedInstance,
        look: &Look,
        payload: InstancePayload,
        parts: PartMask,
    ) {
        amper_client_core::heap_scope!(Render);
        self.instance(
            Submission {
                occlusion: OcclusionMode::Default,
                decal_mask: self.decal_mask,
                parts,
                model: draw.model,
                lod: draw.lod,
                root: draw.root,
                rig: Some(draw.rig),
                payload,
                variant: draw.variant,
                lightmapped: false,
                billboard: None,
            },
            SceneCall::Skinned(draw.model, draw.lod, draw.rig, *look, payload),
        );
    }

    /// Places a registered shadow on horizontal ground, lifted 2 mm to avoid depth fighting.
    /// Use a world-space centre and radius in metres. Opacity is the centre alpha, capped at 1.
    /// Nonfinite inputs or a nonpositive radius or opacity skip the draw.
    pub fn ground_shadow(&mut self, id: ModelId, ground: Vec3, radius: f32, opacity: f32) {
        let diameter = 2. * radius;
        if !ground.is_finite()
            || !diameter.is_finite()
            || radius <= 0.
            || !opacity.is_finite()
            || opacity <= 0.
        {
            return;
        }
        let xf = Affine3A::from_scale_rotation_translation(
            Vec3::splat(diameter),
            glam::Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
            ground + Vec3::Y * 0.002,
        );
        self.mesh(
            id,
            xf,
            &Look {
                opacity: opacity.min(1.),
                ..Default::default()
            },
        );
    }

    /// Submits a rigid model with a world transform and the standard look payload, requesting LOD 0.
    /// # Panics
    /// Panics in debug builds if the scene already holds [`MAX_SCENE_INSTANCES`] instances.
    /// Release builds drop the excess instance.
    pub fn mesh(&mut self, model: ModelId, xf: Affine3A, look: &Look) {
        self.mesh_with_payload(model, Lod::Lod0, xf, look, look.payload());
    }

    /// Requests LOD 0 for a rigid model with a part mask resolved from the model.
    pub fn mesh_parts(&mut self, model: ModelId, xf: Affine3A, look: &Look, parts: PartMask) {
        self.mesh_variant_parts(model, Lod::Lod0, xf, look, look.payload(), None, parts);
    }

    /// Submits a rigid model with explicit detail and shader data. The observer also receives the
    /// original look.
    /// # Panics
    /// Panics in debug builds if the scene already holds [`MAX_SCENE_INSTANCES`] instances.
    /// Release builds drop the excess instance.
    pub fn mesh_with_payload(
        &mut self,
        model: ModelId,
        lod: Lod,
        xf: Affine3A,
        look: &Look,
        payload: InstancePayload,
    ) {
        self.mesh_variant(model, lod, xf, look, payload, None);
    }

    /// Submits a rigid model with an optional material variant.
    pub fn mesh_variant(
        &mut self,
        model: ModelId,
        lod: Lod,
        xf: Affine3A,
        look: &Look,
        payload: InstancePayload,
        variant: Option<MaterialVariantId>,
    ) {
        self.mesh_variant_parts(model, lod, xf, look, payload, variant, PartMask::ALL);
    }

    /// Submits a rigid model with an optional material variant and a part mask.
    #[allow(clippy::too_many_arguments)]
    pub fn mesh_variant_parts(
        &mut self,
        model: ModelId,
        lod: Lod,
        xf: Affine3A,
        look: &Look,
        payload: InstancePayload,
        variant: Option<MaterialVariantId>,
        parts: PartMask,
    ) {
        self.submit_mesh(model, lod, xf, look, payload, variant, parts, false);
    }

    /// Draws a rigid mesh prepared by Layout::prepare_static at its baked transform.
    pub fn lightmapped_mesh(&mut self, model: ModelId, xf: Affine3A, look: &Look) {
        self.lightmapped_mesh_variant_parts(
            model,
            Lod::Lod0,
            xf,
            look,
            look.payload(),
            None,
            PartMask::ALL,
        );
    }

    /// Submits a lightmapped model with the same controls as mesh_variant_parts.
    #[allow(clippy::too_many_arguments)]
    pub fn lightmapped_mesh_variant_parts(
        &mut self,
        model: ModelId,
        lod: Lod,
        xf: Affine3A,
        look: &Look,
        payload: InstancePayload,
        variant: Option<MaterialVariantId>,
        parts: PartMask,
    ) {
        self.submit_mesh(model, lod, xf, look, payload, variant, parts, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_mesh(
        &mut self,
        model: ModelId,
        lod: Lod,
        xf: Affine3A,
        look: &Look,
        payload: InstancePayload,
        variant: Option<MaterialVariantId>,
        parts: PartMask,
        lightmapped: bool,
    ) {
        amper_client_core::heap_scope!(Render);
        let event = if lightmapped {
            SceneCall::LightmappedMesh
        } else {
            SceneCall::Mesh
        };
        self.instance(
            Submission {
                occlusion: OcclusionMode::Default,
                decal_mask: self.decal_mask,
                parts,
                model,
                lod,
                root: xf,
                rig: None,
                payload,
                variant,
                lightmapped,
                billboard: None,
            },
            event(model, xf, *look, payload),
        );
    }

    /// Submits a rigid model that turns to the camera, in every view that draws it: a
    /// flare, a streak, a floating number. `xf` places it and sizes it; `mode` says how it
    /// turns. The model is one that stands in its XY plane facing +Z, such as
    /// [`primitives::quad`]. Instances of one model batch into one draw like any other, and
    /// a billboard casts and is culled as it stands for the main camera.
    pub fn billboard(
        &mut self,
        model: ModelId,
        mode: Billboard,
        xf: Affine3A,
        look: &Look,
        payload: InstancePayload,
    ) {
        amper_client_core::heap_scope!(Render);
        self.instance(
            Submission {
                occlusion: OcclusionMode::Default,
                decal_mask: self.decal_mask,
                parts: PartMask::ALL,
                model,
                lod: Lod::Lod0,
                root: xf,
                rig: None,
                payload,
                variant: None,
                lightmapped: false,
                billboard: Some(mode),
            },
            SceneCall::Billboard(model, mode, xf, *look, payload),
        );
    }

    /// Queues a rigid mesh for the frame's final pose. Missing sockets skip the draw.
    pub fn attach_mesh(&mut self, draw: SocketAttachment, look: &Look, payload: InstancePayload) {
        self.attach_mesh_parts(draw, look, payload, PartMask::ALL);
    }

    /// Queues a masked rigid mesh at an animated socket.
    pub fn attach_mesh_parts(
        &mut self,
        draw: SocketAttachment,
        look: &Look,
        payload: InstancePayload,
        parts: PartMask,
    ) {
        amper_client_core::heap_scope!(Render);
        if self.admit_instance() {
            self.attachments
                .push((draw, *look, payload, parts, self.decal_mask));
            self.note_instances();
        }
    }

    /// Resolves queued attachments against the final pose. The client calls this for
    /// the main scene and active render targets after updating animation.
    pub fn resolve_sockets(&mut self, sockets: &dyn Sockets) {
        amper_client_core::heap_scope!(Render);
        // A resolved attachment counts as its instance only, so this does not raise the count:
        // the peak was recorded when each one was attached.
        let first = self.instances.len();
        let resolved = core::mem::replace(&mut self.resolved, self.attachments.len());
        for &(draw, look, payload, parts, decal_mask) in &self.attachments[resolved..] {
            let Some(socket) = sockets.socket(draw.rig, draw.socket) else {
                continue;
            };
            let root = socket * draw.local;
            self.instances.push(Submission {
                occlusion: OcclusionMode::Default,
                decal_mask,
                parts,
                model: draw.model,
                lod: draw.lod,
                root,
                rig: None,
                payload,
                variant: draw.variant,
                lightmapped: false,
                billboard: None,
            });
            self.observer
                .emit(SceneCall::Mesh(draw.model, root, look, payload));
        }
        self.last_resolve = (resolved, first..self.instances.len());
    }

    /// Takes back the last [`Self::resolve_sockets`], for a scene that was not drawn and waits
    /// for a later frame: its attachments then follow the pose of that frame. Does nothing if
    /// the scene got more instances since.
    pub fn unresolve_sockets(&mut self) {
        let (resolved, added) = core::mem::take(&mut self.last_resolve);
        if added.end == self.instances.len() && resolved < self.resolved {
            self.instances.truncate(added.start);
            self.resolved = resolved;
        }
    }

    /// Apply immediately after submitting a mesh.
    pub fn set_last_occlusion(&mut self, mode: OcclusionMode) {
        if let Some(instance) = self.instances.last_mut() {
            instance.occlusion = mode;
        }
    }

    /// Override a placement after set_world, for this frame.
    pub fn set_world_occlusion(&mut self, index: usize, mode: OcclusionMode) {
        if self.world_modes.len() <= index {
            self.world_modes.resize(index + 1, OcclusionMode::Default);
        }
        self.world_modes[index] = mode;
    }

    /// Sets the static world this frame draws. A dropped or unknown id draws nothing and
    /// logs once; ids are never reused, so it stays dead for the run.
    pub fn set_world(&mut self, world: StaticWorldId) {
        amper_client_core::heap_scope!(Render);
        if self.world != Some(world) {
            self.world_modes.clear();
            self.world_looks.clear();
            self.world_decal_masks.clear();
        }
        self.world = Some(world);
        self.observer.emit(SceneCall::SetWorld(world));
    }
    /// Overrides one static-world instance's look for this frame. The index is
    /// its position in the descriptor passed to `RenderSetup::build_static_world`.
    pub fn set_world_look(&mut self, index: usize, look: Look) {
        amper_client_core::heap_scope!(Render);
        match self
            .world_looks
            .binary_search_by_key(&index, |&(index, _)| index)
        {
            Ok(i) => self.world_looks[i].1 = look,
            Err(i) => self.world_looks.insert(i, (index, look)),
        }
    }

    /// Records up to six world-space watch spheres per frame and emits an observer event for every
    /// call.
    pub fn watch(&mut self, pos: Vec3, radius: f32) {
        amper_client_core::heap_scope!(Render);
        if self.watches.len() < 6 {
            self.watches.push((pos, radius));
        }
        self.observer.emit(SceneCall::Watch(pos, radius));
    }
    /// Submits a point light. A scene keeps every light, with room for 256 before it grows. Each
    /// view draws as many as its preset allows: the ones that are bright, large and well inside
    /// the picture, so a light outside the picture never takes the place of one in it. When some
    /// are left out, the last few that are drawn fade. Lights with nonfinite inputs or
    /// nonpositive intensity or radius are left out. The observer receives every submission.
    pub fn light(&mut self, light: PointLight) {
        self.local_light(light, [0.; 4], 0., None);
    }

    /// Emit along the given world direction. The outer half angle is in radians.
    pub fn spot_light(&mut self, light: PointLight, direction: Vec3, half_angle: f32) {
        self.submit_spot(None, light, direction, half_angle, None);
    }
    /// Request six shadow faces. Keep the ID unique and stable between frames.
    pub fn shadowed_point_light(&mut self, id: u64, light: PointLight) {
        self.local_light(light, [0.; 4], 0., Some(id));
    }
    /// Request a filtered shadow for a spot with an outer half angle in radians.
    pub fn shadowed_spot_light(
        &mut self,
        id: u64,
        light: PointLight,
        direction: Vec3,
        half_angle: f32,
    ) {
        self.submit_spot(Some(id), light, direction, half_angle, None);
    }
    /// Set the outer half angle and the inward width of the fade in radians.
    /// Pass a stable ID to request a shadow, or None for an unshadowed spot.
    pub fn spot_light_with_penumbra(
        &mut self,
        light: PointLight,
        direction: Vec3,
        half_angle: f32,
        penumbra: f32,
        shadow_id: Option<u64>,
    ) {
        self.submit_spot(shadow_id, light, direction, half_angle, Some(penumbra));
    }
    fn submit_spot(
        &mut self,
        id: Option<u64>,
        light: PointLight,
        direction: Vec3,
        half_angle: f32,
        penumbra: Option<f32>,
    ) {
        if let Some(axis) = direction.try_normalize()
            && half_angle.is_finite()
            && half_angle > 0.
        {
            let angle = half_angle.min(std::f32::consts::PI);
            let outer = angle.cos();
            let width = penumbra
                .filter(|p| p.is_finite())
                .map_or((1. - outer) * 0.1, |p| {
                    (angle - p.clamp(0., angle)).cos() - outer
                });
            self.local_light(light, axis.extend(outer).to_array(), width, id);
        }
    }

    fn local_light(&mut self, light: PointLight, cone: [f32; 4], width: f32, id: Option<u64>) {
        amper_client_core::heap_scope!(Render);
        if light.intensity.is_finite()
            && light.intensity > 0.0
            && light.radius.is_finite()
            && light.radius > 0.0
            && light.position.is_finite()
            && Vec3::from_array(light.color).is_finite()
        {
            // Resolve ties before a view applies its preset cap.
            let start = self
                .lights
                .partition_point(|other| other.intensity > light.intensity);
            let end = self
                .lights
                .partition_point(|other| other.intensity >= light.intensity);
            let index = start + self.shadow_ids[start..end].partition_point(|other| *other <= id);
            self.cone_widths.insert(index, width);
            self.shadow_ids.insert(index, id);
            self.cones.insert(index, cone);
            self.lights.insert(index, light);
        }
        self.observer.emit(SceneCall::Light(light));
    }
    /// Returns the directional and ambient lighting override submitted for this frame.
    pub fn lighting_override(&self) -> Option<LightingFrame> {
        self.frame_inputs.lighting
    }

    /// Removes the active static world from the scene.
    pub fn clear_world(&mut self) {
        self.world = None;
        self.world_modes.clear();
        self.world_looks.clear();
        self.world_decal_masks.clear();
    }

    /// Overrides the fields supplied for this frame. Other fields retain their setup values.
    pub fn set_frame_inputs(&mut self, mut inputs: FrameInputs) {
        amper_client_core::heap_scope!(Render);
        if !inputs.game_uniform.is_empty() {
            self.set_game_uniform(&inputs.game_uniform);
        }
        core::mem::swap(
            &mut inputs.game_uniform,
            &mut self.frame_inputs.game_uniform,
        );
        self.frame_inputs = inputs;
    }

    /// Copies borrowed frame globals into reusable scene storage.
    pub fn set_game_uniform(&mut self, bytes: &[u8]) {
        amper_client_core::heap_scope!(Render);
        self.frame_inputs.game_uniform.clear();
        self.frame_inputs.game_uniform.extend_from_slice(bytes);
        self.has_game_uniform = true;
    }

    /// Override the main view background until the next scene clear.
    pub fn set_background(&mut self, [r, g, b]: Rgb) {
        self.clear_override = Some(wgpu::Color {
            r: r.into(),
            g: g.into(),
            b: b.into(),
            a: 1.,
        });
    }

    /// The background [`Self::set_background`] chose for this frame.
    pub fn background(&self) -> Option<Rgb> {
        self.clear_override
            .map(|color| [color.r as f32, color.g as f32, color.b as f32])
    }

    /// Override the configured medium for the current view without rebuilding its grid.
    pub fn set_fog_medium(&mut self, density: f32, ambient: Rgb) {
        self.fog_override = Some((density, ambient));
        self.environment_fog = None;
    }
    /// Bypass the configured fog for this frame.
    pub fn skip_fog(&mut self) {
        self.skip_fog = true;
    }

    /// Selects a diagnostic for this main frame. A scene clear resets it to off.
    pub fn set_debug_view(&mut self, view: DebugView) {
        self.debug_view = view;
    }

    /// Sets the current frame's full-screen multiply. A scene clear resets it.
    pub fn set_multiply(&mut self, effect: ScreenMultiply) {
        self.multiply = effect;
    }

    /// Sets temporal anti-aliasing, motion blur, depth of field and sharpening for the main
    /// view. Kept across [`Self::clear`], so set it when a player changes a setting.
    pub fn set_camera_effects(&mut self, effects: CameraEffects) {
        self.camera_effects = Some(effects);
    }

    /// Call on the first frame after a camera cut, so nothing blends or blurs across it.
    /// Automatic exposure is not reset: it goes on adapting from the shot before.
    pub fn cut_camera(&mut self) {
        self.camera_cut = true;
    }

    /// Submits a full-screen RGB multiply to the current frame's scene queue.
    pub fn set_scene_multiply(&mut self, effect: SceneMultiply) {
        self.scene_multiply = Some(effect);
    }

    /// Reserves room for this many additional game uniform bytes without changing the length.
    /// # Panics
    /// Panics if the requested capacity exceeds the vector size limit.
    pub fn reserve_game_uniform(&mut self, capacity: usize) {
        amper_client_core::heap_scope!(Render);
        self.frame_inputs.game_uniform.reserve(capacity);
    }

    /// Instances submitted since the scene was made that it refused and did not draw. A
    /// scene grows past its starting reservation instead of dropping, so this stays 0 unless a
    /// frame reaches the [`MAX_SCENE_INSTANCES`] safety maximum.
    pub fn dropped_instances(&self) -> u64 {
        self.dropped
    }

    /// The largest [`Scene::instance_count`] reached since the scene was created. `clear`
    /// does not reset it.
    pub fn peak_instances(&self) -> usize {
        self.peak
    }

    /// Sets the quality tier's soft instance budget. A scene still grows past it: the first
    /// submission over it logs once, [`SceneStats::budget`] exposes the number to the game,
    /// and nothing is dropped. The shell sets this from the render preset.
    pub fn set_instance_budget(&mut self, budget: Option<usize>) {
        self.budget = budget;
    }

    /// The quality tier's soft instance budget this scene was given, or `None`.
    pub fn instance_budget(&self) -> Option<usize> {
        self.budget
    }

    /// What this scene has held and refused: its high-water mark, its starting reservation,
    /// its tier budget and any refusals.
    pub fn stats(&self) -> SceneStats {
        SceneStats {
            peak: self.peak,
            reserved: self.reserved,
            budget: self.budget,
            dropped: self.dropped,
        }
    }

    /// Frame-local fallback for games without a persistent entity adapter.
    pub fn debug_nodes(&self) -> Vec<amper_debug::Node> {
        let mut nodes = vec![amper_debug::Node {
            id: "scene".into(),
            name: "Scene".into(),
            parent: None,
            components: serde_json::json!({"instances":self.instance_count()}),
        }];
        nodes.extend(self.instances.iter().take(4096).enumerate().map(|(i,item)|amper_debug::Node{
            id:format!("draw/{i}"),name:format!("Model {}",item.model.0),parent:Some("scene".into()),
            components:serde_json::json!({"transform":item.root.to_cols_array(),"model":item.model.0,"payload":item.payload}),
        }));
        nodes
    }
    /// Number of ordinary instances and socket attachments queued this frame, excluding static
    /// worlds.
    pub fn instance_count(&self) -> usize {
        self.instances.len() + self.attachments.len() - self.resolved
    }
    /// Whether this frame draws no world: no instance, static world, decal, sky, environment or
    /// full-screen multiply was submitted.
    pub fn is_empty(&self) -> bool {
        self.instance_count() == 0
            && self.multimeshes.is_empty()
            && self.world.is_none()
            && self.decals.is_empty()
            && self.sky.is_none()
            && self.environment.is_none()
            && self.multiply.alpha == 0.0
            && self.scene_multiply.is_none()
    }
    /// Clears per-frame submissions and overrides but keeps the selected world, GI bake and
    /// lifetime statistics. Call [`Self::clear_world`] to remove the world.
    pub fn clear(&mut self) {
        self.occluders.clear();
        self.viewport_clip = None;
        self.gi_volume = None;
        self.gi_capture = None;
        self.gi_secondary = None;
        self.gi_meshes.clear();
        self.gi_terrain.clear();
        self.gi_sky = Vec3::ZERO;
        self.gi_rays = 0;
        self.gi_open_world = false;
        self.gi_solids.clear();
        self.instances.clear();
        self.graph_values.clear();
        self.multimeshes.clear();
        self.motion_ids.clear();
        self.attachments.clear();
        self.resolved = 0;
        self.last_resolve = Default::default();
        self.world_modes.clear();
        self.world_looks.clear();
        self.world_decal_masks.clear();
        self.watches.clear();
        self.effect_light_stats = Default::default();
        self.lights.clear();
        self.shadow_ids.clear();
        self.cone_widths.clear();
        self.cones.clear();
        self.decals.clear();
        self.decal_mask = 255;
        let mut game_uniform = core::mem::take(&mut self.frame_inputs.game_uniform);
        game_uniform.clear();
        self.frame_inputs = FrameInputs {
            game_uniform,
            ..FrameInputs::default()
        };
        self.has_game_uniform = false;
        self.clear_override = None;
        self.sky = None;
        self.sky_reflections_only = false;
        self.environment = None;
        self.camera_cut = false;
        self.arena_ev = None;
        self.fog_override = None;
        self.environment_fog = None;
        self.environment_skip_fog = false;
        self.skip_fog = false;
        self.debug_view = DebugView::Off;
        self.multiply = ScreenMultiply::default();
        self.scene_multiply = None;
    }
}

/// Geometry registered together for reuse across frames.
#[derive(Debug, Clone, Default)]
pub struct StaticWorldDesc {
    /// Model, world transform and appearance for each static instance in submission order.
    pub meshes: Vec<(ModelId, Affine3A, Look)>,
}

/// A game's static worlds, and the changes queued for the renderer.
///
/// A world is built once, either at init through [`RenderSetup::build_static_world`] or
/// from a frame through the game's per-frame worlds context. The renderer resolves it once:
/// sorts its primitives, keeps their bounds and uploads their instance data. Each frame then
/// only culls it and draws it.
///
/// An id names one world for the life of the run. [`replace`](Self::replace) swaps its
/// content in place; [`drop`](Self::drop) retires it, and the id is never given to another
/// world. Setting a dropped id on a [`Scene`] draws nothing and logs once.
#[derive(Clone, Default)]
pub struct StaticWorlds {
    pub(crate) descs: std::collections::BTreeMap<usize, StaticWorldDesc>,
    next: u32,
    pub(crate) commands: Vec<WorldCommand>,
}

/// A change a frame made to [`StaticWorlds`], applied by the renderer before it draws.
#[derive(Clone, Copy, Debug)]
pub(crate) enum WorldCommand {
    Build(StaticWorldId),
    Replace(StaticWorldId),
    Drop(StaticWorldId),
}

impl WorldCommand {
    pub(crate) fn id(self) -> StaticWorldId {
        match self {
            Self::Build(id) | Self::Replace(id) | Self::Drop(id) => id,
        }
    }
}

impl StaticWorlds {
    /// Queues the latest change of a world. The renderer copies what the world holds by then, so
    /// an earlier change that still waits, for example while the window is hidden, is not needed.
    fn queue(&mut self, command: WorldCommand) {
        self.commands.retain(|waiting| waiting.id() != command.id());
        self.commands.push(command);
    }

    /// Builds a world and queues it for the renderer. It draws once a scene sets it.
    pub fn build(&mut self, desc: &StaticWorldDesc) -> StaticWorldId {
        amper_client_core::heap_scope!(Render);
        let id = self.allocate(desc);
        self.queue(WorldCommand::Build(id));
        id
    }

    /// Replaces a live world's content, keeping its id. Returns false for an unknown or
    /// dropped id, which is left as it was.
    pub fn replace(&mut self, id: StaticWorldId, desc: &StaticWorldDesc) -> bool {
        amper_client_core::heap_scope!(Render);
        let Some(slot) = self.descs.get_mut(&(id.0 as usize)) else {
            return false;
        };
        *slot = desc.clone();
        self.queue(WorldCommand::Replace(id));
        true
    }

    /// Drops a world. Its id is never reused, and a scene that still sets it draws nothing.
    /// Returns false for an id that was never built or is already dropped.
    pub fn drop(&mut self, id: StaticWorldId) -> bool {
        if self.descs.remove(&(id.0 as usize)).is_none() {
            return false;
        }
        self.queue(WorldCommand::Drop(id));
        true
    }

    /// Whether `id` names a world that is still built.
    pub fn is_live(&self, id: StaticWorldId) -> bool {
        self.descs.contains_key(&(id.0 as usize))
    }

    /// Allocates an id and keeps the descriptor, without queueing a change. Used by
    /// [`RenderSetup::build_static_world`], whose worlds the renderer copies when it is made.
    pub(crate) fn build_at_init(&mut self, desc: &StaticWorldDesc) -> StaticWorldId {
        self.allocate(desc)
    }

    fn allocate(&mut self, desc: &StaticWorldDesc) -> StaticWorldId {
        let id = StaticWorldId(self.next);
        self.next = self
            .next
            .checked_add(1)
            .expect("static world id space exhausted");
        self.descs.insert(id.0 as usize, desc.clone());
        id
    }
}

/// Ambient and sun lighting. The sun direction follows the light's travel, from the sun
/// toward the scene. Use [`Lighting::sun_toward`] with a vector pointing toward the sun.
#[derive(Debug, Clone, Copy)]
pub struct Lighting {
    /// The direction sunlight travels. For a sun directly overhead, use `-Vec3::Y`.
    pub sun_direction: Vec3,
    /// Linear RGB tint of the directional light.
    pub sun_color: Rgb,
    /// Multiplier applied to the sun colour.
    pub sun_intensity: f32,
    /// Linear RGB fill for surfaces outside direct light.
    pub ambient: Rgb,
}

impl Lighting {
    /// Aims the sun at the scene from the given direction. Stores the negated, normalized
    /// vector in [`Self::sun_direction`]. A vector that cannot be normalized leaves it unchanged.
    #[must_use]
    pub fn sun_toward(mut self, toward_sun: Vec3) -> Self {
        if let Some(direction) = toward_sun.try_normalize() {
            self.sun_direction = -direction;
        }
        self
    }
}

/// The default sun is directly overhead. Its light travels down along `-Vec3::Y`.
impl Default for Lighting {
    fn default() -> Self {
        Self {
            sun_direction: -Vec3::Y,
            sun_color: [1.0; 3],
            sun_intensity: 1.0,
            ambient: [0.3; 3],
        }
    }
}

/// Extra pipeline identifier accepted by [`RenderSetup::prewarm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipelineKey(
    /// Numeric key stored with the setup’s warmup requests.
    pub u32,
);

/// Target quality: render scale, MSAA sample count, colour format, shadow size, point-light
/// budget, draw distance and instance budget. The shell changes it from the user's display
/// settings. A standalone renderer can select a tier directly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Preset {
    /// Full quality: 1.0 render scale, 4x MSAA, HDR colour, two 1024-texel shadow cascades
    /// out to 38 m, 32 point lights, no draw distance and no instance budget.
    #[default]
    High,
    /// Reduced desktop quality: 0.85 render scale, no MSAA, 8-bit colour, one 1024-texel
    /// shadow cascade out to 28 m, 8 point lights, no draw distance and no instance budget.
    Medium,
    /// Phone and tablet quality: 0.7 render scale, no MSAA, 8-bit colour, one 512-texel
    /// shadow cascade out to 20 m, four point lights, a 60 m draw distance for perspective
    /// cameras and a soft 2048-instance budget. A scene still grows past the budget; the first
    /// submission over it logs once, and [`SceneStats::budget`] tells the game the number.
    Mobile,
}

impl Preset {
    /// Internal resolution multiplier of 1 on High, 0.85 on Medium and 0.7 on Mobile.
    pub fn scale(self) -> f32 {
        match self {
            Self::High => 1.0,
            Self::Medium => 0.85,
            Self::Mobile => 0.7,
        }
    }

    /// How the scene depth is stored for the passes that read it: packed into colour on the
    /// presets below High, whose readers unpack it, however many samples the scene has.
    pub(crate) fn scene_depth_format(self) -> wgpu::TextureFormat {
        if self.reduced() {
            wgpu::TextureFormat::Rgba8Unorm
        } else {
            wgpu::TextureFormat::R32Float
        }
    }

    /// Scene samples per pixel, four on High and one otherwise. [`RenderSetup::mobile_msaa`] can
    /// raise it on Mobile: a pass drawn into the scene takes [`SceneGpu::samples`].
    pub fn samples(self) -> u32 {
        match self {
            Self::High => 4,
            Self::Medium | Self::Mobile => 1,
        }
    }

    /// Local light limit of 32 on High, eight on Medium and four on Mobile.
    pub const fn point_light_budget(self) -> usize {
        match self {
            Self::High => 32,
            Self::Medium => 8,
            Self::Mobile => 4,
        }
    }

    /// Scene colour attachment format, floating-point HDR on High and sRGB on lower tiers.
    pub fn color_format(self) -> wgpu::TextureFormat {
        match self {
            Self::High => wgpu::TextureFormat::Rgba16Float,
            Self::Medium | Self::Mobile => wgpu::TextureFormat::Rgba8UnormSrgb,
        }
    }

    /// Whether this tier runs the full-quality paths: HDR targets, 4x MSAA, SSAO, bloom,
    /// the depth copy and grading LUTs.
    pub const fn is_high(self) -> bool {
        matches!(self, Self::High)
    }

    /// Whether this tier uses the reduced shader variants and depth-only prepasses.
    pub const fn reduced(self) -> bool {
        !self.is_high()
    }

    /// The tier a renderer falls back to on an adapter without storage buffers (WebGL2 and
    /// GL fallbacks). [`Mobile`](Self::Mobile) stays itself; every other tier runs Medium.
    pub const fn fallback(self) -> Self {
        match self {
            Self::Mobile => Self::Mobile,
            Self::High | Self::Medium => Self::Medium,
        }
    }

    /// The tier's position in [`RenderSetup`]'s per-preset tables.
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::High => 0,
            Self::Medium => 1,
            Self::Mobile => 2,
        }
    }

    /// The main-view distance in metres past which geometry is culled, or `None` to draw to
    /// the camera's far plane. It limits perspective cameras only: an orthographic one shows
    /// the same picture however far away it stands. The game can override it through
    /// [`RenderSetup::draw_distance`].
    pub const fn draw_distance(self) -> Option<f32> {
        match self {
            Self::High | Self::Medium => None,
            Self::Mobile => Some(60.0),
        }
    }

    /// The instances this tier budgets for, or `None` for no soft budget. A scene still grows
    /// past the budget: the first submission over it logs once and the scene keeps drawing.
    pub const fn instance_budget(self) -> Option<usize> {
        match self {
            Self::High | Self::Medium => None,
            Self::Mobile => Some(2048),
        }
    }
}

/// Scene quality selected by a window host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderQuality {
    /// Requested shadow texture edge length in pixels.
    pub shadow_size: u32,
    /// Whether to filter shadow edges for softer transitions.
    pub soft_shadows: bool,
    /// Maximum number of local lights requested per view.
    pub point_lights: usize,
    /// Whether the host requests bloom filtering.
    pub bloom: bool,
    /// Optional ambient occlusion override. Use [`Ao::Off`] to explicitly disable it.
    pub ao: Option<Ao>,
    /// Overrides scene bounce only when `ao` is `Some(Ao::Gtao)`.
    pub ssgi: bool,
}

#[derive(Clone, Copy)]
struct CapturedShadows {
    parameters: [f32; 4],
    tile_size: u32,
    filter_offsets: Option<[[f32; 4]; 2]>,
}

/// Registers a setup's static models again after their GPU device was replaced.
type StaticModelReload =
    Box<dyn Fn(&mut RenderSetup) -> Result<(), amper_client_core::Error> + Send + Sync>;

/// Renderer configuration shared with display rebuilds.
///
/// Uploads are reused only by renderers on the device that made them. Static models drop
/// their CPU data after the first upload, so a renderer on another device needs
/// [`reload_static_models`](Self::reload_static_models) first. A module texture with a
/// [`TextureSource`] drops its pixels after the first upload too, and the source decodes them
/// again for a renderer on another device. Pass a [`DeviceToken`] in [`GpuCx::token`] so the
/// setup can tell devices apart: without one it can only compare wgpu's registry-local ids,
/// which repeat across `wgpu::Instance`s.
pub struct RenderSetup {
    /// Optional main-view highlight controls. Disabled by default.
    pub highlights: Highlights,
    worlds: StaticWorlds,
    decal_layers: Vec<amper_assets::Texture>,
    variants: Vec<MaterialVariant>,
    lighting: Lighting,
    pipelines: Vec<PipelineKey>,
    /// Set by `Effects::configure`. Only then do the effects of a scene replace this setup's passes.
    pub(crate) live_environment: bool,
    fog_disabled: bool,
    clear_color: [f64; 4],
    diagnostic_triangle: bool,
    /// Local, prefiltered specular radiance for stock PBR materials. Uncovered
    /// points use the frame sky. Each probe is uploaded once per renderer.
    pub pbr_probes: [Option<ReflectionProbe>; 4],
    /// Requested quality tier before adapter fallback.
    pub preset: Preset,
    /// Optional reflection settings for the scene.
    pub reflections: Option<Reflections>,
    /// Fog medium to allocate during setup. None skips fog resource creation.
    pub fog: Option<FogSettings>,
    /// Request volumetric integration for configured fog on High with sufficient compute
    /// and storage support.
    pub volumetric_fog: bool,
    /// Customize stock asset passes, retaining alpha mode and sidedness.
    pub stock_material: Option<fn(MaterialModule) -> MaterialModule>,
    /// Give stock cut-out materials such as hair cards, leaves and fences an edge one pixel wide
    /// instead of a hard one. It needs the four samples of High and does nothing elsewhere. A
    /// game's own shader can call `cutout_samples`. Off by default.
    pub smooth_cutouts: bool,
    /// Draw the scene with four samples per pixel on [`Preset::Mobile`] too, where the device can
    /// resolve them, but not on WebGL2. Edges and thin lines hold together, for more memory and
    /// some GPU time. The other presets keep their own count. The settings' render scale then counts
    /// up to 1 on Mobile instead of up to 0.7, which stays the default size. Off by default.
    pub mobile_msaa: bool,
    /// Default image effects and colour grading.
    pub post: PostProcess,
    /// Camera effects until a scene sets its own with [`Scene::set_camera_effects`].
    pub camera_effects: CameraEffects,
    film_grain: Option<FilmGrain>,
    /// Normal reconstruction to use when this preset enables SSAO.
    pub ssao_normals: SsaoNormals,
    /// Optional short-range shading, replacing the ordinary AO estimate.
    pub contacts: Option<ContactSettings>,
    multiply_masks: Vec<post::MaskImage>,
    /// Initial camera, lighting and game shader data.
    pub frame_inputs: FrameInputs,
    /// Overrides the preset's shadow caster rasterizer bias as `(constant, slope_scale)`,
    /// for capture tools and tests that need a non-default bias.
    pub shadow_raster_bias: Option<(i32, f32)>,
    /// Overrides the preset's main-view draw distance, in metres. `None` uses
    /// [`Preset::draw_distance`], which leaves orthographic cameras alone. A distance set here
    /// counts from the eye of every camera, orthographic ones too; `Some(f32::INFINITY)` draws
    /// to the camera's far plane.
    pub draw_distance: Option<f32>,
    /// Size of the game-defined frame uniform. Must be a multiple of 16.
    pub game_uniform_size: u64,
    captured_shadows: Option<CapturedShadows>,
    effect_light_settings: [Option<effect_lights::EffectLightSettings>; 3],
    /// Game shadow settings for High, Medium and Mobile, in that order.
    shadow_settings: [Option<ShadowSettings>; 3],
    warm_pipelines: bool,
    warm_first: Vec<ModelId>,
    pack_pipelines: Vec<ModelId>,
    pipelines_on_demand: Option<bool>,
    warm_debug_views: bool,
    /// Enables GPU pass statistics when the adapter supports timestamp queries.
    pub profile_passes: bool,
    character_shading: Vec<(ModelId, [f32; 2])>,
    emissive_models: Vec<ModelId>,
    stylised: Vec<(ModelId, std::sync::Arc<stylised::StylisedModel>)>,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    shader_paths: std::collections::BTreeMap<u32, renderer::live::Watched>,
    modules: Vec<renderer::ModuleEntry>,
    /// Serializes renderer construction so a second constructor on the same setup sees the
    /// first one's static-model uploads before it compiles modules.
    static_uploads: std::sync::Mutex<()>,
    /// Shared textures uploaded before the renderer that will bind them.
    ahead: std::sync::Mutex<Option<renderer::UploadedAhead>>,
    models: Vec<(ModelId, amper_assets::Model)>,
    static_models: Vec<renderer::StaticModel>,
    static_model_reload: Option<StaticModelReload>,
    prewarm_models: Vec<ModelId>,
    capture_classes: Vec<(ModelId, [u8; 3])>,
    capture_vfx: bool,
}

impl Default for RenderSetup {
    fn default() -> Self {
        Self {
            worlds: StaticWorlds::default(),
            decal_layers: Vec::new(),
            variants: Vec::new(),
            lighting: Lighting::default(),
            pipelines: Vec::new(),
            live_environment: false,
            fog_disabled: false,
            clear_color: [0.02, 0.025, 0.04, 1.0],
            diagnostic_triangle: false,
            pbr_probes: Default::default(),
            preset: Preset::High,
            reflections: None,
            fog: None,
            volumetric_fog: true,
            stock_material: None,
            highlights: Highlights::default(),
            smooth_cutouts: false,
            mobile_msaa: false,
            post: PostProcess::default(),
            camera_effects: CameraEffects::default(),
            film_grain: None,
            ssao_normals: SsaoNormals::default(),
            contacts: None,
            multiply_masks: Vec::new(),
            frame_inputs: FrameInputs::default(),
            shadow_raster_bias: None,
            draw_distance: None,
            game_uniform_size: 16,
            captured_shadows: None,
            effect_light_settings: [None; 3],
            shadow_settings: [None; 3],
            warm_pipelines: false,
            warm_first: Vec::new(),
            pack_pipelines: Vec::new(),
            pipelines_on_demand: None,
            warm_debug_views: false,
            profile_passes: false,
            character_shading: Vec::new(),
            emissive_models: Vec::new(),
            stylised: Vec::new(),
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            shader_paths: Default::default(),
            modules: Vec::new(),
            static_uploads: std::sync::Mutex::new(()),
            ahead: std::sync::Mutex::new(None),
            models: Vec::new(),
            static_models: Vec::new(),
            static_model_reload: None,
            prewarm_models: Vec::new(),
            capture_classes: Vec::new(),
            capture_vfx: false,
        }
    }
}

impl RenderSetup {
    /// Set the effect light override for one quality tier.
    pub fn set_effect_light_settings(
        &mut self,
        preset: Preset,
        settings: effect_lights::EffectLightSettings,
    ) {
        self.effect_light_settings[preset.index()] = Some(settings);
    }

    /// Returns None if VFX manages settings directly. Once configured through setup,
    /// tiers without overrides fall back to disabled when the active preset changes.
    pub fn effect_light_settings(
        &self,
        preset: Preset,
    ) -> Option<effect_lights::EffectLightSettings> {
        self.effect_light_settings[preset.index()].or_else(|| {
            self.effect_light_settings
                .iter()
                .any(Option::is_some)
                .then(|| preset.effect_lights())
        })
    }

    /// CPU model, material and draw data retained for renderer construction or rebuilds.
    /// Shared texture backing is counted once across registered modules and static models.
    pub fn presentation_copy_bytes(&self) -> usize {
        use amper_client_core::vec_bytes;
        use std::{collections::BTreeSet, sync::Arc};

        let mut seen = BTreeSet::new();
        let mut count_textures = |textures: &[Arc<amper_assets::Texture>]| {
            textures
                .iter()
                .filter(|texture| seen.insert(Arc::as_ptr(texture)))
                .map(|texture| size_of_val(texture.as_ref()) + texture.heap_bytes())
                .sum::<usize>()
        };
        let mut seen_modules = BTreeSet::new();
        let modules = self
            .modules
            .iter()
            .map(|entry| {
                let mut bytes = entry.cpu_bytes(&mut count_textures);
                if seen_modules.insert(Arc::as_ptr(&entry.module)) {
                    bytes += size_of_val(entry.module.as_ref()) + entry.module.cpu_bytes();
                }
                bytes
            })
            .sum::<usize>();
        let static_models = self
            .static_models
            .iter()
            .map(|model| model.cpu_bytes(&mut count_textures))
            .sum::<usize>();

        let mut seen_faces = BTreeSet::new();
        let probe_bytes = self
            .pbr_probes
            .iter()
            .flatten()
            .filter(|probe| seen_faces.insert(probe.faces.as_ptr()))
            .map(|probe| probe.faces.len())
            .sum::<usize>();

        probe_bytes
            + vec_bytes(&self.models)
            + self
                .models
                .iter()
                .map(|(_, model)| model.heap_bytes())
                .sum::<usize>()
            + vec_bytes(&self.character_shading)
            + vec_bytes(&self.emissive_models)
            + vec_bytes(&self.modules)
            + modules
            + vec_bytes(&self.variants)
            + self
                .variants
                .iter()
                .map(|variant| vec_bytes(&variant.extra_textures))
                .sum::<usize>()
            + vec_bytes(&self.static_models)
            + static_models
            + self.worlds.descs.len() * std::mem::size_of::<(usize, StaticWorldDesc)>()
            + self
                .worlds
                .descs
                .values()
                .map(|world| vec_bytes(&world.meshes))
                .sum::<usize>()
            + vec_bytes(&self.multiply_masks)
            + self
                .multiply_masks
                .iter()
                .map(|mask| mask.coverage.capacity())
                .sum::<usize>()
            + vec_bytes(&self.frame_inputs.game_uniform)
    }

    /// The decoded texture pixels this setup holds, largest first: module textures without a
    /// [`TextureSource`], shared textures, and textures no renderer has uploaded yet. A shared
    /// `Arc` is listed once. The game's own copies of a shared texture are not counted here.
    pub fn retained_textures(&self) -> Vec<RetainedTexture> {
        let mut seen = std::collections::BTreeSet::new();
        let mut retained = Vec::new();
        for entry in &self.modules {
            entry.retained(&mut seen, &mut retained);
        }
        for model in &self.static_models {
            model.retained(&mut seen, &mut retained);
        }
        retained.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
        retained
    }

    /// Registers a linear 8-bit coverage image, row-major from the top left.
    /// Masks stretch to the output viewport and can be selected each frame.
    pub fn register_multiply_mask(
        &mut self,
        size: [u32; 2],
        coverage: Vec<u8>,
    ) -> Result<MultiplyMaskId, amper_client_core::Error> {
        amper_client_core::heap_scope!(Render);
        if size.contains(&0)
            || (size[0] as usize).checked_mul(size[1] as usize) != Some(coverage.len())
        {
            return Err("screen multiply mask dimensions disagree with its coverage".into());
        }
        let id = MultiplyMaskId(self.multiply_masks.len());
        self.multiply_masks.push(post::MaskImage { size, coverage });
        Ok(id)
    }

    /// Registers a model built directly by the game. Use IDs outside the asset loader's range.
    pub fn register_model(&mut self, id: ModelId, model: amper_assets::Model) {
        amper_client_core::heap_scope!(Render);
        self.models.retain(|(current, _)| *current != id);
        self.static_models.retain(|model| model.id != id);
        self.models.push((id, model));
        self.textures_changed();
    }

    /// Call it with every change to `modules` or `static_models`.
    fn textures_changed(&mut self) {
        let ahead = self.ahead.get_mut();
        if let Some(ahead) = ahead.unwrap_or_else(std::sync::PoisonError::into_inner) {
            ahead.start_over();
        }
    }

    /// Registers immutable geometry with a custom material and shared extra textures.
    /// CPU model and texture data are dropped after upload. Subsequent renderers using
    /// this setup reuse the uploaded buffers and views, so they must use the same device
    /// until [`reload_static_models`](Self::reload_static_models) registers the models again.
    pub fn register_static_model(
        &mut self,
        id: ModelId,
        model: amper_assets::Model,
        module: MaterialModule,
        shared_textures: Vec<std::sync::Arc<amper_assets::Texture>>,
    ) {
        amper_client_core::heap_scope!(Render);
        self.models.retain(|(current, _)| *current != id);
        self.emissive_models.retain(|model| *model != id);
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        self.shader_paths.remove(&id.0);
        self.modules.retain(|entry| entry.id != id);
        self.static_models.retain(|model| model.id != id);
        self.static_models.push(renderer::StaticModel::new(
            id,
            model,
            module,
            shared_textures,
        ));
        self.textures_changed();
    }

    /// Sets the hook that registers every static model again, from wherever the game first
    /// got them. It runs only when the GPU device is replaced, so the setup keeps no CPU copy
    /// in the meantime. The hook calls [`register_static_model`](Self::register_static_model)
    /// with the same IDs; pass shared textures as the same `Arc`s it passes to
    /// [`set_material_module_with_textures`](Self::set_material_module_with_textures) there so
    /// each still uploads once.
    pub fn set_static_model_reload(
        &mut self,
        reload: impl Fn(&mut RenderSetup) -> Result<(), amper_client_core::Error>
        + Send
        + Sync
        + 'static,
    ) {
        self.static_model_reload = Some(Box::new(reload));
    }

    /// Runs the static model reload hook so the next renderer can upload to a new device.
    /// Returns `Ok(false)` when no hook is set. A model the hook did not register again
    /// stays tied to its old device, and a renderer on another device reports it.
    pub fn reload_static_models(&mut self) -> Result<bool, amper_client_core::Error> {
        amper_client_core::heap_scope!(Render);
        let Some(reload) = self.static_model_reload.take() else {
            return Ok(false);
        };
        let result = reload(self);
        // A hook that set a new hook keeps the new one.
        self.static_model_reload.get_or_insert(reload);
        result.map(|()| true)
    }

    /// Uploads loaded asset models during shell initialization.
    pub fn prewarm_models(&mut self, models: &[ModelId]) {
        amper_client_core::heap_scope!(Render);
        self.prewarm_models.extend_from_slice(models);
    }

    /// Models selected for preparation ahead of their first draw.
    pub fn models_to_prewarm(&self) -> &[ModelId] {
        &self.prewarm_models
    }

    /// Registers the description only. The game loads its texture asset when it selects the variant.
    pub fn register_material_variant(&mut self, variant: MaterialVariant) -> MaterialVariantId {
        amper_client_core::heap_scope!(Render);
        let id = MaterialVariantId(
            std::num::NonZeroUsize::new(self.variants.len() + 1)
                .expect("variant index starts at one"),
        );
        self.variants.push(variant);
        id
    }

    /// Stock material edge light strengths in linear units. Both default to zero.
    /// Also applies to the stock emissive material. Custom shaders choose their own shading.
    /// Rim adds the surface colour at grazing angles. Fresnel adds white closer to the
    /// silhouette. Each strength clamps to 0–1 and nonfinite values become zero.
    ///
    /// ```
    /// use amper_render::{ModelId, RenderSetup};
    /// let mut setup = RenderSetup::default();
    /// setup.set_character_shading(ModelId(2), 0.4, 0.15);
    /// setup.set_emissive_material(ModelId(2));
    /// ```
    pub fn set_character_shading(&mut self, id: ModelId, rim: f32, fresnel: f32) {
        self.character_shading.retain(|(model, _)| *model != id);
        let strengths = [rim, fresnel].map(|v| if v.is_finite() { v.clamp(0., 1.) } else { 0. });
        if strengths != [0.; 2] {
            self.character_shading.push((id, strengths));
        }
    }

    /// Draws a model in flat light with one step into a painted shadow. `style` holds for every
    /// material without settings of its own. Other models do not change.
    ///
    /// ```
    /// use amper_render::{ModelId, RenderSetup, Stylised};
    /// let mut setup = RenderSetup::default();
    /// setup.set_stylised(ModelId(2), Stylised { rim_pixels: 1., ..Default::default() });
    /// setup.set_stylised_material(ModelId(2), "eyes", Stylised { unlit: true, ..Default::default() });
    /// ```
    pub fn set_stylised(&mut self, id: ModelId, style: Stylised) {
        self.stylised_model(id).every = style;
    }

    /// Settings for the materials named `material` of a stylised model.
    pub fn set_stylised_material(&mut self, id: ModelId, material: &str, style: Stylised) {
        let named = &mut self.stylised_model(id).named;
        named.retain(|(name, _)| name != material);
        named.push((material.into(), style));
    }

    fn stylised_model(&mut self, id: ModelId) -> &mut stylised::StylisedModel {
        let index =
            (self.stylised.iter().position(|(model, _)| *model == id)).unwrap_or_else(|| {
                self.stylised.push((id, Default::default()));
                self.stylised.len() - 1
            });
        std::sync::Arc::make_mut(&mut self.stylised[index].1)
    }

    /// Registers a soft, transparent ground disc for [Scene::ground_shadow].
    /// Use a dedicated model ID. The disc blends black over the scene without writing depth.
    pub fn register_ground_shadow(&mut self, id: ModelId) {
        self.register_model(id, primitives::quad());
        let mut pass = MaterialPass::new(
            MaterialPhase::Transparent,
            "mesh_vertex",
            Some("ground_shadow"),
        );
        pass.blend = Some(wgpu::BlendState::ALPHA_BLENDING);
        pass.depth_write = false;
        self.set_material_module(
            id,
            MaterialModule {
                label: "ground shadow".into(),
                source: include_str!("../shaders/ground_shadow.wgsl").into(),
                passes: vec![pass],
                textures: Vec::new(),
            },
        );
    }

    /// Selects stock shading plus packed glTF emission for this model. Each primitive
    /// keeps its own sidedness, alpha mode and shadow passes. Replaces any module override.
    /// Stock emission is opt-in. Where the baked team mask has coverage, the instance
    /// tint multiplies both emission and albedo. White leaves both unchanged.
    pub fn set_emissive_material(&mut self, id: ModelId) {
        amper_client_core::heap_scope!(Render);
        self.modules.retain(|entry| entry.id != id);
        self.textures_changed();
        if !self.emissive_models.contains(&id) {
            self.emissive_models.push(id);
        }
    }

    /// Overrides the default GLB material program for all primitives of a model.
    pub fn set_material_module(&mut self, id: ModelId, module: MaterialModule) {
        amper_client_core::heap_scope!(Render);
        self.set_material_module_with_textures(id, module, Vec::new());
    }

    /// Overrides the default GLB material program and shares extra textures with other
    /// modules and static models.
    ///
    /// Module-owned textures bind first at group 1, binding 6 onward, followed by
    /// `shared_textures` in argument order. A shared `Arc` uploads once per renderer,
    /// including same-device rebuilds. Modules and static models reuse pipelines when their
    /// shader source, pass states and extra-texture layout (binding count) match.
    ///
    /// A module-owned texture uploads once per device: every renderer this setup builds on
    /// that device binds the same GPU texture. One with a [`TextureSource`] drops its pixels
    /// after that upload; one without keeps them, and so does a shared texture
    /// ([`retained_textures`](Self::retained_textures)). [`ModuleTexture::from_source`] holds
    /// pixels only while it uploads.
    pub fn set_material_module_with_textures(
        &mut self,
        id: ModelId,
        mut module: MaterialModule,
        shared_textures: Vec<std::sync::Arc<amper_assets::Texture>>,
    ) {
        amper_client_core::heap_scope!(Render);
        self.emissive_models.retain(|model| *model != id);
        self.modules.retain(|entry| entry.id != id);
        let owned = module
            .textures
            .drain(..)
            .map(module_texture::OwnedTexture::new)
            .collect();
        self.modules.push(renderer::ModuleEntry {
            id,
            module: module.into(),
            owned,
            shared: shared_textures,
        });
        self.textures_changed();
    }

    /// Enables a sidecar mask and tags model pixels with an exact RGB capture class.
    /// Geometry with no assigned class writes black and can still occlude a class.
    pub fn set_capture_class(&mut self, id: ModelId, rgb: [u8; 3]) {
        amper_client_core::heap_scope!(Render);
        self.capture_classes.retain(|(model, _)| *model != id);
        self.capture_classes.push((id, rgb));
    }

    /// Reserves the green channel of the capture mask for visible VFX.
    /// Particles simulated on the GPU are absent from this mask.
    /// Red and blue remain available for model capture classes.
    pub fn enable_vfx_capture(&mut self) {
        self.capture_vfx = true;
    }

    /// Adds grain to the graded scene before overlays. Defaults to off.
    /// Pass `None` or a nonpositive strength to disable grain. Strengths above 1 render at 1.
    pub fn set_film_grain(&mut self, grain: Option<FilmGrain>) {
        self.film_grain = grain.filter(|g| g.strength > 0.0);
    }

    /// Sets the default RGBA background for uncovered pixels.
    pub fn set_clear_color(&mut self, rgba: [f64; 4]) {
        self.clear_color = rgba;
    }
    /// Default RGBA background before scene overrides.
    pub fn clear_color(&self) -> [f64; 4] {
        self.clear_color
    }

    /// Draws a test pattern for adapter, surface and capture diagnostics.
    pub fn set_diagnostic_triangle(&mut self, enabled: bool) {
        self.diagnostic_triangle = enabled;
    }
    /// Whether the renderer is configured to draw its diagnostic test pattern.
    pub fn diagnostic_triangle(&self) -> bool {
        self.diagnostic_triangle
    }

    /// Copies a static world into the setup for later selection by a scene.
    /// # Panics
    /// Panics if the world ID counter overflows.
    pub fn build_static_world(&mut self, desc: &StaticWorldDesc) -> StaticWorldId {
        amper_client_core::heap_scope!(Render);
        self.worlds.build_at_init(desc)
    }

    /// The static worlds this setup built. A frame reaches the same store through its
    /// context; a headless test uses this to build one between steps.
    pub fn worlds_mut(&mut self) -> &mut StaticWorlds {
        &mut self.worlds
    }
    /// Copies the default sun and ambient lighting into the setup.
    pub fn set_lighting(&mut self, l: &Lighting) {
        self.lighting = *l;
    }
    /// Sets the shadow distance, cascades, fade border and biases a renderer uses when it
    /// runs at `preset`. Give every preset the game runs: a renderer can run Medium although
    /// High was asked for (a GL adapter forces it), and then uses the Medium settings.
    ///
    /// The renderer fits, fades and samples with these values. It still clamps them to the
    /// adapter, and the window's quality settings still choose the atlas size and soft
    /// filtering. Read what it ended up with from [`Renderer::shadow_settings`].
    pub fn set_shadow_settings(&mut self, preset: Preset, settings: ShadowSettings) {
        self.shadow_settings[preset.index()] = Some(settings);
    }

    /// The settings a renderer starts from at `preset`: the game's, or the preset defaults.
    pub fn shadow_settings(&self, preset: Preset) -> ShadowSettings {
        self.shadow_settings[preset.index()].unwrap_or_else(|| ShadowSettings::for_preset(preset))
    }

    /// Uses a reference directional shadow tile size, comparison offsets, and fade.
    /// Offsets are in units of the renderer atlas width on both axes. The atlas is one tile
    /// high, so the renderer scales the vertical offsets by the cascade count itself.
    pub fn set_captured_shadows(
        &mut self,
        parameters: [f32; 4],
        tile_size: u32,
        filter_offsets: Option<[[f32; 4]; 2]>,
    ) {
        self.captured_shadows = Some(CapturedShadows {
            parameters,
            tile_size,
            filter_offsets,
        });
    }

    /// Draws built-in and registered material permutations during renderer setup, so no
    /// later frame stalls on a first draw. Browsers skip this unless
    /// [`RenderSetup::pipelines_on_demand`] says otherwise.
    pub fn prewarm(&mut self, extra: &[PipelineKey]) {
        amper_client_core::heap_scope!(Render);
        self.warm_pipelines = true;
        self.pipelines.extend_from_slice(extra);
    }

    /// Declares that players can open a material [`DebugView`]. A warm-up
    /// ([`prewarm`](Self::prewarm)) then builds the debug pipelines of every material, stock ones
    /// included, also in a build without debug assertions. A game material whose debug hook the
    /// device rejects draws as stock there. Without this call a release builds each one when a
    /// frame first draws the view, which holds up that frame. Browsers ignore it.
    pub fn warm_debug_views(&mut self) {
        self.warm_debug_views = true;
    }

    /// Names the models of the first scene behind a desktop menu. A [`Warmup::Batched`] renderer
    /// then builds and draws their materials, and the stock ones, before it opens the scene,
    /// and all others while the scene is on screen, whether [`prewarm`](Self::prewarm) was called
    /// or not. Repeated calls add to the set. Without a call a prewarmed scene opens once every
    /// material is ready. Every other start ignores this.
    ///
    /// A model whose material is not ready must not be drawn yet: ask for it on the loading
    /// screen ([`Renderer::want_models`], [`Renderer::model_waits`]). A frame that draws one
    /// anyway is complete, and waits for it.
    pub fn warm_first(&mut self, models: &[ModelId]) {
        self.warm_first.extend_from_slice(models);
    }

    /// The models registered so far that draw with a material of their own, in no fixed order.
    /// A game with many effects names all but those in [`warm_first`](Self::warm_first).
    pub fn material_models(&self) -> impl Iterator<Item = ModelId> + '_ {
        let modules = self.modules.iter().map(|entry| entry.id);
        let models = self.static_models.iter().map(|model| model.id);
        modules
            .chain(models)
            .chain(self.emissive_models.iter().copied())
    }

    /// Whether the renderer opens its first scene before every material is ready.
    pub fn has_warm_first(&self) -> bool {
        !self.warm_first.is_empty()
    }

    /// During browser startup, compile main-view materials for these asset IDs
    /// over UI frames before opening the scene. Repeated calls add to the set.
    /// Stock and emissive models include all alpha and sidedness combinations.
    pub fn warm_pack_pipelines(&mut self, models: &[ModelId]) {
        self.pack_pipelines.extend_from_slice(models);
    }

    /// Whether a registered texture has yet to be decoded by its [`TextureSource`]. The browser
    /// shell then uploads the textures over several frames before it builds the renderer.
    pub fn has_textures_to_decode(&self) -> bool {
        self.modules.iter().any(|entry| entry.has_unread())
            || self.static_models.iter().any(|model| model.has_unread())
    }

    /// Whether the browser shell should stage pack material compilation.
    pub fn has_pack_pipelines(&self) -> bool {
        !self.pack_pipelines.is_empty()
    }

    /// Whether material pipelines are created when a frame first draws them instead of
    /// during setup. On by default in browsers only, where creating every permutation up
    /// front delays the first frame by seconds. A material's shader is then built with its
    /// first pipeline; one the device rejects switches the material to stock. The browser
    /// shell prepares the pipelines of loaded models between frames. On WebGPU a draw is left
    /// out of the frame while its pipeline compiles. Elsewhere setup creates (and with
    /// [`RenderSetup::prewarm`] warms) them, so a material first drawn mid-game does not hitch.
    pub fn pipelines_on_demand(&mut self, on: bool) {
        self.pipelines_on_demand = Some(on);
    }
}

/// Identifies one GPU device for as long as its owner keeps the token.
///
/// wgpu 30.0.2 compares devices by a registry-local id, and the first device of every
/// `wgpu::Instance` gets the same one. Whoever creates a device creates one token with it
/// and passes it in every [`GpuCx`] for that device.
#[derive(Clone, Debug, Default)]
pub struct DeviceToken(std::sync::Arc<()>);

impl DeviceToken {
    /// Creates a fresh identity for distinguishing resources from different devices.
    pub fn new() -> Self {
        Self::default()
    }
}

impl PartialEq for DeviceToken {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for DeviceToken {}

/// Device and submission queue used together to prepare GPU resources.
pub struct GpuCx<'a> {
    /// Allocates resources and records commands for this renderer.
    pub device: &'a wgpu::Device,
    /// Uploads buffer and texture data and submits work to the device.
    pub queue: &'a wgpu::Queue,
    /// Counts pipelines created for the renderer this context belongs to.
    pub collector: pipeline_stats::PipelineCollector,
    /// Optional persistent pipeline cache owned by the device.
    pub cache: Option<&'a wgpu::PipelineCache>,
    /// The device's identity. `None` falls back to wgpu's own device comparison.
    pub token: Option<&'a DeviceToken>,
}

impl<'a> GpuCx<'a> {
    /// A plain context for callers outside amper: counts into a fresh collector
    /// and uses no pipeline cache. Games building `GpuCx` directly should use
    /// this instead of a struct literal so new fields do not break them.
    pub fn new(device: &'a wgpu::Device, queue: &'a wgpu::Queue) -> Self {
        Self {
            device,
            queue,
            collector: pipeline_stats::PipelineCollector::default(),
            cache: None,
            token: None,
        }
    }

    /// Names the device, so uploads kept by a [`RenderSetup`] are never reused on another one.
    pub fn with_token(mut self, token: &'a DeviceToken) -> Self {
        self.token = Some(token);
        self
    }

    /// Whether this is the device that `device` and `token` were taken from. Tokens decide when
    /// both sides have one. wgpu's comparison is the fallback, and it is only reliable within one
    /// `wgpu::Instance`.
    pub fn is_same_device(&self, device: &wgpu::Device, token: Option<&DeviceToken>) -> bool {
        match (token, self.token) {
            (Some(known), Some(current)) => known == current,
            _ => device == self.device,
        }
    }
}

/// Per-view inputs shared with [`PassContributor`] implementations during preparation.
pub struct FrameGpu<'a> {
    /// Frame clock for synchronizing effects with the scene.
    pub time: FrameTime,
    /// Output width and height in pixels.
    pub size: [u32; 2],
    /// Submissions and overrides for this frame.
    pub scene: &'a Scene,
    /// Skinning matrices indexed by each animated instance’s rig.
    pub palettes: &'a PaletteArena,
    /// World-to-clip transform for the current view.
    pub view_projection: Mat4,
    /// World-to-camera transform when available.
    pub view: Option<Mat4>,
    /// Camera origin in world space, resolved before scene preparation.
    pub eye: Option<Vec3>,
    /// Requested resolution scale. The renderer caps it at the preset scale, clamps it to
    /// `0.5..=1.0` and rounds each scaled dimension to at least one pixel.
    pub render_scale: f32,
}

/// Identifies rendering stages. Contributor `draw` callbacks cover only Ground, Vfx, Ui,
/// WorldUi and Capture, with separate callbacks for sorted transparent draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassId {
    /// Render depth from a light’s perspective.
    Shadow,
    /// Draw solid geometry.
    Opaque,
    /// Draw outlines around geometry.
    Outline,
    /// Draw silhouette geometry.
    Silhouette,
    /// Populate depth for subsequent scene sampling.
    SceneDepth,
    /// Blend sorted translucent surfaces.
    Transparent,
    /// Draw effects anchored to the ground.
    Ground,
    /// Draw visual effects over the scene.
    Vfx,
    /// Combine multisample data into a single sample per pixel.
    Resolve,
    /// Filter bright scene colour into a glow texture.
    Bloom,
    /// Apply final image effects and colour grading.
    Post,
    /// Draw interface elements using scene depth.
    WorldUi,
    /// Draw screen-space interface elements.
    Ui,
    /// Record effects for the capture target.
    Capture,
}

/// A submitted transparent draw's sorting key. Larger depth is farther from the camera.
#[derive(Clone, Copy, Debug)]
pub struct TransparentDraw {
    /// Primary sort key, with lower queues drawn first.
    pub queue: i32,
    /// Sorting distance, with larger values drawn first within a queue.
    pub depth: f32,
}

impl TransparentDraw {
    /// Dot this row with a homogeneous world position to obtain its sort depth.
    #[doc(hidden)]
    pub fn depth_axis(vp: Mat4, view: Option<Mat4>) -> glam::Vec4 {
        if let Some(view) = view {
            -view.row(2)
        } else if vp.row(3).truncate() == Vec3::ZERO {
            // Orthographic clip w is constant. Projected z preserves near-to-far order.
            vp.row(2)
        } else {
            vp.row(3)
        }
    }
}

/// Attachments and camera state for a contributor drawing in the scene's transparent pass.
pub struct SceneGpu<'a> {
    /// Directional light for this frame.
    pub sun: DirectionalLight,
    /// Local lights selected for this view, in cone order.
    pub points: &'a [PointLight],
    /// Axis and outer cosine, then penumbra width in cosine space, in points order.
    /// A zero axis denotes an omnidirectional light.
    pub cones: &'a [([f32; 4], f32)],
    /// Active quality tier after renderer fallback.
    pub preset: Preset,
    /// Samples per pixel of the scene's colour and depth, which a pipeline that draws into them
    /// must match.
    pub samples: u32,
    /// Format to match when creating a depth attachment pipeline.
    pub depth_format: wgpu::TextureFormat,
    /// Opaque depth texture available to effect shaders, for this frame only. It holds the frame's
    /// depth only while [`PassContributor::reads_scene_depth`] is true. When the view changes size
    /// or quality it is another texture, and a browser destroys the one before.
    pub scene_depth: &'a wgpu::TextureView,
    /// Depth format for an optional single-sample VFX coverage pass.
    pub vfx_capture_depth: Option<wgpu::TextureFormat>,
    /// Scene dimensions in pixels, width first.
    pub size: [u32; 2],
    /// World-to-camera transform supplied by the caller or derived for this view.
    pub view: Option<Mat4>,
}

/// Resolved opaque depth sampled by the world UI in the output pass.
pub struct WorldUiDepth(wgpu::BindGroup);

impl WorldUiDepth {
    /// Bind group layout for a world UI pipeline.
    pub fn layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        use wgpu::*;
        device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("world UI depth"),
            entries: &[
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: false },
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Buffer {
                        ty: BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: BufferSize::new(16),
                    },
                    count: None,
                },
            ],
        })
    }

    /// Binds R32Float or RGB-packed RGBA8 depth.
    pub fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        view: &wgpu::TextureView,
    ) -> Self {
        use wgpu::{util::DeviceExt, *};
        let weights: [f32; 4] = match view.texture().format() {
            TextureFormat::Rgba8Unorm => [
                16_711_680.0 / 16_777_215.0,
                65_280.0 / 16_777_215.0,
                255.0 / 16_777_215.0,
                0.0,
            ],
            TextureFormat::R32Float => [1.0, 0.0, 0.0, 0.0],
            format => panic!("unsupported world UI depth format {format:?}"),
        };
        let decode = device.create_buffer_init(&util::BufferInitDescriptor {
            label: Some("world UI depth decode"),
            contents: bytemuck::bytes_of(&weights),
            usage: BufferUsages::UNIFORM,
        });
        Self(device.create_bind_group(&BindGroupDescriptor {
            label: Some("world UI depth"),
            layout,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(view),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: decode.as_entire_binding(),
                },
            ],
        }))
    }

    /// Binding for sampling resolved opaque depth with its decoding weights in world UI shaders.
    pub fn bind_group(&self) -> &wgpu::BindGroup {
        &self.0
    }
}

/// Prepares resources and supplies draws to renderer passes, for example UI or effects.
pub trait PassContributor {
    /// Optional single-sample scene-colour destination before transparent rendering.
    fn opaque_snapshot(&self) -> Option<&wgpu::TextureView> {
        None
    }
    /// Whether anything this contributor draws or encodes in this frame reads
    /// [`SceneGpu::scene_depth`] or the depth given to [`Self::draw_world_ui_counted`]. Asked
    /// after it was prepared. The renderer copies the depth only if something reads it: while
    /// every contributor returns false and no material or effect needs it either, the texture
    /// keeps older contents. True by default.
    fn reads_scene_depth(&self) -> bool {
        true
    }
    /// Encode work that samples resolved opaque depth before transparent draws. While
    /// [`Self::reads_scene_depth`] is false, it may run before the opaque draws.
    fn before_transparents(&self, _encoder: &mut wgpu::CommandEncoder) {}

    /// Updates view-dependent resources before recording draws.
    fn prepare(&mut self, gpu: &GpuCx<'_>, frame: &FrameGpu<'_>);
    /// Records commands for the indicated pass, skipping passes this contributor does not use.
    fn draw<'p>(&'p self, pass: PassId, rp: &mut wgpu::RenderPass<'p>);

    /// Prepares with access to scene lighting and depth, falling back to [`Self::prepare`].
    fn prepare_scene(&mut self, gpu: &GpuCx<'_>, frame: &FrameGpu<'_>, _scene: &SceneGpu<'_>) {
        self.prepare(gpu, frame);
    }

    /// Prepares a contributor and returns bytes written to its frame buffers.
    fn prepare_scene_counted(
        &mut self,
        gpu: &GpuCx<'_>,
        frame: &FrameGpu<'_>,
        scene: &SceneGpu<'_>,
    ) -> pipeline_stats::FrameUploads {
        self.prepare_scene(gpu, frame, scene);
        pipeline_stats::FrameUploads::default()
    }

    /// Records through a statistics wrapper. The default forwards to [`Self::draw`] without
    /// counting individual commands.
    fn draw_counted<'p>(&'p self, pass: PassId, rp: &mut pipeline_stats::FramePass<'_, 'p>) {
        self.draw(pass, rp.raw());
    }

    /// Draws world UI with the main view's resolved opaque depth.
    fn draw_world_ui_counted<'p>(
        &'p self,
        rp: &mut pipeline_stats::FramePass<'_, 'p>,
        _depth: &WorldUiDepth,
    ) {
        self.draw_counted(PassId::WorldUi, rp);
    }

    /// Records a sorted draw through the statistics wrapper, forwarding to
    /// [`Self::draw_transparent`] by default.
    fn draw_transparent_counted<'p>(
        &'p self,
        index: usize,
        rp: &mut pipeline_stats::FramePass<'_, 'p>,
    ) {
        self.draw_transparent(index, rp.raw());
    }

    /// Sorting keys for draws to interleave with transparent geometry, empty by default.
    fn transparent_draws(&self) -> &[TransparentDraw] {
        &[]
    }

    /// Records the draw at the given index in [`Self::transparent_draws`], doing nothing by
    /// default.
    fn draw_transparent<'p>(&'p self, _index: usize, _rp: &mut wgpu::RenderPass<'p>) {}
}

#[cfg(test)]
mod scene_tests {
    use super::*;
    use glam::camera::rh::proj::directx::{orthographic, perspective};
    use glam::{Mat3A, Quat};

    fn close(a: Vec3, b: Vec3) -> bool {
        a.distance(b) < 1e-4
    }

    /// A camera above and behind `target`, looking down at it.
    fn looking_down(target: Vec3) -> (Mat4, Vec3) {
        let eye = target + Vec3::new(3.0, 8.0, 6.0);
        (
            glam::camera::rh::view::look_at_mat4(eye, target, Vec3::Y),
            eye,
        )
    }

    fn axes(placed: Affine3A) -> [Vec3; 3] {
        [
            placed.matrix3.x_axis.into(),
            placed.matrix3.y_axis.into(),
            placed.matrix3.z_axis.into(),
        ]
    }

    #[test]
    fn projection_scale_does_not_change_the_camera_kind() {
        let (view, _) = looking_down(Vec3::ZERO);
        let perspective = perspective(1.0, 1.0, 0.1, 100.0) * view;
        let ortho = orthographic(-1.0, 1.0, -1.0, 1.0, 0.1, 100.0) * view;
        for scale in [1.0_f32, 1.0 / 1_048_576.0] {
            assert!(is_perspective(perspective * scale));
            assert!(!is_perspective(ortho * scale));
        }
    }

    #[test]
    fn a_combined_matrix_gives_the_view_it_was_made_with() {
        use glam::camera::rh;
        for i in 0..48 {
            let turn = i as f32 * 0.7;
            let eye = Vec3::new(3.0 * i as f32 - 70.0, 5.0, 40.0 - 2.0 * i as f32);
            let ahead = Vec3::new(turn.sin(), -0.4, turn.cos());
            let view = rh::view::look_at_mat4(eye, eye + ahead, Vec3::Y);
            let mut projection = match i % 3 {
                0 => perspective(1.0, 1.6, 0.1, 100.0),
                1 => rh::proj::directx::perspective_infinite(0.7, 1.6, 0.1),
                _ => orthographic(-8.0, 8.0, -5.0, 5.0, 0.5, 60.0),
            };
            if i % 3 == 0 {
                // Off the view axis, as one eye of a headset sees.
                projection.z_axis.x = 0.2;
                projection.z_axis.y = -0.1;
            }
            let vp = projection * view;
            let derived = view_or_derived(None, vp, None);
            assert!(
                [Vec3::X, Vec3::Y, Vec3::Z].iter().all(|&axis| {
                    (derived.transform_vector3(axis) - view.transform_vector3(axis)).length() < 1e-3
                }),
                "{derived} instead of {view}"
            );
            let from = derived.inverse().w_axis.truncate();
            // An orthographic matrix does not tell how far behind the near plane the camera is.
            let place = if i % 3 == 2 {
                eye + ahead.normalize() * 0.5
            } else {
                eye
            };
            assert!(from.distance(place) < 1e-2, "{from} instead of {place}");
            // A view that the game gives is used as it is.
            assert_eq!(view_or_derived(Some(view), vp, None), view);
        }
        assert_eq!(view_or_derived(None, Mat4::ZERO, None), Mat4::IDENTITY);
    }

    #[test]
    fn a_mirrored_view_keeps_its_up_axis() {
        let view = Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0));
        for projection in [
            perspective(1.0, 1.6, 0.1, 100.0),
            orthographic(-8.0, 8.0, -5.0, 5.0, 0.1, 100.0),
        ] {
            let derived = view_or_derived(None, projection * view, None);
            for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
                assert!(close(
                    derived.transform_vector3(axis),
                    view.transform_vector3(axis)
                ));
            }
        }
    }

    #[test]
    fn a_facing_billboard_lies_in_the_view_plane_at_its_size_and_roll() {
        let at = Vec3::new(1.0, 2.0, -4.0);
        let (view, eye) = looking_down(Vec3::ZERO);
        let ortho = orthographic(-8.0, 8.0, -4.5, 4.5, 0.1, 50.0);
        let back = (eye - Vec3::ZERO).normalize();
        // With and without the view matrix: the projection alone gives the same axes.
        for given in [Some(view), None] {
            let vp = ortho * view;
            let camera = CameraFrame::new(vp, view_or_derived(given, vp, None), None);
            let size = Vec3::new(2.0, 0.5, 1.0);
            let root = Affine3A::from_scale_rotation_translation(size, Quat::IDENTITY, at);
            let [x, y, z] = axes(camera.place(Billboard::Facing, root));
            assert!(close(z, back), "{z} faces {back}");
            assert!(x.dot(back).abs() < 1e-4 && y.dot(back).abs() < 1e-4);
            assert!((x.length() - 2.0).abs() < 1e-4 && (y.length() - 0.5).abs() < 1e-4);
            // Level on the screen: its X is the camera's right, which is horizontal.
            assert!(x.y.abs() < 1e-4 && y.y > 0.0);

            // A quarter turn about Z stands it on its side on the screen.
            let rolled = Affine3A::from_scale_rotation_translation(
                size,
                Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
                at,
            );
            let [rolled_x, _, rolled_z] = axes(camera.place(Billboard::Facing, rolled));
            assert!(close(rolled_z, back));
            assert!(close(rolled_x.normalize(), y.normalize()));
            assert_eq!(
                camera.place(Billboard::Facing, rolled).translation,
                at.into()
            );
        }
    }

    #[test]
    fn an_axis_billboard_keeps_its_axis_and_turns_about_it_to_the_camera() {
        let (view, eye) = looking_down(Vec3::ZERO);
        let back = eye.normalize();
        let ortho = CameraFrame::new(
            orthographic(-8.0, 8.0, -4.5, 4.5, 0.1, 50.0) * view,
            view,
            Some(eye),
        );
        // Upright: Y stays world up whatever the camera's pitch, and Z is level.
        let banner = Affine3A::from_scale_rotation_translation(
            Vec3::new(1.5, 3.0, 1.0),
            Quat::from_rotation_y(2.0),
            Vec3::new(4.0, 0.0, 1.0),
        );
        let [x, y, z] = axes(ortho.place(Billboard::Axis, banner));
        assert!(close(y, Vec3::Y * 3.0));
        assert!(z.y.abs() < 1e-4 && z.dot(back) > 0.0, "{z} turns to {back}");
        assert!((x.length() - 1.5).abs() < 1e-4 && x.dot(back).abs() < 1e-4);
        assert!(Mat3A::from_cols(x.into(), y.into(), z.into()).determinant() > 0.0);

        // A streak from tail to head: Y runs along it, X across it in the screen.
        let (tail, head) = (Vec3::new(-2.0, 1.0, 0.0), Vec3::new(1.0, 3.0, -2.0));
        let along = head - tail;
        let streak = Affine3A::from_mat3_translation(
            glam::Mat3::from_cols(Vec3::X * 0.2, along, Vec3::Z),
            tail,
        );
        let [x, y, _] = axes(ortho.place(Billboard::Axis, streak));
        assert!(close(y, along));
        assert!(x.dot(along).abs() < 1e-4 && x.dot(back).abs() < 1e-4);
        assert!((x.length() - 0.2).abs() < 1e-4);

        // In perspective it turns to the eye itself, not to the view direction.
        let perspective = CameraFrame::new(
            perspective(1.0, 16.0 / 9.0, 0.1, 100.0) * view,
            view,
            Some(eye),
        );
        let off_axis = Vec3::new(-6.0, 0.0, 2.0);
        let post = Affine3A::from_translation(off_axis);
        let [_, _, z] = axes(perspective.place(Billboard::Axis, post));
        let to_eye = (eye - off_axis).with_y(0.0).normalize();
        assert!(close(z, to_eye), "{z} turns to {to_eye}");

        // Seen end on there is no side to turn to: it still has a size and no NaN.
        let end_on = Affine3A::from_mat3_translation(
            glam::Mat3::from_cols(Vec3::X, back * 2.0, Vec3::Z),
            Vec3::ZERO,
        );
        let [x, y, z] = axes(ortho.place(Billboard::Axis, end_on));
        assert!(x.is_finite() && z.is_finite() && close(y, back * 2.0));
        assert!((x.length() - 1.0).abs() < 1e-4);
    }

    #[test]
    fn a_billboard_is_one_more_instance_of_its_model_and_is_recorded() {
        let mut scene = Scene::with_capacity(4);
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = calls.clone();
        scene.observer = Observer::new(move |call| seen.borrow_mut().push(call));
        let look = Look::default();
        let payload = [[0.2, 0.4, 0.6, 1.0], [0.0, 0.0, 0.0, 0.5]];
        let xf = Affine3A::from_translation(Vec3::new(1.0, 2.0, 3.0));
        scene.billboard(ModelId(7), Billboard::Facing, xf, &look, payload);
        scene.billboard(ModelId(7), Billboard::Axis, xf, &look, payload);
        assert_eq!(scene.instance_count(), 2);
        assert!(scene.instances.iter().all(|instance| {
            instance.model == ModelId(7) && instance.payload == payload && instance.rig.is_none()
        }));
        assert_eq!(
            *calls.borrow(),
            [Billboard::Facing, Billboard::Axis].map(|mode| SceneCall::Billboard(
                ModelId(7),
                mode,
                xf,
                look,
                payload
            ))
        );
        assert_eq!(scene.instances[1].billboard, Some(Billboard::Axis));
    }

    #[test]
    fn ground_shadow_skips_unrepresentable_diameter() {
        let mut scene = Scene::default();
        scene.ground_shadow(ModelId(1), Vec3::ZERO, f32::MAX, 1.);
        assert_eq!(scene.instance_count(), 0);
    }

    #[test]
    fn a_recorded_instance_carries_the_payload_it_draws_with() {
        struct Rigs;
        impl Sockets for Rigs {
            fn root(&self, _: RigId) -> Option<Affine3A> {
                None
            }

            fn socket(&self, _: RigId, _: SocketId) -> Option<Affine3A> {
                Some(Affine3A::from_translation(Vec3::Y))
            }
        }

        let mut scene = Scene::with_capacity(8);
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = calls.clone();
        scene.observer = Observer::new(move |call| seen.borrow_mut().push(call));
        let look = Look {
            color: [0.1, 0.2, 0.3],
            flash: 0.5,
            ..Look::default()
        };
        // A game material's own packing, which says nothing the look could.
        let custom = [[0.9, 0.8, 0.7, 2.5], [0.0, 1.0, 0.25, 0.5]];
        let (model, rig, xf) = (ModelId(3), RigId(4), Affine3A::from_translation(Vec3::X));

        scene.mesh(model, xf, &look);
        scene.mesh_with_payload(model, Lod::Lod1, xf, &look, custom);
        scene.skinned(model, Lod::Lod0, rig, &look);
        scene.skinned_at(model, Lod::Lod2, rig, xf, &look, custom);
        let attachment = SocketAttachment {
            model,
            lod: Lod::Lod0,
            rig,
            socket: SocketId(0),
            local: Affine3A::IDENTITY,
            variant: None,
        };
        scene.attach_mesh(attachment, &look, custom);
        scene.resolve_sockets(&Rigs);

        assert_eq!(
            *calls.borrow(),
            [
                SceneCall::Mesh(model, xf, look, look.payload()),
                SceneCall::Mesh(model, xf, look, custom),
                SceneCall::Skinned(model, Lod::Lod0, rig, look, look.payload()),
                SceneCall::Skinned(model, Lod::Lod2, rig, look, custom),
                SceneCall::Mesh(model, Affine3A::from_translation(Vec3::Y), look, custom),
            ]
        );
    }

    #[test]
    fn a_scene_that_was_not_drawn_takes_its_attachments_to_the_next_pose() {
        struct Rigs(Option<Vec3>);
        impl Sockets for Rigs {
            fn root(&self, _: RigId) -> Option<Affine3A> {
                None
            }

            fn socket(&self, _: RigId, _: SocketId) -> Option<Affine3A> {
                self.0.map(Affine3A::from_translation)
            }
        }

        let mut scene = Scene::default();
        let look = Look::default();
        scene.mesh(ModelId(1), Affine3A::IDENTITY, &look);
        scene.attach_mesh(
            SocketAttachment {
                model: ModelId(2),
                lod: Lod::Lod0,
                rig: RigId(0),
                socket: SocketId(0),
                local: Affine3A::IDENTITY,
                variant: None,
            },
            &look,
            look.payload(),
        );
        for at in [Vec3::X, Vec3::Y] {
            scene.resolve_sockets(&Rigs(Some(at)));
            assert_eq!(scene.instances.len(), 2);
            assert_eq!(scene.instances[1].root.translation, at.into());
            assert_eq!(scene.instance_count(), 2);
            scene.unresolve_sockets();
            assert_eq!(scene.instance_count(), 2);
        }
        scene.resolve_sockets(&Rigs(None));
        assert_eq!(scene.instances.len(), 1, "the rig is gone");

        scene.clear();
        scene.unresolve_sockets();
        assert_eq!(scene.instance_count(), 0);
    }

    #[test]
    fn a_scene_grows_past_its_reservation_and_keeps_every_instance() {
        struct Rigs;
        impl Sockets for Rigs {
            fn root(&self, _: RigId) -> Option<Affine3A> {
                None
            }

            fn socket(&self, _: RigId, _: SocketId) -> Option<Affine3A> {
                Some(Affine3A::from_translation(Vec3::Y))
            }
        }

        let mut scene = Scene::with_capacity(4);
        let look = Look::default();
        // Well past the reservation, through both submission paths: meshes, then sockets.
        let (meshes, attachments) = (37, 3);
        for i in 0..meshes {
            let xf = Affine3A::from_translation(Vec3::new(i as f32, 0.0, 0.0));
            scene.mesh(ModelId(1), xf, &look);
        }
        for _ in 0..attachments {
            scene.attach_mesh(
                SocketAttachment {
                    model: ModelId(2),
                    lod: Lod::Lod0,
                    rig: RigId(0),
                    socket: SocketId(0),
                    local: Affine3A::IDENTITY,
                    variant: None,
                },
                &look,
                look.payload(),
            );
        }
        let held = meshes + attachments;
        assert_eq!(scene.instance_count(), held, "no instance was dropped");
        assert_eq!(scene.stats().peak, held);
        assert_eq!(scene.peak_instances(), held);
        assert_eq!(scene.stats().reserved, 4);
        assert_eq!(scene.stats().dropped, 0);
        assert_eq!(scene.dropped_instances(), 0);

        scene.resolve_sockets(&Rigs);
        assert_eq!(
            scene.instance_count(),
            held,
            "sockets keep every attachment"
        );
        assert_eq!(scene.stats().peak, held);
    }

    #[test]
    fn the_mobile_tier_has_its_own_values_and_the_desktop_tiers_do_not_move() {
        assert_eq!(Preset::Mobile.scale(), 0.7);
        assert_eq!(Preset::Mobile.samples(), 1);
        assert_eq!(Preset::Mobile.point_light_budget(), 4);
        assert_eq!(
            Preset::Mobile.color_format(),
            wgpu::TextureFormat::Rgba8UnormSrgb
        );
        assert_eq!(Preset::Mobile.draw_distance(), Some(60.0));
        assert_eq!(Preset::Mobile.instance_budget(), Some(2048));
        assert!(Preset::Mobile.reduced() && !Preset::Mobile.is_high());
        assert_eq!(Preset::Mobile.fallback(), Preset::Mobile);

        // The values a game already runs on do not change.
        assert_eq!(Preset::High.scale(), 1.0);
        assert_eq!(Preset::High.samples(), 4);
        assert_eq!(Preset::High.point_light_budget(), 32);
        assert_eq!(
            Preset::High.color_format(),
            wgpu::TextureFormat::Rgba16Float
        );
        assert_eq!(Preset::High.draw_distance(), None);
        assert_eq!(Preset::High.instance_budget(), None);
        assert_eq!(Preset::Medium.scale(), 0.85);
        assert_eq!(Preset::Medium.samples(), 1);
        assert_eq!(Preset::Medium.point_light_budget(), 8);
        assert_eq!(Preset::Medium.draw_distance(), None);
        assert_eq!(Preset::Medium.instance_budget(), None);
        assert_eq!(Preset::Medium.fallback(), Preset::Medium);
        assert_eq!(Preset::default(), Preset::High);
    }

    #[test]
    fn preset_names_parse_and_older_ones_still_do() {
        for (json, preset) in [
            ("\"high\"", Preset::High),
            ("\"medium\"", Preset::Medium),
            ("\"mobile\"", Preset::Mobile),
        ] {
            let parsed: Preset = serde_json::from_str(json).expect("a known preset name");
            assert_eq!(parsed, preset, "{json}");
        }
        assert!(serde_json::from_str::<Preset>("\"ultra\"").is_err());
    }

    #[test]
    fn a_tier_budget_reports_the_growth_and_never_drops_an_instance() {
        let mut scene = Scene::with_capacity(2);
        scene.set_instance_budget(Some(3));
        let look = Look::default();
        for i in 0..5 {
            scene.mesh(
                ModelId(1),
                Affine3A::from_translation(Vec3::new(i as f32, 0.0, 0.0)),
                &look,
            );
        }
        assert_eq!(
            scene.instance_count(),
            5,
            "a budget never drops a submission"
        );
        let stats = scene.stats();
        assert_eq!((stats.budget, stats.peak, stats.dropped), (Some(3), 5, 0));
        assert_eq!(scene.instance_budget(), Some(3));

        scene.set_instance_budget(None);
        assert_eq!(scene.stats().budget, None);
    }
}

#[test]
fn spot_cones_follow_sorted_lights() {
    let mut scene = Scene::default();
    let mut lamp = PointLight {
        position: Vec3::ZERO,
        color: [1.; 3],
        intensity: 1.,
        radius: 3.,
    };
    scene.spot_light(lamp, -Vec3::Y, 0.5);
    lamp.intensity = 2.;
    scene.light(lamp);
    assert_eq!(scene.cones[0], [0.; 4]);
    assert_eq!(scene.cones[1], (-Vec3::Y).extend(0.5_f32.cos()).to_array());
    scene.clear();
    scene.light(lamp);
    assert_eq!(scene.cones[0], [0.; 4]);
}

#[test]
fn a_static_world_waits_with_its_latest_change_only() {
    let mut worlds = StaticWorlds::default();
    let desc = StaticWorldDesc::default();
    let [kept, dropped] = [(); 2].map(|()| worlds.build(&desc));
    for _ in 0..100 {
        assert!(worlds.replace(kept, &desc));
        assert!(worlds.replace(dropped, &desc));
    }
    assert!(worlds.drop(dropped));
    assert!(matches!(
        worlds.commands[..],
        [WorldCommand::Replace(a), WorldCommand::Drop(b)] if a == kept && b == dropped
    ));
}

#[test]
fn retired_world_storage_is_bounded() {
    let mut worlds = StaticWorlds::default();
    let desc = StaticWorldDesc::default();
    for index in 0..100_000 {
        let id = worlds.build(&desc);
        assert_eq!(id.0, index);
        worlds.commands.clear();
        assert!(worlds.drop(id));
        worlds.commands.clear();
        assert!(!worlds.replace(id, &desc));
    }
    assert!(worlds.descs.len() <= 1);
}
