//! Material passes, model uploads and geometry pipelines.

use std::{
    borrow::Cow,
    collections::BTreeMap,
    mem::size_of,
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};

use amper_assets::{AlphaMode, Indices, Material, Model, Primitive, Vertex, Wrap};
use amper_client_core::Error;
use bytemuck::{Pod, Zeroable};
use glam::Mat4;
use wgpu::{util::DeviceExt, *};

use web_time::Instant;

use crate::{GpuCx, InstancePayload, Preset, compile::Compile, renderer::COMPILING_LIMIT};

/// Stage of scene rendering in which a material pass runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MaterialPhase {
    /// Render shadow casters into the light’s depth atlas.
    Shadow,
    /// Supply depth and surface normals for screen-space effects.
    DepthNormals,
    /// Shade solid surfaces before transparent blending.
    Opaque,
    /// Retained for existing materials. All presets now copy opaque depth directly.
    SceneDepth,
    /// Write the capture mask used to classify geometry.
    CaptureMask,
    /// Record coverage for visual effects capture.
    VfxCoverage,
    /// Draw material-defined outlines around surfaces.
    Outline,
    /// Render silhouette shapes separately from ordinary shading.
    Silhouette,
    /// Blend surfaces in queue and depth order.
    Transparent,
}

impl MaterialPhase {
    fn scene_textures(self) -> usize {
        match self {
            Self::Shadow | Self::SceneDepth | Self::DepthNormals | Self::CaptureMask => 0,
            Self::Transparent | Self::VfxCoverage => 3,
            Self::Opaque | Self::Outline | Self::Silhouette => 2,
        }
    }
}

/// Selects instances for a material pass using a component of the instance payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstanceFilter {
    /// Include instances whose selected payload value is strictly below the threshold.
    LessThan {
        /// Payload vector index, either 0 or 1.
        row: usize,
        /// Vector component from 0 (X) through 3 (W).
        component: usize,
        /// Exclusive upper bound converted to floating point before comparison.
        threshold: i32,
    },
    /// Include instances whose selected payload value meets or exceeds the threshold.
    AtLeast {
        /// Payload vector index, either 0 or 1.
        row: usize,
        /// Vector component from 0 (X) through 3 (W).
        component: usize,
        /// Inclusive lower bound converted to floating point before comparison.
        threshold: i32,
    },
}

impl InstanceFilter {
    pub(crate) fn matches(self, payload: InstancePayload) -> bool {
        match self {
            Self::LessThan {
                row,
                component,
                threshold,
            } => payload[row][component] < threshold as f32,
            Self::AtLeast {
                row,
                component,
                threshold,
            } => payload[row][component] >= threshold as f32,
        }
    }

    fn valid(self) -> bool {
        let (row, component) = match self {
            Self::LessThan { row, component, .. } | Self::AtLeast { row, component, .. } => {
                (row, component)
            }
        };
        row < 2 && component < 4
    }
}

/// Every pass in a game material owns its render state and shader entry points.
#[derive(Clone, Debug, PartialEq)]
pub struct MaterialPass {
    /// Stage in which the renderer schedules this pass.
    pub phase: MaterialPhase,
    /// Optional payload comparison restricting which instances participate.
    pub instance_filter: Option<InstanceFilter>,
    /// WGSL vertex entry point that positions the mesh.
    pub vertex: &'static str,
    /// How far, in world units, `vertex` can place a vertex from where the engine's
    /// `world_vertex` puts it. The renderer skips an instance in a view when its primitive's
    /// bounds, grown by this distance, lie outside that view. Infinity never skips.
    /// [`MaterialPass::new`] sets zero for the engine's `mesh_vertex` and `shadow_vertex` and
    /// infinity for any other entry point; a game that knows its own bound sets it.
    pub vertex_slack: f32,
    /// WGSL fragment entry point, absent for vertex-only passes.
    pub fragment: Option<&'static str>,
    /// Optional opaque-pass WGSL function `fn(v: Fragment, front: bool) -> DebugTerms`.
    /// Share the forward pass's clipping and term calculations with this function.
    pub debug_terms: Option<&'static str>,
    /// Sort priority for transparent draws, lower first and 3000 by default.
    pub queue: i32,
    /// Triangle face to discard, or none for double-sided drawing.
    pub cull: Option<Face>,
    /// Test between incoming and stored depth, defaulting to less than or equal.
    pub depth_compare: CompareFunction,
    /// Whether passing fragments update the depth buffer.
    pub depth_write: bool,
    /// An all-zero bias on a `Shadow` pass inherits the renderer's rasterizer shadow bias;
    /// any non-default value wins. Other phases always use their own value.
    pub depth_bias: DepthBiasState,
    /// Front and back stencil tests, operations and masks.
    pub stencil: StencilState,
    /// Value used for stencil comparisons and replacement writes.
    pub stencil_reference: u32,
    /// How fragment output combines with existing colour. None replaces enabled channels.
    pub blend: Option<BlendState>,
    /// Colour channels this pass may update, all by default.
    pub color_write: ColorWrites,
}

impl MaterialPass {
    /// Creates a back-face culled pass with depth writes enabled for opaque and shadow phases.
    pub fn new(phase: MaterialPhase, vertex: &'static str, fragment: Option<&'static str>) -> Self {
        Self {
            phase,
            instance_filter: None,
            vertex,
            vertex_slack: if matches!(vertex, "mesh_vertex" | "shadow_vertex") {
                0.0
            } else {
                f32::INFINITY
            },
            fragment,
            debug_terms: None,
            queue: 3000,
            cull: Some(Face::Back),
            depth_compare: CompareFunction::LessEqual,
            depth_write: matches!(phase, MaterialPhase::Opaque | MaterialPhase::Shadow),
            depth_bias: DepthBiasState::default(),
            stencil: StencilState::default(),
            stencil_reference: 0,
            blend: None,
            color_write: ColorWrites::ALL,
        }
    }
}

/// WGSL source and passes for a mesh material.
#[derive(Clone, Debug)]
pub struct MaterialModule {
    /// Material name used in GPU labels and validation errors.
    pub label: String,
    /// WGSL appended to the engine's shared material shader code.
    ///
    /// Colour fragments output display-referred RGB. The post chain does not apply a
    /// linear-to-sRGB conversion. If you shade in linear light, pass the resulting RGB
    /// through the shared WGSL function `linear_to_display` before returning it.
    pub source: Cow<'static, str>,
    /// Draw passes sharing this module’s shader source and textures.
    pub passes: Vec<MaterialPass>,
    /// Additional material textures at group 1, binding 6 onward. A plain
    /// [`Texture`](amper_assets::Texture) converts with `.into()` and keeps its pixels;
    /// [`ModuleTexture::with_source`](crate::ModuleTexture::with_source) lets the setup drop them
    /// after upload, and [`ModuleTexture::from_source`](crate::ModuleTexture::from_source) decodes
    /// them only for it.
    pub textures: Vec<crate::ModuleTexture>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MaterialLayout {
    Custom,
    /// Custom, plus the sky cube for `image_light.wgsl`.
    CustomSky,
    Stock,
    Terrain,
}

impl MaterialLayout {
    fn custom(self) -> bool {
        matches!(self, Self::Custom | Self::CustomSky)
    }
}

// A shader built on the stock material already has the sky through its own probes.
fn samples_sky(source: &str) -> bool {
    !source.contains("AMPER_STOCK_AO_BINDING")
        && ["image_reflection(", "image_specular("]
            .iter()
            .any(|call| source.contains(call))
}

impl MaterialModule {
    // The shader declares its stock layout with a named binding constant.
    // Appending passes or stripping comments preserves that declaration.
    fn material_layout(&self) -> MaterialLayout {
        if samples_sky(&self.source) {
            MaterialLayout::CustomSky
        } else if !self.source.contains("AMPER_STOCK_AO_BINDING") {
            MaterialLayout::Custom
        } else if self.source.contains("AMPER_TERRAIN_LAYOUT") {
            MaterialLayout::Terrain
        } else {
            MaterialLayout::Stock
        }
    }

    pub(crate) fn validate_texture_budget(&self, count: usize, limit: u32) -> Result<(), Error> {
        // Pipeline limits count every fragment-visible layout binding, even
        // when an entry point does not sample it. The frame has the diffuse atlas and decal grid.
        let layout = self.material_layout();
        let material = match layout {
            MaterialLayout::Stock => 10,
            MaterialLayout::Terrain => 8,
            MaterialLayout::Custom => 3,
            MaterialLayout::CustomSky => 4,
        };
        let scene = self
            .passes
            .iter()
            .map(|pass| pass.phase.scene_textures())
            .max()
            .unwrap_or(0);
        let required = 2 + material + scene + count;
        if required > limit as usize || (!layout.custom() && count > 14) {
            return Err(format!("{} needs {required} fragment textures (device limit {limit}, stock extensions have bindings 6 through 19)",self.label).into());
        }
        Ok(())
    }

    /// Keep graph hooks, vertex displacement bounds and any explicit two-sided override.
    pub(crate) fn graph_variant(&self, stock: &Self) -> Self {
        let mut result = self.clone();
        result.passes.retain_mut(|pass| {
            if !matches!(pass.phase, MaterialPhase::Opaque | MaterialPhase::Shadow) {
                return true;
            }
            let Some(template) = stock.passes.iter().find(|p| {
                p.phase == pass.phase
                    || (p.phase == MaterialPhase::Transparent
                        && pass.phase == MaterialPhase::Opaque)
            }) else {
                return false;
            };
            if template.cull.is_none() {
                pass.cull = None;
            }
            if pass.phase == MaterialPhase::Shadow {
                pass.fragment = template.fragment;
            } else if template.fragment.is_some_and(is_solid) {
                pass.fragment = pass
                    .fragment
                    .map(|f| solid_twin(&self.source, f).unwrap_or(f));
            } else if template.phase == MaterialPhase::Transparent {
                pass.phase = template.phase;
                pass.blend = template.blend;
                pass.depth_write = template.depth_write;
                pass.debug_terms = None;
            }
            true
        });
        result
    }

    /// Names the entry points without a `discard` in the stock opaque passes, for a program that
    /// draws only materials without an alpha cutoff. [`stock_opaque`](Self::stock_opaque) keeps
    /// the cut-out ones: a game's module draws every material of its model.
    pub(crate) fn solid(mut self) -> Self {
        for pass in &mut self.passes {
            if pass.phase == MaterialPhase::Opaque
                && let Some(solid) = pass.fragment.and_then(|f| solid_twin(&self.source, f))
            {
                pass.fragment = Some(solid);
            }
        }
        self
    }

    pub(crate) fn fallback(&self) -> Self {
        let main = self
            .passes
            .iter()
            .find(|p| matches!(p.phase, MaterialPhase::Opaque | MaterialPhase::Transparent));
        let alpha = if main.is_some_and(|p| p.phase == MaterialPhase::Transparent) {
            AlphaMode::Blend
        } else if self
            .passes
            .iter()
            .any(|p| p.fragment == Some("shadow_mask"))
        {
            AlphaMode::Mask(0.)
        } else {
            AlphaMode::Opaque
        };
        let mut stock = Program::default_module(true, alpha);
        if let Some(main) = main {
            for pass in &mut stock.passes {
                pass.cull = main.cull;
            }
        }
        stock
    }

    /// The stock single-sided opaque passes, for example to add a screen outline.
    pub fn stock_opaque() -> Self {
        Program::default_module(false, AlphaMode::Opaque)
    }

    /// Append a constant-width inverted hull to a closed, opaque material using mesh_vertex.
    /// Width is in render-target pixels. Skips the outline if the width is nonpositive
    /// or twice the width is not finite.
    /// Reserves stencil bit 7. Existing outline or opaque stencil passes take precedence. The hull respects opaque depth per MSAA sample.
    /// Supply finite display-referred RGB components. Invalid colour or a missing opaque pass
    /// leaves the module unchanged. Stock opaque materials have no outline by default.
    pub fn with_screen_outline(mut self, pixels: f32, colour: [f32; 3]) -> Self {
        amper_client_core::heap_scope!(Render);
        if !(2. * pixels).is_finite()
            || pixels <= 0.0
            || !colour.iter().all(|v| v.is_finite())
            || !self.passes.iter().any(|p| p.phase == MaterialPhase::Opaque)
            || self.passes.iter().any(|p| {
                p.phase == MaterialPhase::Outline
                    || (p.phase == MaterialPhase::Opaque && p.stencil.is_enabled())
            })
        {
            return self;
        }
        let [r, g, b] = colour;
        self.source.to_mut().push_str(&format!(
            r#"
@vertex fn amper_outline_vertex(v: Vertex) -> Fragment {{
    var out = world_vertex(v);
    let p = out.clip;
    let n = frame.view_projection * vec4(out.outline_normal, 0.0);
    // Differentiate the perspective divide, then normalize in pixel space.
    let size = frame.size_time.xy;
    let direction = (n.xy * p.w - p.xy * n.w) * size;
    let unit = direction * inverseSqrt(max(dot(direction, direction), 1e-12));
    let offset = unit * (2.0 * {pixels:?} * max(p.w, 0.0)) / size;
    out.clip = vec4(p.xy + offset, p.zw);
    return out;
}}
@fragment fn amper_outline_colour(v: Fragment) -> @location(0) vec4<f32> {{
    return vec4({r:?}, {g:?}, {b:?}, 1.0);
}}
"#
        ));
        let mut pass = MaterialPass::new(
            MaterialPhase::Outline,
            "amper_outline_vertex",
            Some("amper_outline_colour"),
        );
        pass.cull = Some(Face::Front);
        pass.depth_compare = CompareFunction::Less;
        // Per-sample coverage rejects folded hull triangles over the original mesh,
        // and protects other outlined actors regardless of submission order.
        const BIT: u32 = 0x80;
        for opaque in self
            .passes
            .iter_mut()
            .filter(|p| p.phase == MaterialPhase::Opaque)
        {
            let mark = StencilFaceState {
                pass_op: StencilOperation::Replace,
                ..StencilFaceState::IGNORE
            };
            opaque.stencil = StencilState {
                front: mark,
                back: mark,
                write_mask: BIT,
                read_mask: 0,
            };
            opaque.stencil_reference = BIT;
        }
        let outside = StencilFaceState {
            compare: CompareFunction::Equal,
            ..StencilFaceState::IGNORE
        };
        pass.stencil = StencilState {
            front: outside,
            back: outside,
            read_mask: BIT,
            write_mask: 0,
        };
        // A filtered-out instance has no stencil coverage to hide its hull.
        let opaque = self
            .passes
            .iter()
            .filter(|p| p.phase == MaterialPhase::Opaque);
        if opaque.clone().any(|p| p.instance_filter.is_none()) {
            self.passes.push(pass);
        } else {
            let mut filters = Vec::new();
            for filter in opaque.filter_map(|p| p.instance_filter) {
                if !filters.contains(&filter) {
                    filters.push(filter);
                }
            }
            self.passes
                .extend(filters.into_iter().map(|filter| MaterialPass {
                    instance_filter: Some(filter),
                    ..pass.clone()
                }));
        }
        self
    }

    pub(crate) fn cpu_bytes(&self) -> usize {
        let source = match &self.source {
            Cow::Borrowed(_) => 0,
            Cow::Owned(source) => source.capacity(),
        };
        self.label.capacity()
            + source
            + amper_client_core::vec_bytes(&self.passes)
            + amper_client_core::vec_bytes(&self.textures)
            + self
                .textures
                .iter()
                .map(|texture| texture.texture.heap_bytes())
                .sum::<usize>()
    }

    /// Assembles a game module with the engine shader ABI for offline validation.
    pub fn wgsl_source(&self, preset: Preset, texture_palette: bool) -> String {
        amper_client_core::heap_scope!(Render);
        material_wgsl_source(&self.source, preset, texture_palette)
    }
}

/// The engine's material for asset models without a game material.
pub(crate) const DEFAULT_MATERIAL_WGSL: &str = include_str!("../shaders/default_material.wgsl");
const EMISSIVE_MATERIAL_WGSL: &str = include_str!("../shaders/emissive_material.wgsl");

/// The stock fragments that can cut a surface out, each with its twin that never does. A twin
/// lets a tile-based GPU settle depth before it shades. The twins replace the first ones in the
/// opaque programs only, and share their preview-target and debug pipelines.
pub(crate) const SOLID_TWINS: [(&str, &str); 2] = [
    ("forward", "amper_opaque_forward"),
    ("emissive_forward", "amper_opaque_emissive"),
];

/// How `forward` and its solid twin start, in the stock material and in a material graph, which
/// always takes the PBR path.
pub(crate) const STOCK_ENTRIES: [(&str, &str); 2] = [
    (
        "return stock_forward(v, front);",
        "return pbr_forward(v, front);",
    ),
    (
        "return amper_solid_forward(v, front);",
        "return amper_solid_pbr(v, front, pbr_base(v));",
    ),
];

/// The step of `emissive_forward` that its solid twin leaves out besides the cut-out path.
const STOCK_SHADING: &str = "fn stock_shading(v: Fragment, paint: StockSurface) -> vec4<f32> {
    return stock_lit(v, paint, false);
}";

pub(crate) fn is_solid(fragment: &str) -> bool {
    SOLID_TWINS.iter().any(|(_, solid)| *solid == fragment)
}

/// The stock cut-out fragment and its twin that keeps or leaves out single samples.
const SOFT_TWIN: (&str, &str) = ("forward", "amper_soft_forward");

/// The fragment `solid` stands in for, or the name itself.
pub(crate) fn cut_out_twin(fragment: &'static str) -> &'static str {
    SOLID_TWINS
        .iter()
        .chain([&SOFT_TWIN])
        .find(|(_, solid)| *solid == fragment)
        .map_or(fragment, |(cut_out, _)| *cut_out)
}

/// Whether the soft cut-out entry belongs with `source`: it calls the stock paths by name.
fn has_soft_cutout(source: &str, preset: Preset, texture_palette: bool) -> bool {
    !texture_palette && preset.samples() > 1 && source.contains("fn amper_solid_forward(")
}

fn stylised_pass(state: &MaterialPass) -> bool {
    matches!(state.fragment, Some("stylised_forward" | "stylised_solid"))
}

/// The part of the stock material that the solid path leaves out.
fn cut_out_path() -> &'static str {
    let (_, path) = DEFAULT_MATERIAL_WGSL
        .split_once("// The cut-out path:")
        .expect("the stock material marks its cut-out path");
    path.split_once("// End of the cut-out path.")
        .expect("the stock material marks the end of its cut-out path")
        .0
}

/// The solid twin of `fragment`, if `source` still has the stock text between the two. What a
/// game changed in the cut-out path would be missing from the twin; what it changed anywhere
/// else is in both.
pub(crate) fn solid_twin(source: &str, fragment: &str) -> Option<&'static str> {
    let (_, solid) = SOLID_TWINS.iter().find(|(name, _)| *name == fragment)?;
    let path = cut_out_path();
    let [(stock, graph), (solid_stock, solid_graph)] = STOCK_ENTRIES;
    let intact = if fragment == "forward" {
        (source.contains(path) && source.contains(solid_stock))
            || (source.contains(&path.replace(stock, graph)) && source.contains(solid_graph))
    } else {
        // The glowing material adds a way into the cut-out path that has no twin of its own.
        source.contains(path)
            && source.contains(STOCK_SHADING)
            && source.contains(EMISSIVE_MATERIAL_WGSL)
    };
    intact.then_some(*solid)
}

/// The WGSL a D3D12 device compiles. FXC, D3D12's shader compiler, inlines the indirect light at
/// every call and takes minutes over the copies, so a D3D12 module reaches it through one shared
/// call where every other backend keeps the separate calls that render faster: see
/// `GI_SHARED_CALL` in `gi_resolve.wgsl`. Both forms give the same pixels.
pub(crate) fn d3d12_wgsl(source: Cow<'_, str>) -> Cow<'_, str> {
    const SEPARATE: &str = "const GI_SHARED_CALL = false;";
    if source.contains(SEPARATE) {
        Cow::Owned(source.replace(SEPARATE, "const GI_SHARED_CALL = true;"))
    } else {
        source
    }
}

fn material_wgsl_source(source: &str, preset: Preset, texture_palette: bool) -> String {
    let palette = if texture_palette {
        r"
@group(0) @binding(1) var joint_map: texture_2d<f32>;
fn joint(index: u32) -> mat4x4<f32> {
let base = vec2<i32>(i32(index % 256u) * 4, i32(index / 256u));
return mat4x4(textureLoad(joint_map, base, 0), textureLoad(joint_map, base + vec2(1, 0), 0),
    textureLoad(joint_map, base + vec2(2, 0), 0), textureLoad(joint_map, base + vec2(3, 0), 0));
}"
    } else {
        r"
@group(0) @binding(1) var<storage, read> joint_matrices: array<mat4x4<f32>>;
fn joint(index: u32) -> mat4x4<f32> { return joint_matrices[index]; }"
    };
    // WebGL2 has no probe updates. Compiling the unused resolve also emits
    // findLSB, which isn't available in GLSL ES 3.00.
    let gi = if texture_palette {
        "const GI_SHARED_CALL = false;\nfn gi_sample(world: vec3f, normal: vec3f) -> vec3f { return vec3f(0.); }"
    } else {
        include_str!("../shaders/gi_resolve.wgsl")
    };
    // WebGL2 uses a texture unit for the joint palette and has no local atlas.
    let local_shadow = if texture_palette {
        "fn local_visibility(i: u32, to_light: vec3<f32>) -> f32 { return 1.0; }"
    } else {
        include_str!("../shaders/local_shadow.wgsl")
    };
    // WebGL2 cannot bind a comparison texture for raw depth loads.
    let filter = if texture_palette {
        "fn soft_visibility(uv: vec2<f32>, texel: vec2<f32>, lo: vec2<f32>, hi: vec2<f32>, z: f32, scale: f32) -> f32 { return 1.0; }"
    } else {
        include_str!("../shaders/pcss.wgsl")
    };
    let sky = if samples_sky(source) {
        include_str!("../shaders/image_light.wgsl")
    } else {
        ""
    };
    let soft_cutout = if has_soft_cutout(source, preset, texture_palette) {
        include_str!("../shaders/soft_cutout.wgsl")
    } else {
        ""
    };
    // Keep the stock vertex interface for materials without graph stages.
    // Both mesh_vertex and shadow_vertex pass through world_vertex.
    let mut geometry = Cow::Borrowed(include_str!("../shaders/geometry.wgsl"));
    if source.contains("fn amper_graph_vertex(") {
        let mut fields = String::new();
        let mut values = String::new();
        for slot in 0..crate::shader_graph::MAX_VARYINGS {
            if source.contains(&format!("result.graph_v{slot} =")) {
                fields += &format!("@location({}) graph_v{slot}: vec3<f32>,\n", slot + 10);
                values += ", vec3(0.0)";
            }
        }
        geometry = Cow::Owned(
            geometry
                .replace("/* graph fields */", &fields)
                .replace("/* graph vertex */", "amper_graph_vertex(")
                .replace("/* graph values */", &values)
                .replace("/* graph end */", ")"),
        );
    }
    if source.contains("fn toon_axis(") {
        geometry = Cow::Owned(crate::stylised::geometry(&geometry));
    }
    format!(
        "const MEDIUM: bool = {};\nconst MATERIAL_LOBES: bool = {};\n{}\n{geometry}\n{}\n{}\n{}\n{palette}\n{filter}\n{sky}\n{source}\n{soft_cutout}",
        preset.reduced(),
        !texture_palette && !matches!(preset, Preset::Mobile),
        include_str!("../shaders/frame.wgsl"),
        gi,
        local_shadow,
        include_str!("../shaders/shadow_visibility.wgsl"),
    )
}

// The hook is interpolated as WGSL. More complex expressions may introduce
// declarations that must remain private to the separate debug module.
fn plain_debug_hook(hook: &str) -> bool {
    let mut bytes = hook.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'_'))
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// A material's debug view module and its fragment entry: the `debug_terms` hook's terms, or the
/// unsupported color when the pass has no hook.
pub(crate) fn debug_material_wgsl_source(
    source: &str,
    preset: Preset,
    texture_palette: bool,
    hook: Option<&str>,
) -> (String, &'static str) {
    let mut source = material_wgsl_source(source, preset, texture_palette);
    source.push('\n');
    source.push_str(include_str!("../shaders/debug_material.wgsl"));
    let Some(hook) = hook else {
        return (source, "amper_debug_unsupported");
    };
    if hook == "stock_debug_terms" {
        source.push_str(include_str!("../shaders/debug_default_material.wgsl"));
    }
    use std::fmt::Write;
    write!(
        source,
        "\n@fragment fn amper_debug_terms(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {{ let color = debug_color({hook}(v, front)); return select(color, vec4(v.capture_class.rgb, 1.0), frame.point_meta.y == 13u); }}",
    )
    .expect("writing to a string");
    (source, "amper_debug_terms")
}

#[derive(Clone)]
pub(crate) struct GeometryFormat {
    pub preset: Preset,
    /// Samples per pixel of the scene targets.
    pub samples: u32,
    pub depth: TextureFormat,
    pub shadow: TextureFormat,
    /// Default rasterizer bias for shadow casters; game materials may override it per pass.
    pub shadow_bias: DepthBiasState,
    pub texture_palette: bool,
    /// Cut-out edges cover single samples of a pixel.
    pub soft_cutouts: bool,
    pub depth_normals: bool,
    pub capture_mask: bool,
    pub capture_vfx: bool,
}

#[derive(Clone)]
pub(crate) struct Layouts {
    pub frame: BindGroupLayout,
    pub samples: BindGroupLayout,
    pub transparent_samples: BindGroupLayout,
}

impl Layouts {
    /// Creates geometry binding layouts with skin palettes supplied by texture or buffer.
    pub fn new(device: &Device, texture_palette: bool) -> Self {
        let palette = if texture_palette {
            BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: false },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            }
        } else {
            BindingType::Buffer {
                ty: BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            }
        };
        let frame = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("frame layout"),
            entries: &[
                uniform(0, ShaderStages::VERTEX_FRAGMENT),
                entry(1, ShaderStages::VERTEX, palette),
                uniform(2, ShaderStages::VERTEX_FRAGMENT),
                texture(3, TextureSampleType::Float { filterable: true }),
                BindGroupLayoutEntry {
                    visibility: ShaderStages::VERTEX_FRAGMENT,
                    ..texture(4, TextureSampleType::Float { filterable: false })
                },
            ],
        });
        let samples_entries = [
            texture(3, TextureSampleType::Depth),
            texture(0, TextureSampleType::Depth),
            entry(
                1,
                ShaderStages::FRAGMENT,
                BindingType::Sampler(SamplerBindingType::Comparison),
            ),
            texture(2, TextureSampleType::Float { filterable: false }),
        ];
        let make_samples = |entries| {
            device.create_bind_group_layout(&BindGroupLayoutDescriptor {
                label: Some("scene sampling layout"),
                entries,
            })
        };
        let first = usize::from(texture_palette);
        let samples = make_samples(&samples_entries[first..3]);
        let transparent_samples = make_samples(&samples_entries[first..]);
        Self {
            frame,
            samples,
            transparent_samples,
        }
    }
}

pub(crate) fn entry(
    binding: u32,
    visibility: ShaderStages,
    ty: BindingType,
) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty,
        count: None,
    }
}

pub(crate) fn uniform(binding: u32, visibility: ShaderStages) -> BindGroupLayoutEntry {
    entry(
        binding,
        visibility,
        BindingType::Buffer {
            ty: BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
    )
}

pub(crate) fn texture(binding: u32, sample_type: TextureSampleType) -> BindGroupLayoutEntry {
    entry(
        binding,
        ShaderStages::FRAGMENT,
        BindingType::Texture {
            sample_type,
            view_dimension: TextureViewDimension::D2,
            multisampled: false,
        },
    )
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct Instance {
    root: [[f32; 4]; 3],
    palette: u32,
    pub(crate) payload: InstancePayload,
    pub(crate) capture_class: [u8; 4],
    pub(crate) sh: [u32; 6],
    pub(crate) lightmapped: u32,
}

impl Instance {
    pub(crate) fn motion_transform(&self) -> (Mat4, u32) {
        let [x, y, z] = self.root;
        (
            Mat4::from_cols_array_2d(&[x, y, z, [0., 0., 0., 1.]]).transpose(),
            self.palette,
        )
    }
    /// Packs the affine transform, optional skin palette offset, shader payload and capture RGB
    /// into a GPU instance.
    pub fn new(root: Mat4, palette: Option<usize>, payload: InstancePayload, rgb: [u8; 3]) -> Self {
        let [x, y, z, _] = root.transpose().to_cols_array_2d();
        Self {
            root: [x, y, z],
            palette: palette.map_or(u32::MAX, |base| base as u32),
            payload,
            sh: [0; 6],
            lightmapped: 0,
            capture_class: [rgb[0], rgb[1], rgb[2], 255],
        }
    }

    /// Where the instance stands, or `None` if joints place its vertices.
    pub(crate) fn rigid_root(&self) -> Option<&[[f32; 4]; 3]> {
        (self.palette == u32::MAX).then_some(&self.root)
    }

    pub(crate) fn transform(&self) -> Mat4 {
        Mat4::from_cols(
            self.root[0].into(),
            self.root[1].into(),
            self.root[2].into(),
            glam::Vec4::W,
        )
        .transpose()
    }

    const LAYOUT: VertexBufferLayout<'static> = VertexBufferLayout {
        array_stride: size_of::<Self>() as u64,
        step_mode: VertexStepMode::Instance,
        attributes: &vertex_attr_array![
            6 => Float32x4, 7 => Float32x4, 8 => Float32x4, 9 => Uint32,
            10 => Float32x4, 11 => Float32x4, 13 => Unorm8x4,14 => Uint32x4,15 => Uint32x3
        ],
    };
}

const VERTEX: VertexBufferLayout<'_> = VertexBufferLayout {
    array_stride: size_of::<Vertex>() as u64,
    step_mode: VertexStepMode::Vertex,
    attributes: &vertex_attr_array![
        0 => Float32x3, 1 => Snorm16x2, 2 => Sint16x2, 3 => Unorm16x2,
        4 => Uint8x4, 5 => Unorm8x4
    ],
};

const OUTLINE: VertexBufferLayout<'_> = VertexBufferLayout {
    array_stride: size_of::<[i16; 4]>() as u64,
    step_mode: VertexStepMode::Vertex,
    attributes: &vertex_attr_array![12 => Snorm16x4],
};

pub(crate) struct Pipeline {
    pub state: MaterialPass,
    pub gpu: LazyPipeline,
    variants: Option<SharedMaterialVariants>,
    front_face: FrontFace,
    /// None on the pipeline of mirrored draws itself.
    mirror: Option<SharedMirror>,
}

#[cfg(target_arch = "wasm32")]
type SharedMirror = std::rc::Rc<Mirror>;
#[cfg(not(target_arch = "wasm32"))]
type SharedMirror = Arc<Mirror>;

/// The pass for draws whose transform turns the winding around, made when the first one appears.
struct Mirror {
    build: PipelineBuild,
    pipeline: OnceLock<Pipeline>,
}

impl Mirror {
    fn shared(build: PipelineBuild) -> SharedMirror {
        SharedMirror::new(Self {
            build,
            pipeline: OnceLock::new(),
        })
    }
}

/// A material pipeline, created at once or on first use. Clones share one pipeline.
///
/// A [`ProgramCache`] that defers leaves pipeline creation to the first draw or an
/// explicit preparation step.
#[derive(Clone)]
pub(crate) struct LazyPipeline(SharedLazyPipeline);

#[cfg(target_arch = "wasm32")]
type SharedLazyPipeline = std::rc::Rc<LazyPipelineState>;
#[cfg(not(target_arch = "wasm32"))]
type SharedLazyPipeline = Arc<LazyPipelineState>;

struct LazyPipelineState {
    pipeline: OnceLock<RenderPipeline>,
    failed: OnceLock<()>,
    build: std::sync::Mutex<Option<PipelineBuild>>,
    compile: std::sync::Mutex<Compile>,
    /// When a frame first asked for this pipeline while it compiled, and last.
    asked: std::sync::Mutex<Option<(Instant, Instant)>>,
}

/// How often frames ask WebGL2 for a pipeline that is still compiling. Asking repeats part of
/// its setup.
pub(crate) const ASK_AGAIN: std::time::Duration = std::time::Duration::from_millis(50);

#[derive(Clone)]
struct PipelineBuild {
    device: Device,
    collector: crate::pipeline_stats::PipelineCollector,
    cache: Option<PipelineCache>,
    label: String,
    shader: LazyShader,
    layout: PipelineLayout,
    format: GeometryFormat,
    state: MaterialPass,
    front_face: FrontFace,
    /// Report a rejected pipeline through [`LazyPipeline::failed`], not the device's handler.
    checked: bool,
}

/// Creates a pipeline. With `checked`, a rejected one is reported once and returned as `Err`,
/// so the caller can skip its draw. The device must resolve error scopes at once, which every
/// backend except browser WebGPU does.
fn create_checked(
    device: &Device,
    checked: bool,
    label: &str,
    create: impl FnOnce() -> RenderPipeline,
) -> Result<RenderPipeline, RenderPipeline> {
    use std::task::{Context, Poll, Waker};
    if !checked {
        return Ok(create());
    }
    let (pipeline, mut check) = checked_creation(device, create);
    match check.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(Some(error)) => {
            log::warn!("{label}: {error}, using stock material");
            Err(pipeline)
        }
        _ => Ok(pipeline),
    }
}

/// Creates a pipeline or shader for the slot that is being filled, and keeps the device's error in
/// `refused`. `failed` is set before the slot shows it, so another thread that finds it there
/// never takes a refused one for a good one.
#[cfg(not(target_arch = "wasm32"))]
fn create_noting<T>(
    device: &Device,
    failed: &OnceLock<()>,
    refused: &mut Option<wgpu::Error>,
    create: impl FnOnce() -> T,
) -> T {
    use std::task::{Context, Poll, Waker};
    let (created, mut check) = checked_creation(device, create);
    // Native devices answer at once.
    if let Poll::Ready(Some(error)) = check.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        let _ = failed.set(());
        *refused = Some(error);
    }
    created
}

impl PipelineBuild {
    fn rejected(&self, error: &str) {
        if self.checked {
            log::warn!("{}: {error}, using stock material", self.label);
        } else {
            crate::compile::reject(format!("{}: {error}", self.label));
        }
    }

    fn create(&self) -> RenderPipeline {
        material_pipeline(
            crate::pipeline_stats::PipelineCtx::with_cache(
                &self.device,
                &self.collector,
                self.cache.as_ref(),
            ),
            &self.label,
            self.shader.get(),
            &self.layout,
            &self.format,
            &self.state,
            self.front_face,
            false,
        )
    }
}

impl LazyPipeline {
    /// Starts the pipeline, or takes it if the driver has finished. True once it is ready.
    /// Where the driver cannot compile in the background this creates it at once.
    pub fn poll(&self) -> bool {
        use std::task::{Context, Poll, Waker};
        let mut slot = self
            .0
            .build
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(build) = slot.as_ref() else {
            return true;
        };
        if self.0.failed.get().is_some() {
            return true;
        }
        if Compile::supported(&build.device) {
            let mut compile = self
                .0
                .compile
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match compile.poll(|| build.create()) {
                None => return false,
                Some(Ok(pipeline)) => {
                    let _ = self.0.pipeline.set(pipeline);
                    *slot = None;
                }
                Some(Err(error)) => {
                    build.rejected(&error);
                    let _ = self.0.failed.set(());
                }
            }
            return true;
        }
        // The scopes also swallow the failure that means "still compiling".
        let ((pipeline, mut check), compiling) = crate::pipeline_stats::without_waiting(|| {
            checked_creation(&build.device, || build.create())
        });
        if compiling {
            return false;
        }
        if let Poll::Ready(Some(error)) =
            check.as_mut().poll(&mut Context::from_waker(Waker::noop()))
        {
            build.rejected(&error.to_string());
            let _ = self.0.failed.set(());
        }
        let _ = self.0.pipeline.set(pipeline);
        *slot = None;
        true
    }

    fn ready(pipeline: RenderPipeline) -> Self {
        Self(SharedLazyPipeline::new(LazyPipelineState {
            pipeline: OnceLock::from(pipeline),
            failed: OnceLock::new(),
            build: std::sync::Mutex::new(None),
            compile: Default::default(),
            asked: Default::default(),
        }))
    }

    fn deferred(build: PipelineBuild) -> Self {
        Self(SharedLazyPipeline::new(LazyPipelineState {
            pipeline: OnceLock::new(),
            failed: OnceLock::new(),
            build: std::sync::Mutex::new(Some(build)),
            compile: Default::default(),
            asked: Default::default(),
        }))
    }

    /// Whether the GPU pipeline has already been created, without triggering a deferred build.
    pub fn is_ready(&self) -> bool {
        self.0.pipeline.get().is_some()
    }

    /// The shader a pipeline that is not built yet waits for, if that is not made yet either.
    #[cfg(not(target_arch = "wasm32"))]
    fn missing_shader(&self) -> Option<LazyShader> {
        self.0
            .build
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|build| build.shader.clone())
            .filter(|shader| !shader.is_ready())
    }

    /// Whether the device rejected this pipeline. Such a pipeline must not be drawn.
    pub fn failed(&self) -> bool {
        self.0.failed.get().is_some()
    }

    /// Whether a frame can draw with this pipeline. In browsers a missing one compiles while
    /// frames go on, and the frame leaves its draws out. Elsewhere the first draw waits for it.
    pub fn drawable(&self) -> bool {
        if !cfg!(target_arch = "wasm32") {
            return true;
        }
        if self.is_ready() {
            return !self.failed();
        }
        let aside = self
            .0
            .build
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|build| Compile::supported(&build.device));
        if aside {
            return self.poll() && !self.failed();
        }
        let now = Instant::now();
        let first = {
            let mut asked = self
                .0
                .asked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((first, last)) = *asked
                && now - last < ASK_AGAIN
            {
                return now - first > COMPILING_LIMIT;
            }
            let first = asked.map_or(now, |(first, _)| first);
            *asked = Some((first, now));
            first
        };
        if self.poll() {
            return !self.failed();
        }
        // A driver may never report that it has finished. The draw waits for it then.
        now - first > COMPILING_LIMIT
    }

    /// The pipeline, created now if this is its first use.
    pub fn get(&self) -> &RenderPipeline {
        self.0.pipeline.get_or_init(|| {
            let build = self.take_build();
            create_checked(&build.device, build.checked, &build.label, || {
                build.create()
            })
            .unwrap_or_else(|rejected| {
                let _ = self.0.failed.set(());
                rejected
            })
        })
    }

    /// Creates the pipeline unless it is there, and returns the error if the device refuses it.
    #[cfg(not(target_arch = "wasm32"))]
    fn get_noting(&self) -> Option<wgpu::Error> {
        let mut refused = None;
        self.0.pipeline.get_or_init(|| {
            let build = self.take_build();
            create_noting(&build.device, &self.0.failed, &mut refused, || {
                build.create()
            })
        });
        refused
    }

    fn take_build(&self) -> PipelineBuild {
        self.0
            .build
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("a deferred pipeline keeps its build until created")
    }
}

impl PartialEq for LazyPipeline {
    fn eq(&self, other: &Self) -> bool {
        SharedLazyPipeline::ptr_eq(&self.0, &other.0)
    }
}

#[cfg(target_arch = "wasm32")]
type SharedMaterialVariants = std::rc::Rc<MaterialVariants>;
#[cfg(not(target_arch = "wasm32"))]
type SharedMaterialVariants = Arc<MaterialVariants>;

/// A material's shader, made at once or when its first pipeline is. Clones share one module.
#[derive(Clone)]
struct LazyShader(Arc<ShaderSlot>);

struct ShaderSlot {
    module: OnceLock<ShaderModule>,
    build: Option<ShaderBuild>,
    /// The device refused the module. Set before `module`, so whoever finds a module there
    /// knows whether it is a good one.
    #[cfg(not(target_arch = "wasm32"))]
    refused: OnceLock<()>,
}

struct ShaderBuild {
    device: Device,
    collector: crate::pipeline_stats::PipelineCollector,
    label: String,
    source: Arc<Cow<'static, str>>,
    preset: Preset,
    texture_palette: bool,
}

#[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
impl LazyShader {
    fn ready(module: ShaderModule) -> Self {
        Self::new(OnceLock::from(module), None)
    }

    fn deferred(build: ShaderBuild) -> Self {
        Self::new(OnceLock::new(), Some(build))
    }

    fn new(module: OnceLock<ShaderModule>, build: Option<ShaderBuild>) -> Self {
        Self(Arc::new(ShaderSlot {
            module,
            build,
            #[cfg(not(target_arch = "wasm32"))]
            refused: OnceLock::new(),
        }))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_ready(&self) -> bool {
        self.0.module.get().is_some()
    }

    fn get(&self) -> &ShaderModule {
        self.0.module.get_or_init(|| self.build().create())
    }

    /// Makes the module unless it is there, and returns the error if the device refuses it.
    #[cfg(not(target_arch = "wasm32"))]
    fn get_noting(&self) -> Option<wgpu::Error> {
        let mut refused = None;
        self.0.module.get_or_init(|| {
            let build = self.build();
            create_noting(&build.device, &self.0.refused, &mut refused, || {
                build.create()
            })
        });
        refused
    }

    fn build(&self) -> &ShaderBuild {
        let build = self.0.build.as_ref();
        build.expect("a deferred shader keeps its source")
    }
}

impl ShaderBuild {
    fn create(&self) -> ShaderModule {
        let source = self
            .collector
            .assemble(|| material_wgsl_source(&self.source, self.preset, self.texture_palette));
        self.collector.create_shader_module(
            &self.device,
            ShaderModuleDescriptor {
                label: Some(&self.label),
                source: ShaderSource::Wgsl(Cow::Owned(source)),
            },
        )
    }
}

#[derive(Clone)]
struct MaterialShader {
    module: LazyShader,
    // Eager validation needs both entry points. Another pass sharing this
    // source may request a different hook, which still gets its own module.
    debug: Option<DebugEntry>,
}

#[derive(Clone, Copy)]
struct DebugEntry {
    hook: Option<&'static str>,
    fragment: &'static str,
}

struct MaterialVariants {
    shader: MaterialShader,
    source: Arc<Cow<'static, str>>,
    layout: PipelineLayout,
    /// Built on first use, so a rejected variant leaves `None` here and sets `failed`.
    checked: bool,
    /// The debug or diffusion variant was left to its first use, which then checks it.
    on_use: OnceLock<()>,
    failed: OnceLock<()>,
    /// Variants the browser has not answered for yet.
    checks: std::sync::Mutex<Vec<std::pin::Pin<Box<ShaderCheck>>>>,
    target: OnceLock<Option<RenderPipeline>>,
    diffusion: OnceLock<Option<RenderPipeline>>,
    /// The browser's work on `diffusion`.
    compile: std::sync::Mutex<Compile>,
    debug: OnceLock<Option<RenderPipeline>>,
    /// The same for mirrored draws, made when the first one appears.
    mirrored: OnceLock<SharedMaterialVariants>,
}

impl MaterialVariants {
    /// The same shader with none of its variants built.
    fn unbuilt(&self) -> Self {
        Self {
            shader: self.shader.clone(),
            source: Arc::clone(&self.source),
            layout: self.layout.clone(),
            checked: self.checked,
            on_use: OnceLock::new(),
            failed: OnceLock::new(),
            checks: Default::default(),
            target: OnceLock::new(),
            diffusion: OnceLock::new(),
            compile: Default::default(),
            debug: OnceLock::new(),
            mirrored: OnceLock::new(),
        }
    }

    /// The variants of mirrored draws, which the solid and the cut-out twin share like these.
    fn mirrored(&self) -> &SharedMaterialVariants {
        self.mirrored.get_or_init(|| {
            let variants = self.unbuilt();
            let _ = variants.on_use.set(());
            SharedMaterialVariants::new(variants)
        })
    }

    fn create(
        &self,
        device: &Device,
        label: &str,
        create: impl FnOnce() -> RenderPipeline,
    ) -> Option<RenderPipeline> {
        if device.adapter_info().backend == Backend::BrowserWebGpu {
            let (pipeline, check) = checked_creation(device, create);
            self.checks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(check);
            return Some(pipeline);
        }
        let on_use = self.on_use.get().is_some();
        create_checked(device, self.checked || on_use, label, create)
            .map_err(|_| {
                // The material was accepted without this variant. Another one that shares it and
                // is checked later must be accepted too.
                if !on_use {
                    let _ = self.failed.set(());
                }
            })
            .ok()
    }

    /// The pipeline for diffuse lighting, created on first use. None if it was rejected, and in
    /// a frame that comes before the browser has finished compiling it.
    fn diffusion(
        &self,
        device: &Device,
        create: impl FnOnce() -> RenderPipeline,
    ) -> Option<&RenderPipeline> {
        let (slot, label) = (&self.diffusion, "diffuse lighting");
        if let Some(pipeline) = slot.get() {
            return pipeline.as_ref();
        }
        if !Compile::supported(device) {
            return slot
                .get_or_init(|| self.create(device, label, create))
                .as_ref();
        }
        let result = self
            .compile
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .poll(create)?;
        slot.get_or_init(|| {
            result
                .map_err(|error| {
                    log::warn!("{label}: {error}, using stock material");
                    let _ = self.failed.set(());
                })
                .ok()
        })
        .as_ref()
    }

    /// Takes the browser's answers.
    fn take_checks(&self) {
        use std::task::{Context, Poll, Waker};
        let mut checks = self
            .checks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        checks.retain_mut(|check| {
            match check.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
                Poll::Pending => true,
                Poll::Ready(None) => false,
                Poll::Ready(Some(error)) => {
                    log::warn!("material variant: {error}, using stock material");
                    let _ = self.failed.set(());
                    false
                }
            }
        });
    }
}

impl Pipeline {
    /// The entry later passes with the shared state `state` reuse. An opaque pass with a
    /// fragment stage also carries what its target and debug variants are built from.
    fn shared(
        state: MaterialPass,
        gpu: LazyPipeline,
        shader: &MaterialShader,
        source: &Arc<Cow<'static, str>>,
        layout: PipelineLayout,
        build: PipelineBuild,
    ) -> Self {
        let checked = build.checked;
        let variants =
            (state.phase == MaterialPhase::Opaque && state.fragment.is_some()).then(|| {
                SharedMaterialVariants::new(MaterialVariants {
                    shader: shader.clone(),
                    source: Arc::clone(source),
                    layout,
                    checked,
                    on_use: OnceLock::new(),
                    failed: OnceLock::new(),
                    checks: Default::default(),
                    target: OnceLock::new(),
                    diffusion: OnceLock::new(),
                    compile: Default::default(),
                    debug: OnceLock::new(),
                    mirrored: OnceLock::new(),
                })
            });
        Self {
            state,
            gpu,
            variants,
            front_face: build.front_face,
            mirror: Some(Mirror::shared(build)),
        }
    }

    /// The pass to draw with, which is another one for draws whose transform turns the winding
    /// around, so that they show and light their outside like any other. Only its GPU pipelines
    /// count: draws of several passes share it, and each keeps its own stencil reference and
    /// filter.
    pub fn facing(&self, mirrored: bool) -> &Self {
        let Some(mirror) = self.mirror.as_ref().filter(|_| mirrored) else {
            return self;
        };
        mirror.pipeline.get_or_init(|| {
            let mut build = mirror.build.clone();
            build.front_face = FrontFace::Cw;
            Self {
                state: self.state.clone(),
                gpu: LazyPipeline::deferred(build),
                variants: self.variants.as_ref().map(|v| v.mirrored().clone()),
                front_face: FrontFace::Cw,
                mirror: None,
            }
        })
    }

    /// Whether the device rejected the pipeline, or the one mirrored draws asked for.
    fn rejected(&self) -> bool {
        let failed = |pipeline: &Self| {
            pipeline.gpu.failed()
                || pipeline.variants.as_ref().is_some_and(|variants| {
                    variants.take_checks();
                    variants.failed.get().is_some()
                })
        };
        failed(self)
            || self
                .mirror
                .as_ref()
                .and_then(|m| m.pipeline.get())
                .is_some_and(failed)
    }

    /// Takes the off-screen, scatter and debug variants of the solid or cut-out twin, if one of
    /// the `built` pipelines is that. Both programs draw them with the same fragments.
    fn share_variants(&mut self, built: &[Self]) {
        let named = |state: &MaterialPass| MaterialPass {
            fragment: state.fragment.map(cut_out_twin),
            ..state.clone()
        };
        let state = named(&self.state);
        if self.variants.is_some()
            && let Some(twin) = built.iter().find(|pipeline| {
                pipeline.state.fragment != self.state.fragment && named(&pipeline.state) == state
            })
        {
            self.variants = twin.variants.clone();
        }
    }

    /// Creates or reuses an off-screen variant, returning none for blended passes or missing
    /// variants.
    pub fn target(
        &self,
        device: &Device,
        format: &GeometryFormat,
        collector: &crate::pipeline_stats::PipelineCollector,
        cache: Option<&wgpu::PipelineCache>,
    ) -> Option<&RenderPipeline> {
        let variants = self
            .variants
            .as_ref()
            .filter(|_| self.state.blend.is_none())?;
        let ctx = crate::pipeline_stats::PipelineCtx::with_cache(device, collector, cache);
        let create = || self.create_target(variants, ctx, format);
        variants
            .target
            .get_or_init(|| variants.create(device, "target material", create))
            .as_ref()
    }

    fn create_target(
        &self,
        variants: &MaterialVariants,
        ctx: crate::pipeline_stats::PipelineCtx<'_>,
        format: &GeometryFormat,
    ) -> RenderPipeline {
        // Shared with the solid twin: a small picture is not worth a pipeline of its own.
        let mut state = self.state.clone();
        state.fragment = state.fragment.map(cut_out_twin);
        // A game may draw a portrait once and keep the picture, so this one is waited for.
        material_pipeline(
            ctx,
            "target material",
            variants.shader.module.get(),
            &variants.layout,
            format,
            &state,
            self.front_face,
            true,
        )
    }

    /// The entry point of this pass's diffuse scattering variant, if its shader has one.
    fn diffusion_fragment(&self) -> Option<&'static str> {
        let source = &self.variants.as_ref()?.source;
        match self.state.fragment? {
            "forward" | "amper_opaque_forward" | "amper_soft_forward"
                if source.contains("fn stock_diffusion(") =>
            {
                Some("stock_diffusion")
            }
            "studio_forward" if source.contains("fn studio_diffusion(") => Some("studio_diffusion"),
            _ => None,
        }
    }

    /// Lazily prepares a diffuse scattering pass for compatible forward shaders, otherwise
    /// yielding none.
    pub fn diffusion(
        &self,
        ctx: crate::pipeline_stats::PipelineCtx<'_>,
        format: &GeometryFormat,
    ) -> Option<&RenderPipeline> {
        let variants = self.variants.as_ref()?;
        let fragment = self.diffusion_fragment()?;
        let create = || self.create_diffusion(variants, fragment, ctx, format);
        variants.diffusion(ctx.device, create)
    }

    fn create_diffusion(
        &self,
        variants: &MaterialVariants,
        fragment: &'static str,
        ctx: crate::pipeline_stats::PipelineCtx<'_>,
        format: &GeometryFormat,
    ) -> RenderPipeline {
        let mut state = self.state.clone();
        state.fragment = Some(fragment);
        material_pipeline(
            ctx,
            "diffuse lighting",
            variants.shader.module.get(),
            &variants.layout,
            format,
            &state,
            self.front_face,
            false,
        )
    }

    /// Selects the diagnostic variant on demand, falling back to the main pipeline when variants
    /// are absent.
    pub fn debug(
        &self,
        ctx: crate::pipeline_stats::PipelineCtx<'_>,
        format: &GeometryFormat,
    ) -> &RenderPipeline {
        let Some(variants) = &self.variants else {
            return self.gpu.get();
        };
        let debug = variants.debug.get_or_init(|| {
            variants.create(ctx.device, "debug material", || {
                self.create_debug(variants, ctx, format)
            })
        });
        debug.as_ref().unwrap_or_else(|| self.gpu.get())
    }

    fn create_debug(
        &self,
        variants: &MaterialVariants,
        ctx: crate::pipeline_stats::PipelineCtx<'_>,
        format: &GeometryFormat,
    ) -> RenderPipeline {
        let mut state = self.state.clone();
        let separate;
        let shader = if let Some(entry) = variants.shader.debug
            && entry.hook == state.debug_terms
        {
            state.fragment = Some(entry.fragment);
            variants.shader.module.get()
        } else {
            let (source, fragment) = ctx.collector.assemble(|| {
                debug_material_wgsl_source(
                    &variants.source,
                    format.preset,
                    format.texture_palette,
                    state.debug_terms,
                )
            });
            state.fragment = Some(fragment);
            separate = ctx.create_shader_module(ShaderModuleDescriptor {
                label: Some("debug material"),
                source: ShaderSource::Wgsl(Cow::Owned(source)),
            });
            &separate
        };
        material_pipeline(
            ctx,
            "debug material",
            shader,
            &variants.layout,
            format,
            &state,
            self.front_face,
            false,
        )
    }
}

pub(crate) struct Program {
    /// The module's WGSL, which tells [`prepare_programs`] what its pipelines share.
    #[cfg(not(target_arch = "wasm32"))]
    source: Arc<Cow<'static, str>>,
    pub emissive: bool,
    /// Base of a family ordered by alpha mode and sidedness.
    pub variants: bool,
    material_layout: MaterialLayout,
    pub layout: BindGroupLayout,
    pub pipelines: Vec<Pipeline>,
    pub has_transparent: bool,
    needs_outline_normals: bool,
    /// The widest culling slack among the passes drawn for the main view, then among the
    /// shadow passes. Negative infinity where the program has no such pass.
    pub reach: [f32; 2],
    pub can_occlude: bool,
    /// Whether the opaque passes keep the nearest surface whole, colour and depth, and place it
    /// where its bounds are, so that a sky drawn after them ends on the same picture as one drawn
    /// before.
    pub hides_sky: bool,
    /// A custom vertex entry point may read `instance_index`.
    pub reads_instance_index: bool,
    /// A shader graph places the vertices, also those of the stock entry points.
    graph_vertex: bool,
    /// The module names the scene depth or its bind group.
    pub reads_scene_depth: bool,
    extra: Vec<TextureView>,
}

impl Program {
    /// Whether the depth a shadow pass draws depends on nothing but the mesh, the place of the
    /// instance and the light's view. A fragment stage reads the material, and other vertex
    /// stages can read the time or the game's uniforms.
    pub(crate) fn casts_plainly(&self, pass: &MaterialPass) -> bool {
        !self.graph_vertex && pass.vertex == "shadow_vertex" && pass.fragment.is_none()
    }
}

/// A slack that is negative or not a number is read as unbounded.
pub(crate) fn cull_slack(slack: f32) -> f32 {
    if slack >= 0.0 { slack } else { f32::INFINITY }
}

impl Program {
    pub(crate) fn draws_opaque(&self) -> bool {
        (self.pipelines.iter()).any(|pipeline| pipeline.state.phase == MaterialPhase::Opaque)
    }

    /// Extra texture views bound from group 1, binding 6 onward. The tests that read it need lavapipe.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn extra(&self) -> &[TextureView] {
        &self.extra
    }
}

/// Uploaded views by the address of their shared texture.
pub(crate) type SharedTextures = BTreeMap<usize, (Weak<amper_assets::Texture>, TextureView)>;

type MaterialLayouts = BTreeMap<(usize, MaterialLayout), BindGroupLayout>;

/// One graph can build several programs. Report the first rejection for each
/// material label, including failures received after the initial upload.
#[derive(Default)]
pub(crate) struct MaterialErrors(std::collections::BTreeSet<String>);

impl MaterialErrors {
    /// Logs the first shader or pipeline rejection for this material label.
    pub fn report(&mut self, label: &str, message: impl std::fmt::Display) {
        if self.0.insert(label.to_owned()) {
            log::error!("{message}");
        }
    }
}

#[derive(Default)]
pub(crate) struct ProgramCache {
    pub errors: MaterialErrors,
    #[cfg(test)]
    warnings: Vec<String>,
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    parallel_groups: usize,
    pub pending: Vec<PendingProgram>,
    /// Leave each new material pipeline to its first draw (see [`LazyPipeline`]).
    pub defer: bool,
    /// Check a game material's shader at once, but leave each of its pipelines to the first
    /// draw. A program whose pipeline is then rejected takes its entry in `fallbacks`.
    pub check_on_use: bool,
    /// Leave a material's shader to its first pipeline too, so nothing is checked before then.
    pub shaders_on_use: bool,
    pub fallbacks: Vec<(usize, Program, String)>,
    pub batched: bool,
    shaders: MaterialShaders,
    plain_shaders: MaterialShaders,
    layouts: Arc<std::sync::Mutex<MaterialLayouts>>,
    textures: SharedTextures,
}

#[cfg(target_arch = "wasm32")]
type ShaderCheck = dyn Future<Output = Option<wgpu::Error>>;
#[cfg(not(target_arch = "wasm32"))]
type ShaderCheck = dyn Future<Output = Option<wgpu::Error>> + Send;

pub(crate) struct PendingProgram {
    pub label: String,
    pub index: usize,
    pub program: Program,
    /// Checked by itself, because a preset can draw none of the material's passes.
    shader: Option<LazyShader>,
    needs_variants: bool,
    // Only polled through `&mut`; the mutex keeps the renderer `Sync` without locking.
    pub check: std::sync::Mutex<std::pin::Pin<Box<ShaderCheck>>>,
}

type MaterialShaders = BTreeMap<Cow<'static, str>, CompiledMaterial>;

// An appended debug fragment must never satisfy a game's entry point lookup.
fn needs_plain_shader(states: &[MaterialPass]) -> bool {
    states
        .iter()
        .filter_map(|pass| pass.fragment)
        .any(|name| name.starts_with("amper_debug_"))
}

struct CompiledMaterial {
    source: Arc<Cow<'static, str>>,
    shader: MaterialShader,
    passes: BTreeMap<usize, Vec<Pipeline>>,
}

impl ProgramCache {
    /// Takes views that were uploaded before this cache existed.
    pub fn take_ahead(&mut self, textures: SharedTextures) {
        if self.textures.is_empty() {
            self.textures = textures;
        } else {
            self.textures.extend(textures);
        }
    }

    /// Whether the views hold `texture`, so binding it uploads nothing.
    pub fn holds(&self, texture: &Arc<amper_assets::Texture>) -> bool {
        self.textures.contains_key(&(Arc::as_ptr(texture) as usize))
    }

    /// Uploads `texture` for a later cache, unless this one has it. The caller keeps it alive.
    pub fn upload_ahead(
        &mut self,
        uploads: &AssetUploads<'_>,
        texture: &Arc<amper_assets::Texture>,
    ) -> Result<(), Error> {
        let key = Arc::as_ptr(texture) as usize;
        if let std::collections::btree_map::Entry::Vacant(entry) = self.textures.entry(key) {
            let view = upload_texture(uploads, texture)?.view;
            entry.insert((Arc::downgrade(texture), view));
        }
        Ok(())
    }

    /// Hands the uploaded views to a later cache.
    pub fn into_textures(self) -> SharedTextures {
        self.textures
    }

    /// Reuses texture views by shared asset identity and uploads missing entries.
    /// # Errors
    /// Propagates texture upload failures, including invalid mip data.
    pub fn shared_textures(
        &mut self,
        uploads: &AssetUploads<'_>,
        textures: &[Arc<amper_assets::Texture>],
    ) -> Result<Vec<TextureView>, Error> {
        textures
            .iter()
            .map(|texture| {
                let key = Arc::as_ptr(texture) as usize;
                if let Some((_, view)) = self.textures.get(&key) {
                    return Ok(view.clone());
                }
                let view = upload_texture(uploads, texture)?.view;
                if Arc::strong_count(texture) > 1 {
                    // A weak owner keeps the address unique without keeping the CPU pixels.
                    self.textures
                        .insert(key, (Arc::downgrade(texture), view.clone()));
                }
                Ok(view)
            })
            .collect()
    }

    /// Reuses a view an earlier renderer on the same device uploaded for `source`.
    ///
    /// The stored `Weak` keeps the source address reserved, so a later lookup cannot match
    /// a different `Arc` that happens to reuse the address.
    pub fn reuse_texture(&mut self, source: &Weak<amper_assets::Texture>, view: &TextureView) {
        if source.strong_count() > 0 {
            self.textures
                .insert(source.as_ptr() as usize, (source.clone(), view.clone()));
        }
    }
}

impl ProgramCache {
    /// The bind group layout for a material with `count` extra textures. The first module to
    /// ask labels it.
    fn material_layout(
        &mut self,
        device: &Device,
        module: &MaterialModule,
        count: usize,
    ) -> BindGroupLayout {
        let label = &module.label;
        let kind = module.material_layout();
        self.layouts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry((count, kind))
            .or_insert_with(|| {
                let mut entries = vec![
                    uniform(0, ShaderStages::VERTEX_FRAGMENT),
                    filtered(1),
                    filtered(2),
                    filtered(3),
                    entry(
                        4,
                        ShaderStages::FRAGMENT,
                        BindingType::Sampler(SamplerBindingType::Filtering),
                    ),
                    entry(
                        5,
                        ShaderStages::FRAGMENT,
                        BindingType::Sampler(SamplerBindingType::Filtering),
                    ),
                ];
                if kind == MaterialLayout::CustomSky {
                    entries.push(entry(
                        26,
                        ShaderStages::FRAGMENT,
                        BindingType::Sampler(SamplerBindingType::Filtering),
                    ));
                    entries.push(entry(
                        30,
                        ShaderStages::FRAGMENT,
                        BindingType::Texture {
                            sample_type: TextureSampleType::Float { filterable: true },
                            view_dimension: TextureViewDimension::Cube,
                            multisampled: false,
                        },
                    ));
                }
                if !kind.custom() {
                    // Leave 6..20 for module textures, even when extending stock WGSL.
                    if kind == MaterialLayout::Stock {
                        entries.extend([filtered(20), filtered(21)]);
                    }
                    // Only stock and terrain shaders sample the decal atlas. Keeping it
                    // out of the frame layout leaves custom materials a slot for local shadows.
                    entries.extend([
                        entry(
                            31,
                            ShaderStages::FRAGMENT,
                            BindingType::Texture {
                                sample_type: TextureSampleType::Float { filterable: true },
                                view_dimension: TextureViewDimension::D2Array,
                                multisampled: false,
                            },
                        ),
                        entry(
                            32,
                            ShaderStages::FRAGMENT,
                            BindingType::Sampler(SamplerBindingType::Filtering),
                        ),
                    ]);
                    entries.push(uniform(25, ShaderStages::FRAGMENT));
                    entries.push(entry(
                        26,
                        ShaderStages::FRAGMENT,
                        BindingType::Sampler(SamplerBindingType::Filtering),
                    ));
                    entries.extend((27..31).map(|binding| {
                        entry(
                            binding,
                            ShaderStages::FRAGMENT,
                            BindingType::Texture {
                                sample_type: TextureSampleType::Float { filterable: true },
                                view_dimension: TextureViewDimension::Cube,
                                multisampled: false,
                            },
                        )
                    }));
                    entries.extend((22..25).map(|i| {
                        entry(
                            i,
                            ShaderStages::FRAGMENT,
                            BindingType::Sampler(SamplerBindingType::Filtering),
                        )
                    }));
                }
                entries.extend((0..count).map(|index| filtered(6 + index as u32)));
                if !kind.custom() {
                    // Vertex graphs sample the base map and module maps at explicit LOD.
                    for entry in &mut entries {
                        if matches!(entry.binding, 1 | 4 | 6..=19) {
                            entry.visibility = ShaderStages::VERTEX_FRAGMENT;
                        }
                    }
                }
                device.create_bind_group_layout(&BindGroupLayoutDescriptor {
                    label: Some(label),
                    entries: &entries,
                })
            })
            .clone()
    }

    fn shader_cache(&mut self, plain: bool) -> &mut MaterialShaders {
        if plain {
            &mut self.plain_shaders
        } else {
            &mut self.shaders
        }
    }

    /// The shader of `module`'s source and the pipelines built from it so far.
    fn compiled(
        &mut self,
        gpu: &GpuCx<'_>,
        format: &GeometryFormat,
        module: &MaterialModule,
        validate_debug: bool,
        plain: bool,
    ) -> &mut CompiledMaterial {
        let device = gpu.device;
        // A warm-up on threads makes the module there: see `prepare_programs`.
        let on_use = self.shaders_on_use || (self.batched && cfg!(not(target_arch = "wasm32")));
        self.shader_cache(plain)
            .entry(module.source.clone())
            .or_insert_with(|| {
                if on_use {
                    let source = Arc::new(module.source.clone());
                    return CompiledMaterial {
                        source: Arc::clone(&source),
                        shader: MaterialShader {
                            module: LazyShader::deferred(ShaderBuild {
                                device: device.clone(),
                                collector: gpu.collector.clone(),
                                label: module.label.to_string(),
                                source,
                                preset: format.preset,
                                texture_palette: format.texture_palette,
                            }),
                            debug: None,
                        },
                        passes: BTreeMap::new(),
                    };
                }
                let (source, debug) = gpu.collector.assemble(|| {
                    // Keep the original namespace when the game references
                    // diagnostic helpers. Appending them must never turn an
                    // unresolved name in the game shader into a valid call.
                    if validate_debug
                        && !plain
                        && ![
                            "amper_debug_",
                            "debug_color",
                            "debug_radiance",
                            "stock_terms",
                            "stock_debug_terms",
                        ]
                        .iter()
                        .any(|name| module.source.contains(name))
                        && let Some(pass) = module
                            .passes
                            .iter()
                            .find(|p| p.phase == MaterialPhase::Opaque && p.fragment.is_some())
                        && pass.debug_terms.is_none_or(plain_debug_hook)
                    {
                        let hook = pass.debug_terms;
                        let (source, fragment) = debug_material_wgsl_source(
                            &module.source,
                            format.preset,
                            format.texture_palette,
                            hook,
                        );
                        (source, Some(DebugEntry { hook, fragment }))
                    } else {
                        (
                            module.wgsl_source(format.preset, format.texture_palette),
                            None,
                        )
                    }
                });
                let shader = gpu.collector.create_shader_module(
                    device,
                    ShaderModuleDescriptor {
                        label: Some(&module.label),
                        source: ShaderSource::Wgsl(Cow::Owned(source)),
                    },
                );
                CompiledMaterial {
                    source: Arc::new(module.source.clone()),
                    shader: MaterialShader {
                        module: LazyShader::ready(shader),
                        debug,
                    },
                    passes: BTreeMap::new(),
                }
            })
    }
}

/// A pipeline no earlier pass shares, planned by [`ProgramCache::precompile`].
#[cfg(not(target_arch = "wasm32"))]
struct PlannedPipeline<'m> {
    module: &'m MaterialModule,
    plain: bool,
    count: usize,
    state: MaterialPass,
    shared: MaterialPass,
    shader: ShaderModule,
    layout: PipelineLayout,
}

/// Whether WGSL `source` has a function called `name`.
#[cfg(not(target_arch = "wasm32"))]
fn defines_function(source: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    source.match_indices(name).any(|(at, _)| {
        let before = source[..at].trim_end();
        before.len() < at
            && before
                .strip_suffix("fn")
                .is_some_and(|rest| !rest.ends_with(word))
            && !source[at + name.len()..].starts_with(word)
    })
}

/// Hands planned pipelines to the building threads so that no two of them compile the same
/// shader stage at once.
///
/// D3D12 keeps each compiled stage for the pipelines that follow, but only once its compile
/// has returned: two pipelines that start together both compile a stage they share. A
/// pipeline therefore waits while another thread is on the first compile of one of its
/// stages, and takes that stage from wgpu when its turn comes.
#[cfg(not(target_arch = "wasm32"))]
struct PrecompileQueue {
    /// Each pipeline's vertex and fragment stage, as indices into the stage flags.
    stages: Vec<[Option<usize>; 2]>,
    state: std::sync::Mutex<PrecompileState>,
    changed: std::sync::Condvar,
}

#[cfg(not(target_arch = "wasm32"))]
struct PrecompileState {
    taken: Vec<bool>,
    left: usize,
    /// Per stage: a thread is on its first compile.
    compiling: Vec<bool>,
    /// Per stage: a pipeline that uses it has been built.
    compiled: Vec<bool>,
}

/// A pipeline a thread took from the queue. Dropping it releases the stages it held, also
/// when the build panicked, so the threads waiting on them finish.
#[cfg(not(target_arch = "wasm32"))]
struct TakenPipeline<'q> {
    queue: &'q PrecompileQueue,
    index: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl PrecompileQueue {
    /// A queue for `planned`. A stage is one entry point under one material layout: of the
    /// module that defines it, or of the engine's shader, whose entry points compile to the
    /// same stage in every module. This only schedules: a stage told apart wrongly is
    /// compiled twice or waited for, and the pipelines are the same either way.
    fn new(planned: &[PlannedPipeline<'_>]) -> Self {
        let mut keys = Vec::new();
        let stages = planned
            .iter()
            .map(|pipeline| {
                [Some(pipeline.state.vertex), pipeline.state.fragment].map(|entry| {
                    let entry = entry?;
                    let source = &pipeline.module.source;
                    let key = (
                        defines_function(source, entry).then_some(source),
                        pipeline.count,
                        entry,
                    );
                    Some(
                        keys.iter()
                            .position(|other| *other == key)
                            .unwrap_or_else(|| {
                                keys.push(key);
                                keys.len() - 1
                            }),
                    )
                })
            })
            .collect();
        Self::with_stages(stages, keys.len())
    }

    fn with_stages(stages: Vec<[Option<usize>; 2]>, count: usize) -> Self {
        Self {
            state: std::sync::Mutex::new(PrecompileState {
                taken: vec![false; stages.len()],
                left: stages.len(),
                compiling: vec![false; count],
                compiled: vec![false; count],
            }),
            stages,
            changed: std::sync::Condvar::new(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, PrecompileState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// The next pipeline none of whose stages another thread is compiling. Waits for one
    /// while pipelines are left, and returns `None` when all are taken.
    fn take(&self) -> Option<TakenPipeline<'_>> {
        let mut state = self.state();
        loop {
            if state.left == 0 {
                return None;
            }
            let ready = (0..self.stages.len()).find(|&index| {
                !state.taken[index]
                    && self.stages[index]
                        .iter()
                        .flatten()
                        .all(|&stage| !state.compiling[stage])
            });
            if let Some(index) = ready {
                state.taken[index] = true;
                state.left -= 1;
                for &stage in self.stages[index].iter().flatten() {
                    state.compiling[stage] = !state.compiled[stage];
                }
                return Some(TakenPipeline { queue: self, index });
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for TakenPipeline<'_> {
    fn drop(&mut self) {
        let mut state = self.queue.state();
        for &stage in self.queue.stages[self.index].iter().flatten() {
            state.compiling[stage] = false;
            state.compiled[stage] = true;
        }
        drop(state);
        self.queue.changed.notify_all();
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ProgramCache {
    /// Builds the pipelines `modules` will ask for on up to `workers` threads, so the
    /// [`Program::with_textures`] calls that follow find them built and only share them.
    ///
    /// `modules` pairs each module with its number of extra textures, in the order the
    /// programs are created. The pipelines, their shaders and their sharing are the ones
    /// those calls would have produced one after another: only the thread and the order of
    /// the pipeline compiles differ. D3D12 compiles each shader stage with FXC while it
    /// creates the pipeline, and that is what the threads are for.
    pub fn precompile<'m>(
        &mut self,
        gpu: &GpuCx<'_>,
        layouts: &Layouts,
        format: &GeometryFormat,
        modules: impl IntoIterator<Item = (&'m MaterialModule, usize)>,
        workers: usize,
    ) {
        if workers < 2 || self.defer {
            return;
        }
        let device = gpu.device;
        let mut planned: Vec<PlannedPipeline<'m>> = Vec::new();
        for (module, count) in modules {
            // `with_textures` rejects this module before it compiles anything.
            if module
                .validate_texture_budget(
                    count,
                    device.limits().max_sampled_textures_per_shader_stage,
                )
                .is_err()
            {
                continue;
            }
            if module
                .passes
                .iter()
                .filter_map(|pass| pass.instance_filter)
                .any(|filter| !filter.valid())
            {
                continue;
            }
            let layout = self.material_layout(device, module, count);
            let states = pass_states(module, format);
            let plain = needs_plain_shader(&states);
            let compiled = self.compiled(gpu, format, module, false, plain);
            let shader = compiled.shader.module.get().clone();
            let built = compiled.passes.entry(count).or_default();
            for state in states {
                let shared = shared_state(&state);
                let waiting = planned.iter().filter_map(|pipeline| {
                    (pipeline.module.source == module.source
                        && pipeline.plain == plain
                        && pipeline.count == count)
                        .then_some(&pipeline.shared)
                });
                if built
                    .iter()
                    .map(|pipeline| &pipeline.state)
                    .chain(waiting)
                    .any(|other| shares_pipeline(other, &shared))
                {
                    continue;
                }
                planned.push(PlannedPipeline {
                    module,
                    plain,
                    count,
                    layout: pass_layout(device, layouts, &layout, &module.label, state.phase),
                    shader: shader.clone(),
                    state,
                    shared,
                });
            }
        }
        let ctx = crate::pipeline_stats::PipelineCtx::with_cache(device, &gpu.collector, gpu.cache);
        let queue = PrecompileQueue::new(&planned);
        let pipelines: Vec<OnceLock<RenderPipeline>> =
            planned.iter().map(|_| OnceLock::new()).collect();
        let build = || {
            amper_client_core::heap_scope!(Render);
            while let Some(taken) = queue.take() {
                let pipeline = &planned[taken.index];
                let _ = pipelines[taken.index].set(material_pipeline(
                    ctx,
                    &pipeline.module.label,
                    &pipeline.shader,
                    &pipeline.layout,
                    format,
                    &pipeline.state,
                    FrontFace::Ccw,
                    false,
                ));
            }
        };
        // This thread builds too. A worker that panics takes the constructor down with it,
        // as the same failure does when the pipelines are built one after another.
        crate::pipeline_stats::drain_on_threads(workers.min(planned.len()), build);
        for (planned, pipeline) in planned.into_iter().zip(pipelines) {
            let main = LazyPipeline::ready(
                pipeline
                    .into_inner()
                    .expect("every planned pipeline is built"),
            );
            let compiled = self
                .shader_cache(planned.plain)
                .get_mut(&planned.module.source)
                .expect("planning compiled the module");
            let build = PipelineBuild {
                device: device.clone(),
                collector: gpu.collector.clone(),
                cache: gpu.cache.cloned(),
                label: planned.module.label.to_string(),
                shader: compiled.shader.module.clone(),
                layout: planned.layout.clone(),
                format: format.clone(),
                state: planned.state,
                front_face: FrontFace::Ccw,
                checked: false,
            };
            let mut shared = Pipeline::shared(
                planned.shared,
                main,
                &compiled.shader,
                &compiled.source,
                planned.layout,
                build,
            );
            let built = compiled.passes.entry(planned.count).or_default();
            shared.share_variants(built);
            built.push(shared);
        }
    }
}

pub(crate) struct MaterialBuild<'a> {
    pub module: Cow<'a, MaterialModule>,
    pub fallback: Cow<'a, MaterialModule>,
    pub extra: Vec<TextureView>,
    pub variants: bool,
}

impl ProgramCache {
    /// Build each new source on one worker, including its thread-local
    /// validation scopes. Keep every use of that source in registration order
    /// so passes, variants and failures share the same cache as in serial.
    pub fn build_materials(
        &mut self,
        gpu: &GpuCx<'_>,
        layouts: &Layouts,
        format: &GeometryFormat,
        programs: &mut Vec<Program>,
        jobs: &[MaterialBuild<'_>],
        workers: usize,
    ) -> Result<(), Error> {
        let base = programs.len();
        let build = |i: usize, cache: &mut Self| {
            let job = &jobs[i];
            Program::validate(
                gpu,
                layouts,
                format,
                &job.module,
                job.extra.clone(),
                cache,
                base + i,
            )
        };
        let finish = |i: usize, cache: &mut Self, result| {
            let job = &jobs[i];
            let mut program = Program::finish_checked(
                gpu,
                layouts,
                format,
                &job.module,
                cache,
                &job.fallback,
                result,
                base + i,
            )?;
            program.variants = job.variants;
            Ok::<_, Error>(program)
        };
        #[cfg(not(target_arch = "wasm32"))]
        if workers > 1 && !self.defer && jobs.len() > 1 {
            let mut groups = BTreeMap::<&str, Vec<usize>>::new();
            for (i, job) in jobs.iter().enumerate() {
                let source = &job.module.source;
                if !self.shaders.contains_key(source)
                    && !self.plain_shaders.contains_key(source)
                    && source != DEFAULT_MATERIAL_WGSL
                {
                    groups.entry(source).or_default().push(i);
                }
            }
            if groups.len() > 1 {
                let groups: Vec<_> = groups.into_values().collect();
                let batches = crate::pipeline_stats::build_on_threads(workers, groups.len(), |g| {
                    amper_client_core::heap_scope!(Render);
                    // Programs retain their layout after these workers exit.
                    // Share one handle per layout kind and texture count.
                    let mut local = Self {
                        layouts: self.layouts.clone(),
                        ..Self::default()
                    };
                    let built = groups[g]
                        .iter()
                        .map(|&i| (i, build(i, &mut local)))
                        .collect::<Vec<_>>();
                    (local, built)
                });
                let mut results: Vec<_> = jobs.iter().map(|_| None).collect();
                #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
                {
                    self.parallel_groups = batches.len();
                }
                for (mut local, built) in batches {
                    self.shaders.extend(local.shaders);
                    self.plain_shaders.extend(local.plain_shaders);
                    self.pending.append(&mut local.pending);
                    for (i, result) in built {
                        results[i] = Some(result);
                    }
                }
                for (i, result) in results.into_iter().enumerate() {
                    let result = result.unwrap_or_else(|| build(i, self));
                    programs.push(finish(i, self, result)?);
                }
                return Ok(());
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = workers;
        for i in 0..jobs.len() {
            let result = build(i, self);
            programs.push(finish(i, self, result)?);
        }
        Ok(())
    }
}

fn checked_creation<T>(
    device: &Device,
    create: impl FnOnce() -> T,
) -> (T, std::pin::Pin<Box<ShaderCheck>>) {
    let validation = device.push_error_scope(ErrorFilter::Validation);
    let internal = device.push_error_scope(ErrorFilter::Internal);
    let result = create();
    let internal = internal.pop();
    let validation = validation.pop();
    (
        result,
        Box::pin(async move { internal.await.or(validation.await) }),
    )
}

impl PendingProgram {
    /// Start validating this program's pipeline variants for `format`, once. Warm-up calls it in
    /// batches, so constructing a renderer builds no pipelines.
    pub fn prepare(&mut self, gpu: &GpuCx<'_>, format: &GeometryFormat) {
        if self.needs_variants {
            let (_, variants) = checked_creation(gpu.device, || {
                if let Some(shader) = &self.shader {
                    shader.get();
                }
                self.program.validate_variants(gpu, format);
            });
            self.prepared(variants);
        }
    }

    /// Starts every main-view pipeline of the program, or takes those the driver has finished.
    /// True once each is ready or rejected.
    pub fn compiled(&self) -> bool {
        let mut done = true;
        // Poll each: stopping at the first unfinished one would leave the others unstarted.
        for pipeline in &self.program.pipelines {
            done &= pipeline.gpu.poll();
        }
        done
    }

    /// Whether the device rejected a pipeline of the program, or its shader for a program that
    /// was prepared before.
    pub fn failed(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let refused = (self.shader.as_ref()).is_some_and(|shader| shader.0.refused.get().is_some());
        #[cfg(target_arch = "wasm32")]
        let refused = false;
        refused || self.program.failed()
    }

    /// Adds the answer for the pipelines to the one for the module, which counts first.
    fn prepared(&mut self, variants: std::pin::Pin<Box<ShaderCheck>>) {
        let check = self
            .check
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let module = std::mem::replace(check, Box::pin(std::future::ready(None)));
        *check = Box::pin(async move { module.await.or(variants.await) });
        self.needs_variants = false;
    }
}

/// What a material pass can be drawn as. Each is a pipeline of its own.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PassVariant {
    Main,
    Debug,
    Target,
    Diffusion,
}

/// A pipeline [`prepare_programs`] has to build.
#[cfg(not(target_arch = "wasm32"))]
struct WarmupJob<'p> {
    program: &'p Program,
    pipeline: &'p Pipeline,
    variant: PassVariant,
    /// The pending program that is rejected if the device refuses this pipeline.
    owner: Option<usize>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<'p> WarmupJob<'p> {
    /// Identifies the slot the pipeline goes into, or `None` if there is nothing to build.
    /// Passes that share a pipeline share its slot.
    fn slot(&self) -> Option<(usize, PassVariant)> {
        let gpu = &self.pipeline.gpu;
        if self.variant == PassVariant::Main {
            return (!gpu.is_ready()).then_some((Arc::as_ptr(&gpu.0) as usize, self.variant));
        }
        let variants = self.pipeline.variants.as_ref()?;
        let missing = match self.variant {
            PassVariant::Main => false,
            PassVariant::Debug => variants.debug.get().is_none(),
            PassVariant::Target => {
                self.pipeline.state.blend.is_none() && variants.target.get().is_none()
            }
            PassVariant::Diffusion => {
                self.pipeline.diffusion_fragment().is_some() && variants.diffusion.get().is_none()
            }
        };
        missing.then_some((Arc::as_ptr(variants) as usize, self.variant))
    }

    /// The shader stage that takes the time: the fragment stage, or the vertex stage of a pass
    /// without one. A vertex stage beside a fragment stage is not named: holding every other
    /// pass back until the first long fragment compile is over costs more than compiling the
    /// small stage twice.
    fn stage(&self) -> (Option<&'p str>, usize, &'p str) {
        let state = &self.pipeline.state;
        let source: &'p str = &self.program.source;
        let entry = match self.variant {
            // Its own module, made from this source and the hook.
            PassVariant::Debug => {
                let hook = state.debug_terms.unwrap_or("amper_debug");
                return (Some(source), self.program.extra.len(), hook);
            }
            PassVariant::Diffusion => self.pipeline.diffusion_fragment(),
            PassVariant::Target => state.fragment.map(cut_out_twin),
            PassVariant::Main => state.fragment,
        }
        .unwrap_or(state.vertex);
        (
            defines_function(source, entry).then_some(source),
            self.program.extra.len(),
            entry,
        )
    }

    /// Builds the pipeline unless its slot was filled by now, and returns the error if the device
    /// refuses it. The refusal stays with the slot, for every program that shares it now or later.
    /// An error in a pipeline without an owner goes to the device's handler.
    fn build(
        &self,
        ctx: crate::pipeline_stats::PipelineCtx<'_>,
        format: &GeometryFormat,
    ) -> Option<wgpu::Error> {
        let pipeline = self.pipeline;
        if self.owner.is_none() {
            if self.variant == PassVariant::Target {
                pipeline.target(ctx.device, format, ctx.collector, ctx.cache);
            } else {
                pipeline.gpu.get();
            }
            return None;
        }
        if self.variant == PassVariant::Main {
            return pipeline.gpu.get_noting();
        }
        let variants = pipeline.variants.as_deref()?;
        let mut refused = None;
        let mut fill = |slot: &OnceLock<Option<RenderPipeline>>,
                        create: &dyn Fn() -> RenderPipeline| {
            slot.get_or_init(|| {
                let made = create_noting(ctx.device, &variants.failed, &mut refused, create);
                refused.is_none().then_some(made)
            });
        };
        match self.variant {
            PassVariant::Main => {}
            PassVariant::Debug => fill(&variants.debug, &|| {
                pipeline.create_debug(variants, ctx, format)
            }),
            PassVariant::Target => fill(&variants.target, &|| {
                pipeline.create_target(variants, ctx, format)
            }),
            PassVariant::Diffusion => {
                let fragment = pipeline.diffusion_fragment()?;
                fill(&variants.diffusion, &|| {
                    pipeline.create_diffusion(variants, fragment, ctx, format)
                });
            }
        }
        refused
    }
}

/// Does [`PendingProgram::prepare`] for all of `pending`, and builds the main and target
/// pipelines of the `loaded` programs, on up to `workers` threads. The shader modules come first,
/// so an error in one is the one reported, whichever thread is faster.
///
/// The pipelines and the answers are the ones that building in turn gives, for any number of
/// threads: `pending` first, then `loaded`, each in order. A pipeline several programs share is
/// built once. An error in it belongs to the first of them, and [`Program::failed`] is then true
/// for them all. wgpu keeps error scopes per thread, so each pipeline has its own.
///
/// With `on_use` a pending program's debug variant, and a diffusion variant this preset never
/// draws, are left to their first use. An error in one is then a warning at that point, and
/// the material stays.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn prepare_programs(
    gpu: &GpuCx<'_>,
    format: &GeometryFormat,
    pending: &mut [&mut PendingProgram],
    loaded: &[&Program],
    on_use: bool,
    workers: usize,
) {
    let ctx = crate::pipeline_stats::PipelineCtx::with_cache(gpu.device, &gpu.collector, gpu.cache);
    let programs = pending
        .iter()
        .enumerate()
        .filter(|(_, pending)| pending.needs_variants)
        .map(|(owner, pending)| (&pending.program, Some(owner)))
        .chain(loaded.iter().map(|&program| (program, None)));
    // The scene is drawn with diffusion as soon as a model scatters light, on these presets.
    let diffuses = format.preset.is_high() && !format.texture_palette;
    let mut slots = std::collections::BTreeSet::new();
    let mut jobs = Vec::new();
    for (program, owner) in programs {
        for pipeline in &program.pipelines {
            for variant in [
                PassVariant::Main,
                PassVariant::Debug,
                PassVariant::Target,
                PassVariant::Diffusion,
            ] {
                let wanted = match variant {
                    PassVariant::Main | PassVariant::Target => true,
                    PassVariant::Debug => owner.is_some() && !on_use,
                    PassVariant::Diffusion => owner.is_some() && (!on_use || diffuses),
                };
                let job = WarmupJob {
                    program,
                    pipeline,
                    variant,
                    owner,
                };
                if wanted && job.slot().is_some_and(|slot| slots.insert(slot)) {
                    jobs.push(job);
                }
            }
        }
    }
    let mut modules = std::collections::BTreeSet::new();
    // A pending program's own shader first: it has no job if the preset draws none of its passes.
    let shaders: Vec<_> = pending
        .iter()
        .enumerate()
        .filter(|(_, pending)| pending.needs_variants)
        .filter_map(|(owner, pending)| Some((Some(owner), pending.shader.clone()?)))
        .filter(|(_, shader)| !shader.is_ready())
        .chain(
            jobs.iter()
                .filter_map(|job| Some((job.owner, job.pipeline.gpu.missing_shader()?))),
        )
        .filter(|(_, shader)| modules.insert(Arc::as_ptr(&shader.0) as usize))
        .collect();
    let beside = crate::pipeline_stats::is_beside_frames();
    let refused = crate::pipeline_stats::build_on_threads(workers, shaders.len(), |index| {
        amper_client_core::heap_scope!(Render);
        let (owner, shader) = &shaders[index];
        if owner.is_none() {
            shader.get();
            return None;
        }
        shader.get_noting()
    });
    let mut stages = BTreeMap::new();
    let order = jobs
        .iter()
        .map(|job| {
            let next = stages.len();
            [Some(*stages.entry(job.stage()).or_insert(next)), None]
        })
        .collect();
    let queue = PrecompileQueue::with_stages(order, stages.len());
    let built: Vec<OnceLock<Option<wgpu::Error>>> = jobs.iter().map(|_| OnceLock::new()).collect();
    let build = || {
        amper_client_core::heap_scope!(Render);
        while let Some(taken) = queue.take() {
            let job = &jobs[taken.index];
            let error = crate::pipeline_stats::beside_frames(beside, || job.build(ctx, format));
            let _ = built[taken.index].set(error);
        }
    };
    crate::pipeline_stats::drain_on_threads(workers.min(jobs.len()), build);
    let mut errors: Vec<Option<wgpu::Error>> = pending.iter().map(|_| None).collect();
    for ((owner, _), error) in shaders.iter().zip(refused) {
        if let (Some(owner), Some(error)) = (*owner, error) {
            errors[owner].get_or_insert(error);
        }
    }
    for (job, built) in jobs.iter().zip(built) {
        let error = built.into_inner().expect("every planned pipeline is built");
        let (Some(owner), Some(error)) = (job.owner, error) else {
            continue;
        };
        // As one scope around the whole program reports it: the first internal error, or the
        // first validation error if there is none.
        let internal = |error: &wgpu::Error| matches!(error, wgpu::Error::Internal { .. });
        let first = &mut errors[owner];
        if first
            .as_ref()
            .is_none_or(|first| internal(&error) && !internal(first))
        {
            *first = Some(error);
        }
    }
    for (pending, error) in pending.iter_mut().zip(errors) {
        if pending.needs_variants {
            if on_use {
                for pipeline in &pending.program.pipelines {
                    if let Some(variants) = &pipeline.variants {
                        let _ = variants.on_use.set(());
                    }
                }
            }
            pending.prepared(Box::pin(std::future::ready(error)));
        }
    }
}

impl Program {
    /// Keep invalid shaders and pipelines out of the shared cache. The browser
    /// resolves error scopes asynchronously, so draw stock until validation ends.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn checked(
        gpu: &GpuCx<'_>,
        layouts: &Layouts,
        format: &GeometryFormat,
        module: &MaterialModule,
        extra: Vec<TextureView>,
        cache: &mut ProgramCache,
        index: usize,
        fallback: &MaterialModule,
    ) -> Result<Self, Error> {
        let result = Self::validate(gpu, layouts, format, module, extra, cache, index);
        Self::finish_checked(gpu, layouts, format, module, cache, fallback, result, index)
    }

    // A pending browser check needs stock too, but has no error yet.
    fn validate(
        gpu: &GpuCx<'_>,
        layouts: &Layouts,
        format: &GeometryFormat,
        module: &MaterialModule,
        extra: Vec<TextureView>,
        cache: &mut ProgramCache,
        index: usize,
    ) -> Result<Option<Self>, Error> {
        use std::task::{Context, Poll, Waker};
        let device = gpu.device;
        // Stock passes can omit the optional debug hook. Keep their variants
        // lazy, but validate any new entry point or pipeline state.
        if module.source == DEFAULT_MATERIAL_WGSL
            && extra.is_empty()
            && let Some(stock) = cache
                .shaders
                .get(&module.source)
                .and_then(|s| s.passes.get(&0))
            && pass_states(module, format).iter().all(|pass| {
                let state = shared_state(pass);
                // A pass that another material still waits to have checked is not proven yet.
                let unchecked = |p: &Pipeline| {
                    let mut waiting = cache.pending.iter().flat_map(|w| &w.program.pipelines);
                    waiting.any(|other| other.gpu == p.gpu)
                };
                stock.iter().any(|p| {
                    (p.state == state
                        || (state.debug_terms.is_none() && shares_pipeline(&p.state, &state)))
                        && !unchecked(p)
                })
            })
        {
            return Self::with_textures(gpu, layouts, format, module, extra, cache).map(Some);
        }
        if cache.shaders_on_use {
            return Self::build(gpu, layouts, format, module, extra, cache, false, true).map(Some);
        }
        let (result, mut check) = checked_creation(device, || {
            let on_use = cache.check_on_use;
            // The browser would compile every variant before the first frame. Each has its own
            // check there, from its first use.
            let debug = !cache.batched && !on_use && !crate::compile::browser_webgpu(device);
            let result = Self::build(gpu, layouts, format, module, extra, cache, debug, on_use);
            if debug && let Ok(program) = &result {
                program.validate_variants(gpu, format);
            }
            result
        });
        // Keep stock bound until the batch has checked both the module and its pipelines.
        let status = if cache.batched || crate::compile::browser_webgpu(device) {
            Poll::Pending
        } else {
            check.as_mut().poll(&mut Context::from_waker(Waker::noop()))
        };
        let outcome = match (result, status) {
            (Ok(program), Poll::Ready(None)) => return Ok(Some(program)),
            (Ok(program), Poll::Pending) => {
                let shader = cache
                    .shader_cache(needs_plain_shader(&pass_states(module, format)))
                    .get(&module.source)
                    .map(|compiled| compiled.shader.module.clone());
                cache.pending.push(PendingProgram {
                    shader,
                    label: module.label.clone(),
                    index,
                    program,
                    needs_variants: cache.batched,
                    check: std::sync::Mutex::new(check),
                });
                // Later materials with this source take its shader and pipelines, as they do from
                // a checked one. A refusal reaches them all: see `WarmupJob::build`.
                if cache.batched && cfg!(not(target_arch = "wasm32")) {
                    return Ok(None);
                }
                Ok(None)
            }
            (Err(error), _) => Err(error),
            (_, Poll::Ready(Some(error))) => Err(error.to_string().into()),
        };
        cache
            .shader_cache(needs_plain_shader(&pass_states(module, format)))
            .remove(&module.source);
        outcome
    }

    // Report rejections and bind stock in registration order on the renderer thread.
    #[allow(clippy::too_many_arguments)]
    fn finish_checked(
        gpu: &GpuCx<'_>,
        layouts: &Layouts,
        format: &GeometryFormat,
        module: &MaterialModule,
        cache: &mut ProgramCache,
        fallback: &MaterialModule,
        result: Result<Option<Self>, Error>,
        index: usize,
    ) -> Result<Self, Error> {
        let mut unproven = None;
        match result {
            Ok(Some(program)) if cache.check_on_use => unproven = Some(program),
            Ok(Some(program)) => return Ok(program),
            Ok(None) => {}
            Err(error) => {
                let message = format!("{}: {error}, using stock material", module.label);
                cache.errors.report(&module.label, &message);
                #[cfg(test)]
                cache.warnings.push(message);
            }
        }
        let mut stock = Self::with_textures(gpu, layouts, format, fallback, Vec::new(), cache)?;
        // Mesh upload may finish before the browser resolves the error scopes.
        // Generate smooth normals while we still have the source vertices.
        stock.needs_outline_normals |= module
            .passes
            .iter()
            .any(|p| p.phase == MaterialPhase::Outline);
        Ok(match unproven {
            Some(program) => {
                cache.fallbacks.push((index, stock, module.label.clone()));
                program
            }
            None => stock,
        })
    }

    /// Whether the main view and a render target need no new pipeline for this program.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn is_built(&self) -> bool {
        self.pipelines.iter().all(|pipeline| {
            pipeline.gpu.is_ready()
                && pipeline.variants.as_ref().is_none_or(|variants| {
                    pipeline.state.blend.is_some() || variants.target.get().is_some()
                })
        })
    }

    /// Whether the device rejected a pipeline of this program, built on first use or shared with
    /// a program that was checked before.
    pub(crate) fn failed(&self) -> bool {
        self.pipelines.iter().any(Pipeline::rejected)
    }

    pub(crate) fn validate_variants(&self, gpu: &GpuCx<'_>, format: &GeometryFormat) {
        let device = gpu.device;
        let ctx = crate::pipeline_stats::PipelineCtx::with_cache(device, &gpu.collector, gpu.cache);
        for pipeline in &self.pipelines {
            pipeline.gpu.get();
            pipeline.debug(ctx, format);
            pipeline.target(device, format, &gpu.collector, gpu.cache);
            pipeline.diffusion(ctx, format);
        }
    }

    /// Builds material passes with extra texture bindings using cached shader state.
    /// # Errors
    /// Rejects invalid payload indices and texture counts exceeding the binding budget.
    pub fn with_textures(
        gpu: &GpuCx<'_>,
        layouts: &Layouts,
        format: &GeometryFormat,
        module: &MaterialModule,
        extra: Vec<TextureView>,
        cache: &mut ProgramCache,
    ) -> Result<Self, Error> {
        Self::build(gpu, layouts, format, module, extra, cache, false, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        gpu: &GpuCx<'_>,
        layouts: &Layouts,
        format: &GeometryFormat,
        module: &MaterialModule,
        extra: Vec<TextureView>,
        cache: &mut ProgramCache,
        validate_debug: bool,
        checked: bool,
    ) -> Result<Self, Error> {
        if module
            .passes
            .iter()
            .filter_map(|pass| pass.instance_filter)
            .any(|filter| !filter.valid())
        {
            return Err(format!("{} has an invalid instance filter", module.label).into());
        }
        let device = gpu.device;
        let count = extra.len();
        module.validate_texture_budget(
            count,
            device.limits().max_sampled_textures_per_shader_stage,
        )?;
        let layout = cache.material_layout(device, module, count);
        // Checked browser materials need an individual job even during eager startup.
        let defer = cache.defer || checked;
        let states = pass_states(module, format);
        let compiled = cache.compiled(
            gpu,
            format,
            module,
            validate_debug,
            needs_plain_shader(&states),
        );
        let shader = &compiled.shader;
        let compiled_material_source = &compiled.source;
        let shared_pipelines = compiled.passes.entry(count).or_default();
        let has_transparent = states
            .iter()
            .any(|state| state.phase == MaterialPhase::Transparent);
        let pipelines: Vec<Pipeline> = states
            .into_iter()
            .map(|state| {
                let compiled = shared_state(&state);
                if let Some(pipeline) = shared_pipelines
                    .iter()
                    .find(|pipeline| pipeline.state == compiled)
                {
                    return Pipeline {
                        state,
                        gpu: pipeline.gpu.clone(),
                        variants: pipeline.variants.clone(),
                        front_face: FrontFace::Ccw,
                        mirror: pipeline.mirror.clone(),
                    };
                }
                // The debug-terms hook only shapes the lazily built debug pipeline: a pass that
                // differs in nothing else shares the beauty pipeline and gets its own variants.
                if let Some(pipeline) = shared_pipelines
                    .iter()
                    .find(|pipeline| shares_pipeline(&pipeline.state, &compiled))
                {
                    let gpu = pipeline.gpu.clone();
                    let variants = pipeline
                        .variants
                        .as_ref()
                        .map(|shared| SharedMaterialVariants::new(shared.unbuilt()));
                    // Its mirrored pass differs in the hook too, so it cannot be shared.
                    let mirror = pipeline
                        .mirror
                        .as_ref()
                        .map(|mirror| Mirror::shared(mirror.build.clone()));
                    shared_pipelines.push(Pipeline {
                        state: compiled,
                        gpu: gpu.clone(),
                        variants: variants.clone(),
                        front_face: FrontFace::Ccw,
                        mirror: mirror.clone(),
                    });
                    return Pipeline {
                        state,
                        gpu,
                        variants,
                        front_face: FrontFace::Ccw,
                        mirror,
                    };
                }
                let pipeline_layout =
                    pass_layout(device, layouts, &layout, &module.label, state.phase);
                let build = PipelineBuild {
                    device: device.clone(),
                    collector: gpu.collector.clone(),
                    cache: gpu.cache.cloned(),
                    label: module.label.to_string(),
                    shader: shader.module.clone(),
                    layout: pipeline_layout.clone(),
                    format: format.clone(),
                    state: state.clone(),
                    front_face: FrontFace::Ccw,
                    checked,
                };
                let gpu = if defer {
                    LazyPipeline::deferred(build.clone())
                } else {
                    LazyPipeline::ready(build.create())
                };
                let mut shared = Pipeline::shared(
                    compiled,
                    gpu,
                    shader,
                    compiled_material_source,
                    pipeline_layout,
                    build,
                );
                shared.share_variants(shared_pipelines);
                let gpu = shared.gpu.clone();
                let (variants, mirror) = (shared.variants.clone(), shared.mirror.clone());
                shared_pipelines.push(shared);
                Pipeline {
                    state,
                    gpu,
                    variants,
                    front_face: FrontFace::Ccw,
                    mirror,
                }
            })
            .collect();
        let mut reach = [f32::NEG_INFINITY; 2];
        for pipeline in &pipelines {
            let view = usize::from(pipeline.state.phase == MaterialPhase::Shadow);
            reach[view] = reach[view].max(cull_slack(pipeline.state.vertex_slack));
        }
        Ok(Self {
            #[cfg(not(target_arch = "wasm32"))]
            source: Arc::clone(compiled_material_source),
            layout,
            pipelines,
            has_transparent,
            needs_outline_normals: module
                .passes
                .iter()
                .any(|p| p.phase == MaterialPhase::Outline),
            emissive: false,
            variants: false,
            material_layout: module.material_layout(),
            reach,
            reads_instance_index: module.source.contains("instance_index"),
            graph_vertex: module.source.contains("fn amper_graph_vertex("),
            reads_scene_depth: names_scene_depth(&module.source),
            hides_sky: !module.source.contains("frag_depth")
                && module
                    .passes
                    .iter()
                    .all(|pass| pass.phase != MaterialPhase::Opaque || hides_sky(pass)),
            // Depth-fail stencil operations and through-wall passes can contribute
            // even when their entire bounds are behind a solid surface.
            can_occlude: !module.source.contains("frag_depth")
                && module.passes.iter().all(|pass| {
                    pass.phase == MaterialPhase::Shadow
                        || (matches!(
                            pass.depth_compare,
                            CompareFunction::Less | CompareFunction::LessEqual
                        ) && pass.stencil == StencilState::default()
                            && pass.depth_bias == DepthBiasState::default())
                }),
            extra,
        })
    }

    /// Adapts stock forward and diagnostic entry points to include emissive shading.
    pub fn emissive_module(stock: &MaterialModule) -> MaterialModule {
        let mut passes = stock.passes.clone();
        for pass in &mut passes {
            let emissive = match pass.fragment {
                Some("forward") => Some("emissive_forward"),
                Some("amper_opaque_forward") => Some("amper_opaque_emissive"),
                _ => None,
            };
            if emissive.is_some() {
                pass.fragment = emissive;
                pass.debug_terms = pass.debug_terms.map(|_| "emissive_debug_terms");
            }
        }
        MaterialModule {
            label: "emissive asset material".into(),
            source: Cow::Borrowed(concat!(
                include_str!("../shaders/default_material.wgsl"),
                include_str!("../shaders/debug_default_material.wgsl"),
                include_str!("../shaders/emissive_material.wgsl"),
            )),
            passes,
            textures: Vec::new(),
        }
    }

    /// The stock passes with the shading of drawn characters.
    pub fn stylised_module(stock: &MaterialModule, ink: bool) -> MaterialModule {
        let cut_out = (stock.passes.iter())
            .any(|pass| pass.phase == MaterialPhase::Shadow && pass.fragment.is_none());
        let mut passes = stock.passes.clone();
        for pass in &mut passes {
            if matches!(pass.fragment, Some("forward" | "amper_opaque_forward")) {
                pass.fragment = Some(if cut_out {
                    "stylised_solid"
                } else {
                    "stylised_forward"
                });
                pass.debug_terms = None;
            }
        }
        // Only a figure with ink reads the scene depth, which costs a copy.
        if ink && let Some(paint) = passes.iter().find(|p| p.phase == MaterialPhase::Opaque) {
            let line = MaterialPass {
                blend: Some(BlendState::ALPHA_BLENDING),
                cull: paint.cull,
                vertex_slack: paint.vertex_slack,
                depth_bias: DepthBiasState {
                    constant: -2,
                    ..Default::default()
                },
                ..MaterialPass::new(
                    MaterialPhase::Transparent,
                    "toon_ink_vertex",
                    Some("toon_ink"),
                )
            };
            passes.push(line);
        }
        MaterialModule {
            label: "stylised asset material".into(),
            source: Cow::Borrowed(if ink {
                concat!(
                    include_str!("../shaders/default_material.wgsl"),
                    include_str!("../shaders/stylised.wgsl"),
                    include_str!("../shaders/stylised_ink.wgsl"),
                )
            } else {
                concat!(
                    include_str!("../shaders/default_material.wgsl"),
                    include_str!("../shaders/stylised.wgsl"),
                )
            }),
            passes,
            textures: Vec::new(),
        }
    }

    /// Builds the stock mesh material for the requested sidedness and alpha mode.
    pub fn default_module(double_sided: bool, alpha: AlphaMode) -> MaterialModule {
        let blended = matches!(alpha, AlphaMode::Blend);
        let mut forward = MaterialPass::new(
            if blended {
                MaterialPhase::Transparent
            } else {
                MaterialPhase::Opaque
            },
            "mesh_vertex",
            Some("forward"),
        );
        let mut passes = Vec::with_capacity(2);
        if double_sided {
            forward.cull = None;
        }
        if blended {
            forward.blend = Some(BlendState::ALPHA_BLENDING);
        } else {
            forward.debug_terms = Some("stock_debug_terms");
            let fragment = matches!(alpha, AlphaMode::Mask(_)).then_some("shadow_mask");
            let mut shadow = MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", fragment);
            shadow.cull = forward.cull;
            passes.push(shadow);
        }
        passes.push(forward);
        MaterialModule {
            label: "asset material".into(),
            source: Cow::Borrowed(DEFAULT_MATERIAL_WGSL),
            passes,
            textures: Vec::new(),
        }
    }
}

/// The passes `module` is built with for `format`: its own, the ones the format derives from
/// its opaque passes, and none the format does not draw.
fn pass_states(module: &MaterialModule, format: &GeometryFormat) -> Vec<MaterialPass> {
    let mut states = module.passes.clone();
    if format.soft_cutouts && has_soft_cutout(&module.source, format.preset, format.texture_palette)
    {
        for state in &mut states {
            if state.phase == MaterialPhase::Opaque
                && state.blend.is_none()
                && state.fragment == Some(SOFT_TWIN.0)
            {
                state.fragment = Some(SOFT_TWIN.1);
            }
        }
    }
    let terrain = module.material_layout() == MaterialLayout::Terrain;
    if format.depth_normals
        && !states
            .iter()
            .any(|state| state.phase == MaterialPhase::DepthNormals)
    {
        states.extend(
            module
                .passes
                .iter()
                // Ambient occlusion would draw soft grey shapes over a drawn figure.
                .filter(|state| state.phase == MaterialPhase::Opaque && !stylised_pass(state))
                .map(|state| MaterialPass {
                    phase: MaterialPhase::DepthNormals,
                    instance_filter: state.instance_filter,
                    vertex: state.vertex,
                    vertex_slack: state.vertex_slack,
                    fragment: Some(match state.fragment {
                        Some("terrain_fragment") if terrain => "amper_opaque_normals",
                        Some(fragment) if is_solid(fragment) => "amper_opaque_normals",
                        _ => "depth_normals",
                    }),
                    cull: state.cull,
                    depth_write: true,
                    ..MaterialPass::new(
                        MaterialPhase::DepthNormals,
                        "mesh_vertex",
                        Some("depth_normals"),
                    )
                }),
        );
    }
    if format.capture_mask
        && !states
            .iter()
            .any(|state| state.phase == MaterialPhase::CaptureMask)
    {
        states.extend(
            module
                .passes
                .iter()
                .filter(|state| state.phase == MaterialPhase::Opaque)
                .map(|state| MaterialPass {
                    phase: MaterialPhase::CaptureMask,
                    instance_filter: state.instance_filter,
                    vertex: state.vertex,
                    vertex_slack: state.vertex_slack,
                    fragment: Some("capture_mask"),
                    cull: state.cull,
                    depth_write: true,
                    ..MaterialPass::new(
                        MaterialPhase::CaptureMask,
                        "mesh_vertex",
                        Some("capture_mask"),
                    )
                }),
        );
    }
    states
        .into_iter()
        .filter(|state| {
            (state.phase != MaterialPhase::DepthNormals || format.depth_normals)
                && (state.phase != MaterialPhase::CaptureMask || format.capture_mask)
                && (state.phase != MaterialPhase::VfxCoverage || format.capture_vfx)
                && state.phase != MaterialPhase::SceneDepth
        })
        .collect()
}

/// Whether a module's own WGSL names the scene depth, or may declare a binding of its group under
/// another name: with any group that is not plainly 0 or 1.
fn names_scene_depth(source: &str) -> bool {
    let other_group = |attribute: &str| {
        let attribute = attribute.trim_start();
        let Some(rest) = attribute.strip_prefix("group") else {
            // A comment may hide the name.
            return attribute.starts_with('/');
        };
        let index = (rest.trim_start().strip_prefix('('))
            .and_then(|rest| rest.split_once(')'))
            .map(|(index, _)| index.trim().trim_end_matches(',').trim_end());
        !matches!(index, Some("0" | "0u" | "0i" | "1" | "1u" | "1i"))
    };
    source.contains("scene_depth") || source.split('@').skip(1).any(other_group)
}

/// See [`Program::hides_sky`]. A stencil test only leaves pixels out, which both orders show. A
/// vertex entry of a game may write any depth, such as that of the far plane, and a depth bias may
/// push a surface there.
fn hides_sky(pass: &MaterialPass) -> bool {
    matches!(pass.vertex, "mesh_vertex" | "vegetation_vertex")
        && pass.depth_bias == DepthBiasState::default()
        && pass.fragment.is_some()
        && pass.depth_write
        && pass.blend.is_none()
        && pass.color_write == ColorWrites::ALL
        && matches!(
            pass.depth_compare,
            CompareFunction::Less | CompareFunction::LessEqual
        )
}

/// What decides a pass's pipeline: the pass without its per-draw fields.
fn shared_state(state: &MaterialPass) -> MaterialPass {
    MaterialPass {
        instance_filter: None,
        queue: 0,
        stencil_reference: 0,
        ..state.clone()
    }
}

/// Whether a pass with the shared state `compiled` draws with the pipeline built for `built`.
/// The debug-terms hook only shapes the lazily built debug pipeline.
fn shares_pipeline(built: &MaterialPass, compiled: &MaterialPass) -> bool {
    MaterialPass {
        debug_terms: compiled.debug_terms,
        ..built.clone()
    } == *compiled
}

/// The pipeline layout of a pass in `phase`: the frame group, the material group `layout` and,
/// for the phases that sample the scene, the sample group.
fn pass_layout(
    device: &Device,
    layouts: &Layouts,
    layout: &BindGroupLayout,
    label: &str,
    phase: MaterialPhase,
) -> PipelineLayout {
    let mut groups = vec![Some(&layouts.frame), Some(layout)];
    match phase.scene_textures() {
        0 => {}
        2 => groups.push(Some(&layouts.samples)),
        _ => groups.push(Some(&layouts.transparent_samples)),
    }
    device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &groups,
        immediate_size: 0,
    })
}

#[allow(clippy::too_many_arguments)]
fn material_pipeline(
    ctx: crate::pipeline_stats::PipelineCtx<'_>,
    label: &str,
    shader: &ShaderModule,
    layout: &PipelineLayout,
    format: &GeometryFormat,
    state: &MaterialPass,
    front_face: FrontFace,
    target: bool,
) -> RenderPipeline {
    let shadow = state.phase == MaterialPhase::Shadow;
    let depth_normals = state.phase == MaterialPhase::DepthNormals;
    let mask = matches!(
        state.phase,
        MaterialPhase::CaptureMask | MaterialPhase::VfxCoverage
    );
    // Shadow casters get the preset's rasterizer bias unless the game material
    // already sets its own depth bias on the pass.
    let bias = if shadow
        && state.depth_bias.constant == 0
        && state.depth_bias.slope_scale == 0.0
        && state.depth_bias.clamp == 0.0
    {
        format.shadow_bias
    } else {
        state.depth_bias
    };
    let targets = [Some(ColorTargetState {
        format: if depth_normals || mask {
            TextureFormat::Rgba8Unorm
        } else {
            format.preset.color_format()
        },
        blend: if target {
            // Store zero in alpha for covered samples, independent of material alpha.
            // The resolve averages the remaining clear samples' inverse alpha.
            Some(BlendState {
                color: BlendComponent::REPLACE,
                alpha: BlendComponent {
                    src_factor: BlendFactor::Zero,
                    dst_factor: BlendFactor::Zero,
                    operation: BlendOperation::Add,
                },
            })
        } else {
            state.blend
        },
        write_mask: if target && state.color_write.intersects(ColorWrites::COLOR) {
            state.color_write | ColorWrites::ALPHA
        } else {
            state.color_write
        },
    })];
    ctx.create_render_pipeline(
        crate::pipeline_stats::PipelineOrigin::Materials,
        &RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(layout),
            vertex: VertexState {
                module: shader,
                entry_point: Some(state.vertex),
                buffers: &[Some(VERTEX), Some(Instance::LAYOUT), Some(OUTLINE)],
                compilation_options: Default::default(),
            },
            fragment: state.fragment.map(|name| FragmentState {
                module: shader,
                entry_point: Some(name),
                targets: if shadow { &[] } else { &targets },
                compilation_options: Default::default(),
            }),
            primitive: PrimitiveState {
                front_face,
                cull_mode: state.cull,
                ..Default::default()
            },
            depth_stencil: Some(DepthStencilState {
                format: if shadow || depth_normals || mask {
                    format.shadow
                } else {
                    format.depth
                },
                depth_write_enabled: Some(state.depth_write),
                depth_compare: Some(state.depth_compare),
                stencil: state.stencil.clone(),
                bias,
            }),
            multisample: MultisampleState {
                count: if shadow || depth_normals || mask {
                    1
                } else {
                    format.samples
                },
                ..Default::default()
            },
            multiview_mask: None,
            cache: ctx.cache,
        },
    )
}

fn filtered(binding: u32) -> BindGroupLayoutEntry {
    texture(binding, TextureSampleType::Float { filterable: true })
}

#[derive(Clone)]
pub(crate) struct GpuModel {
    /// Last replacement of the geometry or programs used to resolve static draws.
    pub world_generation: u64,
    pub first_bind_position: glam::Vec3,
    pub meshes: Vec<GpuMesh>,
    stream: Option<std::collections::BTreeMap<u32, StreamTexture>>,
    /// Uploaded texture views by model texture index, kept so a rebuilt renderer
    /// can rebind materials without the CPU pixels.
    textures: BTreeMap<u32, ModelTexture>,
}

#[derive(Clone)]
pub(crate) struct GpuMesh {
    pub part: Option<u8>,
    pub transform: Mat4,
    pub lod: u8,
    pub skinned: bool,
    pub primitives: Vec<GpuPrimitive>,
}

#[derive(Clone)]
pub(crate) struct GpuPrimitive {
    pub vertices: Buffer,
    skin: SkinBlends,
    pub normals: Buffer,
    pub indices: Buffer,
    pub index_format: IndexFormat,
    pub count: u32,
    pub levels: Vec<crate::lod::Level>,
    pub half_extents: glam::Vec3,
    pub center: glam::Vec3,
    /// Radius of the sphere around `center` that holds the primitive's bounds.
    pub radius: f32,
    pub material: BindGroup,
    pub program: usize,
    material_index: Option<u32>,
    /// Material inputs, kept so a rebuilt renderer can rebind this primitive.
    bindings: Box<MaterialBindings>,
}

// Keep the same layout for stylized draws, sky-only PBR and local probes.
// WebGL2 needs individual cube bindings, even for the inactive slots.
#[derive(Clone)]
struct ProbeBindings {
    boxes: Buffer,
    cubes: Vec<TextureView>,
    sky: Option<TextureView>,
    sampler: Sampler,
}

impl ProbeBindings {
    fn new(gpu: &GpuCx<'_>, probes: &[Option<crate::ReflectionProbe>; 4]) -> Self {
        let cube = |size: u32, data: &[u8]| {
            gpu.device
                .create_texture_with_data(
                    gpu.queue,
                    &TextureDescriptor {
                        label: Some("PBR reflection probe"),
                        size: Extent3d {
                            width: size,
                            height: size,
                            depth_or_array_layers: 6,
                        },
                        mip_level_count: size.ilog2() + 1,
                        sample_count: 1,
                        dimension: TextureDimension::D2,
                        format: TextureFormat::Rgba16Float,
                        usage: TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    },
                    util::TextureDataOrder::MipMajor,
                    data,
                )
                .create_view(&TextureViewDescriptor {
                    dimension: Some(TextureViewDimension::Cube),
                    ..Default::default()
                })
        };
        let mut values = [[0f32; 4]; 9];
        let mut cubes = Vec::new();
        for (i, probe) in probes.iter().flatten().enumerate() {
            let b = probe.bounds;
            values[1 + 2 * i] = b.center.extend(b.resolution.ilog2() as f32).to_array();
            values[2 + 2 * i] = b.half_extent.extend(b.blend).to_array();
            cubes.push(cube(b.resolution, &probe.faces));
        }
        values[0][0] = cubes.len() as f32;
        if cubes.is_empty() {
            cubes.push(cube(1, &[0; 48]));
        }
        Self {
            boxes: gpu.device.create_buffer_init(&util::BufferInitDescriptor {
                label: Some("PBR probe boxes"),
                contents: bytemuck::cast_slice(&values),
                usage: BufferUsages::UNIFORM,
            }),
            cubes,
            sky: None,
            sampler: sampler(gpu.device, [AddressMode::ClampToEdge; 2], 1),
        }
    }

    fn bind_sky<'a>(&'a self, entries: &mut Vec<BindGroupEntry<'a>>) {
        entries.push(BindGroupEntry {
            binding: 26,
            resource: BindingResource::Sampler(&self.sampler),
        });
        entries.push(view_entry(30, self.sky.as_ref().unwrap_or(&self.cubes[0])));
    }

    fn bind<'a>(&'a self, entries: &mut Vec<BindGroupEntry<'a>>) {
        entries.push(BindGroupEntry {
            binding: 25,
            resource: self.boxes.as_entire_binding(),
        });
        entries.push(BindGroupEntry {
            binding: 26,
            resource: BindingResource::Sampler(&self.sampler),
        });
        for i in 0..4 {
            entries.push(view_entry(
                27 + i as u32,
                self.cubes
                    .get(i)
                    .or(self.sky.as_ref())
                    .unwrap_or(&self.cubes[0]),
            ));
        }
    }
}

#[derive(Clone)]
pub(crate) struct AssetDefaults {
    environment: ProbeBindings,
    decal_maps: TextureView,
    decal_sampler: Sampler,
    white: TextureView,
    normal: TextureView,
    map_sampler: Sampler,
    anisotropy: u16,
}

impl AssetDefaults {
    pub(crate) fn init_sky(&mut self, gpu: &GpuCx<'_>, preset: crate::Preset) {
        self.environment.sky = Some(crate::sky::cube(gpu, preset));
    }
    pub(crate) fn sky(&self) -> &TextureView {
        self.environment.sky.as_ref().unwrap()
    }
    /// Whether a material samples the cube of [`Self::sky`]. Four local probes take its place.
    pub(crate) fn sky_slot(&self) -> bool {
        self.environment.cubes.len() < 4
    }

    /// Creates fallback material textures, samplers and probe bindings for model uploads.
    /// # Errors
    /// Fails if the decal atlas exceeds the device's texture size or array layer limits.
    pub fn new(
        gpu: &GpuCx<'_>,
        anisotropy: u16,
        setup: &crate::RenderSetup,
    ) -> Result<Self, Error> {
        let pixel = |label, rgba: [u8; 4], format| {
            let image = amper_client_core::heap_scope!(
                Wgpu,
                gpu.device.create_texture(&TextureDescriptor {
                    label: Some(label),
                    size: crate::renderer::extent([1, 1]),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format,
                    usage: TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
            );
            write_image(gpu.queue, &image, 0, [1, 1], &rgba, 4);
            image.create_view(&Default::default())
        };
        Ok(Self {
            environment: ProbeBindings::new(gpu, &setup.pbr_probes),
            decal_maps: setup.decal_view(gpu)?,
            decal_sampler: gpu.device.create_sampler(&SamplerDescriptor {
                mag_filter: FilterMode::Linear,
                min_filter: FilterMode::Linear,
                mipmap_filter: MipmapFilterMode::Linear,
                ..Default::default()
            }),
            white: pixel("white", [255; 4], TextureFormat::Rgba8UnormSrgb),
            normal: pixel(
                "flat normal",
                [128, 128, 255, 255],
                TextureFormat::Rgba8Unorm,
            ),
            map_sampler: sampler(gpu.device, [AddressMode::ClampToEdge; 2], anisotropy),
            anisotropy,
        })
    }
}

#[derive(Clone, Copy)]
enum UploadTextures<'a> {
    /// Views uploaded from the model's CPU pixels, kept for later rebinds.
    Resident(&'a [ModelTexture]),
    /// Views arrive later, one streamed mip at a time.
    Streamed,
}

#[derive(Clone, Default)]
pub(crate) struct ModelStyle {
    pub program: Option<usize>,
    pub edge: [f32; 2],
    pub stylised: Option<Arc<crate::stylised::StylisedModel>>,
}

impl GpuModel {
    /// Builds only bind groups and uniforms. All mesh data and program layouts stay on the base model.
    pub fn variant_bindings(
        &self,
        gpu: &GpuCx<'_>,
        programs: &[Program],
        defaults: &AssetDefaults,
        variant: &crate::MaterialVariant,
        source: Option<(&GpuModel, &Model)>,
    ) -> Vec<Vec<BindGroup>> {
        let get = |index| source.and_then(|(model, _)| model.textures.get(&index));
        self.meshes
            .iter()
            .map(|mesh| {
                mesh.primitives
                    .iter()
                    .map(|part| {
                        let bindings = &part.bindings;
                        let material = source.and_then(|(_, model)| {
                            model.materials.get(part.material_index? as usize)
                        });
                        let maps = material.map_or([None; 5], |m| {
                            [
                                m.base_color_texture,
                                m.normal_texture,
                                if programs[part.program].emissive && !bindings.pbr() {
                                    m.emissive_texture
                                } else {
                                    m.metallic_roughness_texture
                                },
                                m.occlusion_texture,
                                m.emissive_texture,
                            ]
                        });
                        let refs = maps;
                        let overrides = maps.map(|map| map.and_then(|r| get(r.texture)));
                        let maps = std::array::from_fn(|i| {
                            overrides[i].or_else(|| {
                                bindings.textures[i].and_then(|index| self.textures.get(&index))
                            })
                        });
                        // Keep coverage tied to the map actually selected, including
                        // variants that only replace the other texture.
                        let replacement = material.map_or(TeamChannel::Off, |m| {
                            TeamChannel::new(m, programs[part.program].emissive)
                        });
                        let team =
                            if replacement.bound(&overrides) || bindings.team.bound(&overrides) {
                                replacement.active(&overrides)
                            } else {
                                bindings.team
                            };
                        let paint = material.map_or([1.0; 4], |m| m.base_color);
                        let mut values = bindings.values;
                        let mut samplers = bindings.pbr_samplers.clone();
                        if bindings.pbr() {
                            let mut bits = values[4][1] as u8;
                            for (i, map) in refs.iter().enumerate() {
                                if let Some(r) = map.filter(|_| overrides[i].is_some()) {
                                    samplers[i] = Some(gltf_sampler(gpu.device, r));
                                    bits = (bits & !(1 << i)) | (u8::from(r.uv_set == 1) << i);
                                }
                            }
                            values[4][1] = f32::from(bits);
                            if let Some(m) = material.filter(|_| overrides[1].is_some()) {
                                values[4][2] = normal_mode(m);
                            }
                        }
                        for (i, color) in values[0].iter_mut().enumerate() {
                            *color *= paint[i] * variant.tint[i];
                        }
                        let bc5 = maps[1].is_some_and(|map| stores_normal_xy(map.format));
                        let uniform = MaterialBindings::uniform(
                            gpu,
                            values,
                            bc5,
                            bindings.edge,
                            team.active(&maps),
                            bindings.stylised.as_deref(),
                        );
                        bindings.bind_views(
                            gpu,
                            &programs[part.program],
                            defaults,
                            (&uniform, &samplers),
                            maps,
                            |i| {
                                variant
                                    .extra_textures
                                    .get(i)
                                    .copied()
                                    .flatten()
                                    .and_then(get)
                            },
                        )
                    })
                    .collect()
            })
            .collect()
    }

    pub(crate) fn cpu_draw_bytes(&self) -> usize {
        use amper_client_core::vec_bytes;

        vec_bytes(&self.meshes)
            + self
                .meshes
                .iter()
                .map(|mesh| {
                    vec_bytes(&mesh.primitives)
                        + mesh.primitives.len() * size_of::<MaterialBindings>()
                        + mesh
                            .primitives
                            .iter()
                            .map(|p| {
                                vec_bytes(&p.levels)
                                    + p.bindings
                                        .stylised
                                        .as_deref()
                                        .map_or(0, std::mem::size_of_val)
                            })
                            .sum::<usize>()
                })
                .sum::<usize>()
    }

    /// Uploads a complete model and binds its textures and material programs.
    /// # Errors
    /// Fails for invalid texture data or mesh buffers larger than the device allows.
    pub fn upload(
        uploads: &AssetUploads<'_>,
        model: &Model,
        custom: ModelStyle,
        programs: &[Program],
        defaults: &AssetDefaults,
    ) -> Result<Self, Error> {
        let textures = model
            .textures
            .iter()
            .map(|texture| upload_texture(uploads, texture))
            .collect::<Result<Vec<_>, _>>()?;
        Self::upload_meshes(
            uploads,
            model,
            custom,
            programs,
            defaults,
            UploadTextures::Resident(&textures),
        )
    }

    /// Points a static model's primitives at a rebuilt renderer's program and rebinds.
    pub fn rebind_static(
        &mut self,
        gpu: &GpuCx<'_>,
        program: usize,
        programs: &[Program],
        defaults: &AssetDefaults,
    ) {
        for primitive in self.meshes.iter_mut().flat_map(|mesh| &mut mesh.primitives) {
            primitive.program = program;
        }
        self.rebind(gpu, programs, defaults, None);
    }

    /// Uploads mesh geometry while leaving texture mips to arrive incrementally.
    pub fn begin_stream(
        uploads: &AssetUploads<'_>,
        model: &Model,
        custom: ModelStyle,
        programs: &[Program],
        defaults: &AssetDefaults,
    ) -> Result<Self, Error> {
        Self::upload_meshes(
            uploads,
            model,
            custom,
            programs,
            defaults,
            UploadTextures::Streamed,
        )
    }

    fn upload_meshes(
        uploads: &AssetUploads<'_>,
        model: &Model,
        custom: ModelStyle,
        programs: &[Program],
        defaults: &AssetDefaults,
        textures: UploadTextures<'_>,
    ) -> Result<Self, Error> {
        #[cfg(all(target_arch = "wasm32", feature = "load-profile"))]
        let _timer = amper_assets::load_profile::Stage::Upload.time();
        amper_client_core::heap_scope!(Render);
        let material = |primitive: &Primitive| {
            primitive
                .material
                .and_then(|i| model.materials.get(i as usize))
        };
        let parts: BTreeMap<_, _> = model
            .part_names()
            .take(u64::BITS as usize)
            .enumerate()
            .map(|(index, name)| (name, index as u8))
            .collect();
        let meshes = model
            .meshes
            .iter()
            .enumerate()
            .map(|(mesh_index, mesh)| {
                let resolve = |raw: &Primitive| {
                    let mat = material(raw);
                    if let Some(index) = custom.program.filter(|&i| !programs[i].variants) {
                        index
                    } else {
                        let (sided, alpha) =
                            mat.map_or((false, AlphaMode::Opaque), |m| (m.double_sided, m.alpha));
                        let kind = match alpha {
                            AlphaMode::Opaque => 0,
                            AlphaMode::Mask(_) => 1,
                            AlphaMode::Blend => 2,
                        };
                        custom.program.unwrap_or(0) + 2 * kind + usize::from(sided)
                    }
                };
                let has_outline = mesh
                    .primitives
                    .iter()
                    .any(|raw| programs[resolve(raw)].needs_outline_normals);
                let smoothed = has_outline.then(|| crate::outline::smooth_normals(mesh));
                let primitives = mesh
                    .primitives
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| !p.indices.is_empty())
                    .map(|(index, raw)| {
                        let mat = material(raw);
                        let program_index = resolve(raw);
                        GpuPrimitive::upload(
                            uploads,
                            (
                                raw,
                                mesh.skinned,
                                model
                                    .lods
                                    .get(&(mesh_index, index))
                                    .map(Vec::as_slice)
                                    .unwrap_or_default(),
                            ),
                            mat,
                            textures,
                            (
                                program_index,
                                &programs[program_index],
                                custom.edge,
                                custom
                                    .stylised
                                    .as_ref()
                                    .map(|s| s.of(mat.map(|m| m.name.as_str())).values()),
                            ),
                            defaults,
                            smoothed.as_ref().map(|p| p[index].as_slice()),
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(GpuMesh {
                    part: mesh.part_name().and_then(|name| parts.get(name).copied()),
                    transform: mesh.transform,
                    lod: mesh.lod,
                    skinned: mesh.skinned,
                    primitives,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let uploaded = match textures {
            UploadTextures::Resident(textures) => textures
                .iter()
                .enumerate()
                .map(|(index, texture)| (index as u32, texture.clone()))
                .collect(),
            UploadTextures::Streamed => BTreeMap::new(),
        };
        // A skinning matrix includes the inverse bind. Recover the joint's
        // model-space bind position once so its posed world position is exact.
        let first_bind_position = model
            .skin
            .as_ref()
            .and_then(|s| s.joints.first())
            .filter(|j| j.inverse_bind.determinant() != 0.)
            .map_or(glam::Vec3::ZERO, |j| {
                j.inverse_bind.inverse().w_axis.truncate()
            });
        Ok(Self {
            world_generation: 0,
            first_bind_position,
            meshes,
            stream: matches!(textures, UploadTextures::Streamed).then(Default::default),
            textures: uploaded,
        })
    }

    /// Whether the model still holds incremental texture upload state.
    pub fn is_streaming(&self) -> bool {
        self.stream.is_some()
    }

    /// Uploads one streamed mip. If the view changed, returns the bytes written
    /// and the bytes that needed CPU decoding.
    pub fn upload_mip(
        &mut self,
        uploads: &AssetUploads<'_>,
        texture: u32,
        level: u32,
        layout: amper_assets::TextureLayout,
        mip: amper_assets::Mip,
    ) -> Result<Option<(usize, usize)>, Error> {
        #[cfg(all(target_arch = "wasm32", feature = "load-profile"))]
        let _timer = amper_assets::load_profile::Stage::Upload.time();
        amper_client_core::heap_scope!(TextureStream);
        use std::collections::btree_map::Entry;

        let Some(stream) = &mut self.stream else {
            return Ok(None);
        };
        let image = match stream.entry(texture) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let normal = self
                    .meshes
                    .iter()
                    .flat_map(|mesh| &mesh.primitives)
                    .any(|p| p.bindings.is_plain_normal_map(texture));
                entry.insert(StreamTexture::new(uploads.gpu, layout, normal)?)
            }
        };
        image.upload(uploads, level, layout, mip)
    }

    /// Rebinds materials affected by a streamed mip or all materials after a rebuild.
    pub fn rebind(
        &mut self,
        gpu: &GpuCx<'_>,
        programs: &[Program],
        defaults: &AssetDefaults,
        changed: Option<u32>,
    ) {
        let Self {
            meshes,
            stream,
            textures,
            ..
        } = self;
        let get = |index| match stream.as_ref() {
            Some(stream) => stream.get(&index).and_then(|texture| texture.view.as_ref()),
            None => textures.get(&index),
        };
        for primitive in meshes.iter_mut().flat_map(|mesh| &mut mesh.primitives) {
            if changed.is_none_or(|index| primitive.bindings.textures.contains(&Some(index))) {
                primitive.material =
                    primitive
                        .bindings
                        .bind(gpu, &programs[primitive.program], defaults, get);
            }
        }
    }

    /// Ends streaming and retains uploaded texture views for rebinding. Calling again has no
    /// effect.
    pub fn finish_stream(&mut self) {
        if let Some(stream) = self.stream.take() {
            // Keep the uploaded views so a rebuilt renderer can rebind this model.
            self.textures = stream
                .into_iter()
                .filter_map(|(index, texture)| texture.view.map(|view| (index, view)))
                .collect();
        }
    }
}

// Keep the original signed 16-bit precision on each axis that fits, including lightmaps.
fn uv1_scale(coords: &[[f32; 2]]) -> [f32; 2] {
    coords
        .iter()
        .fold([1.; 2], |[x, y], &[u, v]| [u.abs().max(x), v.abs().max(y)])
}

// A draw has one winding. Keep a few distinct indexed blends in case the
// pose collapses the first part of the primitive to hide it.
#[derive(Clone, Default)]
struct SkinBlends {
    required_joints: usize,
    candidates: [([u8; 4], [u8; 4]); 4],
}

impl SkinBlends {
    fn new(raw: &Primitive, lods: &[amper_assets::MeshLod]) -> Self {
        let mut skin = Self::default();
        let mut count = 0;
        for vertex in raw
            .indices
            .iter()
            .chain(lods.iter().flat_map(|lod| lod.indices.iter().copied()))
            .filter_map(|i| raw.vertices.get(i as usize))
        {
            // The shader addresses the entire packed palette. Check every
            // indexed influence, even after the winding samples are full.
            for (index, weight) in vertex.joints.into_iter().zip(vertex.weights) {
                if weight != 0 {
                    skin.required_joints = skin.required_joints.max(usize::from(index) + 1);
                }
            }
            let candidate = (vertex.joints, vertex.weights);
            if count < skin.candidates.len()
                && vertex.weights != [0; 4]
                && !skin.candidates[..count].contains(&candidate)
            {
                skin.candidates[count] = candidate;
                count += 1;
            }
        }
        skin
    }

    fn mirrored(&self, root: Mat4, joints: &[Mat4]) -> bool {
        use amper_assets::occlusion::mirrored;
        // None if neither sign of the volume clears the tolerance.
        let side = |mut placed: Mat4| {
            if mirrored(&placed) {
                return Some(true);
            }
            // A positive volume becomes negative when one axis flips.
            placed.x_axis = -placed.x_axis;
            mirrored(&placed).then_some(false)
        };
        for (indices, weights) in self.candidates {
            if weights == [0; 4] {
                break;
            }
            let total = weights.into_iter().map(f32::from).sum::<f32>();
            let mut blend = Mat4::ZERO;
            for (index, weight) in indices.into_iter().zip(weights) {
                if weight != 0 {
                    blend += joints[usize::from(index)] * (f32::from(weight) / total);
                }
            }
            if let Some(mirrored) = side(root * blend) {
                return mirrored;
            }
        }
        // All of them belong to a hidden part. Ask the joints the rest can follow.
        joints
            .iter()
            .take(self.required_joints)
            .find_map(|joint| side(root * *joint))
            .unwrap_or(false)
    }
}

#[test]
fn collapsed_or_unweighted_corners_do_not_choose_the_visible_face() {
    let mut model = crate::primitives::plane();
    let part = &mut model.meshes[0].primitives[0];
    part.vertices.extend_from_within(0..2);
    part.indices = Indices::U16(vec![0, 1, 2, 3, 4, 5]);
    let root = Mat4::from_scale(glam::Vec3::new(-1., 1., 1.));
    let joints = [Mat4::from_scale(glam::Vec3::ZERO), Mat4::IDENTITY];
    for v in &mut part.vertices[3..] {
        v.joints[0] = 1;
        v.weights[0] = 255;
    }
    for weight in [255, 0] {
        for v in &mut part.vertices[..3] {
            v.weights[0] = weight;
        }
        let skin = SkinBlends::new(part, &[]);
        assert!(skin.mirrored(root, &joints));
        assert!(!skin.mirrored(Mat4::IDENTITY, &joints));
    }
    // A hidden part with more blends than the samples hold comes first.
    let seen = part.vertices[3..].to_vec();
    part.vertices.truncate(3);
    part.vertices.extend_from_within(..);
    for (weight, v) in (1..).zip(&mut part.vertices) {
        v.joints = [0, 2, 0, 0];
        v.weights = [255 - weight, weight, 0, 0];
    }
    part.vertices.extend(seen);
    part.indices = Indices::U16((0..9).collect());
    let hidden = Mat4::from_scale(glam::Vec3::ZERO);
    let joints = [hidden, Mat4::IDENTITY, hidden];
    let skin = SkinBlends::new(part, &[]);
    assert!(skin.mirrored(root, &joints));
    assert!(!skin.mirrored(Mat4::IDENTITY, &joints));
    assert!(!skin.mirrored(root, &[hidden; 3]));
}

impl GpuPrimitive {
    pub(crate) fn required_joints(&self) -> usize {
        self.skin.required_joints
    }

    pub(crate) fn skinned_mirror(&self, root: Mat4, joints: &[Mat4]) -> bool {
        self.skin.mirrored(root, joints)
    }

    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) fn preview_binding(
        &self,
        gpu: &GpuCx<'_>,
        program: &Program,
        defaults: &AssetDefaults,
    ) -> BindGroup {
        let b = &self.bindings;
        b.bind_views(
            gpu,
            program,
            defaults,
            (&b.uniform, &b.pbr_samplers),
            [None; 5],
            |_| None,
        )
    }

    pub(crate) fn preview_layers(&mut self, queue: &wgpu::Queue, m: &amper_assets::Material) {
        let values = layer_values(m.lobes.active(), m.alpha != AlphaMode::Blend);
        self.bindings.values[5..8].copy_from_slice(&values);
        let cloth = cloth_values(m.lobes.active());
        self.bindings.values[8][2..].copy_from_slice(&cloth);
        queue.write_buffer(&self.bindings.uniform, 152, bytemuck::cast_slice(&cloth));
        if m.shading != amper_assets::Shading::Pbr {
            self.bindings.values[7][0] = 0.;
        }
        queue.write_buffer(
            &self.bindings.uniform,
            92,
            bytemuck::bytes_of(&m.lobes.active().transmission_depth),
        );
        let [r, g, b] = m.emissive.map(|x| x * m.emissive_strength);
        let glow = [r, g, b, m.occlusion_strength];
        queue.write_buffer(
            &self.bindings.uniform,
            36,
            bytemuck::bytes_of(&m.normal_scale),
        );
        queue.write_buffer(&self.bindings.uniform, 0, bytemuck::bytes_of(&m.base_color));
        queue.write_buffer(&self.bindings.uniform, 4 * 16, bytemuck::bytes_of(&glow));
        queue.write_buffer(
            &self.bindings.uniform,
            6 * 16,
            bytemuck::cast_slice(&values),
        );
    }

    /// Whether this PBR primitive has both scattering controls enabled.
    pub fn scatters(&self) -> bool {
        self.bindings.pbr() && self.bindings.values[7][0] > 0. && self.bindings.values[7][3] > 0.
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn edge_strengths(&self) -> [f32; 2] {
        self.bindings.edge
    }

    fn upload(
        uploads: &AssetUploads<'_>,
        (raw, skinned, lods): (&Primitive, bool, &[amper_assets::MeshLod]),
        material: Option<&Material>,
        textures: UploadTextures<'_>,
        program: (usize, &Program, [f32; 2], Option<StylisedValues>),
        defaults: &AssetDefaults,
        smoothed: Option<&[[i16; 2]]>,
    ) -> Result<Self, Error> {
        let gpu = uploads.gpu;
        let (program_index, program, edge, stylised) = program;
        let vertices = uploads.buffer(
            "mesh vertices",
            bytemuck::cast_slice(&raw.vertices),
            BufferUsages::VERTEX,
        )?;
        let uv1 = raw.uv1.as_deref().unwrap_or_default();
        let [su, sv] = uv1_scale(uv1);
        let outline_normals = raw
            .vertices
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let [x, y] = smoothed.map_or(v.normal, |normals| normals[i]);
                let [u, v] = uv1.get(i).copied().unwrap_or_default();
                let [u, v] = [u / su, v / sv].map(|f| (f * 32767.).round() as i16);
                [x, y, u, v]
            })
            .collect::<Vec<_>>();
        let normals = uploads.buffer(
            "outline normals",
            bytemuck::cast_slice(&outline_normals),
            BufferUsages::VERTEX,
        )?;
        let (bytes, index_format) = match &raw.indices {
            Indices::U16(data) => (bytemuck::cast_slice(data), IndexFormat::Uint16),
            Indices::U32(data) => (bytemuck::cast_slice(data), IndexFormat::Uint32),
        };
        let mut levels = Vec::new();
        let mut combined = Vec::new();
        if !lods.is_empty() {
            combined.extend_from_slice(bytes);
            let mut start = raw.indices.len() as u32;
            for lod in lods.iter().take(4) {
                if lod.indices.iter().any(|&i| {
                    i as usize >= raw.vertices.len()
                        || (index_format == IndexFormat::Uint16 && i > u16::MAX as u32)
                }) {
                    break;
                }
                if index_format == IndexFormat::Uint16 {
                    combined.extend(lod.indices.iter().flat_map(|&i| (i as u16).to_le_bytes()));
                } else {
                    combined.extend_from_slice(bytemuck::cast_slice(&lod.indices));
                }
                let end = start + lod.indices.len() as u32;
                levels.push(crate::lod::Level {
                    error: lod.error,
                    indices: start..end,
                });
                start = end;
            }
        }
        let indices = uploads.buffer(
            "mesh indices",
            if combined.is_empty() {
                bytes
            } else {
                &combined
            },
            BufferUsages::INDEX,
        )?;
        let get = |index| match textures {
            UploadTextures::Resident(textures) => textures.get(index as usize),
            UploadTextures::Streamed => None,
        };
        let [sx, sy] = raw.uv_scale;
        let [ox, oy] = raw.uv_offset;
        let transforms = [[sx, sy, ox, oy], [su, sv, 0., 0.]];
        let mut bindings = MaterialBindings::new(
            gpu,
            transforms,
            material,
            defaults,
            get,
            program.emissive,
            (edge, stylised),
        );
        let material = bindings.bind(gpu, program, defaults, get);
        Ok(Self {
            vertices,
            skin: if skinned {
                SkinBlends::new(raw, &lods[..levels.len()])
            } else {
                SkinBlends::default()
            },
            normals,
            indices,
            index_format,
            material,
            program: program_index,
            material_index: raw.material,
            count: raw.indices.len() as u32,
            levels,
            half_extents: (raw.bounds.max - raw.bounds.min) * 0.5,
            center: (raw.bounds.min + raw.bounds.max) * 0.5,
            radius: (raw.bounds.max - raw.bounds.min).length() * 0.5,
            bindings: Box::new(bindings),
        })
    }
}

// Opaque white alpha is indistinguishable from full coverage. Only the
// exporter-marked material opts in, even when a model mixes several materials.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TeamChannel {
    Off = 0,
    Base = 1,
    Emission = 2,
}

impl TeamChannel {
    fn new(material: &Material, emissive: bool) -> Self {
        if material.alpha == AlphaMode::Opaque {
            if material.name.ends_with("#team_alpha") && material.base_color_texture.is_some() {
                return Self::Base;
            }
            if emissive
                && material.name.ends_with("#team_mask_alpha")
                && material.emissive_texture.is_some()
            {
                return Self::Emission;
            }
        }
        Self::Off
    }

    fn bound(self, maps: &[Option<&ModelTexture>; 5]) -> bool {
        match self {
            Self::Off => false,
            Self::Base => maps[0].is_some(),
            Self::Emission => maps[2].is_some(),
        }
    }

    // A streamed atlas can still be using the white fallback.
    fn active(self, maps: &[Option<&ModelTexture>; 5]) -> Self {
        if self.bound(maps) { self } else { Self::Off }
    }
}

// The normal map can also carry the coat's XY pair in its blue and alpha channels.
fn normal_mode(material: &Material) -> f32 {
    f32::from(material.normal_texture.is_some()) + f32::from(material.lobes.packed_coat)
}

type StylisedValues = [[f32; 4]; crate::stylised::VALUES];

#[derive(Clone)]
struct MaterialBindings {
    team: TeamChannel,
    active_team: TeamChannel,
    uniform: Buffer,
    values: [[f32; 4]; 9],
    sampler: Sampler,
    emission_sampler: Option<Sampler>,
    pbr_samplers: [Option<Sampler>; 5],
    textures: [Option<u32>; 5],
    bc5_normal: bool,
    edge: [f32; 2],
    stylised: Option<Box<StylisedValues>>,
}

impl MaterialBindings {
    fn pbr(&self) -> bool {
        self.values[4][0] > 0.
    }

    /// Whether `texture` is the normal map and holds one normal. With a packed clearcoat it holds
    /// two, in all four channels, and must not be read as one.
    fn is_plain_normal_map(&self, texture: u32) -> bool {
        self.textures[1] == Some(texture) && self.values[4][2] <= 1.
    }

    fn new<'a>(
        gpu: &GpuCx<'_>,
        [uv, uv1]: [[f32; 4]; 2],
        material: Option<&Material>,
        defaults: &AssetDefaults,
        get: impl Fn(u32) -> Option<&'a ModelTexture>,
        emissive: bool,
        (edge, stylised): ([f32; 2], Option<StylisedValues>),
    ) -> Self {
        let device = gpu.device;
        let color = material.map_or([1.0; 4], |m| m.base_color);
        let params = material.map_or([-1.0, 1.0, 0.0, 1.0], |m| {
            let cutoff = if let AlphaMode::Mask(cutoff) = m.alpha {
                cutoff
            } else {
                -1.0
            };
            [cutoff, m.normal_scale, m.metallic, m.roughness]
        });
        let albedo = material.and_then(|m| m.base_color_texture);
        let normal = material.and_then(|m| m.normal_texture);
        // Stock shading only needs the cutoff. Reuse its remaining slots so
        // streaming, white fallback and variant rebinding use the same layout.
        let pbr =
            stylised.is_some() || material.is_some_and(|m| m.shading == amper_assets::Shading::Pbr);
        let emissive = emissive && !pbr;
        let (params, mask) = if emissive {
            let [r, g, b] =
                material.map_or([0.; 3], |m| m.emissive.map(|c| c * m.emissive_strength));
            (
                [params[0], r, g, b],
                material.and_then(|m| m.emissive_texture),
            )
        } else {
            (params, material.and_then(|m| m.metallic_roughness_texture))
        };
        let bc5_normal = normal
            .and_then(|reference| get(reference.texture))
            .is_some_and(|texture| stores_normal_xy(texture.format));
        let mut maps = [albedo, normal, mask, None, None];
        let mut glow_ao = [0.; 4];
        if let Some(m) = material.filter(|_| pbr) {
            maps[3] = m.occlusion_texture;
            maps[4] = m.emissive_texture;
            let [r, g, b] = m.emissive.map(|c| c * m.emissive_strength);
            glow_ao = [r, g, b, m.occlusion_strength];
        }
        let uv_sets = maps.iter().enumerate().fold(0u8, |bits, (i, map)| {
            bits | (u8::from(map.is_some_and(|r| r.uv_set == 1)) << i)
        });
        let mode = [
            f32::from(pbr),
            f32::from(uv_sets),
            material.map_or(0., normal_mode),
            material.map_or(0., |m| m.lobes.transmission_depth.clamp(0., 1.)),
        ];
        let l = material.map(|m| m.lobes.active()).unwrap_or_default();
        let [coat, grain, scatter] =
            layer_values(l, material.is_some_and(|m| m.alpha != AlphaMode::Blend));
        let mut uv1 = uv1;
        uv1[2..].copy_from_slice(&cloth_values(l));
        let values = [color, uv, params, glow_ao, mode, coat, grain, scatter, uv1];
        let textures = maps.map(|reference| reference.map(|r| r.texture));
        let team = material.map_or(TeamChannel::Off, |m| TeamChannel::new(m, emissive));
        let active_team = if team == TeamChannel::Off {
            TeamChannel::Off
        } else {
            team.active(&textures.map(|index| index.and_then(&get)))
        };
        let uniform = Self::uniform(
            gpu,
            values,
            bc5_normal,
            edge,
            active_team,
            stylised.as_ref(),
        );
        let wrap = |r: amper_assets::TextureRef| {
            r.wrap.map(|mode| match mode {
                Wrap::Repeat => AddressMode::Repeat,
                Wrap::Mirror => AddressMode::MirrorRepeat,
                Wrap::Clamp => AddressMode::ClampToEdge,
            })
        };
        let base_wrap = albedo.map_or([AddressMode::Repeat; 2], wrap);
        let emission_sampler = mask
            .filter(|_| emissive)
            .map(|r| sampler(device, wrap(r), defaults.anisotropy));
        Self {
            team,
            active_team,
            uniform,
            values,
            sampler: sampler(device, base_wrap, defaults.anisotropy),
            emission_sampler,
            pbr_samplers: maps.map(|map| map.filter(|_| pbr).map(|r| gltf_sampler(device, r))),
            textures,
            bc5_normal,
            edge,
            stylised: stylised.map(Box::new),
        }
    }

    fn uniform(
        gpu: &GpuCx<'_>,
        [color, uv, params, glow_ao, mode, coat, grain, scatter, uv1]: [[f32; 4]; 9],
        bc5_normal: bool,
        edge: [f32; 2],
        team: TeamChannel,
        stylised: Option<&StylisedValues>,
    ) -> Buffer {
        let flags = [
            f32::from(bc5_normal),
            edge[0],
            edge[1],
            f32::from(team as u8),
        ];
        amper_client_core::heap_scope!(Wgpu);
        let data = [
            color, uv, params, flags, glow_ao, mode, coat, grain, scatter, uv1,
        ];
        let buffer = gpu.device.create_buffer(&BufferDescriptor {
            label: Some("material parameters"),
            size: (std::mem::size_of_val(&data) + stylised.map_or(0, std::mem::size_of_val)) as u64,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.queue
            .write_buffer(&buffer, 0, bytemuck::cast_slice(&data));
        if let Some(values) = stylised {
            let after = std::mem::size_of_val(&data) as u64;
            gpu.queue
                .write_buffer(&buffer, after, bytemuck::cast_slice(values));
        }
        buffer
    }

    fn bind<'a>(
        &mut self,
        gpu: &GpuCx<'_>,
        program: &Program,
        defaults: &AssetDefaults,
        get: impl Fn(u32) -> Option<&'a ModelTexture>,
    ) -> BindGroup {
        let maps = self.textures.map(|reference| reference.and_then(&get));
        let bc5_normal = maps[1].is_some_and(|map| stores_normal_xy(map.format));
        let team = self.team.active(&maps);
        if bc5_normal != self.bc5_normal || team != self.active_team {
            let flags = [
                f32::from(bc5_normal),
                self.edge[0],
                self.edge[1],
                f32::from(team as u8),
            ];
            amper_client_core::heap_scope!(
                Wgpu,
                gpu.queue.write_buffer(
                    &self.uniform,
                    3 * size_of::<[f32; 4]>() as u64,
                    bytemuck::bytes_of(&flags),
                )
            );
            self.bc5_normal = bc5_normal;
            self.active_team = team;
        }
        self.bind_views(
            gpu,
            program,
            defaults,
            (&self.uniform, &self.pbr_samplers),
            maps,
            |_| None,
        )
    }

    fn bind_views<'a>(
        &self,
        gpu: &GpuCx<'_>,
        program: &Program,
        defaults: &AssetDefaults,
        (uniform, samplers): (&Buffer, &[Option<Sampler>; 5]),
        maps: [Option<&ModelTexture>; 5],
        extra: impl Fn(usize) -> Option<&'a ModelTexture>,
    ) -> BindGroup {
        let [albedo, normal, mask, ao, glow] =
            maps.map(|texture| texture.map(|texture| &texture.view));
        let mut entries = vec![
            BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            view_entry(1, albedo.unwrap_or(&defaults.white)),
            view_entry(2, normal.unwrap_or(&defaults.normal)),
            view_entry(3, mask.unwrap_or(&defaults.white)),
            BindGroupEntry {
                binding: 4,
                resource: BindingResource::Sampler(samplers[0].as_ref().unwrap_or(&self.sampler)),
            },
            BindGroupEntry {
                binding: 5,
                resource: BindingResource::Sampler(
                    samplers[2]
                        .as_ref()
                        .or(self.emission_sampler.as_ref())
                        .unwrap_or(&defaults.map_sampler),
                ),
            },
        ];
        if program.material_layout == MaterialLayout::CustomSky {
            defaults.environment.bind_sky(&mut entries);
        }
        if !program.material_layout.custom() {
            defaults.environment.bind(&mut entries);
            entries.push(view_entry(31, &defaults.decal_maps));
            entries.push(BindGroupEntry {
                binding: 32,
                resource: BindingResource::Sampler(&defaults.decal_sampler),
            });
            if program.material_layout == MaterialLayout::Stock {
                entries.push(view_entry(20, ao.unwrap_or(&defaults.white)));
                entries.push(view_entry(21, glow.unwrap_or(&defaults.white)));
            }
            entries.extend(
                [1, 3, 4]
                    .map(|index| &samplers[index])
                    .into_iter()
                    .enumerate()
                    .map(|(i, s)| BindGroupEntry {
                        binding: 22 + i as u32,
                        resource: BindingResource::Sampler(s.as_ref().unwrap_or(&self.sampler)),
                    }),
            );
        }
        entries.extend(
            program.extra.iter().enumerate().map(|(i, fallback)| {
                view_entry(i as u32 + 6, extra(i).map_or(fallback, |t| &t.view))
            }),
        );
        gpu.device.create_bind_group(&BindGroupDescriptor {
            label: Some("material inputs"),
            layout: &program.layout,
            entries: &entries,
        })
    }
}

pub(crate) fn view_entry(binding: u32, view: &TextureView) -> BindGroupEntry<'_> {
    BindGroupEntry {
        binding,
        resource: BindingResource::TextureView(view),
    }
}

fn gltf_sampler(device: &Device, map: amper_assets::TextureRef) -> Sampler {
    use amper_assets::Filter::*;
    let [u, v] = map.wrap.map(|mode| match mode {
        Wrap::Repeat => AddressMode::Repeat,
        Wrap::Mirror => AddressMode::MirrorRepeat,
        Wrap::Clamp => AddressMode::ClampToEdge,
    });
    let min = map.min_filter.unwrap_or(LinearMipmapLinear);
    device.create_sampler(&SamplerDescriptor {
        address_mode_u: u,
        address_mode_v: v,
        mag_filter: if map.mag_filter == Some(Nearest) {
            FilterMode::Nearest
        } else {
            FilterMode::Linear
        },
        min_filter: match min {
            Nearest | NearestMipmapNearest | NearestMipmapLinear => FilterMode::Nearest,
            _ => FilterMode::Linear,
        },
        mipmap_filter: match min {
            NearestMipmapLinear | LinearMipmapLinear => MipmapFilterMode::Linear,
            _ => MipmapFilterMode::Nearest,
        },
        lod_max_clamp: if matches!(min, Nearest | Linear) {
            0.
        } else {
            32.
        },
        ..Default::default()
    })
}

fn sampler(device: &Device, wrap: [AddressMode; 2], anisotropy: u16) -> Sampler {
    device.create_sampler(&SamplerDescriptor {
        address_mode_u: wrap[0],
        address_mode_v: wrap[1],
        mag_filter: FilterMode::Linear,
        min_filter: FilterMode::Linear,
        mipmap_filter: MipmapFilterMode::Linear,
        anisotropy_clamp: anisotropy,
        ..Default::default()
    })
}

#[derive(Clone)]
pub(crate) struct ModelTexture {
    view: TextureView,
    format: TextureFormat,
}

#[derive(Clone)]
struct StreamTexture {
    image: Texture,
    view: Option<ModelTexture>,
    layout: amper_assets::TextureLayout,
    base: u32,
    next: u32,
    usage: amper_assets::TextureUsage,
    half: bool,
}

impl StreamTexture {
    fn new(
        gpu: &GpuCx<'_>,
        layout: amper_assets::TextureLayout,
        normal: bool,
    ) -> Result<Self, Error> {
        use amper_assets::TextureUsage;
        layout.format.byte_len(layout.width, layout.height)?;
        if !(1..=layout.width.max(layout.height).ilog2() + 1).contains(&layout.levels) {
            return Err("invalid stream mip count".into());
        }
        let compressed = layout.format.is_block_compressed();
        let gpu_format = gpu_texture_format(layout.format);
        let unsupported =
            compressed && !(gpu.device.features()).contains(gpu_format.required_features());
        let half = unsupported && layout.levels == 1;
        let dimensions = |level: u32| {
            let shift = level + u32::from(half);
            [
                (layout.width >> shift).max(1),
                (layout.height >> shift).max(1),
            ]
        };
        let max = crate::renderer::content_limit(gpu.device);
        let base = (u32::from(unsupported && !half)..layout.levels)
            .find(|&level| dimensions(level).into_iter().all(|edge| edge <= max))
            .ok_or("stream has no mip that fits the adapter")?;
        let size = dimensions(base);
        let block = layout.format.block_edge();
        let decode = unsupported || size.iter().any(|edge| !edge.is_multiple_of(block));
        let format = if decode {
            if layout.format.is_srgb() {
                TextureFormat::Rgba8UnormSrgb
            } else {
                TextureFormat::Rgba8Unorm
            }
        } else {
            gpu_format
        };
        let usage = if layout.format.is_srgb() {
            TextureUsage::Color
        } else if normal {
            TextureUsage::Normal
        } else {
            TextureUsage::Data
        };
        Ok(Self {
            image: create_model_texture(
                gpu.device,
                "streamed texture",
                size,
                layout.levels - base,
                format,
            ),
            view: None,
            layout,
            base,
            next: layout.levels,
            usage,
            half,
        })
    }

    fn upload(
        &mut self,
        uploads: &AssetUploads<'_>,
        level: u32,
        layout: amper_assets::TextureLayout,
        mip: amper_assets::Mip,
    ) -> Result<Option<(usize, usize)>, Error> {
        if layout != self.layout || self.next.checked_sub(1) != Some(level) {
            return Err("unexpected stream mip level or layout".into());
        }
        self.next = level;
        if level < self.base {
            return Ok(None);
        }
        if mip.width != (layout.width >> level).max(1)
            || mip.height != (layout.height >> level).max(1)
            || mip.bytes.len() != layout.format.byte_len(mip.width, mip.height)?
        {
            return Err("invalid stream mip dimensions".into());
        }
        let format = self.image.format();
        let decoded;
        let decoded_bytes;
        let mip = if format != gpu_texture_format(layout.format) {
            let source = amper_assets::Texture {
                name: String::new(),
                usage: self.usage,
                format: layout.format,
                mips: vec![mip],
            };
            decoded = if self.half {
                source.to_rgba8_half()?
            } else {
                source.to_rgba8_full()?
            };
            decoded_bytes = decoded.mips[0].bytes.len();
            &decoded.mips[0]
        } else {
            decoded_bytes = 0;
            &mip
        };
        let base_mip_level = level - self.base;
        uploads.mip(&self.image, base_mip_level, mip);
        self.view = Some(ModelTexture {
            view: self.image.create_view(&TextureViewDescriptor {
                base_mip_level,
                mip_level_count: Some(layout.levels - level),
                ..Default::default()
            }),
            format,
        });
        Ok(Some((mip.bytes.len(), decoded_bytes)))
    }
}

fn gpu_texture_format(format: amper_assets::TextureFormat) -> TextureFormat {
    use amper_assets::TextureFormat as AssetFormat;
    match format {
        AssetFormat::Rgba8 => TextureFormat::Rgba8Unorm,
        AssetFormat::Rgba8Srgb => TextureFormat::Rgba8UnormSrgb,
        AssetFormat::Bc1 | AssetFormat::Bc1Alpha => TextureFormat::Bc1RgbaUnorm,
        AssetFormat::Bc1Srgb | AssetFormat::Bc1AlphaSrgb => TextureFormat::Bc1RgbaUnormSrgb,
        AssetFormat::Bc3 => TextureFormat::Bc3RgbaUnorm,
        AssetFormat::Bc3Srgb => TextureFormat::Bc3RgbaUnormSrgb,
        AssetFormat::Bc4 => TextureFormat::Bc4RUnorm,
        AssetFormat::Bc5 => TextureFormat::Bc5RgUnorm,
        AssetFormat::Bc7 => TextureFormat::Bc7RgbaUnorm,
        AssetFormat::Bc7Srgb => TextureFormat::Bc7RgbaUnormSrgb,
        AssetFormat::Astc4x4 => astc(AstcBlock::B4x4, AstcChannel::Unorm),
        AssetFormat::Astc4x4Srgb => astc(AstcBlock::B4x4, AstcChannel::UnormSrgb),
        AssetFormat::Astc5x5 => astc(AstcBlock::B5x5, AstcChannel::Unorm),
        AssetFormat::Astc5x5Srgb => astc(AstcBlock::B5x5, AstcChannel::UnormSrgb),
    }
}

fn astc(block: AstcBlock, channel: AstcChannel) -> TextureFormat {
    TextureFormat::Astc { block, channel }
}

/// Whether a normal map of this format holds only X and Y, so the shader works out Z.
fn stores_normal_xy(format: TextureFormat) -> bool {
    matches!(
        format,
        TextureFormat::Bc5RgUnorm | TextureFormat::Astc { .. }
    )
}

/// Uploads one texture for a holder that tracks its own GPU copy.
pub(crate) fn upload_view(
    uploads: &AssetUploads<'_>,
    source: &amper_assets::Texture,
) -> Result<TextureView, Error> {
    Ok(upload_texture(uploads, source)?.view)
}

fn upload_texture(
    uploads: &AssetUploads<'_>,
    source: &amper_assets::Texture,
) -> Result<ModelTexture, Error> {
    write_texture(
        uploads,
        source,
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        None,
    )
}

// Validate the entire mip chain before touching an existing binding.
#[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
pub(crate) fn refresh_view(
    uploads: &AssetUploads<'_>,
    source: &amper_assets::Texture,
    view: &TextureView,
) -> Result<(), Error> {
    write_texture(uploads, source, Some(view)).map(drop)
}

fn write_texture(
    uploads: &AssetUploads<'_>,
    source: &amper_assets::Texture,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))] existing: Option<
        &TextureView,
    >,
) -> Result<ModelTexture, Error> {
    #[cfg(all(target_arch = "wasm32", feature = "load-profile"))]
    let _timer = amper_assets::load_profile::Stage::Upload.time();
    amper_client_core::heap_scope!(TextureStream);
    let gpu = uploads.gpu;
    let (source, first) = uploadable(gpu.device, Cow::Borrowed(source))?;
    let format = gpu_texture_format(source.format);
    let mips = &source.mips[first..];
    let base = &mips[0];
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    if let Some(view) = existing {
        let image = view.texture();
        if image.width() != base.width
            || image.height() != base.height
            || image.format() != format
            || image.mip_level_count() != mips.len() as u32
        {
            return Err(format!(
                "{}: module texture reload requires the same dimensions, mip count and format",
                source.name
            )
            .into());
        }
        for (level, mip) in mips.iter().enumerate() {
            uploads.mip(image, level as u32, mip);
        }
        return Ok(ModelTexture {
            view: view.clone(),
            format,
        });
    }
    let image = create_model_texture(
        gpu.device,
        &source.name,
        [base.width, base.height],
        mips.len() as u32,
        format,
    );
    for (level, mip) in mips.iter().enumerate() {
        uploads.mip(&image, level as u32, mip);
    }
    Ok(ModelTexture {
        view: image.create_view(&Default::default()),
        format,
    })
}

/// What a device takes of a model's textures.
#[derive(Clone, Copy)]
pub(crate) struct TextureCaps {
    features: Features,
    max_edge: u32,
}

/// What `device` takes of a model's textures, for `Assets::set_texture_support`.
pub fn texture_support(device: &Device) -> amper_assets::TextureSupport {
    let caps = TextureCaps::new(device);
    amper_assets::TextureSupport {
        bc: caps.features.contains(Features::TEXTURE_COMPRESSION_BC),
        astc: caps.features.contains(Features::TEXTURE_COMPRESSION_ASTC),
        max_edge: caps.max_edge,
    }
}

/// How a compressed texture is decoded on the CPU for a device that cannot take it.
enum CpuDecode {
    /// From its second level on, or its only level at half the size.
    Half,
    Full,
}

impl TextureCaps {
    pub(crate) fn new(device: &Device) -> Self {
        Self {
            features: device.features(),
            max_edge: crate::renderer::content_limit(device),
        }
    }

    fn first_fitting(self, mips: &[amper_assets::Mip]) -> Option<usize> {
        mips.iter()
            .position(|mip| mip.width <= self.max_edge && mip.height <= self.max_edge)
    }

    fn decode(self, texture: &amper_assets::Texture) -> Option<CpuDecode> {
        if !texture.format.is_block_compressed() {
            return None;
        }
        let needed = gpu_texture_format(texture.format).required_features();
        if !self.features.contains(needed) {
            return Some(CpuDecode::Half);
        }
        // WebGPU requires the top-level dimensions of a compressed texture to be block-aligned.
        let block = texture.format.block_edge();
        let top = &texture.mips[self.first_fitting(&texture.mips)?];
        (!top.width.is_multiple_of(block) || !top.height.is_multiple_of(block))
            .then_some(CpuDecode::Full)
    }

    /// The RGBA8 bytes of the levels an upload decodes, or `None` for a texture that uploads as
    /// it is.
    pub fn decoded_bytes(self, texture: &amper_assets::Texture) -> Option<usize> {
        let skipped = match self.decode(texture)? {
            CpuDecode::Half => usize::from(texture.mips.len() > 1),
            CpuDecode::Full => 0,
        };
        let levels = texture.mips.iter().skip(skipped);
        Some(
            levels
                .map(|mip| mip.width as usize * mip.height as usize * 4)
                .sum(),
        )
    }
}

/// The texture in a format `device` takes, with its first level that fits, once the whole chain
/// below that level is valid.
fn uploadable<'a>(
    device: &Device,
    mut source: Cow<'a, amper_assets::Texture>,
) -> Result<(Cow<'a, amper_assets::Texture>, usize), Error> {
    let caps = TextureCaps::new(device);
    match caps.decode(&source) {
        Some(CpuDecode::Half) => source = Cow::Owned(source.to_rgba8_half()?),
        Some(CpuDecode::Full) => source = Cow::Owned(source.to_rgba8_full()?),
        None => {}
    }
    let first = caps
        .first_fitting(&source.mips)
        .ok_or_else(|| format!("{} has no mip that fits the adapter", source.name))?;
    let mips = &source.mips[first..];
    let base = &mips[0];
    let format = gpu_texture_format(source.format);
    let (bw, bh) = format.block_dimensions();
    let block_bytes = format.block_copy_size(None).expect("color block size");
    if base.width == 0
        || base.height == 0
        || mips.len() > base.width.max(base.height).ilog2() as usize + 1
    {
        return Err(format!("{} has invalid mip dimensions", source.name).into());
    }
    for (level, mip) in mips.iter().enumerate() {
        if (base.width >> level).max(1) != mip.width
            || (base.height >> level).max(1) != mip.height
            || u64::from(mip.width.div_ceil(bw))
                * u64::from(mip.height.div_ceil(bh))
                * u64::from(block_bytes)
                != mip.bytes.len() as u64
        {
            return Err(format!("{} has invalid mip {level}", source.name).into());
        }
    }
    Ok((source, first))
}

/// A texture on its way to the GPU, at most 4 MiB a step. It gives the texture [`upload_view`]
/// gives. Of pixels it owns, it lets go of each level once it is written.
pub(crate) struct TextureUpload {
    /// The pixels, unless the caller keeps them and hands them to each step.
    source: Option<amper_assets::Texture>,
    /// The level of the pixels that is level zero of `image`.
    first: usize,
    image: Texture,
    level: u32,
    /// Block rows of `level` that are written.
    row: u32,
}

impl TextureUpload {
    /// Creates the texture. Its pixels follow in steps.
    pub fn new(uploads: &AssetUploads<'_>, source: amper_assets::Texture) -> Result<Self, Error> {
        let device = uploads.gpu.device;
        let (source, first) = uploadable(device, Cow::Owned(source))?;
        let mut upload = Self::begin(device, &source, first);
        upload.source = Some(source.into_owned());
        Ok(upload)
    }

    /// As [`new`](Self::new), but the caller hands the levels of `source` to each step. Only
    /// pixels the device cannot take are converted, and then owned.
    fn of(uploads: &AssetUploads<'_>, source: &amper_assets::Texture) -> Result<Self, Error> {
        let device = uploads.gpu.device;
        let (source, first) = uploadable(device, Cow::Borrowed(source))?;
        let mut upload = Self::begin(device, &source, first);
        if let Cow::Owned(converted) = source {
            upload.source = Some(converted);
        }
        Ok(upload)
    }

    fn begin(device: &Device, source: &amper_assets::Texture, first: usize) -> Self {
        amper_client_core::heap_scope!(TextureStream);
        let base = &source.mips[first];
        Self {
            source: None,
            first,
            image: create_model_texture(
                device,
                &source.name,
                [base.width, base.height],
                (source.mips.len() - first) as u32,
                gpu_texture_format(source.format),
            ),
            level: 0,
            row: 0,
        }
    }

    /// Writes the next rows. Returns the view with the last ones, and is not called again then.
    pub fn step(&mut self, uploads: &AssetUploads<'_>) -> Option<TextureView> {
        self.write(uploads, &[]).1
    }

    /// Writes the next rows, from `shared` unless the pixels are its own. Returns their bytes,
    /// and the view with the last ones.
    fn write(
        &mut self,
        uploads: &AssetUploads<'_>,
        shared: &[amper_assets::Mip],
    ) -> (usize, Option<TextureView>) {
        #[cfg(all(target_arch = "wasm32", feature = "load-profile"))]
        let _timer = amper_assets::load_profile::Stage::Upload.time();
        amper_client_core::heap_scope!(TextureStream);
        let level = self.first + self.level as usize;
        let mips = self
            .source
            .as_ref()
            .map_or(shared, |own| own.mips.as_slice());
        let (mip, last) = (&mips[level], level + 1 == mips.len());
        let format = self.image.format();
        let (bw, bh) = format.block_dimensions();
        let row_bytes = mip.width.div_ceil(bw) * format.block_copy_size(None).unwrap();
        let rows = mip.height.div_ceil(bh);
        let step = (AssetUploads::MAX_STAGING_BYTES as u32 / row_bytes).max(1);
        let end = rows.min(self.row + step);
        uploads.mip_rows(&self.image, self.level, mip, self.row..end);
        let bytes = ((end - self.row) * row_bytes) as usize;
        if end < rows {
            self.row = end;
            return (bytes, None);
        }
        if let Some(own) = &mut self.source {
            own.mips[level].bytes = Vec::new();
        }
        self.level += 1;
        self.row = 0;
        (
            bytes,
            last.then(|| self.image.create_view(&Default::default())),
        )
    }
}

/// A model on its way to the GPU over several frames: its textures first, at most 4 MiB a step,
/// then its meshes. It is no [`GpuModel`] before that, so nothing can draw half of it. The
/// textures that are done need no pixels any more.
pub(crate) struct ModelUpload {
    textures: Vec<ModelTexture>,
    current: Option<TextureUpload>,
    /// Vertices the model had at the start.
    vertices: usize,
}

fn vertices(model: &Model) -> usize {
    let primitives = model.meshes.iter().flat_map(|mesh| &mesh.primitives);
    primitives.map(|primitive| primitive.vertices.len()).sum()
}

impl ModelUpload {
    /// Starts an upload of `model` that goes on over several frames.
    pub fn new(model: &Model) -> Self {
        Self {
            textures: Vec::with_capacity(model.textures.len()),
            current: None,
            vertices: vertices(model),
        }
    }

    /// Whether only the meshes are left.
    pub fn has_textures(&self, model: &Model) -> bool {
        self.textures.len() == model.textures.len()
    }

    /// Whether the model still holds what is left to upload.
    pub fn can_go_on(&self, model: &Model) -> bool {
        let converted = self
            .current
            .as_ref()
            .is_some_and(|now| now.source.is_some());
        vertices(model) == self.vertices
            && model
                .textures
                .get(self.textures.len())
                .is_none_or(|next| converted || next.mips.iter().all(|mip| !mip.bytes.is_empty()))
    }

    /// Writes the next rows of a texture. Returns their bytes, and which texture they completed.
    /// # Errors
    /// Fails for invalid texture data.
    pub fn step(
        &mut self,
        uploads: &AssetUploads<'_>,
        model: &Model,
    ) -> Result<(usize, Option<u32>), Error> {
        let index = self.textures.len();
        let source = &model.textures[index];
        let mut now = match self.current.take() {
            Some(now) => now,
            None => TextureUpload::of(uploads, source)?,
        };
        let (bytes, view) = now.write(uploads, &source.mips);
        let Some(view) = view else {
            self.current = Some(now);
            return Ok((bytes, None));
        };
        let format = now.image.format();
        self.textures.push(ModelTexture { view, format });
        Ok((bytes, Some(index as u32)))
    }

    /// Uploads the meshes and binds the textures, all of which are there.
    /// # Errors
    /// Fails for mesh buffers larger than the device allows.
    pub fn finish(
        self,
        uploads: &AssetUploads<'_>,
        model: &Model,
        custom: ModelStyle,
        programs: &[Program],
        defaults: &AssetDefaults,
    ) -> Result<GpuModel, Error> {
        GpuModel::upload_meshes(
            uploads,
            model,
            custom,
            programs,
            defaults,
            UploadTextures::Resident(&self.textures),
        )
    }
}

fn create_model_texture(
    device: &Device,
    label: &str,
    size: [u32; 2],
    mip_level_count: u32,
    format: TextureFormat,
) -> Texture {
    amper_client_core::heap_scope!(Wgpu);
    device.create_texture(&TextureDescriptor {
        label: Some(label),
        size: crate::renderer::extent(size),
        mip_level_count,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format,
        usage: {
            let usage = TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING;
            // The live-reload test reads back a texel through the original binding.
            #[cfg(all(test, debug_assertions, feature = "dev", target_os = "linux"))]
            let usage = usage | TextureUsages::COPY_SRC;
            usage
        },
        view_formats: &[],
    })
}

// Both upload paths round the allocation up, including an odd number of 16-bit indices.
fn mesh_buffer_size(label: &str, bytes: usize, limit: u64) -> Result<u64, Error> {
    let size = (bytes as u64)
        .checked_next_multiple_of(COPY_BUFFER_ALIGNMENT)
        .ok_or("mesh buffer size overflow")?;
    if size > limit {
        return Err(format!("{label} needs {size} bytes, device buffer limit is {limit}").into());
    }
    Ok(size)
}

#[test]
fn mesh_buffers_fit_at_the_limit_but_not_one_element_above() {
    for stride in [
        size_of::<Vertex>(),
        size_of::<[i16; 4]>(),
        size_of::<u16>(),
        size_of::<u32>(),
    ] {
        let bytes = 4 * stride;
        let limit = bytes as u64;
        assert_eq!(mesh_buffer_size("mesh", bytes, limit).unwrap(), limit);
        assert!(mesh_buffer_size("mesh", bytes + stride, limit).is_err());
    }
    assert_eq!(mesh_buffer_size("indices", 6, 8).unwrap(), 8);
    assert!(mesh_buffer_size("indices", 6, 6).is_err());
}

/// Fills a buffer made with `mapped_at_creation`. Mapping fails when the device refused the
/// allocation. The device has then reported the cause itself.
pub(crate) fn fill_mapped(buffer: &Buffer, contents: &[u8]) -> Result<(), MapRangeError> {
    buffer
        .get_mapped_range_mut(..)?
        .slice(..contents.len())
        .copy_from_slice(contents);
    buffer.unmap();
    Ok(())
}

/// Batches asset uploads on GL, where wgpu can use a Rust heap allocation for
/// each queued write. Normal frame writes still share the frame submission.
pub(crate) struct AssetUploads<'a> {
    pub gpu: &'a GpuCx<'a>,
    budget: &'a AssetUploadBudget,
}

pub(crate) struct AssetUploadBudget(Option<AtomicUsize>);

impl AssetUploadBudget {
    /// Tracks outstanding staging bytes on GL devices, where uploads need periodic submission.
    pub fn new(device: &Device) -> Self {
        Self((device.adapter_info().backend == Backend::Gl).then(|| AtomicUsize::new(0)))
    }
}

impl<'a> AssetUploads<'a> {
    /// The most bytes that wait in staging memory before they are submitted.
    pub const MAX_STAGING_BYTES: usize = 4 * 1024 * 1024;

    /// Pairs an upload queue with the staging budget shared by asset transfers.
    pub fn new(gpu: &'a GpuCx<'a>, budget: &'a AssetUploadBudget) -> Self {
        Self { gpu, budget }
    }

    fn reserve(&self, bytes: usize) {
        if let Some(pending) = &self.budget.0 {
            let mut outstanding = pending.load(Relaxed);
            if outstanding + bytes > Self::MAX_STAGING_BYTES {
                self.gpu.queue.submit([]);
                outstanding = 0;
            }
            pending.store(outstanding + bytes, Relaxed);
        }
    }

    /// Uploads data whose size a game decides. A refused allocation is an error, not a panic.
    pub(crate) fn buffer(
        &self,
        label: &str,
        contents: &[u8],
        usage: BufferUsages,
    ) -> Result<Buffer, Error> {
        amper_client_core::heap_scope!(Wgpu);
        let size = mesh_buffer_size(
            label,
            contents.len(),
            self.gpu.device.limits().max_buffer_size,
        )?;
        if self.budget.0.is_none() && !cfg!(target_arch = "wasm32") {
            let buffer = self.gpu.device.create_buffer(&BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation: size != 0,
            });
            if size != 0 {
                fill_mapped(&buffer, contents)?;
            }
            return Ok(buffer);
        }

        const ALIGN: usize = COPY_BUFFER_ALIGNMENT as usize;
        let buffer = self.gpu.device.create_buffer(&BufferDescriptor {
            label: Some(label),
            size,
            usage: usage | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut offset = 0;
        for chunk in contents.chunks(Self::MAX_STAGING_BYTES) {
            let aligned = chunk.len().next_multiple_of(ALIGN);
            self.reserve(aligned);
            let queue = self.gpu.queue;
            if aligned == chunk.len() {
                queue.write_buffer(&buffer, offset, chunk);
            } else {
                let (head, tail) = chunk.split_at(chunk.len() / ALIGN * ALIGN);
                if !head.is_empty() {
                    queue.write_buffer(&buffer, offset, head);
                }
                let mut padding = [0; ALIGN];
                padding[..tail.len()].copy_from_slice(tail);
                queue.write_buffer(&buffer, offset + head.len() as u64, &padding);
            }
            offset += aligned as u64;
        }
        Ok(buffer)
    }

    fn mip(&self, image: &Texture, level: u32, mip: &amper_assets::Mip) {
        let (_, bh) = image.format().block_dimensions();
        self.mip_rows(image, level, mip, 0..mip.height.div_ceil(bh));
    }

    /// Writes some block rows of a level.
    fn mip_rows(
        &self,
        image: &Texture,
        level: u32,
        mip: &amper_assets::Mip,
        block_rows: std::ops::Range<u32>,
    ) {
        amper_client_core::heap_scope!(Wgpu);
        let format = image.format();
        let (bw, bh) = format.block_dimensions();
        let bytes_per_row = mip.width.div_ceil(bw) * format.block_copy_size(None).unwrap();
        let stage_row_bytes = (bytes_per_row as usize).next_multiple_of(4);
        let chunk_rows = if self.budget.0.is_some() {
            (Self::MAX_STAGING_BYTES / stage_row_bytes).max(1) as u32
        } else {
            block_rows.len() as u32
        };
        let [start, end] =
            [block_rows.start, block_rows.end].map(|row| (row * bytes_per_row) as usize);
        for (i, chunk) in mip.bytes[start..end]
            .chunks((chunk_rows * bytes_per_row) as usize)
            .enumerate()
        {
            let rows = chunk.len() as u32 / bytes_per_row;
            self.reserve(rows as usize * stage_row_bytes);
            self.gpu.queue.write_texture(
                TexelCopyTextureInfo {
                    texture: image,
                    mip_level: level,
                    origin: Origin3d {
                        x: 0,
                        y: (block_rows.start + i as u32 * chunk_rows) * bh,
                        z: 0,
                    },
                    aspect: TextureAspect::All,
                },
                chunk,
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(rows),
                },
                crate::renderer::extent([mip.width.next_multiple_of(bw), rows * bh]),
            );
        }
    }
}

pub(crate) fn write_image(
    queue: &Queue,
    image: &Texture,
    mip: u32,
    size: [u32; 2],
    bytes: &[u8],
    bpp: u32,
) {
    queue.write_texture(
        TexelCopyTextureInfo {
            texture: image,
            mip_level: mip,
            origin: Origin3d::ZERO,
            aspect: TextureAspect::All,
        },
        bytes,
        TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size[0] * bpp),
            rows_per_image: Some(size[1]),
        },
        crate::renderer::extent(size),
    );
}

#[cfg(test)]
#[test]
fn uv1_scale_expands_only_tiled_axes() {
    assert_eq!(uv1_scale(&[]), [1., 1.]);
    assert_eq!(uv1_scale(&[[-1., 0.25], [0.5, 1.]]), [1., 1.]);
    assert_eq!(uv1_scale(&[[-7., 0.25], [1.75, 1.]]), [7., 1.]);
    assert_eq!(uv1_scale(&[[0., -2.], [0.5, 4.]]), [1., 4.]);
}

#[cfg(test)]
#[test]
fn stock_extensions_respect_web_texture_budgets() {
    let mut opaque = MaterialModule::stock_opaque();
    opaque.source = opaque
        .source
        .lines()
        .map(|line| line.split("//").next().unwrap())
        .collect::<Vec<_>>()
        .join("\n")
        .into();
    assert!(opaque.validate_texture_budget(2, 16).is_ok());
    assert!(opaque.validate_texture_budget(3, 16).is_err());
    let transparent = Program::default_module(false, AlphaMode::Blend);
    assert!(transparent.validate_texture_budget(1, 16).is_ok());
    assert!(transparent.validate_texture_budget(2, 16).is_err());
}

#[cfg(test)]
#[test]
fn custom_fragment_can_compile_linear_to_display() {
    let source = material_wgsl_source(
        r#"
    @fragment fn encode(v: Fragment) -> @location(0) vec4<f32> {
        return vec4(linear_to_display(v.payload_a.rgb), 1.0);
    }
    "#,
        Preset::High,
        false,
    );
    let module = naga::front::wgsl::parse_str(&source)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap();
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[test]
fn checked_workers_isolate_errors_and_share_repeated_sources() -> Result<(), Error> {
    let instance = wgpu::Instance::new(InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    let layouts = Layouts::new(&device, false);
    let format = GeometryFormat {
        preset: Preset::High,
        samples: 4,
        depth: TextureFormat::Depth32Float,
        shadow: TextureFormat::Depth32Float,
        shadow_bias: DepthBiasState::default(),
        texture_palette: false,
        soft_cutouts: false,
        depth_normals: false,
        capture_mask: false,
        capture_vfx: false,
    };
    let valid = crate::primitives::lit_material([1.; 3]);
    // Even a hooked module includes the unsupported fragment.
    let mut optional = valid.clone();
    optional
        .source
        .to_mut()
        .push_str("\nfn terms(v: Fragment, front: bool) -> DebugTerms { return DebugTerms(); }");
    optional.passes[0].debug_terms = Some("terms");
    optional
        .passes
        .iter_mut()
        .find(|p| p.phase == MaterialPhase::DepthNormals)
        .unwrap()
        .fragment = Some("amper_debug_unsupported");
    let mut cache = ProgramCache::default();
    for depth_normals in [false, true] {
        let program = Program::checked(
            &gpu,
            &layouts,
            &GeometryFormat {
                depth_normals,
                ..format.clone()
            },
            &optional,
            Vec::new(),
            &mut cache,
            0,
            &optional.fallback(),
        )?;
        let expected = if depth_normals {
            "forward"
        } else {
            "primitive_lit"
        };
        assert!(
            program
                .pipelines
                .iter()
                .any(|p| p.state.fragment == Some(expected))
        );
        assert_eq!(cache.warnings.len(), usize::from(depth_normals));
        if !depth_normals {
            assert!(cache.shaders[&optional.source].shader.debug.is_some());
        }
    }
    // This is valid in the debug module. The ordinary module must still
    // reject a fragment declared solely by the interpolated hook.
    let mut injected = valid.clone();
    injected
        .source
        .to_mut()
        .push_str("\nfn terms(v: Fragment, front: bool) -> DebugTerms { return DebugTerms(); }");
    injected.passes[0].debug_terms = Some(
        "terms(v, front)); return color; }
         @fragment fn added(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
             let color = debug_color(terms",
    );
    for fragment in ["primitive_lit", "added"] {
        injected.passes[0].fragment = Some(fragment);
        let mut cache = ProgramCache::default();
        let program = Program::checked(
            &gpu,
            &layouts,
            &format,
            &injected,
            Vec::new(),
            &mut cache,
            0,
            &injected.fallback(),
        )?;
        let expected = if fragment == "added" {
            "forward"
        } else {
            fragment
        };
        assert!(
            program
                .pipelines
                .iter()
                .any(|p| p.state.fragment == Some(expected))
        );
        assert_eq!(cache.warnings.len(), usize::from(fragment == "added"));
    }
    let mut missing = valid.clone();
    missing.passes[0].fragment = Some("amper_debug_unsupported");
    // 0.3.2 validated the original module first, with a separate debug
    // shader for variants. Ask this device for the complete warning.
    let released_warning = |module: &MaterialModule| -> Result<String, Error> {
        let (result, check) = checked_creation(&device, || {
            let program = Program::with_textures(
                &gpu,
                &layouts,
                &format,
                module,
                Vec::new(),
                &mut ProgramCache::default(),
            )?;
            program.validate_variants(&gpu, &format);
            Ok::<_, Error>(())
        });
        result?;
        let error = pollster::block_on(check).expect("expected wgpu validation to fail");
        Ok(format!("{}: {error}, using stock material", module.label))
    };
    missing.label = "missing entry".into();
    let expected_missing = released_warning(&missing)?;
    let mut malformed = missing.clone();
    malformed.label = "broken shader".into();
    malformed.source = "invalid shader".into();
    let mut hook = valid.clone();
    hook.label = "missing hook".into();
    hook.passes[0].debug_terms = Some("absent_terms");
    for module in [&malformed, &missing, &hook] {
        let expected = released_warning(module)?;
        let mut cache = ProgramCache::default();
        let program = Program::checked(
            &gpu,
            &layouts,
            &format,
            module,
            Vec::new(),
            &mut cache,
            0,
            &module.fallback(),
        )?;
        assert!(
            program
                .pipelines
                .iter()
                .any(|p| p.state.fragment == Some("forward"))
        );
        assert!(!cache.plain_shaders.contains_key(&module.source));
        let [actual] = cache.warnings.as_slice() else {
            panic!("expected one material warning")
        };
        if module.passes[0].debug_terms == Some("absent_terms") {
            for message in [&expected, actual] {
                assert!(message.contains("missing hook") && message.contains("absent_terms"));
            }
        } else {
            assert_eq!(actual, &expected);
        }
    }
    // Force the browser's pending path after an eager cache hit. The
    // original validation future must survive until variants are checked.
    let mut cache = ProgramCache::default();
    Program::checked(
        &gpu,
        &layouts,
        &format,
        &valid,
        Vec::new(),
        &mut cache,
        0,
        &valid.fallback(),
    )?;
    cache.batched = true;
    let stock = Program::checked(
        &gpu,
        &layouts,
        &format,
        &missing,
        Vec::new(),
        &mut cache,
        1,
        &missing.fallback(),
    )?;
    assert!(
        stock
            .pipelines
            .iter()
            .any(|p| p.state.fragment == Some("forward"))
    );
    assert!(cache.warnings.is_empty());
    assert!(cache.shaders[&valid.source].shader.debug.is_some());
    let mut pending = cache.pending.pop().unwrap();
    pending.prepare(&gpu, &format);
    let error = pollster::block_on(pending.check.into_inner().unwrap()).unwrap();
    assert_eq!(
        format!("{}: {error}, using stock material", pending.label),
        expected_missing
    );
    // A second source ensures the parallel path actually runs.
    let other = crate::primitives::unlit_material([0.5; 3]);
    for workers in [1, 4] {
        for bad in [0, 1] {
            let mut modules = [&valid, &valid, &other];
            modules[bad] = &missing;
            let jobs = modules.map(|module| MaterialBuild {
                module: Cow::Borrowed(module),
                fallback: Cow::Owned(module.fallback()),
                extra: Vec::new(),
                variants: false,
            });
            let mut programs = Vec::new();
            let mut cache = ProgramCache::default();
            cache.build_materials(&gpu, &layouts, &format, &mut programs, &jobs, workers)?;
            assert_eq!(cache.warnings, [expected_missing.as_str()]);
            assert!(!cache.plain_shaders.contains_key(&valid.source));
            let ordinary = &programs[1 - bad].pipelines[0];
            let variants = ordinary.variants.as_ref().unwrap();
            assert!(variants.shader.debug.is_some());
            assert!(variants.debug.get().is_some());
            assert_eq!(
                variants.shader.module.get(),
                cache.shaders[&valid.source].shader.module.get()
            );
            assert_eq!(cache.parallel_groups, if workers == 1 { 0 } else { 2 });
            assert_eq!(
                programs[1 - bad].pipelines[0].state.fragment,
                Some("primitive_lit")
            );
            assert!(
                programs[bad]
                    .pipelines
                    .iter()
                    .any(|p| p.state.fragment == Some("forward"))
            );
        }
    }
    let mut invalid = valid.clone();
    invalid.source = "invalid shader".into();
    invalid.label = "bad shader".into();
    let run = |workers, second_error| -> Result<_, Error> {
        let gpu = GpuCx::new(&device, &queue);
        let mut cache = ProgramCache::default();
        let stock = Program::with_textures(
            &gpu,
            &layouts,
            &format,
            &valid.fallback(),
            Vec::new(),
            &mut cache,
        )?;
        let last = if second_error { &missing } else { &other };
        let jobs = [&valid, &invalid, &valid, &other, last].map(|module| MaterialBuild {
            module: Cow::Borrowed(module),
            fallback: Cow::Owned(module.fallback()),
            extra: Vec::new(),
            variants: false,
        });
        let mut programs = Vec::new();
        cache.build_materials(&gpu, &layouts, &format, &mut programs, &jobs, workers)?;
        assert!(!cache.shaders.contains_key(&invalid.source));
        assert_eq!(programs[0].layout, programs[3].layout);
        assert!(programs[0].pipelines[0].gpu == programs[2].pipelines[0].gpu);
        assert!(programs[1].pipelines[0].gpu == stock.pipelines[0].gpu);
        assert_eq!(cache.warnings.len(), if second_error { 2 } else { 1 });
        assert!(cache.warnings[0].starts_with("bad shader:"));
        if second_error {
            assert!(cache.warnings[1].starts_with("missing entry:"));
        }
        Ok((gpu.collector.counts(), cache.warnings))
    };
    for second_error in [false, true] {
        assert_eq!(run(1, second_error)?, run(4, second_error)?);
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// Whether anything the fragment entry `name` runs can discard.
    fn discards(source: &str, name: &str) -> bool {
        fn block(module: &naga::Module, code: &naga::Block) -> bool {
            code.iter().any(|statement| match statement {
                naga::Statement::Kill => true,
                naga::Statement::Block(inner) => block(module, inner),
                naga::Statement::If { accept, reject, .. } => {
                    block(module, accept) || block(module, reject)
                }
                naga::Statement::Switch { cases, .. } => {
                    cases.iter().any(|case| block(module, &case.body))
                }
                naga::Statement::Loop {
                    body, continuing, ..
                } => block(module, body) || block(module, continuing),
                naga::Statement::Call { function, .. } => {
                    block(module, &module.functions[*function].body)
                }
                _ => false,
            })
        }
        let module = naga::front::wgsl::parse_str(source)
            .unwrap_or_else(|error| panic!("{name}: {}", error.emit_to_string(source)));
        let entry = module.entry_points.iter().find(|e| e.name == name);
        let entry = entry.unwrap_or_else(|| panic!("no entry point {name}"));
        block(&module, &entry.function.body)
    }

    fn family() -> [MaterialModule; 3] {
        [AlphaMode::Opaque, AlphaMode::Mask(0.5), AlphaMode::Blend]
            .map(|alpha| Program::default_module(false, alpha))
    }

    fn main_fragment(module: &MaterialModule) -> &'static str {
        let mut passes = module.passes.iter();
        let main =
            passes.find(|p| matches!(p.phase, MaterialPhase::Opaque | MaterialPhase::Transparent));
        main.and_then(|pass| pass.fragment).expect("a main pass")
    }

    #[test]
    fn solid_materials_never_reach_a_discard() {
        let graph: crate::shader_graph::Graph =
            serde_json::from_str(include_str!("../../../examples/editor/opal.shader.json"))
                .unwrap();
        let graph = graph.material().unwrap();
        let [stock, mask, blend] = family();
        let emissive = Program::emissive_module(&stock).solid();
        let solid = stock.clone().solid();
        let graph_solid = graph.graph_variant(&solid);
        assert_eq!(main_fragment(&solid), "amper_opaque_forward");
        assert_eq!(main_fragment(&emissive), "amper_opaque_emissive");
        assert_eq!(main_fragment(&graph_solid), "amper_opaque_forward");
        for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
            for texture_palette in [false, true] {
                for module in [&solid, &emissive, &graph_solid] {
                    let source = module.wgsl_source(preset, texture_palette);
                    assert!(
                        !discards(&source, main_fragment(module)),
                        "{}",
                        module.label
                    );
                    assert!(!discards(&source, "amper_opaque_normals"));
                }
                // What can be cut out still is.
                for module in [&stock, &graph, &graph.graph_variant(&mask), &mask, &blend] {
                    assert_eq!(main_fragment(module), "forward");
                    let source = module.wgsl_source(preset, texture_palette);
                    assert!(discards(&source, "forward"), "{}", module.label);
                }
                let source = Program::emissive_module(&mask).wgsl_source(preset, texture_palette);
                assert!(discards(&source, "emissive_forward"));
                assert!(discards(&source, "depth_normals"));
                assert!(discards(&source, "shadow_mask"));
            }
        }
    }

    #[test]
    fn a_reader_of_the_scene_depth_is_known_however_it_declares_it() {
        for source in [
            "let near = load_scene_depth(pixel);",
            "@group(2) @binding(2) var depth: texture_2d<f32>;",
            "@binding(2) @group( 2 ) var depth: texture_2d<f32>;",
            "@ group\n(2u,) @binding(2) var depth: texture_2d<f32>;",
            "const DEPTH = 2; @group(DEPTH) @binding(2) var depth: texture_2d<f32>;",
            "@group(/* depth */ 2) @binding(2) var depth: texture_2d<f32>;",
            "@group /* depth */ (2) @binding(2) var depth: texture_2d<f32>;",
            "@group(0) @binding(2) var<uniform> own: vec4f; @group(1 + 1) @binding(2) var d: f32;",
        ] {
            assert!(names_scene_depth(source), "{source}");
        }
        for source in [
            "",
            "@group(0) @binding(2) var<uniform> own: vec4f;",
            "@group( 1u, ) @binding(6) var own: texture_2d<f32>;",
            "@fragment fn glass(v: Fragment) -> @location(0) vec4f { return vec4f(1.); }",
        ] {
            assert!(!names_scene_depth(source), "{source}");
        }
        assert!(!names_scene_depth(&MaterialModule::stock_opaque().source));
    }

    #[test]
    fn an_edited_cut_out_path_keeps_its_entry_point() {
        let edited = |from: &str, to: &str| {
            let mut module = MaterialModule::stock_opaque();
            assert!(module.source.contains(from), "{from}");
            module.source = module.source.replace(from, to).into();
            main_fragment(&module.solid())
        };
        // Both paths have this line.
        let shared = edited("linear_to_display(radiance)", "radiance");
        assert_eq!(shared, "amper_opaque_forward");
        // The solid path would miss these.
        for (from, to) in [
            ("return stock_forward(v, front);", "return vec4(1.0);"),
            ("let albedo = pbr_base(v);", "let albedo = vec4(1.0);"),
        ] {
            assert_eq!(edited(from, to), "forward", "{from}");
        }
    }

    #[test]
    fn an_edited_stock_shading_keeps_the_glowing_entry_point() {
        let call = "return stock_lit(v, paint, false);";
        let edit = |mut module: MaterialModule| {
            assert_eq!(module.source.matches(call).count(), 1);
            module.source = module.source.replace(call, "return vec4(1.0);").into();
            main_fragment(&module.solid())
        };
        let [stock, ..] = family();
        let glowing = Program::emissive_module(&stock);
        assert_eq!(edit(glowing), "emissive_forward");
        // Only the glowing material shades through this function.
        assert_eq!(edit(stock), "amper_opaque_forward");
    }

    #[test]
    fn a_solid_program_adds_only_its_main_pipelines() -> Result<(), Error> {
        let (device, queue) = device()?;
        let [stock, mask, _] = family();
        let built = |modules: &[MaterialModule], mirrored: bool| -> Result<_, Error> {
            let gpu = GpuCx::new(&device, &queue);
            let ctx = crate::pipeline_stats::PipelineCtx::new(&device, &gpu.collector);
            let layouts = Layouts::new(&device, false);
            let mut cache = ProgramCache::default();
            for module in modules {
                let program =
                    Program::with_textures(&gpu, &layouts, &format(), module, vec![], &mut cache)?;
                program.validate_variants(&gpu, &format());
                for pipeline in program.pipelines.iter().filter(|_| mirrored) {
                    let pipeline = pipeline.facing(true);
                    pipeline.gpu.get();
                    pipeline.debug(ctx, &format());
                    pipeline.target(&device, &format(), &gpu.collector, None);
                    pipeline.diffusion(ctx, &format());
                }
            }
            Ok(gpu.collector.counts().materials)
        };
        let shared = built(&[stock.clone(), mask.clone()], false)?;
        // The opaque pass and the depth and normal pass. Target, scatter and debug are shared.
        for modules in [[stock.clone().solid(), mask.clone()], [mask, stock.solid()]] {
            assert_eq!(built(&modules, false)?, shared + 2);
            // Mirrored draws need each of them once more, and share the same ones.
            assert_eq!(built(&modules, true)?, 2 * (shared + 2));
        }
        Ok(())
    }

    fn device() -> Result<(Device, Queue), Error> {
        let mut descriptor = InstanceDescriptor::new_without_display_handle_from_env();
        descriptor.backends = Backends::VULKAN;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        }))?;
        Ok(pollster::block_on(adapter.request_device(
            &DeviceDescriptor {
                required_limits: Limits::downlevel_defaults(),
                ..Default::default()
            },
        ))?)
    }

    #[test]
    fn stock_materials_keep_their_uniform_size() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let defaults = AssetDefaults::new(&gpu, 16, &Default::default())?;
        for style in [None, Some(crate::Stylised::default().values())] {
            let bindings = MaterialBindings::new(
                &gpu,
                [[1., 1., 0., 0.]; 2],
                None,
                &defaults,
                |_| None,
                false,
                ([0.; 2], style),
            );
            let extra = style.as_ref().map_or(0, std::mem::size_of_val);
            assert_eq!(bindings.uniform.size(), (160 + extra) as u64);
        }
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

    #[test]
    fn runtime_only_prepares_depth_that_the_view_draws() {
        use MaterialPhase::{DepthNormals, Opaque, SceneDepth, Shadow};
        for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
            for depth_normals in [false, true] {
                let format = GeometryFormat {
                    preset,
                    samples: preset.samples(),
                    depth_normals,
                    ..format()
                };
                let mut module = Program::default_module(false, AlphaMode::Opaque);
                let mut expected = vec![Shadow, Opaque];
                if depth_normals {
                    expected.push(DepthNormals);
                }
                for authored in [false, true] {
                    if authored {
                        module.passes.push(MaterialPass::new(
                            SceneDepth,
                            "mesh_vertex",
                            Some("depth_color"),
                        ));
                    }
                    let phases: Vec<_> = pass_states(&module, &format)
                        .iter()
                        .map(|pass| pass.phase)
                        .collect();
                    assert_eq!(phases, expected, "{preset:?}, authored {authored}");
                }
            }
        }
    }

    fn format() -> GeometryFormat {
        GeometryFormat {
            preset: Preset::High,
            samples: 4,
            depth: TextureFormat::Depth24PlusStencil8,
            shadow: TextureFormat::Depth32Float,
            shadow_bias: DepthBiasState::default(),
            texture_palette: false,
            soft_cutouts: false,
            depth_normals: true,
            capture_mask: false,
            capture_vfx: false,
        }
    }

    /// Modules that between them share pipelines exactly, share one that differs only in
    /// its debug hook, define their own fragment, use the engine's entry points, and take
    /// an extra texture.
    fn modules() -> Vec<(MaterialModule, usize)> {
        let custom = |label: &str, tint: f32, passes: Vec<MaterialPass>| MaterialModule {
            label: label.into(),
            source: format!(
                "@fragment fn shade(v: Fragment) -> @location(0) vec4<f32> {{
                    return vec4(v.normal * {tint:.1}, 1.0);
                }}"
            )
            .into(),
            passes,
            textures: Vec::new(),
        };
        let opaque = || MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("shade"));
        let shadow = || MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None);
        let mut hooked = opaque();
        hooked.debug_terms = Some("stock_debug_terms");
        let mut queued = opaque();
        queued.queue = 3;
        let mut modules: Vec<_> = [AlphaMode::Opaque, AlphaMode::Mask(0.0), AlphaMode::Blend]
            .into_iter()
            .flat_map(|alpha| [false, true].map(|sided| Program::default_module(sided, alpha)))
            .map(|module| (module, 0))
            .collect();
        modules.push((custom("red", 1.0, vec![shadow(), opaque()]), 0));
        modules.push((custom("red again", 1.0, vec![shadow(), queued, hooked]), 0));
        modules.push((custom("green", 2.0, vec![shadow(), opaque()]), 0));
        modules.push((custom("green textured", 2.0, vec![opaque()]), 1));
        modules
    }

    /// Per pass, the first pass with its pipeline and the first with its variants; then the
    /// collector's counts.
    type Built = (
        Vec<(usize, Option<usize>)>,
        crate::pipeline_stats::PipelineCounts,
    );

    /// Builds every module's program and reports, per pass, which earlier pass it shares
    /// its pipeline and its variants with, then what the collector counted.
    fn programs(
        gpu: &GpuCx<'_>,
        modules: &[(MaterialModule, usize)],
        threads: usize,
    ) -> Result<Built, Error> {
        let layouts = Layouts::new(gpu.device, false);
        let format = format();
        let defaults = AssetDefaults::new(gpu, 16, &Default::default())?;
        let mut cache = ProgramCache::default();
        cache.precompile(
            gpu,
            &layouts,
            &format,
            modules.iter().map(|(module, count)| (module, *count)),
            threads,
        );
        let mut passes: Vec<Pipeline> = Vec::new();
        for (module, count) in modules {
            let extra = vec![defaults.white.clone(); *count];
            let program =
                Program::with_textures(gpu, &layouts, &format, module, extra, &mut cache)?;
            passes.extend(program.pipelines);
        }
        let shared = passes
            .iter()
            .map(|pass| {
                let first = |same: &dyn Fn(&Pipeline) -> bool| passes.iter().position(same);
                (
                    first(&|other| other.gpu == pass.gpu).expect("the pass itself"),
                    pass.variants.as_ref().and_then(|variants| {
                        first(&|other| {
                            other
                                .variants
                                .as_ref()
                                .is_some_and(|other| Arc::ptr_eq(other, variants))
                        })
                    }),
                )
            })
            .collect();
        Ok((shared, gpu.collector.counts()))
    }

    #[test]
    fn invalid_diffusion_variant_is_rejected_before_publication() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let layouts = Layouts::new(&device, false);
        let mut module = MaterialModule::stock_opaque();
        // Valid WGSL and forward pass, but the optional hook is missing its
        // fragment attribute. Only creating the diffusion pipeline reveals it.
        module.source = module
            .source
            .replace("fn stock_diffusion(", "fn other_diffusion(")
            .into();
        module.source.to_mut().push_str("\nfn stock_diffusion() {}");
        let mut cache = ProgramCache::default();
        let result = Program::checked(
            &gpu,
            &layouts,
            &format(),
            &module,
            vec![],
            &mut cache,
            0,
            &module.fallback(),
        )?;
        assert!(!cache.shaders.contains_key(&module.source));
        assert!(cache.shaders.contains_key(DEFAULT_MATERIAL_WGSL));
        assert!(
            result
                .pipelines
                .iter()
                .any(|p| p.state.phase == MaterialPhase::Opaque)
        );
        Ok(())
    }

    #[test]
    fn only_incompatible_palette_uses_stock() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut module = modules().pop().unwrap().0;
        module.source = "fn storage_joint() -> mat4x4<f32> { return joint_matrices[0]; }
        @fragment fn shade(v: Fragment) -> @location(0) vec4<f32> {
            return vec4(v.normal, 1.0);
        }"
        .into();
        for texture_palette in [true, false] {
            let layouts = Layouts::new(&device, texture_palette);
            let mut format = format();
            format.preset = Preset::Medium;
            format.texture_palette = texture_palette;
            let mut cache = ProgramCache {
                defer: true,
                ..Default::default()
            };
            let program = Program::checked(
                &gpu,
                &layouts,
                &format,
                &module,
                vec![],
                &mut cache,
                0,
                &MaterialModule::stock_opaque(),
            )?;
            let opaque = program
                .pipelines
                .iter()
                .find(|p| p.state.phase == MaterialPhase::Opaque)
                .unwrap();
            assert_eq!(
                opaque.state.fragment,
                Some(if texture_palette { "forward" } else { "shade" })
            );
            opaque.gpu.get();
        }
        Ok(())
    }

    #[test]
    fn pipelines_built_on_threads_are_the_ones_built_in_turn() -> Result<(), Error> {
        let (device, queue) = device()?;
        let modules = modules();
        let in_turn = programs(&GpuCx::new(&device, &queue), &modules, 1)?;
        let on_threads = programs(&GpuCx::new(&device, &queue), &modules, 4)?;

        assert_eq!(on_threads, in_turn);
        let (shared, counts) = in_turn;
        assert!(
            shared
                .iter()
                .enumerate()
                .any(|(pass, (first, _))| *first != pass),
            "the modules share pipelines, so the comparison covers sharing"
        );
        assert!(counts.materials > 8 && counts.materials < shared.len());
        Ok(())
    }

    #[test]
    fn precompiled_pipelines_are_not_built_again() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let modules = modules();
        let layouts = Layouts::new(gpu.device, false);
        let format = format();
        let mut cache = ProgramCache::default();
        cache.precompile(
            &gpu,
            &layouts,
            &format,
            modules.iter().map(|(module, count)| (module, *count)),
            4,
        );
        let precompiled = gpu.collector.counts();
        let defaults = AssetDefaults::new(&gpu, 16, &Default::default())?;
        for (module, count) in &modules {
            let extra = vec![defaults.white.clone(); *count];
            Program::with_textures(&gpu, &layouts, &format, module, extra, &mut cache)?;
        }

        assert!(precompiled.materials > 8);
        assert_eq!(gpu.collector.counts(), precompiled);
        Ok(())
    }

    /// Programs as a batched warm-up finds them: nothing built, the custom ones waiting for
    /// their check behind the stock program that holds their place.
    struct Waiting {
        loaded: Vec<Program>,
        pending: Vec<PendingProgram>,
    }

    fn waiting(gpu: &GpuCx<'_>, modules: &[MaterialModule]) -> Result<Waiting, Error> {
        let layouts = Layouts::new(gpu.device, false);
        let format = format();
        let mut cache = ProgramCache {
            defer: true,
            batched: true,
            ..Default::default()
        };
        let mut loaded = Vec::new();
        for module in [
            Program::default_module(false, AlphaMode::Opaque),
            Program::default_module(true, AlphaMode::Blend),
        ] {
            loaded.push(Program::with_textures(
                gpu,
                &layouts,
                &format,
                &module,
                Vec::new(),
                &mut cache,
            )?);
        }
        for (index, module) in modules.iter().enumerate() {
            Program::checked(
                gpu,
                &layouts,
                &format,
                module,
                Vec::new(),
                &mut cache,
                index,
                &module.fallback(),
            )?;
        }
        assert_eq!(cache.pending.len(), modules.len());
        assert_eq!(gpu.collector.counts().materials, 0, "nothing is built yet");
        Ok(Waiting {
            loaded,
            pending: cache.pending,
        })
    }

    /// Every pending program's name and the error it is rejected with.
    fn answers(pending: Vec<PendingProgram>) -> Vec<(String, Option<String>)> {
        pending
            .into_iter()
            .map(|pending| {
                let error = pollster::block_on(pending.check.into_inner().unwrap());
                (pending.label, error.map(|error| error.to_string()))
            })
            .collect()
    }

    /// Custom modules that share a source and pipelines, and two that a device rejects. The
    /// second of those has two faults, so the order of its errors shows.
    fn warmup_modules() -> Vec<MaterialModule> {
        // The stock hook needs the stock material's source, which these do not have.
        const HOOK: &str = "
            fn shade_terms(v: Fragment, front: bool) -> DebugTerms {
                return DebugTerms(
                    v.normal, v.normal, 1.0, vec3(0.0), vec3(0.0), vec3(0.0), vec3(0.0), 1.0,
                );
            }";
        let mut modules: Vec<_> = modules()
            .into_iter()
            .filter(|(module, count)| *count == 0 && module.source != DEFAULT_MATERIAL_WGSL)
            .map(|(mut module, _)| {
                module.source.to_mut().push_str(HOOK);
                for pass in &mut module.passes {
                    pass.debug_terms = pass.debug_terms.map(|_| "shade_terms");
                }
                module
            })
            .collect();
        let mut missing = modules[0].clone();
        missing.label = "missing fragment".into();
        missing.source.to_mut().push_str("\n// its own source");
        missing.passes[1].fragment = Some("absent");
        let mut twice = modules[0].clone();
        twice.label = "missing vertex and hook".into();
        twice.source.to_mut().push_str("\n// another source");
        twice.passes[0].vertex = "absent_vertex";
        twice.passes[1].debug_terms = Some("absent_terms");
        modules.insert(1, missing);
        modules.push(twice);
        modules
    }

    #[test]
    fn a_warm_up_on_threads_is_the_one_in_turn() -> Result<(), Error> {
        let (device, queue) = device()?;
        let modules = warmup_modules();
        let format = format();
        let in_turn = {
            let gpu = GpuCx::new(&device, &queue);
            let mut waiting = waiting(&gpu, &modules)?;
            for pending in &mut waiting.pending {
                pending.prepare(&gpu, &format);
            }
            for pipeline in waiting.loaded.iter().flat_map(|program| &program.pipelines) {
                pipeline.gpu.get();
                pipeline.target(&device, &format, &gpu.collector, gpu.cache);
            }
            (gpu.collector.counts(), answers(waiting.pending))
        };
        let rejected: Vec<_> = in_turn
            .1
            .iter()
            .filter(|(_, error)| error.is_some())
            .map(|(label, _)| label.as_str())
            .collect();
        assert_eq!(rejected, ["missing fragment", "missing vertex and hook"]);

        for workers in [1, 2, 4, 64] {
            let gpu = GpuCx::new(&device, &queue);
            let mut waiting = waiting(&gpu, &modules)?;
            let loaded: Vec<_> = waiting.loaded.iter().collect();
            let mut pending: Vec<_> = waiting.pending.iter_mut().collect();
            prepare_programs(&gpu, &format, &mut pending, &loaded, false, workers);
            let counts = gpu.collector.counts();
            for pipeline in loaded.iter().flat_map(|program| &program.pipelines) {
                assert!(pipeline.gpu.is_ready());
            }
            prepare_programs(&gpu, &format, &mut pending, &loaded, false, workers);
            for pending in pending {
                pending.prepare(&gpu, &format);
            }
            assert_eq!(
                gpu.collector.counts(),
                counts,
                "{workers} threads: a pipeline was built twice"
            );
            assert_eq!(
                (counts, answers(waiting.pending)),
                in_turn,
                "{workers} threads"
            );
        }
        Ok(())
    }

    #[test]
    fn waiting_materials_share_their_pipelines_and_a_refusal() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let format = format();
        let first = warmup_modules().swap_remove(0);
        let mut refused = first.clone();
        refused.source.to_mut().push_str("\n// its own source");
        refused.passes[1].fragment = Some("absent");
        let modules = [first.clone(), first, refused.clone(), refused];
        let mut waiting = waiting(&gpu, &modules)?;
        let mut pending: Vec<_> = waiting.pending.iter_mut().collect();
        // The last one comes in a later batch, when its pipelines are already refused.
        prepare_programs(&gpu, &format, &mut pending[..3], &[], false, 4);
        let counts = gpu.collector.counts();
        prepare_programs(&gpu, &format, &mut pending[3..], &[], false, 4);
        assert_eq!(gpu.collector.counts(), counts, "nothing is built twice");

        let programs: Vec<_> = waiting.pending.iter().map(|p| &p.program).collect();
        for pair in programs.chunks(2) {
            for (one, other) in pair[0].pipelines.iter().zip(&pair[1].pipelines) {
                assert!(one.gpu == other.gpu);
            }
        }
        let failed: Vec<_> = programs.iter().map(|program| program.failed()).collect();
        assert_eq!(failed, [false, false, true, true]);
        Ok(())
    }

    #[test]
    fn a_shader_module_that_fails_refuses_every_material_that_shares_it() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut broken = warmup_modules().swap_remove(0);
        let source = broken.source.to_mut();
        source.push_str("\nfn broken() -> f32 { return true; }");
        let mut waiting = waiting(&gpu, &[broken.clone(), broken.clone(), broken])?;
        let mut pending: Vec<_> = waiting.pending.iter_mut().collect();
        prepare_programs(&gpu, &format(), &mut pending[..2], &[], false, 4);
        prepare_programs(&gpu, &format(), &mut pending[2..], &[], false, 4);
        assert!(waiting.pending.iter().all(|p| p.program.failed()));
        Ok(())
    }

    #[test]
    fn a_shader_is_checked_though_the_preset_draws_none_of_its_passes() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut idle = warmup_modules().swap_remove(0);
        idle.passes = vec![MaterialPass::new(
            MaterialPhase::VfxCoverage,
            "mesh_vertex",
            Some("absent"),
        )];
        let mut broken = idle.clone();
        let source = broken.source.to_mut();
        source.push_str("\nfn broken() -> f32 { return true; }");
        let mut waiting = waiting(&gpu, &[idle, broken.clone(), broken.clone(), broken])?;
        let format = format();
        assert!(!format.capture_vfx);
        assert!((waiting.pending.iter()).all(|p| p.program.pipelines.is_empty()));
        let mut pending: Vec<_> = waiting.pending.iter_mut().collect();
        prepare_programs(&gpu, &format, &mut pending[..3], &[], false, 4);
        prepare_programs(&gpu, &format, &mut pending[3..], &[], false, 4);
        let failed: Vec<_> = waiting.pending.iter().map(|p| p.failed()).collect();
        assert_eq!(failed, [false, true, true, true]);
        let errors = answers(waiting.pending)
            .into_iter()
            .map(|(_, e)| e.is_some());
        assert_eq!(errors.collect::<Vec<_>>(), [false, true, false, false]);
        Ok(())
    }

    #[test]
    fn decoded_levels_count_with_their_uncompressed_size() {
        use amper_assets::TextureFormat::{Bc1, Rgba8};

        let texture = |format, edges: &[u32]| amper_assets::Texture {
            name: "map".into(),
            usage: amper_assets::TextureUsage::Data,
            format,
            mips: edges
                .iter()
                .map(|&edge| amper_assets::Mip {
                    width: edge,
                    height: edge,
                    bytes: Vec::new(),
                })
                .collect(),
        };
        let caps = |bc, max_edge| TextureCaps {
            features: if bc {
                Features::TEXTURE_COMPRESSION_BC
            } else {
                Features::empty()
            },
            max_edge,
        };
        let chain = texture(Bc1, &[16, 8, 4]);
        assert_eq!(caps(true, 16).decoded_bytes(&chain), None);
        assert_eq!(
            caps(false, 16).decoded_bytes(&chain),
            Some((64 + 16) * 4),
            "the first level is left out"
        );
        assert_eq!(
            caps(false, 16).decoded_bytes(&texture(Bc1, &[16])),
            Some(256 * 4)
        );
        // Aligned at the top, but not at the first level that fits.
        let odd = texture(Bc1, &[12, 6, 3]);
        assert_eq!(caps(true, 16).decoded_bytes(&odd), None);
        assert_eq!(caps(true, 8).decoded_bytes(&odd), Some((144 + 36 + 9) * 4));
        assert_eq!(caps(false, 8).decoded_bytes(&texture(Rgba8, &[8])), None);
    }

    #[test]
    fn a_refused_mesh_buffer_returns_a_mapping_error() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let budget = AssetUploadBudget::new(&device);
        let uploads = AssetUploads::new(&gpu, &budget);
        // Empty usage forces a failed allocation without exhausting device memory.
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let result = uploads.buffer("mesh", &[0; 4], BufferUsages::empty());
        assert!(pollster::block_on(scope.pop()).is_some());
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn a_refused_placement_buffer_does_not_panic() -> Result<(), Error> {
        use crate::multimesh::{MultiMesh, Placement};

        let (device, _queue) = device()?;
        let item = Placement::new(glam::Affine3A::IDENTITY, [1.; 4], [0.; 4]);
        let mesh = MultiMesh::new([item], 1., 1., 0.);
        // A destroyed device refuses every allocation.
        device.destroy();
        assert_eq!(mesh.upload(&device).size(), mesh.gpu_bytes() as u64);
        Ok(())
    }

    #[cfg(all(debug_assertions, feature = "dev"))]
    #[test]
    fn a_large_level_uploads_in_steps_and_goes_on_at_its_next_row() -> Result<(), Error> {
        use crate::renderer::shared_texture_tests::levels;

        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let budget = AssetUploadBudget::new(&device);
        let uploads = AssetUploads::new(&gpu, &budget);
        // Just above the 4 MiB of one step, then a small level. No byte is zero.
        let (width, height) = (1024, 1100);
        let mip = |width: u32, height: u32| amper_assets::Mip {
            width,
            height,
            bytes: (0..width * height * 4)
                .map(|i| (i.wrapping_mul(0x9E37_79B1) >> 24) as u8 | 1)
                .collect(),
        };
        let source = amper_assets::Texture {
            name: "map".into(),
            usage: amper_assets::TextureUsage::Data,
            format: amper_assets::TextureFormat::Rgba8,
            mips: vec![mip(width, height), mip(width / 2, height / 2)],
        };
        let expected: Vec<_> = source.mips.iter().map(|mip| mip.bytes.clone()).collect();
        let mut upload = TextureUpload::new(&uploads, source)?;

        assert!(upload.step(&uploads).is_none());
        assert_eq!((upload.level, upload.row), (0, 1024));
        let written = 4 * 1024 * 1024;
        let half = levels(&gpu, &upload.image.create_view(&Default::default()))?;
        // Not assert_eq, which would print every pixel.
        assert!(half[0][..written] == expected[0][..written]);
        assert!(half[0][written..].iter().all(|&byte| byte == 0));

        assert!(upload.step(&uploads).is_none());
        assert_eq!((upload.level, upload.row), (1, 0));
        let view = upload.step(&uploads).expect("the last level");
        assert!(levels(&gpu, &view)? == expected);
        Ok(())
    }

    #[test]
    fn a_refused_shader_is_known_as_such_once_it_shows() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut broken = warmup_modules().swap_remove(0);
        let source = broken.source.to_mut();
        source.push_str("\nfn broken() -> f32 { return true; }");
        let mut waiting = waiting(&gpu, &[broken])?;
        let shared = waiting.pending[0].shader.clone().unwrap();
        std::thread::scope(|scope| {
            let frame = scope.spawn(move || {
                // wall-clock: hang guard for the build.
                let start = Instant::now();
                while !shared.is_ready() {
                    assert!(start.elapsed().as_secs() < 60);
                    std::thread::yield_now();
                }
                shared.0.refused.get().is_some()
            });
            let mut pending: Vec<_> = waiting.pending.iter_mut().collect();
            prepare_programs(&gpu, &format(), &mut pending, &[], false, 2);
            assert!(frame.join().unwrap());
        });
        Ok(())
    }

    #[test]
    fn a_refused_pipeline_is_known_as_such_once_it_shows() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut refused = warmup_modules().swap_remove(0);
        refused.passes[1].fragment = Some("absent");
        let mut waiting = waiting(&gpu, &[refused])?;
        let shared = (waiting.pending[0].program.pipelines.iter())
            .find(|pipeline| pipeline.state.fragment == Some("absent"))
            .map(|pipeline| pipeline.gpu.clone())
            .unwrap();
        std::thread::scope(|scope| {
            // A frame that shares the pipeline looks at it while the threads build.
            let frame = scope.spawn(move || {
                // wall-clock: hang guard for the build.
                let start = Instant::now();
                while !shared.is_ready() {
                    assert!(start.elapsed().as_secs() < 60);
                    std::thread::yield_now();
                }
                shared.failed()
            });
            let mut pending: Vec<_> = waiting.pending.iter_mut().collect();
            prepare_programs(&gpu, &format(), &mut pending, &[], false, 2);
            assert!(frame.join().unwrap());
        });
        Ok(())
    }

    #[test]
    fn a_refused_pass_on_the_stock_shader_is_checked_for_each_material() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut refused = MaterialModule::stock_opaque();
        refused.passes.last_mut().unwrap().fragment = Some("absent");
        // Both wait for the check, though the second shares every pipeline of the first.
        let mut waiting = waiting(&gpu, &[refused.clone(), refused])?;
        let mut pending: Vec<_> = waiting.pending.iter_mut().collect();
        prepare_programs(&gpu, &format(), &mut pending, &[], false, 4);
        assert!(waiting.pending.iter().all(|p| p.program.failed()));
        Ok(())
    }

    #[test]
    fn a_debug_view_left_to_its_first_use_is_checked_there() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let format = format();
        let mut modules = warmup_modules();
        modules.truncate(2);
        modules[1] = modules[0].clone();
        modules[1].label = "missing hook".into();
        modules[1].source.to_mut().push_str("\n// its own source");
        modules[1].passes[1].debug_terms = Some("absent_terms");
        let mut waiting = waiting(&gpu, &modules)?;
        let mut pending: Vec<_> = waiting.pending.iter_mut().collect();
        prepare_programs(&gpu, &format, &mut pending, &[], true, 4);

        let ctx = crate::pipeline_stats::PipelineCtx::new(&device, &gpu.collector);
        for (pending, valid) in waiting.pending.iter().zip([true, false]) {
            let pipeline = pending
                .program
                .pipelines
                .iter()
                .find(|pipeline| pipeline.state.phase == MaterialPhase::Opaque)
                .unwrap();
            let variants = pipeline.variants.as_ref().unwrap();
            assert!(pipeline.gpu.is_ready() && variants.target.get().is_some());
            assert!(variants.debug.get().is_none(), "not built during loading");
            // An unchecked error would panic in wgpu's own handler here.
            let drawn = pipeline.debug(ctx, &format);
            assert_eq!(std::ptr::eq(drawn, pipeline.gpu.get()), !valid);
            assert!(!pending.program.failed(), "the material stays");
        }
        for (label, error) in answers(waiting.pending) {
            assert_eq!(error, None, "{label}");
        }
        Ok(())
    }

    #[test]
    fn a_pending_mirrored_debug_error_rejects_the_program() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut module = warmup_modules().swap_remove(0);
        module.passes[1].debug_terms = Some("absent_terms");
        let waiting = waiting(&gpu, &[module])?;
        let program = &waiting.pending[0].program;
        let pass = program
            .pipelines
            .iter()
            .find(|pipeline| pipeline.state.phase == MaterialPhase::Opaque)
            .unwrap();
        assert!(!program.failed());
        assert!(pass.mirror.as_ref().unwrap().pipeline.get().is_none());
        let mirrored = pass.facing(true);
        let variants = mirrored.variants.as_ref().unwrap();
        // Queue the validation result just as a browser does on first use.
        let ctx = crate::pipeline_stats::PipelineCtx::new(&device, &gpu.collector);
        let (_, check) =
            checked_creation(&device, || mirrored.create_debug(variants, ctx, &format()));
        variants.checks.lock().unwrap().push(check);
        assert!(program.failed());
        assert!(variants.failed.get().is_some());
        assert!(pass.variants.as_ref().unwrap().failed.get().is_none());
        Ok(())
    }

    #[test]
    fn no_two_threads_compile_one_stage_at_once() {
        // Pipelines as [vertex, fragment]: all share vertex stage 0 or 1, some a fragment.
        let stages: Vec<[Option<usize>; 2]> = (0..40)
            .map(|index| [Some(index % 2), (index % 5 != 0).then_some(2 + index % 7)])
            .collect();
        let queue = PrecompileQueue::with_stages(stages.clone(), 9);
        let compiling = std::sync::Mutex::new((vec![false; 9], vec![false; 9]));
        let built = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    while let Some(taken) = queue.take() {
                        let first: Vec<usize> = {
                            let mut state = compiling.lock().unwrap();
                            let (busy, done) = &mut *state;
                            let first: Vec<usize> = stages[taken.index]
                                .iter()
                                .flatten()
                                .copied()
                                .filter(|&stage| !done[stage])
                                .collect();
                            for &stage in &first {
                                assert!(!busy[stage], "stage {stage} is compiled twice at once");
                                busy[stage] = true;
                            }
                            first
                        };
                        std::thread::yield_now();
                        let mut state = compiling.lock().unwrap();
                        for stage in first {
                            state.0[stage] = false;
                            state.1[stage] = true;
                        }
                        built.fetch_add(1, Relaxed);
                    }
                });
            }
        });

        assert_eq!(
            built.load(Relaxed),
            stages.len(),
            "every pipeline is built once"
        );
    }

    #[test]
    fn a_panicking_build_releases_its_stages() {
        let queue = PrecompileQueue::with_stages(vec![[Some(0), None]; 3], 1);
        let built = AtomicUsize::new(0);
        let work = || {
            while let Some(taken) = queue.take() {
                if taken.index == 0 {
                    panic!("the first build fails");
                }
                built.fetch_add(1, Relaxed);
            }
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            std::thread::scope(|scope| {
                scope.spawn(work);
                scope.spawn(work);
            })
        }));

        assert!(outcome.is_err(), "the panic reaches the caller");
        assert_eq!(
            built.load(Relaxed),
            2,
            "the other thread finished the queue"
        );
    }

    #[test]
    fn a_module_defines_only_the_functions_it_spells_out() {
        let source = "@fragment fn shade(v: Fragment) -> vec4<f32> { return mesh_vertex_tint(); }
            fn\n  helper () {}";
        assert!(defines_function(source, "shade"));
        assert!(defines_function(source, "helper"));
        assert!(!defines_function(source, "mesh_vertex"));
        assert!(!defines_function(source, "mesh_vertex_tint"));
        assert!(!defines_function(
            "const fn_shade = 1; let shade = 2;",
            "shade"
        ));
    }

    #[test]
    fn shared_textures_upload_one_view_per_arc() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        let texture = Arc::new(texture());
        let mut cache = ProgramCache::default();

        // The game keeps its own Arc alive, so the cache may retain the uploaded view.
        let held = Arc::clone(&texture);
        let budget = AssetUploadBudget::new(gpu.device);
        let uploads = AssetUploads::new(&gpu, &budget);
        let first = cache.shared_textures(&uploads, std::slice::from_ref(&held))?;
        let second = cache.shared_textures(&uploads, std::slice::from_ref(&held))?;

        assert_eq!(first.len(), 1);
        assert_eq!(first, second, "one shared Arc reuses its uploaded view");
        assert_eq!(
            first[0].texture(),
            second[0].texture(),
            "the reused view belongs to one texture object"
        );
        Ok(())
    }

    #[test]
    fn textures_uploaded_ahead_are_not_uploaded_again() -> Result<(), Error> {
        let (device, queue) = device()?;
        let gpu = GpuCx::new(&device, &queue);
        // Nothing but the setup owns this one.
        let texture = Arc::new(texture());
        let budget = AssetUploadBudget::new(gpu.device);
        let uploads = AssetUploads::new(&gpu, &budget);
        let mut ahead = ProgramCache::default();
        ahead.upload_ahead(&uploads, &texture)?;
        let ahead = ahead.into_textures();
        let first = ahead.values().next().expect("one view").1.clone();

        let mut again = ProgramCache::default();
        again.take_ahead(ahead);
        again.upload_ahead(&uploads, &texture)?;
        let bound = again.shared_textures(&uploads, std::slice::from_ref(&texture))?;
        assert_eq!(bound, [first]);
        Ok(())
    }

    #[test]
    fn astc_reaches_the_gpu_as_blocks_or_as_half_size_texels() -> Result<(), Error> {
        let mut descriptor = InstanceDescriptor::new_without_display_handle_from_env();
        descriptor.backends = Backends::VULKAN;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        }))?;
        let astc = Features::TEXTURE_COMPRESSION_ASTC;
        // A block of one colour.
        let mut white = [0xFF; 16];
        white[..2].copy_from_slice(&[0xFC, 0xFD]);
        let source = amper_assets::Texture {
            name: "phone".into(),
            usage: amper_assets::TextureUsage::Color,
            format: amper_assets::TextureFormat::Astc5x5Srgb,
            mips: [10_u32, 5, 2, 1]
                .map(|edge| amper_assets::Mip {
                    width: edge,
                    height: edge,
                    bytes: white.repeat(edge.div_ceil(5).pow(2) as usize),
                })
                .to_vec(),
        };
        for features in [Features::empty(), adapter.features() & astc] {
            let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
                required_features: features,
                required_limits: Limits::downlevel_defaults(),
                ..Default::default()
            }))?;
            let gpu = GpuCx::new(&device, &queue);
            let budget = AssetUploadBudget::new(&device);
            let uploads = AssetUploads::new(&gpu, &budget);
            let scope = device.push_error_scope(ErrorFilter::Validation);
            let whole = upload_texture(&uploads, &source)?;
            let layout = amper_assets::TextureLayout {
                format: source.format,
                width: 10,
                height: 10,
                levels: 4,
            };
            let mut streamed = StreamTexture::new(&gpu, layout, false)?;
            for level in (0..4).rev() {
                let mip = source.mips[level as usize].clone();
                streamed.upload(&uploads, level, layout, mip)?;
            }
            assert!(pollster::block_on(scope.pop()).is_none());
            let (format, edge) = if features.contains(astc) {
                (gpu_texture_format(source.format), 10)
            } else {
                (TextureFormat::Rgba8UnormSrgb, 5)
            };
            for image in [whole.view.texture(), &streamed.image] {
                assert_eq!((image.format(), image.width()), (format, edge));
            }
        }
        Ok(())
    }

    #[test]
    fn webgl_material_skips_unsupported_probe_instructions() {
        let source = material_wgsl_source("", Preset::Medium, true);
        assert!(source.contains("fn gi_sample("));
        assert!(!source.contains("firstTrailingBit"));
        assert!(material_wgsl_source("", Preset::High, false).contains("fn gi_visible("));
    }

    #[test]
    fn only_d3d12_shares_the_indirect_light_call() {
        for texture_palette in [false, true] {
            let source = material_wgsl_source(DEFAULT_MATERIAL_WGSL, Preset::High, texture_palette);
            assert_eq!(source.matches("const GI_SHARED_CALL = false;").count(), 1);
            let d3d12 = d3d12_wgsl(Cow::Borrowed(&source));
            assert_eq!(d3d12.matches("const GI_SHARED_CALL = true;").count(), 1);
            assert_eq!(d3d12.len() + 1, source.len());
        }
        assert!(matches!(
            d3d12_wgsl(Cow::Borrowed("fn f() {}")),
            Cow::Borrowed(_)
        ));
    }
}

// Use the unused half of uv1_scale. Two 12-bit strengths fit exactly in one float.
// The sign selects twill. Keep the thread count at full precision for tiled UVs.
fn cloth_values(l: amper_assets::Lobes) -> [f32; 2] {
    if l.weave == 0. && l.sheen == 0. {
        return [0.; 2];
    }
    let strengths = (l.weave * 4095.).round() + 4096. * (l.sheen * 4095.).round();
    [
        if l.twill { -strengths } else { strengths },
        l.weave_threads,
    ]
}

fn layer_values(l: amper_assets::Lobes, opaque: bool) -> [[f32; 4]; 3] {
    let (sin, cos) = l.flow_degrees.to_radians().sin_cos();
    let coat = [l.clearcoat, l.coat_roughness, l.coat_x, l.coat_y];
    let grain = [l.anisotropy, cos, sin, f32::from(l.mask_albedo_alpha)];
    let scatter = [
        l.scattering,
        l.transmittance,
        l.wax_mix,
        if opaque {
            l.scattering_radius.clamp(0., 1.)
        } else {
            0.
        },
    ];
    [coat, grain, scatter]
}
