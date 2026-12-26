//! Mesh placement and material overrides for animated effects.
use std::borrow::Cow;

use amper_assets::{Bounds, Indices, Mesh, Model, Primitive, Vertex};
use amper_client_core::Error;
use amper_render::{MaterialModule, MaterialPass, MaterialPhase, ModelId, RenderSetup, wgpu};
use glam::{Affine3A, FloatExt, Mat4, Quat, Vec3};
use serde::Deserialize;

use crate::{
    Anchored, BeamLength, Instance, LayerFrame,
    recipe::{Color, Common, one},
};

#[derive(Deserialize)]
pub(crate) struct MeshLayer {
    #[serde(flatten)]
    pub common: Common,
    #[serde(flatten)]
    pub visual: MeshVisual,
    #[serde(default)]
    pub scale: Scale,
    #[serde(default = "unit_scale", alias = "meshScale")]
    pub mesh_scale: [f32; 3],
    #[serde(default)]
    pub model_relative: bool,
    #[serde(default, alias = "scaleOverLife")]
    pub scale_over_life: Option<[f32; 2]>,
    #[serde(default, alias = "fadeOverLife")]
    pub fade_over_life: bool,
    #[serde(default, alias = "riseSeconds")]
    pub rise_seconds: f32,
    #[serde(default, alias = "pulseHz")]
    pub pulse_hz: f32,
    #[serde(default)]
    pub soft_distance: f32,
    #[serde(default)]
    pub hold: f32,
    #[serde(default)]
    pub boost: f32,
    #[serde(default)]
    pub coverage_cap: f32,
    pub hold_until: Option<String>,
    #[serde(default)]
    pub playback: String,
    #[serde(skip)]
    pub models: Vec<ModelId>,
    #[serde(skip)]
    pub restart_required: bool,
}

impl MeshLayer {
    pub(crate) fn cpu_bytes(&self) -> usize {
        self.hold_until.as_ref().map_or(0, String::capacity)
            + self.playback.capacity()
            + amper_client_core::vec_bytes(&self.models)
            + self.visual.asset.as_ref().map_or(0, String::capacity)
            + self
                .visual
                .materials
                .keys()
                .map(|name| size_of::<(String, Slot)>() + name.capacity())
                .sum::<usize>()
            + amper_client_core::vec_bytes(&self.visual.boxes)
            + self
                .visual
                .boxes
                .iter()
                .map(|part| part.material.capacity())
                .sum::<usize>()
    }
}

const fn unit_scale() -> [f32; 3] {
    [1.0; 3]
}

#[derive(Deserialize, PartialEq)]
pub(crate) struct MeshVisual {
    pub asset: Option<String>,
    #[serde(default)]
    materials: std::collections::BTreeMap<String, Slot>,
    #[serde(default)]
    boxes: Vec<BoxPart>,
}

#[derive(Deserialize, PartialEq)]
struct BoxPart {
    material: String,
    center: [f32; 3],
    size: [f32; 3],
    #[serde(default)]
    yaw: f32,
}

// Preserve bad fields until layer validation can name the recipe and material.
// A serde error here would be swallowed by the untagged document variants.
#[derive(Clone, Copy, Default, PartialEq)]
enum Blend {
    Opaque,
    Alpha,
    AlphaOver,
    #[default]
    Additive,
    Invalid,
}

impl<'de> Deserialize<'de> for Blend {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match serde_json::Value::deserialize(d)?.as_str() {
            Some("opaque") => Self::Opaque,
            Some("alpha") => Self::Alpha,
            Some("alpha_over") => Self::AlphaOver,
            Some("additive") => Self::Additive,
            _ => Self::Invalid,
        })
    }
}

fn emission_limit<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<f32>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(Some(value.as_f64().unwrap_or_default() as f32))
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
struct Slot {
    #[serde(default)]
    color: Color,
    #[serde(default = "one")]
    opacity: f32,
    #[serde(default)]
    emission: f32,
    #[serde(default, deserialize_with = "emission_limit")]
    emission_limit: Option<f32>,
    #[serde(default)]
    blend: Blend,
    #[serde(default)]
    falloff: f32,
    #[serde(default)]
    rim: f32,
    #[serde(default)]
    tint: bool,
}

impl Default for Slot {
    fn default() -> Self {
        Self {
            color: Color::White,
            opacity: 1.0,
            emission: 1.0,
            emission_limit: None,
            blend: Blend::Additive,
            falloff: 0.0,
            rim: 0.0,
            tint: true,
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Scale {
    mode: ScaleMode,
    #[serde(default = "one", alias = "referenceMeters")]
    reference_meters: f32,
    #[serde(default = "one", alias = "tileMeters")]
    tile_meters: f32,
}

impl Default for Scale {
    fn default() -> Self {
        Self {
            mode: ScaleMode::Fixed,
            reference_meters: 1.0,
            tile_meters: 1.0,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum ScaleMode {
    Fixed,
    #[serde(alias = "cueSize")]
    Uniform,
    AreaRadius,
    BeamSpan,
    BeamWidth,
    LineFootprint,
    BeamTile,
    Length,
}

#[derive(Clone, Copy)]
pub(crate) struct MeshDraw {
    pub model: ModelId,
    pub transform: Affine3A,
    pub payload: amper_render::InstancePayload,
}

impl MeshLayer {
    /// Drop unmatched boxes before validating a recipe for playback. An asset replaces all boxes.
    pub(crate) fn skip_unknown_boxes(&mut self, mut warn: impl FnMut(&str)) {
        let visual = &mut self.visual;
        if visual.asset.is_none() {
            visual.boxes.retain(|part| {
                let known = visual.materials.contains_key(&part.material);
                if !known {
                    warn(&part.material);
                }
                known
            });
        }
    }

    /// Checks mesh appearance and placement parameters before a recipe is accepted.
    ///
    /// # Errors
    /// Requires finite material values and one of `opaque`, `additive`, `alpha` or `alpha_over`.
    /// Emission limits must be positive and finite, and reference and tile lengths positive.
    pub fn validate(&self) -> Result<(), Error> {
        for (name, slot) in &self.visual.materials {
            // These values become WGSL literals. JSON numbers can overflow f32.
            for (field, value) in [
                ("emission", slot.emission),
                ("opacity", slot.opacity),
                ("falloff", slot.falloff),
                ("rim", slot.rim),
            ] {
                if !value.is_finite() {
                    return Err(format!("mesh slot {name}: {field} must be finite").into());
                }
            }
            if let Color::Linear(rgba) = slot.color
                && !rgba.iter().all(|c| c.is_finite())
            {
                return Err(format!("mesh slot {name}: color components must be finite").into());
            }
            if slot.blend == Blend::Invalid {
                return Err(format!(
                    "mesh slot {name}: expected blend opaque, additive, alpha or alpha_over"
                )
                .into());
            }
            if slot
                .emission_limit
                .is_some_and(|limit| !limit.is_finite() || limit <= 0.0)
            {
                return Err(format!(
                    "mesh slot {name}: emission_limit must be a positive finite number"
                )
                .into());
            }
        }
        // With an asset the boxes are not drawn.
        if self.visual.asset.is_none()
            && let Some(part) = self
                .visual
                .boxes
                .iter()
                .find(|part| !self.visual.materials.contains_key(&part.material))
        {
            return Err(format!("mesh box: unknown material {:?}", part.material).into());
        }
        if self.scale.reference_meters <= 0.0 || self.scale.tile_meters <= 0.0 {
            return Err("mesh reference and tile lengths must be positive".into());
        }
        Ok(())
    }

    /// Whether a hold condition or state playback controls this layer's lifetime.
    pub fn state_bound(&self) -> bool {
        self.hold_until.is_some() || self.playback == "state"
    }

    /// Builds a mesh draw from the resolved anchor, current instance scale and sampled layer
    /// state.
    pub fn transform(&self, at: Anchored, i: &Instance, f: LayerFrame) -> MeshDraw {
        let size = i.live.size.max(0.0);
        let radius = at.radius.unwrap_or(size);
        let factor = size / self.scale.reference_meters;
        let span = i
            .beam_length
            .map(BeamLength::current)
            .unwrap_or(at.length.unwrap_or(size));
        let width = size.max(0.13);
        let mut scale = match self.scale.mode {
            ScaleMode::Fixed => Vec3::ONE,
            ScaleMode::Uniform => Vec3::splat(factor),
            ScaleMode::AreaRadius => Vec3::new(radius * factor, 1.0, radius * factor),
            ScaleMode::BeamSpan => Vec3::new(width, factor, span),
            ScaleMode::BeamWidth => Vec3::splat(width / self.scale.reference_meters),
            ScaleMode::LineFootprint => Vec3::new(2.0 * radius * factor, 1.0, span),
            ScaleMode::BeamTile => Vec3::new(width, width, span / self.scale.tile_meters),
            ScaleMode::Length => Vec3::new(1.0, 1.0, span / self.scale.reference_meters),
        } * Vec3::from_array(self.mesh_scale);
        if self.model_relative {
            scale *= at.model_scale;
        }
        if let Some([from, to]) = self.scale_over_life {
            scale *= from.lerp(to, smooth(f.progress));
        }
        if self.rise_seconds > 0.0 {
            scale.y *= 0.05_f32.lerp(1.0, smooth(f.age / self.rise_seconds));
        }
        let mut coverage = f.release;
        if self.fade_over_life {
            coverage *= 1.0 - smooth(f.progress);
        } else if self.hold > 0.0 {
            coverage *= 1.0 - smooth((f.progress - self.hold) / (1.0 - self.hold).max(0.0001));
        }
        if self.pulse_hz > 0.0 {
            coverage *= 0.69 + 0.31 * (std::f32::consts::TAU * self.pulse_hz * f.age).cos();
        }
        MeshDraw {
            model: ModelId(0),
            transform: Affine3A::from_scale_rotation_translation(scale, at.rotation, at.position),
            payload: [
                f.tint,
                [coverage, self.boost, self.soft_distance, self.coverage_cap],
            ],
        }
    }
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(crate) fn register(
    visual: &MeshVisual,
    model: Option<&Model>,
    setup: &mut RenderSetup,
    queue: i32,
    next: &mut u32,
) -> Result<Vec<ModelId>, Error> {
    let mut out = Vec::new();
    if let Some(model) = model {
        let asset_name = visual
            .asset
            .as_deref()
            .and_then(|path| std::path::Path::new(path).file_stem())
            .and_then(|name| name.to_str());
        // Exporters may qualify the source slot as "<asset>.<slot>".
        let short_name = |m: &amper_assets::Material| {
            let name = m.name.strip_prefix(asset_name?)?.strip_prefix('.')?;
            Some(name.to_owned())
        };
        for name in visual.materials.keys() {
            let known = |m: &amper_assets::Material| {
                m.name == *name || short_name(m).as_ref() == Some(name)
            };
            if !model.materials.iter().any(known) {
                log::warn!(
                    "VFX mesh {:?} has no material {name:?}, so its settings have no effect",
                    visual.asset.as_deref().unwrap_or_default()
                );
            }
        }
        // glTF geometry is already +Y up and -Z forward. Preserve its node transforms.
        for material in 0..=model.materials.len() {
            if let Some(part) = material_part(model, material) {
                let slot = model
                    .materials
                    .get(material)
                    .map_or_else(Slot::default, |m| {
                        let authored = visual
                            .materials
                            .get(&m.name)
                            .or_else(|| visual.materials.get(&short_name(m)?));
                        authored.copied().unwrap_or(Slot {
                            color: Color::Linear(m.base_color),
                            emission: m.emissive_strength,
                            blend: match m.alpha {
                                amper_assets::AlphaMode::Blend => Blend::Alpha,
                                _ => Blend::Opaque,
                            },
                            ..Slot::default()
                        })
                    });
                out.push(register_part(setup, part, slot, next, queue)?);
            }
        }
    } else if visual.asset.is_none() {
        for (name, &slot) in &visual.materials {
            let primitives: Vec<_> = visual
                .boxes
                .iter()
                .filter(|p| p.material == *name)
                .map(box_primitive)
                .collect();
            if !primitives.is_empty() {
                out.push(register_part(
                    setup,
                    Model {
                        meshes: vec![Mesh {
                            name: name.clone(),
                            lod: 0,
                            transform: Mat4::IDENTITY,
                            skinned: false,
                            primitives,
                        }],
                        ..Model::default()
                    },
                    slot,
                    next,
                    queue,
                )?);
            }
        }
    }
    Ok(out)
}

/// The primitives of `model` that use `material`, with that material alone and the textures it
/// names. The index after the last material stands for primitives without one.
fn material_part(model: &Model, material: usize) -> Option<Model> {
    let own = model.materials.get(material);
    let id = own.map(|_| material as u32);
    let meshes: Vec<_> = model
        .meshes
        .iter()
        .filter_map(|mesh| {
            let primitives: Vec<_> = mesh
                .primitives
                .iter()
                .filter(|p| p.material == id)
                .cloned()
                .collect();
            (!primitives.is_empty()).then(|| Mesh {
                name: mesh.name.clone(),
                lod: mesh.lod,
                transform: mesh.transform,
                skinned: false,
                primitives,
            })
        })
        .collect();
    if meshes.is_empty() {
        return None;
    }
    let mut part = Model {
        meshes,
        ..Model::default()
    };
    if let Some(own) = own {
        part.materials.push(own.clone());
        part.textures.clone_from(&model.textures);
    }
    for p in part.meshes.iter_mut().flat_map(|m| &mut m.primitives) {
        p.material = id.map(|_| 0);
        // Static VFX has no skin palette. The RGBA8 attribute carries the baked
        // vertex tint and coverage ramps in the material's vertex entry point.
        let colors = p.colors.first();
        for (index, vertex) in p.vertices.iter_mut().enumerate() {
            vertex.weights = colors
                .and_then(|colors| colors.get(index))
                .copied()
                .unwrap_or([255; 4]);
        }
    }
    part.prune_textures();
    Some(part)
}

fn register_part(
    setup: &mut RenderSetup,
    model: Model,
    slot: Slot,
    next: &mut u32,
    queue: i32,
) -> Result<ModelId, Error> {
    let id = ModelId(*next);
    let opaque = slot.blend == Blend::Opaque;
    let [r, g, b, a] = match slot.color {
        Color::Linear(c) => c,
        _ => [1.0; 4],
    };
    let emission = slot.emission
        + if slot.blend == Blend::Alpha {
            0.30
        } else {
            0.0
        };
    let alpha_over = slot.blend == Blend::AlphaOver;
    let limit = slot.emission_limit.unwrap_or_default();
    let values = [
        r,
        g,
        b,
        a,
        f32::from(slot.tint),
        slot.opacity,
        emission,
        slot.falloff,
        slot.rim,
        limit,
    ];
    // Recipes are validated, but `emission` adds to a game value. A non-finite value would
    // print as a WGSL token that does not parse.
    if !values.iter().all(|v| v.is_finite()) {
        return Err("VFX mesh slot: material values must be finite".into());
    }
    let constants = slot_constants(values, alpha_over);
    let mut forward = MaterialPass::new(
        if opaque {
            MaterialPhase::Opaque
        } else {
            MaterialPhase::Transparent
        },
        "vfx_vertex",
        Some(if opaque {
            "vfx_opaque"
        } else if alpha_over {
            "vfx_alpha_over"
        } else {
            "vfx_additive"
        }),
    );
    forward.cull = None;
    forward.queue = queue;
    let mut passes = vec![forward];
    if opaque {
        for (phase, fragment) in [
            (MaterialPhase::SceneDepth, "vfx_depth"),
            (MaterialPhase::DepthNormals, "vfx_normals"),
        ] {
            let mut pass = MaterialPass::new(phase, "vfx_vertex", Some(fragment));
            pass.cull = None;
            pass.depth_write = phase == MaterialPhase::DepthNormals;
            passes.push(pass);
        }
    } else {
        passes[0].blend = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        passes.push(MaterialPass {
            cull: None,
            color_write: wgpu::ColorWrites::GREEN,
            ..MaterialPass::new(
                MaterialPhase::VfxCoverage,
                "vfx_vertex",
                Some("vfx_capture"),
            )
        });
    }
    let module = MaterialModule {
        label: "VFX mesh slot".into(),
        source: Cow::Owned(constants + include_str!("mesh.wgsl")),
        passes,
        textures: Vec::new(),
    };
    validate_slot_shader(setup.preset)?;
    *next = next.checked_add(1).ok_or("VFX model ID range exhausted")?;
    setup.set_material_module(id, module);
    setup.register_model(id, model);
    Ok(id)
}

/// The WGSL constants header of one mesh slot: `BASE` RGBA, then `TINTABLE`, `OPACITY`,
/// `EMISSION`, `FALLOFF`, `RIM` and `EMISSION_LIMIT`.
fn slot_constants(v: [f32; 10], alpha_over: bool) -> String {
    let [r, g, b, a, tint, opacity, emission, falloff, rim, limit] = v;
    format!(
        "const BASE: vec4<f32> = vec4({r:?}, {g:?}, {b:?}, {a:?});\n\
         const TINTABLE: f32 = {tint:?};\nconst OPACITY: f32 = {opacity:?};\n\
         const EMISSION: f32 = {emission:?};\nconst FALLOFF: f32 = {falloff:?};\n\
         const RIM: f32 = {rim:?};\nconst ALPHA_OVER: bool = {alpha_over};\nconst EMISSION_LIMIT: f32 = {limit:?};\n"
    )
}

/// Validates the mesh slot shader for `preset`.
///
/// Slots differ only in the scalar constants of [`slot_constants`], and finite values cannot
/// change whether the module is valid. One placeholder header therefore stands for every slot,
/// and the source is checked once per preset rather than once per slot.
fn validate_slot_shader(preset: amper_render::Preset) -> Result<(), Error> {
    let module = MaterialModule {
        label: "VFX mesh slot".into(),
        source: Cow::Owned(slot_constants([0.0; 10], false) + include_str!("mesh.wgsl")),
        passes: Vec::new(),
        textures: Vec::new(),
    };
    crate::validate_wgsl_once(&module.label, module.wgsl_source(preset, false))
}

fn box_primitive(b: &BoxPart) -> Primitive {
    let world = |p: Vec3| Vec3::new(p.x, p.z, p.y);
    let size = Vec3::from_array(b.size) * 0.5;
    let center = world(Vec3::from_array(b.center));
    let rotation = Quat::from_rotation_y(-b.yaw.to_radians());
    let mut vertices = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = -min;
    for (normal, u, v) in [
        (Vec3::X, Vec3::Y, Vec3::Z),
        (Vec3::NEG_X, Vec3::Z, Vec3::Y),
        (Vec3::Y, Vec3::Z, Vec3::X),
        (Vec3::NEG_Y, Vec3::X, Vec3::Z),
        (Vec3::Z, Vec3::X, Vec3::Y),
        (Vec3::NEG_Z, Vec3::Y, Vec3::X),
    ] {
        let base = vertices.len() as u16;
        for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            let pos = center + rotation * ((normal + u * x + v * y) * world(size));
            min = min.min(pos);
            max = max.max(pos);
            let n = rotation * normal;
            let n = n / n.abs().element_sum();
            let oct = if n.z < 0.0 {
                [
                    (1.0 - n.y.abs()) * n.x.signum(),
                    (1.0 - n.x.abs()) * n.y.signum(),
                ]
            } else {
                [n.x, n.y]
            };
            vertices.push(Vertex {
                position: pos.to_array(),
                normal: oct.map(|c| (c * 32767.0).round() as i16),
                tangent: [32767, 0],
                uv: [
                    if x < 0.0 { 0 } else { u16::MAX },
                    if y < 0.0 { 0 } else { u16::MAX },
                ],
                joints: [0; 4],
                weights: [255; 4],
            });
        }
        indices.extend([base, base + 1, base + 2, base + 1, base + 3, base + 2]);
    }
    Primitive {
        material: None,
        bounds: Bounds { min, max },
        vertices,
        indices: Indices::U16(indices),
        uv_scale: [1.0; 2],
        uv_offset: [0.0; 2],
        uv1: None,
        colors: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_assets::{Material, Mip, Texture, TextureFormat, TextureRef, TextureUsage, Wrap};
    use amper_render::Preset;

    #[test]
    fn a_part_holds_only_the_textures_of_its_material() {
        let texture = |name: &str| Texture {
            name: name.into(),
            usage: TextureUsage::Color,
            format: TextureFormat::Rgba8Srgb,
            mips: vec![Mip {
                width: 1,
                height: 1,
                bytes: vec![255; 4],
            }],
        };
        let mut model = amper_render::primitives::cuboid();
        let primitive = model.meshes[0].primitives[0].clone();
        model.meshes[0].primitives = (0..2)
            .map(|index| Primitive {
                material: Some(index),
                ..primitive.clone()
            })
            .collect();
        model.materials = [1, 0]
            .map(|texture| Material {
                base_color_texture: Some(TextureRef {
                    texture,
                    uv_set: 0,
                    wrap: [Wrap::Repeat; 2],
                    min_filter: None,
                    mag_filter: None,
                }),
                ..Material::default()
            })
            .into();
        model.textures = vec![texture("bark"), texture("leaf")];
        for (material, name) in [(0, "leaf"), (1, "bark")] {
            let part = material_part(&model, material).unwrap();
            let names: Vec<_> = part.textures.iter().map(|t| t.name.as_str()).collect();
            assert_eq!(names, [name]);
            assert_eq!(part.materials[0].base_color_texture.unwrap().texture, 0);
            assert_eq!(part.meshes[0].primitives.len(), 1);
        }
        // Nothing is drawn without a material here.
        assert!(material_part(&model, 2).is_none());
    }

    #[test]
    fn slot_header_text_is_unchanged() {
        // The renderer keys compiled shaders by this text: the same slots must keep the same
        // source, and so the same pipelines.
        assert_eq!(
            slot_constants([1.0, 0.5, 0.25, 1.0, 1.0, 0.8, 2.3, 0.0, 1.5, 0.0], true),
            "const BASE: vec4<f32> = vec4(1.0, 0.5, 0.25, 1.0);\n\
             const TINTABLE: f32 = 1.0;\nconst OPACITY: f32 = 0.8;\n\
             const EMISSION: f32 = 2.3;\nconst FALLOFF: f32 = 0.0;\n\
             const RIM: f32 = 1.5;\nconst ALPHA_OVER: bool = true;\nconst EMISSION_LIMIT: f32 = 0.0;\n"
        );
    }

    #[test]
    fn any_finite_slot_validates_like_the_placeholder() -> Result<(), Error> {
        for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
            validate_slot_shader(preset)?;
            for (v, alpha_over) in [
                ([f32::MAX; 10], true),
                ([f32::MIN; 10], false),
                ([f32::MIN_POSITIVE / 8.0; 10], true),
                (
                    [-0.0, 1e-7, 3.0e9, 1.0, 0.0, 0.5, 12.25, 4.0, 0.0, 1.28],
                    false,
                ),
            ] {
                let module = MaterialModule {
                    label: "VFX mesh slot".into(),
                    source: Cow::Owned(slot_constants(v, alpha_over) + include_str!("mesh.wgsl")),
                    passes: Vec::new(),
                    textures: Vec::new(),
                };
                crate::validate_wgsl(&module.label, &module.wgsl_source(preset, false))?;
            }
        }
        Ok(())
    }
}
