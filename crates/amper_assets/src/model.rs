//! Imported geometry, materials, skeletons and animation clips.
use amper_client_core::{
    Error,
    glam::{Mat4, Quat, Vec2, Vec3, Vec4},
    vec_bytes,
};
use serde::{Deserialize, Serialize};

use crate::{AnimSidecar, Texture};

/// One imported model: its meshes and LODs, optional skin and clips, materials, textures and
/// the animation sidecar. Units are metres and the model faces -Z, as glTF specifies.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    /// Meshes across all imported levels of detail.
    pub meshes: Vec<Mesh>,
    /// Simplified index sets keyed by mesh and primitive, finest first.
    pub lods: crate::MeshLods,
    /// Skeleton and joint palette for skinned meshes, if present.
    pub skin: Option<Skin>,
    /// Animation clips available for playback.
    pub clips: Vec<Clip>,
    /// Animation metadata and event markers associated with the model.
    pub sidecar: AnimSidecar,
    /// Materials indexed by mesh primitives.
    pub materials: Vec<Material>,
    /// Textures indexed by material texture references.
    pub textures: Vec<Texture>,
    /// Nonfatal diagnostics collected during import.
    pub warnings: Vec<String>,
}

/// The named parts visible in one instance of the model used to resolve this mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PartMask(u64);

impl PartMask {
    /// Draws every part, including unnamed meshes.
    pub const ALL: Self = Self(u64::MAX);

    /// Tests a part index from [`Model::part_names`]. Meshes without an index are always visible.
    pub fn includes(self, part: Option<u8>) -> bool {
        part.is_none_or(|bit| {
            1_u64
                .checked_shl(u32::from(bit))
                .is_some_and(|bit| self.0 & bit != 0)
        })
    }
}

impl Model {
    /// The unique part names in mask bit order. LOD suffixes are omitted.
    pub fn part_names(&self) -> impl Iterator<Item = &str> {
        self.meshes
            .iter()
            .filter_map(Mesh::part_name)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
    }

    /// Resolves visible parts once when the model is loaded. Unnamed meshes always draw.
    ///
    /// Returns an error when the model has more than 64 distinct named parts. Use the
    /// resulting mask with this model and resolve it again if the model is replaced.
    pub fn part_mask(&self, visible: impl Fn(&str) -> bool) -> Result<PartMask, Error> {
        let mut mask = PartMask::ALL;
        for (index, name) in self.part_names().enumerate() {
            if index >= u64::BITS as usize {
                return Err("part masks support at most 64 named model parts".into());
            }
            if !visible(name) {
                mask.0 &= !(1 << index);
            }
        }
        Ok(mask)
    }

    /// Resolves the visible parts whose names start with `prefix`.
    pub fn part_mask_prefix(&self, prefix: &str) -> Result<PartMask, Error> {
        self.part_mask(|name| name.starts_with(prefix))
    }

    /// Heap payload of the imported model, including CPU texture data and vector capacity.
    pub fn heap_bytes(&self) -> usize {
        vec_bytes(&self.meshes)
            + self
                .lods
                .values()
                .map(|levels| {
                    vec_bytes(levels) + levels.iter().map(|l| vec_bytes(&l.indices)).sum::<usize>()
                })
                .sum::<usize>()
            + self
                .meshes
                .iter()
                .map(|mesh| {
                    mesh.name.capacity()
                        + vec_bytes(&mesh.primitives)
                        + mesh
                            .primitives
                            .iter()
                            .map(|primitive| {
                                vec_bytes(&primitive.vertices)
                                    + match &primitive.indices {
                                        Indices::U16(indices) => vec_bytes(indices),
                                        Indices::U32(indices) => vec_bytes(indices),
                                    }
                                    + primitive.uv1.as_ref().map_or(0, vec_bytes)
                                    + vec_bytes(&primitive.colors)
                                    + primitive.colors.iter().map(vec_bytes).sum::<usize>()
                            })
                            .sum::<usize>()
                })
                .sum::<usize>()
            + self.skin.as_ref().map_or(0, Skin::heap_bytes)
            + vec_bytes(&self.clips)
            + self.clips.iter().map(Clip::heap_bytes).sum::<usize>()
            + self.sidecar.heap_bytes()
            + vec_bytes(&self.materials)
            + self
                .materials
                .iter()
                .map(|material| material.name.capacity())
                .sum::<usize>()
            + vec_bytes(&self.textures)
            + self.textures.iter().map(Texture::heap_bytes).sum::<usize>()
            + vec_bytes(&self.warnings)
            + self.warnings.iter().map(String::capacity).sum::<usize>()
    }

    /// Drops texture data not referenced by the current mesh primitives.
    /// Material indices stay stable for callers that look up export metadata.
    pub fn prune_textures(&mut self) {
        retain_material_textures(&mut self.materials, &self.meshes, &mut self.textures);
    }

    /// Returns the first clip with this exact name, or `None` if absent.
    pub fn clip(&self, name: &str) -> Option<&Clip> {
        self.clips.iter().find(|clip| clip.name == name)
    }

    /// Retains the requested LOD where available and falls back to the closest mesh LOD.
    pub fn lod(&self, requested: u8) -> impl Iterator<Item = &Mesh> {
        let lod = self
            .meshes
            .iter()
            .map(|mesh| mesh.lod)
            .min_by_key(|lod| (lod.abs_diff(requested), *lod));
        self.meshes.iter().filter(move |mesh| Some(mesh.lod) == lod)
    }
}

pub(crate) fn retain_material_textures<T>(
    materials: &mut [Material],
    meshes: &[Mesh],
    textures: &mut Vec<T>,
) {
    let used: std::collections::BTreeSet<_> = meshes
        .iter()
        .flat_map(|mesh| &mesh.primitives)
        .filter_map(|primitive| primitive.material)
        .collect();
    let mut remap = vec![None; textures.len()];
    for (index, material) in materials.iter_mut().enumerate() {
        for reference in material.texture_refs() {
            if let Some(slot) = reference
                .as_ref()
                .and_then(|r| remap.get_mut(r.texture as usize))
                && used.contains(&(index as u32))
            {
                *slot = Some(0);
            } else {
                *reference = None;
            }
        }
    }
    let mut indices = remap.iter_mut();
    let mut next = 0;
    textures.retain(|_| {
        let index = indices.next().expect("one index per texture");
        if index.is_none() {
            return false;
        }
        *index = Some(next);
        next += 1;
        true
    });
    for reference in materials
        .iter_mut()
        .flat_map(Material::texture_refs)
        .flatten()
    {
        reference.texture = remap[reference.texture as usize].expect("referenced texture retained");
    }
}

/// A group of primitives sharing a transform and level of detail.
#[derive(Clone, Debug, PartialEq)]
pub struct Mesh {
    /// Mesh name, falling back to the node name on import. Use `lod` for the resolved detail level.
    pub name: String,
    /// Level of detail, with zero denoting the most detailed level.
    pub lod: u8,
    /// Model-space transform for static meshes. For skinned meshes, use the joint palette.
    pub transform: Mat4,
    /// Whether the joint palette transforms this mesh's vertices.
    pub skinned: bool,
    /// Primitives in source order, each with an optional material.
    pub primitives: Vec<Primitive>,
}

impl Mesh {
    /// The mesh's part name shared across LODs, if an authored name is present.
    pub fn part_name(&self) -> Option<&str> {
        let name = match self.name.rsplit_once("_LOD") {
            Some((base, lod)) if lod.parse::<u8>().is_ok() => base,
            _ => &self.name,
        };
        (!name.is_empty()).then_some(name)
    }
}

/// Indexed triangles that share a material and vertex data.
#[derive(Clone, Debug, PartialEq)]
pub struct Primitive {
    /// Index into the model's materials, or `None` for the default material.
    pub material: Option<u32>,
    /// Local bounds before applying the mesh transform.
    pub bounds: Bounds,
    /// Packed vertices in the order addressed by the indices.
    pub vertices: Vec<Vertex>,
    /// Vertex indices in groups of three, one group per triangle.
    pub indices: Indices,
    /// UV0 = decoded unorm16 * uv_scale + uv_offset.
    pub uv_scale: [f32; 2],
    /// UV offset added after scaling the normalized UV0 coordinates.
    pub uv_offset: [f32; 2],
    /// Second set of UV coordinates, one pair per vertex when present.
    pub uv1: Option<Vec<[f32; 2]>>,
    /// Vertex colour sets, each with one RGBA value per vertex in normalized 8-bit channels.
    pub colors: Vec<Vec<[u8; 4]>>,
}

/// An axis-aligned bounding box in metres.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bounds {
    /// Lowest coordinate on each axis.
    pub min: Vec3,
    /// Highest coordinate on each axis.
    pub max: Vec3,
}

/// Interleaved GPU vertex. The last bit of tangent Y stores bitangent handedness.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    /// Local position in metres.
    pub position: [f32; 3],
    /// Unit normal encoded as two signed octahedral coordinates.
    pub normal: [i16; 2],
    /// Octahedral tangent with handedness in the low bit of Y.
    pub tangent: [i16; 2],
    /// UV0 encoded from 0 to 65535 per axis before applying the primitive's scale and offset.
    pub uv: [u16; 2],
    /// Four indices into the skin's joint palette.
    pub joints: [u8; 4],
    /// Weights for the corresponding joints, with 255 representing full influence.
    pub weights: [u8; 4],
}

const _: () = assert!(std::mem::size_of::<Vertex>() == 32);

impl Vertex {
    /// Packs one skinned vertex exactly as the glTF importer does: the normal is
    /// octahedron-encoded into `i16` pairs, `uv` is stored as unorm16, and `joints` and
    /// `weights` are the importer's `[u8; 4]` palette indices and unorm8 weights (`255` is
    /// full weight). The tangent is the engine's default, `[32766, 0]`; use
    /// [`Vertex::with_tangent`] for a model with a normal map.
    pub fn new(position: Vec3, normal: Vec3, uv: Vec2, joints: [u8; 4], weights: [u8; 4]) -> Self {
        Self {
            position: position.to_array(),
            normal: octahedral(normal),
            tangent: [32766, 0],
            uv: uv.to_array().map(unorm16),
            joints,
            weights,
        }
    }

    /// Like [`Vertex::new`] but with an explicit tangent. The sign of `tangent.w` is the
    /// bitangent handedness, stored in the low bit of the encoded tangent Y as a shader
    /// decodes it.
    pub fn with_tangent(
        position: Vec3,
        normal: Vec3,
        tangent: Vec4,
        uv: Vec2,
        joints: [u8; 4],
        weights: [u8; 4],
    ) -> Self {
        Self {
            position: position.to_array(),
            normal: octahedral(normal),
            tangent: encode_tangent(tangent),
            uv: uv.to_array().map(unorm16),
            joints,
            weights,
        }
    }

    /// Returns the bitangent sign, +1 for an even encoded tangent Y and −1 for an odd one.
    pub fn tangent_handedness(&self) -> f32 {
        if self.tangent[1] & 1 == 0 { 1.0 } else { -1.0 }
    }
}

/// Encodes a unit direction as two octahedron coordinates, the importer's vertex format.
fn octahedral(normal: Vec3) -> [i16; 2] {
    let mut n = normal / normal.abs().element_sum();
    if n.z < 0.0 {
        n = Vec3::new(1.0 - n.y.abs(), 1.0 - n.x.abs(), 0.0) * n.signum();
    }
    [n.x, n.y].map(|v| (v * 32767.0).round() as i16)
}

fn encode_tangent(tangent: Vec4) -> [i16; 2] {
    let mut encoded = octahedral(tangent.truncate());
    encoded[1] = (encoded[1].max(-32766) & !1) | i16::from(tangent.w < 0.0);
    encoded
}

fn unorm16(value: f32) -> u16 {
    (value * 65535.0).round() as u16
}

/// Vertex indices stored at the primitive's chosen integer width.
#[derive(Clone, Debug, PartialEq)]
pub enum Indices {
    /// Uses 16-bit vertex indices.
    U16(
        /// Indices in draw order, each in `0..=65535`.
        Vec<u16>,
    ),
    /// Uses 32-bit vertex indices.
    U32(
        /// Indices in draw order, each addressing one vertex.
        Vec<u32>,
    ),
}

impl Indices {
    /// Returns the number of indices, counting repeated vertices.
    pub fn len(&self) -> usize {
        match self {
            Self::U16(indices) => indices.len(),
            Self::U32(indices) => indices.len(),
        }
    }

    /// Returns whether the index buffer contains no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Yields indices in draw order, widening 16-bit values to `u32`.
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        let (short, long) = match self {
            Self::U16(indices) => (indices.as_slice(), &[][..]),
            Self::U32(indices) => (&[][..], indices.as_slice()),
        };
        short
            .iter()
            .copied()
            .map(u32::from)
            .chain(long.iter().copied())
    }
}

/// A pose hierarchy with a skinning palette and named attachment points.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Skin {
    /// Pose nodes in parent-before-child order, including animated rig ancestors and sockets.
    pub bones: Vec<Bone>,
    /// Palette order. Each vertex joint index addresses this array.
    pub joints: Vec<Joint>,
    /// Named attachment points that follow the pose.
    pub sockets: Vec<Socket>,
}

impl Skin {
    /// Heap payload reserved for bones, joints, sockets and their names.
    pub fn heap_bytes(&self) -> usize {
        vec_bytes(&self.bones)
            + vec_bytes(&self.joints)
            + vec_bytes(&self.sockets)
            + self
                .bones
                .iter()
                .map(|bone| bone.name.capacity())
                .sum::<usize>()
            + self
                .sockets
                .iter()
                .map(|socket| socket.name.capacity())
                .sum::<usize>()
    }

    /// The inverse bind matrix of every bone, in bone order, from the bones' rest pose.
    ///
    /// A bone's rest is relative to its parent, so each bind transform here is the full
    /// model-space chain from the root. Use this when a model's vertices are authored in
    /// model space at the bind pose, which is the usual case for a skinned mesh built in
    /// code. Bones must be in parent-before-child order, as [`Skin::bones`] requires.
    pub fn inverse_binds_from_bones(bones: &[Bone]) -> Vec<Joint> {
        amper_client_core::heap_scope!(Anim);
        let mut global: Vec<Mat4> = Vec::with_capacity(bones.len());
        bones
            .iter()
            .enumerate()
            .map(|(index, bone)| {
                let parent = bone
                    .parent
                    .map(|parent| parent as usize)
                    .filter(|&parent| parent < index)
                    .and_then(|parent| global.get(parent).copied())
                    .unwrap_or(Mat4::IDENTITY);
                let bind = parent * bone.rest.matrix();
                global.push(bind);
                Joint {
                    bone: index as u32,
                    inverse_bind: bind.inverse(),
                }
            })
            .collect()
    }
}

/// A node in the skin's pose hierarchy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bone {
    /// Name of the pose node.
    pub name: String,
    /// Index of an earlier bone in the skin, or `None` for a root.
    pub parent: Option<u32>,
    /// Local transform relative to the parent in the rest pose.
    pub rest: Trs,
}

/// A transform that scales, rotates and then translates a point.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trs {
    /// Displacement in metres along each axis.
    pub translation: Vec3,
    /// Rotation as a unit quaternion.
    pub rotation: Quat,
    /// Unitless scale factors along the local axes.
    pub scale: Vec3,
}

impl Trs {
    /// Builds the matrix that applies scale, rotation and translation in that order.
    ///
    /// # Panics
    /// Panics if glam assertions are enabled and the rotation is not normalized.
    pub fn matrix(self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }
}

/// One entry in the skinning palette.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Joint {
    /// Index into the skin's bones for this joint.
    pub bone: u32,
    /// Maps bind-pose vertex positions into the joint's local space.
    pub inverse_bind: Mat4,
}

impl Joint {
    /// A joint for `bone` whose inverse bind takes a vertex from the bone's bind pose to the
    /// bone's own space. `bind` is the bone's model-space transform at the bind pose.
    pub fn from_bind_pose(bone: u32, bind: Trs) -> Self {
        Self {
            bone,
            inverse_bind: bind.matrix().inverse(),
        }
    }
}

/// A named attachment point on the animated skeleton.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Socket {
    /// Exported name including the socket_ prefix.
    pub name: String,
    /// Index of the bone whose pose determines the attachment transform.
    pub bone: u32,
}

/// An animation sampled over a fixed time span.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    /// Name used to look up this clip on the model.
    pub name: String,
    /// Sampling rate in frames per second.
    pub fps: u16,
    /// Playback length in seconds at normal speed.
    pub duration: f32,
    /// Number of poses sampled from time zero at `fps`. The last sample can fall just short
    /// of the clip duration.
    pub sample_count: u32,
    /// Animation channels grouped by target bone.
    pub tracks: Vec<BoneTrack>,
}

impl Clip {
    /// Heap payload reserved for a clip name, tracks and samples.
    pub fn heap_bytes(&self) -> usize {
        fn samples<T>(track: &Option<Track<T>>) -> usize {
            match track {
                Some(Track::Samples(values)) => vec_bytes(values),
                _ => 0,
            }
        }
        self.name.capacity()
            + vec_bytes(&self.tracks)
            + self
                .tracks
                .iter()
                .map(|track| samples(&track.rotation) + samples(&track.translation))
                .sum::<usize>()
    }
}

/// Local rotation and translation channels for one bone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BoneTrack {
    /// Index of the animated bone in the skin.
    pub bone: u32,
    /// Missing properties use the bone's rest transform.
    pub rotation: Option<Track<Quat>>,
    /// Local translation in metres, falling back to the rest translation when absent.
    pub translation: Option<Track<Vec3>>,
}

/// Values of one animated property over a clip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Track<T> {
    /// Holds the property fixed throughout the clip.
    Constant(
        /// Value used at every sample.
        T,
    ),
    /// Stores the property at successive sample times.
    Samples(
        /// Values in playback order, one per clip sample.
        Vec<T>,
    ),
}

/// Stock lighting model. Legacy packs and glTF imports retain their original appearance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shading {
    /// Uses the default stylized lighting model.
    #[default]
    Stylized,
    /// Uses physically based metallic-roughness shading.
    Pbr,
}

impl Shading {
    fn is_stylized(&self) -> bool {
        *self == Self::Stylized
    }
}

/// Surface factors, texture maps and rendering options for a primitive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Material {
    /// Lighting model used to shade the surface.
    #[serde(default, skip_serializing_if = "Shading::is_stylized")]
    pub shading: Shading,
    /// Material name supplied by the asset.
    pub name: String,
    /// Linear RGBA multiplier with each component in `0..=1`.
    pub base_color: [f32; 4],
    /// Metalness from 0 for a dielectric to 1 for a metal.
    pub metallic: f32,
    /// Surface roughness from 0 for smooth to 1 for fully rough.
    pub roughness: f32,
    /// Linear RGB emission factors before applying emissive strength.
    pub emissive: [f32; 3],
    /// Nonnegative multiplier for emitted light, with 1 preserving the original intensity.
    pub emissive_strength: f32,
    /// How surface alpha affects visibility and blending.
    pub alpha: AlphaMode,
    /// Whether both front and back faces are visible.
    pub double_sided: bool,
    /// Colour and alpha map multiplied by the base colour factor.
    pub base_color_texture: Option<TextureRef>,
    /// Map with roughness in green and metalness in blue.
    pub metallic_roughness_texture: Option<TextureRef>,
    /// Tangent-space normal map.
    pub normal_texture: Option<TextureRef>,
    #[serde(default, skip_serializing_if = "Lobes::disabled")]
    /// Additional coating, directional reflection and subsurface lighting settings.
    pub lobes: Lobes,
    /// Multiplier for the normal map's X and Y components before normalization.
    pub normal_scale: f32,
    /// Ambient occlusion map sampled from the red channel.
    pub occlusion_texture: Option<TextureRef>,
    /// Occlusion map influence from 0 for none to 1 for full strength.
    pub occlusion_strength: f32,
    /// Colour map modulating the material's emission.
    pub emissive_texture: Option<TextureRef>,
}

/// Optional direct-light lobes. Angles in degrees, normal offsets in tangent space.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lobes {
    /// Mute a layer without losing its authored strength.
    pub clearcoat_enabled: bool,
    /// Enables directional highlights without changing the stored anisotropy.
    pub anisotropy_enabled: bool,
    /// Enables both subsurface scattering and transmitted light.
    pub scattering_enabled: bool,
    /// Uses albedo alpha to mask subsurface scattering.
    pub mask_albedo_alpha: bool,
    /// Strength of the clear reflective layer over the base material.
    pub clearcoat: f32,
    /// Roughness of reflections in the clear layer.
    pub coat_roughness: f32,
    /// X component of the coating normal, clamped to −1 through 1 by [`Self::active`].
    pub coat_x: f32,
    /// Y component of the coating normal, clamped to −1 through 1 by [`Self::active`].
    pub coat_y: f32,
    /// Strength of directional highlights along the material grain.
    pub anisotropy: f32,
    /// Rotation of the grain direction in degrees.
    pub flow_degrees: f32,
    /// Strength of subsurface light diffusion.
    pub scattering: f32,
    /// Strength of light passing through the surface.
    pub transmittance: f32,
    /// Normalized transmission depth, clamped to 0 through 1 by [`Self::active`].
    pub transmission_depth: f32,
    /// Diffusion radius in metres.
    pub scattering_radius: f32,
    /// The material resolver packed independent coat XY into normal BA.
    pub packed_coat: bool,
    /// Zero selects skin, one wax and two marble.
    pub wax_mix: f32,
    /// Depth of a woven thread pattern from 0 (off) to 1. It follows the UVs of the normal map and
    /// fades with distance before its threads get smaller than a pixel.
    pub weave: f32,
    /// Threads across one UV unit.
    pub weave_threads: f32,
    /// Weave in diagonal ribs like denim instead of over and under.
    pub twill: bool,
    /// Strength of the soft light that fibres catch at grazing angles.
    pub sheen: f32,
}
impl Default for Lobes {
    fn default() -> Self {
        Self {
            clearcoat_enabled: true,
            anisotropy_enabled: true,
            scattering_enabled: true,
            mask_albedo_alpha: false,
            clearcoat: 0.,
            coat_roughness: 0.2,
            coat_x: 0.,
            coat_y: 0.,
            anisotropy: 0.,
            flow_degrees: 0.,
            scattering: 0.,
            transmittance: 0.,
            transmission_depth: 0.05,
            wax_mix: 0.,
            scattering_radius: 0.065,
            packed_coat: false,
            weave: 0.,
            weave_threads: 120.,
            twill: false,
            sheen: 0.,
        }
    }
}
impl Lobes {
    /// Prepares settings for rendering by zeroing disabled strengths and clamping
    /// the coating normal components and transmission depth.
    pub fn active(mut self) -> Self {
        self.coat_x = self.coat_x.clamp(-1., 1.);
        self.coat_y = self.coat_y.clamp(-1., 1.);
        self.transmission_depth = self.transmission_depth.clamp(0., 1.);
        self.weave = self.weave.clamp(0., 1.);
        self.weave_threads = self.weave_threads.max(0.);
        self.sheen = self.sheen.clamp(0., 1.);
        if !self.clearcoat_enabled {
            self.clearcoat = 0.;
        }
        if !self.anisotropy_enabled {
            self.anisotropy = 0.;
        }
        if !self.scattering_enabled {
            self.scattering = 0.;
            self.transmittance = 0.;
        }
        self
    }

    fn disabled(&self) -> bool {
        *self == Self::default()
    }
}

/// glTF factor defaults with the legacy lighting model.
impl Default for Material {
    fn default() -> Self {
        Self {
            name: String::new(),
            shading: Shading::Stylized,
            base_color: [1.; 4],
            metallic: 1.,
            roughness: 1.,
            emissive: [0.; 3],
            emissive_strength: 1.,
            alpha: AlphaMode::Opaque,
            double_sided: false,
            base_color_texture: None,
            metallic_roughness_texture: None,
            normal_texture: None,
            lobes: Lobes::default(),
            normal_scale: 1.,
            occlusion_texture: None,
            occlusion_strength: 1.,
            emissive_texture: None,
        }
    }
}

impl Material {
    fn texture_refs(&mut self) -> [&mut Option<TextureRef>; 5] {
        [
            &mut self.base_color_texture,
            &mut self.metallic_roughness_texture,
            &mut self.normal_texture,
            &mut self.occlusion_texture,
            &mut self.emissive_texture,
        ]
    }
}

/// How a material uses alpha to composite its surface.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum AlphaMode {
    /// Treats the surface as fully opaque.
    Opaque,
    /// Discards fragments below the alpha cutoff.
    Mask(
        /// Alpha threshold passed to the renderer without clamping.
        f32,
    ),
    /// Blends the surface with the background using alpha.
    Blend,
}

/// A model texture with its UV set and sampling options.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextureRef {
    /// Index into the model's textures.
    pub texture: u32,
    /// Coordinate set, 0 for UV0 or 1 for UV1.
    pub uv_set: u32,
    /// Address modes for U and V, in that order.
    pub wrap: [Wrap; 2],
    /// Filter for minification, or `None` if unspecified.
    pub min_filter: Option<Filter>,
    /// Filter for magnification, normally nearest or linear when specified.
    pub mag_filter: Option<Filter>,
}

/// How a sampler handles coordinates outside the unit interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Wrap {
    /// Repeats the texture every unit.
    Repeat,
    /// Reverses direction on alternate repetitions.
    Mirror,
    /// Extends the nearest edge texel beyond the texture.
    Clamp,
}

/// How a sampler selects and combines texels and mip levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Filter {
    /// Selects the nearest texel at the base level.
    Nearest,
    /// Interpolates adjacent texels at the base level.
    Linear,
    /// Selects the nearest texel in the nearest mip level.
    NearestMipmapNearest,
    /// Interpolates adjacent texels in the nearest mip level.
    LinearMipmapNearest,
    /// Blends the nearest texel from each of two adjacent mip levels.
    NearestMipmapLinear,
    /// Interpolates texels within two adjacent mip levels and blends the results.
    LinearMipmapLinear,
}

/// The shader's octahedron decode (`geometry.wgsl`), used by the simplifier.
pub(crate) fn oct_decode(encoded: [i16; 2]) -> Vec3 {
    use amper_client_core::glam::Vec2Swizzles;
    let encoded = Vec2::new(
        f32::from(encoded[0]) / 32767.0,
        f32::from(encoded[1]) / 32767.0,
    );
    let z = 1.0 - encoded.x.abs() - encoded.y.abs();
    let xy = if z < 0.0 {
        (1.0 - encoded.yx().abs()) * encoded.signum()
    } else {
        encoded
    };
    Vec3::new(xy.x, xy.y, z).normalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertex_new_round_trips_through_the_vertex_decode() {
        for normal in [Vec3::Y, Vec3::NEG_Z, Vec3::new(0.3, -0.8, 0.5).normalize()] {
            let vertex = Vertex::new(
                Vec3::new(1.0, 2.0, 3.0),
                normal,
                Vec2::new(0.25, 1.0),
                [2, 1, 0, 0],
                [255, 0, 0, 0],
            );
            assert_eq!(vertex.position, [1.0, 2.0, 3.0]);
            let decoded = oct_decode(vertex.normal);
            assert!(
                decoded.distance(normal) < 0.002,
                "{normal:?} decoded as {decoded:?}"
            );
            assert_eq!(vertex.uv, [16384, 65535]);
            assert_eq!(vertex.joints, [2, 1, 0, 0]);
            assert_eq!(vertex.weights, [255, 0, 0, 0]);
            assert_eq!(vertex.tangent_handedness(), 1.0);
        }
    }

    #[test]
    fn with_tangent_keeps_the_handedness_bit() {
        let normal = Vec3::Y;
        let tangent = Vec3::X.extend(-1.0);
        let vertex = Vertex::with_tangent(
            Vec3::ZERO,
            normal,
            tangent,
            Vec2::ZERO,
            [0; 4],
            [255, 0, 0, 0],
        );
        assert_eq!(vertex.tangent_handedness(), -1.0);
        assert!(oct_decode(vertex.tangent).distance(Vec3::X) < 0.002);
    }

    #[test]
    fn inverse_binds_from_bones_walks_the_parent_chain() {
        let translation = |x: f32, y: f32| Trs {
            translation: Vec3::new(x, y, 0.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        };
        let bones = [
            Bone {
                name: "hip".into(),
                parent: None,
                rest: translation(0.0, 1.0),
            },
            Bone {
                name: "hand".into(),
                parent: Some(0),
                rest: translation(0.5, 0.5),
            },
        ];
        let joints = Skin::inverse_binds_from_bones(&bones);
        assert_eq!(joints.len(), 2);
        assert_eq!(joints[0].bone, 0);
        assert_eq!(joints[1].bone, 1);
        // The hand's bind pose is its parent's translation plus its own.
        let hand = joints[1].inverse_bind * Vec3::new(0.5, 1.5, 0.0).extend(1.0);
        assert!(hand.truncate().length() < 1e-5, "{hand:?}");
        let hip = joints[0].inverse_bind * Vec3::new(0.0, 1.0, 0.0).extend(1.0);
        assert!(hip.truncate().length() < 1e-5, "{hip:?}");
    }

    #[test]
    fn from_bind_pose_inverts_the_models_space_transform() {
        let bind = Trs {
            translation: Vec3::new(0.0, 2.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        };
        let joint = Joint::from_bind_pose(3, bind);
        assert_eq!(joint.bone, 3);
        let local = joint.inverse_bind.transform_point3(Vec3::Y * 2.0);
        assert!(local.length() < 1e-5, "{local:?}");
    }
}
