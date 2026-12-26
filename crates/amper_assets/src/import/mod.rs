mod animation;
mod geometry;

use std::collections::{BTreeMap, BTreeSet};

use amper_client_core::Error;
use amper_client_core::glam::{Mat4, Quat};
use gltf::{
    Document, Gltf,
    accessor::{DataType, Dimensions},
    buffer, image,
};

use crate::{
    AlphaMode, AnimSidecar, Bone, Filter, Joint, Material, Model, Skin, Socket, Texture,
    TextureRef, TextureUsage, Trs, Wrap,
};

/// Imports a GLB and optional, already parsed sidecar. The resolver handles relative image
/// and buffer URIs beside the GLB. An embedded-only GLB never calls it.
pub fn import(
    bytes: &[u8],
    sidecar: Option<AnimSidecar>,
    mut resolve: impl FnMut(&str) -> Result<Vec<u8>, Error>,
) -> Result<Model, Error> {
    amper_client_core::heap_scope!(Assets);
    ParsedGlb::new(bytes)?
        .import(sidecar, &mut resolve)
        .map(|(model, _)| model)
}

/// Imports only the requested mesh LOD and reads only images its materials reference.
pub fn import_lod(
    bytes: &[u8],
    lod: u8,
    mut resolve: impl FnMut(&str) -> Result<Vec<u8>, Error>,
) -> Result<Model, Error> {
    amper_client_core::heap_scope!(Assets);
    ParsedGlb::new(bytes)?
        .import_selected(None, &mut resolve, Some(lod))
        .map(|(model, _)| model)
}

pub(crate) struct ParsedGlb {
    document: Document,
    blob: Option<Vec<u8>>,
}

impl ParsedGlb {
    pub(crate) fn new(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > crate::pack::MAX_PACK_SIZE {
            return Err("glTF exceeds the size limit".into());
        }
        // `gltf` subtracts the 12 bytes of the header from this length without a check.
        if bytes.starts_with(b"glTF")
            && let Some(&length) = bytes.get(8..).and_then(<[u8]>::first_chunk)
            && u32::from_le_bytes(length) < 12
        {
            return Err("GLB is shorter than its own header".into());
        }
        let Gltf { document, blob } = Gltf::from_slice_without_validation(bytes)?;
        let json = document.into_json();
        // gltf-json's primitive validation hook indexes POSITION before checking its bounds.
        for primitive in json.meshes.iter().flat_map(|mesh| &mesh.primitives) {
            if primitive
                .attributes
                .values()
                .any(|index| index.value() >= json.accessors.len())
            {
                return Err("glTF mesh attribute refers to a missing accessor".into());
            }
        }
        let document = Document::from_json(json)?;
        validate_document(&document)?;
        Ok(Self { document, blob })
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn blob_capacity(&self) -> usize {
        self.blob.as_ref().map_or(0, Vec::capacity)
    }

    pub(crate) fn dependencies(&self) -> BTreeSet<&str> {
        let buffers = self
            .document
            .buffers()
            .filter_map(|buffer| match buffer.source() {
                buffer::Source::Uri(uri) => Some(uri),
                buffer::Source::Bin => None,
            });
        // Only images bound by materials reach the full model importer.
        let (_, used) = materials(&self.document);
        let images = used.into_iter().filter_map(|(index, _)| {
            match self.document.images().nth(index)?.source() {
                image::Source::Uri { uri, .. } => Some(uri),
                image::Source::View { .. } => None,
            }
        });
        buffers.chain(images).collect()
    }

    // Only runtime loads need the PNG slots. A single uncompressed mip
    // can also be authored in a KTX2 and must be left alone.
    pub(crate) fn import(
        self,
        sidecar: Option<AnimSidecar>,
        resolve: &mut impl FnMut(&str) -> Result<Vec<u8>, Error>,
    ) -> Result<(Model, Vec<usize>), Error> {
        self.import_selected(sidecar, resolve, None)
    }

    fn import_selected(
        self,
        sidecar: Option<AnimSidecar>,
        resolve: &mut impl FnMut(&str) -> Result<Vec<u8>, Error>,
        lod: Option<u8>,
    ) -> Result<(Model, Vec<usize>), Error> {
        let Self { document, mut blob } = self;
        let mut sidecar = sidecar.unwrap_or_default();
        sidecar.validate()?;
        let buffers = document
            .buffers()
            .map(|buffer| {
                let bytes = match buffer.source() {
                    buffer::Source::Bin => blob.take().ok_or("GLB has no binary chunk")?,
                    buffer::Source::Uri(uri) => resolve(uri)?,
                };
                if bytes.len() < buffer.length() {
                    return Err("glTF buffer is truncated".into());
                }
                Ok(bytes)
            })
            .collect::<Result<Vec<_>, Error>>()?;
        validate_views(&document, &buffers)?;
        let data = |index| buffers.get(index).map(Vec::as_slice);
        let nodes = Nodes::new(&document)?;
        let mut warnings = texture_transform_warnings(&document);
        let skin_count = document.skins().len();
        if skin_count > 1 {
            return Err("a model can contain at most one skin".into());
        }
        let skin_source = document.skins().next();
        let (skin, bone_indices, motion_bone) = build_skin(skin_source, &nodes, data)?;
        let (mut materials, mut images) = materials(&document);
        crate::pack::check_texture_count(images.len())?;
        let (mut meshes, authored) = geometry::meshes(&nodes, skin.as_ref(), &materials, data)?;
        let lods = if authored {
            crate::MeshLods::new()
        } else {
            crate::lod::generate(&meshes)
        };
        if let Some(requested) = lod
            && let Some(selected) = meshes
                .iter()
                .map(|mesh| mesh.lod)
                .min_by_key(|lod| (lod.abs_diff(requested), *lod))
        {
            meshes.retain(|mesh| mesh.lod == selected);
            crate::model::retain_material_textures(&mut materials, &meshes, &mut images);
        }
        let clips = animation::clips(
            &document,
            skin.as_ref(),
            &bone_indices,
            motion_bone,
            &mut sidecar,
            data,
            &mut warnings,
        )?;
        let mut remaining_texture_bytes = crate::pack::MAX_DECODED_SIZE;
        let mut pngs = Vec::new();
        let textures = images
            .into_iter()
            .enumerate()
            .map(|(slot, (index, usage))| {
                let source = document.images().nth(index).ok_or("invalid image index")?;
                let name = source
                    .name()
                    .map_or_else(|| format!("image_{index}"), str::to_owned);
                let external;
                let bytes = match source.source() {
                    image::Source::View { view, .. } => {
                        &buffers[view.buffer().index()]
                            [view.offset()..view.offset() + view.length()]
                    }
                    image::Source::Uri { uri, .. } => {
                        external = resolve(uri)?;
                        &external
                    }
                };
                if !bytes.starts_with(&ktx2::MAGIC) {
                    pngs.push(slot);
                }
                Texture::from_bytes_with_budget(name, usage, bytes, &mut remaining_texture_bytes)
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let model = Model {
            lods,
            meshes,
            skin,
            clips,
            sidecar,
            materials,
            textures,
            warnings,
        };
        Ok((model, pngs))
    }
}

fn validate_document(document: &Document) -> Result<(), Error> {
    for image in &document.as_json().images {
        match (&image.buffer_view, &image.mime_type, &image.uri) {
            (Some(_), Some(mime), None) if !mime.0.is_empty() => {}
            (None, _, Some(uri)) if !uri.is_empty() => {}
            _ => return Err("glTF image requires a URI or a buffer view with a MIME type".into()),
        }
    }

    use DataType::{F32, I8, I16, U8, U16, U32};
    use Dimensions::{Mat4, Scalar, Vec2, Vec3, Vec4};
    use gltf::{Semantic, animation::Property};

    let check = |accessor: gltf::Accessor<'_>, types: &[DataType], dimensions: &[Dimensions]| {
        if !types.contains(&accessor.data_type()) || !dimensions.contains(&accessor.dimensions()) {
            return Err(format!(
                "invalid glTF accessor {} type or dimensions",
                accessor.index()
            )
            .into());
        }
        Ok::<(), Error>(())
    };
    for mesh in document.meshes() {
        for primitive in mesh.primitives() {
            if let Some(indices) = primitive.indices() {
                check(indices, &[U8, U16, U32], &[Scalar])?;
            }
            for (semantic, accessor) in primitive.attributes() {
                let (types, dimensions): (&[_], &[_]) = match semantic {
                    Semantic::Positions | Semantic::Normals => (&[F32], &[Vec3]),
                    Semantic::Tangents => (&[F32], &[Vec4]),
                    Semantic::TexCoords(_) => (&[U8, U16, F32], &[Vec2]),
                    Semantic::Colors(_) => (&[U8, U16, F32], &[Vec3, Vec4]),
                    Semantic::Joints(_) => (&[U8, U16], &[Vec4]),
                    Semantic::Weights(_) => (&[U8, U16, F32], &[Vec4]),
                    #[allow(unreachable_patterns)]
                    _ => continue,
                };
                check(accessor, types, dimensions)?;
            }
        }
    }
    for animation in document.animations() {
        for channel in animation.channels() {
            let sampler = channel.sampler();
            check(sampler.input(), &[F32], &[Scalar])?;
            match channel.target().property() {
                Property::Translation | Property::Scale => {
                    check(sampler.output(), &[F32], &[Vec3])?
                }
                Property::Rotation => check(sampler.output(), &[I8, U8, I16, U16, F32], &[Vec4])?,
                Property::MorphTargetWeights => return Err("morph animation is unsupported".into()),
            }
        }
    }
    for skin in document.skins() {
        if let Some(accessor) = skin.inverse_bind_matrices() {
            check(accessor, &[F32], &[Mat4])?;
        }
    }
    Ok(())
}

fn validate_views(document: &Document, buffers: &[Vec<u8>]) -> Result<(), Error> {
    for view in document.views() {
        if view.offset().checked_add(view.length()).is_none_or(|end| {
            end > view.buffer().length() || end > buffers[view.buffer().index()].len()
        }) {
            return Err("glTF buffer view falls outside its buffer".into());
        }
    }
    let mut decoded = 0_usize;
    for accessor in document.accessors() {
        decoded = accessor
            .count()
            .checked_mul(accessor.size())
            .and_then(|bytes| decoded.checked_add(bytes))
            .filter(|&bytes| bytes <= crate::pack::MAX_DECODED_SIZE)
            .ok_or("glTF accessor data exceeds the decoded size limit")?;
        if accessor.count() == 0 || (accessor.view().is_none() && accessor.sparse().is_none()) {
            return Err("glTF accessor is empty or has no data".into());
        }
        if let Some(view) = accessor.view() {
            let stride = view.stride().unwrap_or(accessor.size());
            if stride < accessor.size()
                || !fits(
                    &view,
                    accessor.offset(),
                    accessor.count(),
                    stride,
                    accessor.size(),
                )
            {
                return Err("glTF accessor falls outside its view".into());
            }
        }
        if let Some(sparse) = accessor.sparse() {
            let indices = sparse.indices();
            let values = sparse.values();
            let step = indices.index_type().size();
            if sparse.count() > accessor.count()
                || !fits(
                    &indices.view(),
                    indices.offset(),
                    sparse.count(),
                    step,
                    step,
                )
                || !fits(
                    &values.view(),
                    values.offset(),
                    sparse.count(),
                    accessor.size(),
                    accessor.size(),
                )
            {
                return Err("invalid glTF sparse accessor layout".into());
            }
            let view = indices.view();
            let start = view.offset() + indices.offset();
            let bytes = &buffers[view.buffer().index()][start..start + sparse.count() * step];
            let mut last = None;
            for entry in bytes.chunks_exact(step) {
                let mut index = [0; 4];
                index[..step].copy_from_slice(entry);
                let index = u32::from_le_bytes(index) as usize;
                if index >= accessor.count() || last.is_some_and(|last| index <= last) {
                    return Err("invalid glTF sparse accessor index".into());
                }
                last = Some(index);
            }
        }
    }
    Ok(())
}

fn fits(view: &buffer::View<'_>, offset: usize, count: usize, stride: usize, size: usize) -> bool {
    count
        .checked_sub(1)
        .and_then(|last| last.checked_mul(stride))
        .and_then(|last| last.checked_add(size))
        .and_then(|end| end.checked_add(offset))
        .is_some_and(|end| end <= view.length())
}

struct Nodes<'a> {
    by_index: Vec<gltf::Node<'a>>,
    parents: Vec<Option<usize>>,
    active: Vec<usize>,
    globals: Vec<Mat4>,
}

impl<'a> Nodes<'a> {
    fn new(document: &'a Document) -> Result<Self, Error> {
        let by_index: Vec<_> = document.nodes().collect();
        let mut parents = vec![None; by_index.len()];
        for node in &by_index {
            for child in node.children() {
                if parents[child.index()].replace(node.index()).is_some() {
                    return Err("glTF node has multiple parents".into());
                }
            }
        }
        let scene = document
            .default_scene()
            .or_else(|| document.scenes().next());
        let roots: Vec<_> = scene.map_or_else(
            || {
                (0..by_index.len())
                    .filter(|&i| parents[i].is_none())
                    .collect()
            },
            |scene| scene.nodes().map(|node| node.index()).collect(),
        );
        let mut active = Vec::new();
        let mut globals = vec![Mat4::IDENTITY; by_index.len()];
        let mut seen = vec![false; by_index.len()];
        let mut stack: Vec<_> = roots
            .into_iter()
            .rev()
            .map(|index| (index, Mat4::IDENTITY))
            .collect();
        while let Some((index, parent)) = stack.pop() {
            if std::mem::replace(&mut seen[index], true) {
                return Err("glTF scene contains a cycle or duplicate node".into());
            }
            let node = &by_index[index];
            let global = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
            if !global.is_finite() {
                return Err("glTF node transform is not finite".into());
            }
            globals[index] = global;
            active.push(index);
            let children: Vec<_> = node.children().map(|n| n.index()).collect();
            stack.extend(children.into_iter().rev().map(|child| (child, global)));
        }
        Ok(Self {
            by_index,
            parents,
            active,
            globals,
        })
    }
}

type BuiltSkin = (Option<Skin>, BTreeMap<usize, u32>, Option<u32>);

fn build_skin<'a>(
    source: Option<gltf::Skin<'a>>,
    nodes: &Nodes<'a>,
    data: impl Fn(usize) -> Option<&'a [u8]> + Clone,
) -> Result<BuiltSkin, Error> {
    let mut joints = Vec::new();
    let joint_nodes: Vec<_> = source
        .as_ref()
        .map(|skin| skin.joints().map(|n| n.index()).collect())
        .unwrap_or_default();
    let joint_set: BTreeSet<_> = joint_nodes.iter().copied().collect();
    if joint_nodes.len() > 255
        || joint_set.len() != joint_nodes.len()
        || (source.is_some() && joint_nodes.is_empty())
    {
        return Err("skin must have 1–255 distinct joints".into());
    }
    let active: BTreeSet<_> = nodes.active.iter().copied().collect();
    if !joint_set.is_subset(&active) {
        return Err("skin joint is outside the selected scene".into());
    }
    let mut relevant = BTreeSet::new();
    for index in &nodes.active {
        let node = &nodes.by_index[*index];
        if !joint_set.contains(index) && !node.name().is_some_and(|n| n.starts_with("socket_")) {
            continue;
        }
        let mut next = Some(*index);
        while let Some(node) = next {
            if !relevant.insert(node) {
                break;
            }
            next = nodes.parents[node].filter(|p| active.contains(p));
        }
    }
    if relevant.is_empty() {
        return Ok((None, BTreeMap::new(), None));
    }
    let mut bones = Vec::new();
    let mut sockets = Vec::new();
    let mut indices = BTreeMap::new();
    let mut socket_names = BTreeSet::new();
    for &index in nodes.active.iter().filter(|i| relevant.contains(i)) {
        let node = &nodes.by_index[index];
        let name = node
            .name()
            .map_or_else(|| format!("node_{index}"), str::to_owned);
        let (translation, rotation, scale) = node.transform().decomposed();
        let rest = Trs {
            translation: translation.into(),
            rotation: animation::normalise(Quat::from_array(rotation))?,
            scale: scale.into(),
        };
        if !rest.scale.is_finite() || !rest.translation.is_finite() {
            return Err(format!("invalid rest transform for {name}").into());
        }
        let bone = u32::try_from(bones.len())?;
        if name.starts_with("socket_") {
            if !socket_names.insert(name.clone()) {
                return Err(format!("duplicate socket name {name}").into());
            }
            sockets.push(Socket {
                name: name.clone(),
                bone,
            });
        }
        bones.push(Bone {
            name,
            parent: nodes.parents[index].and_then(|p| indices.get(&p).copied()),
            rest,
        });
        indices.insert(index, bone);
    }
    if let Some(source) = source {
        let inverse_binds = source
            .reader(|buffer| data(buffer.index()))
            .read_inverse_bind_matrices()
            .map(|matrices| {
                matrices
                    .map(|m| Mat4::from_cols_array_2d(&m))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| vec![Mat4::IDENTITY; joint_nodes.len()]);
        if inverse_binds.len() != joint_nodes.len() || inverse_binds.iter().any(|m| !m.is_finite())
        {
            return Err("skin inverse bind matrices do not match its joints".into());
        }
        joints.extend(
            joint_nodes
                .iter()
                .zip(inverse_binds)
                .map(|(node, inverse_bind)| Joint {
                    bone: indices[node],
                    inverse_bind,
                }),
        );
    }
    let motion_bone = joints
        .iter()
        .map(|joint| joint.bone)
        .filter(|&bone| {
            let mut parent = bones[bone as usize].parent;
            while let Some(p) = parent {
                if joints.iter().any(|joint| joint.bone == p) {
                    return false;
                }
                parent = bones[p as usize].parent;
            }
            true
        })
        .min_by_key(|&bone| {
            (
                !bones[bone as usize].name.eq_ignore_ascii_case("root"),
                bone,
            )
        });
    Ok((
        Some(Skin {
            bones,
            joints,
            sockets,
        }),
        indices,
        motion_bone,
    ))
}

fn texture_transform_warnings(document: &Document) -> Vec<String> {
    const TRANSFORM: &str = "KHR_texture_transform";
    let mut warnings = Vec::new();
    for (index, material) in document.materials().enumerate() {
        let pbr = material.pbr_metallic_roughness();
        let transformed = [
            pbr.base_color_texture(),
            pbr.metallic_roughness_texture(),
            material.emissive_texture(),
        ]
        .into_iter()
        .flatten()
        .any(|info| info.extension_value(TRANSFORM).is_some())
            || material
                .normal_texture()
                .is_some_and(|info| info.extension_value(TRANSFORM).is_some())
            || material
                .occlusion_texture()
                .is_some_and(|info| info.extension_value(TRANSFORM).is_some());
        if transformed {
            let name = material
                .name()
                .filter(|name| !name.is_empty())
                .map_or_else(|| index.to_string(), str::to_owned);
            warnings.push(format!("Material {name} ignores {TRANSFORM}"));
        }
    }
    if warnings.is_empty() && document.extensions_used().any(|ext| ext == TRANSFORM) {
        // A declaration alone cannot identify a binding in a multi-material file.
        let materials = &document.as_json().materials;
        let name = match materials.as_slice() {
            [only] => only.name.as_deref().filter(|name| !name.is_empty()),
            _ => None,
        };
        warnings.push(match name {
            Some(name) => format!("Material {name} declares {TRANSFORM}, which is ignored"),
            None => format!("The model declares {TRANSFORM}, which is ignored"),
        });
    }
    warnings
}

fn materials(document: &Document) -> (Vec<Material>, Vec<(usize, TextureUsage)>) {
    let mut images = Vec::new();
    let mut bind = |texture: gltf::Texture<'_>, uv_set, usage| {
        let image = (texture.source().index(), usage);
        let index = images.iter().position(|i| *i == image).unwrap_or_else(|| {
            images.push(image);
            images.len() - 1
        });
        let sampler = texture.sampler();
        let wrap = |mode| match mode {
            gltf::texture::WrappingMode::ClampToEdge => Wrap::Clamp,
            gltf::texture::WrappingMode::MirroredRepeat => Wrap::Mirror,
            gltf::texture::WrappingMode::Repeat => Wrap::Repeat,
        };
        let min_filter = sampler.min_filter().map(|filter| match filter {
            gltf::texture::MinFilter::Nearest => Filter::Nearest,
            gltf::texture::MinFilter::Linear => Filter::Linear,
            gltf::texture::MinFilter::NearestMipmapNearest => Filter::NearestMipmapNearest,
            gltf::texture::MinFilter::LinearMipmapNearest => Filter::LinearMipmapNearest,
            gltf::texture::MinFilter::NearestMipmapLinear => Filter::NearestMipmapLinear,
            gltf::texture::MinFilter::LinearMipmapLinear => Filter::LinearMipmapLinear,
        });
        let mag_filter = sampler.mag_filter().map(|filter| match filter {
            gltf::texture::MagFilter::Nearest => Filter::Nearest,
            gltf::texture::MagFilter::Linear => Filter::Linear,
        });
        TextureRef {
            texture: index as u32,
            uv_set,
            wrap: [wrap(sampler.wrap_s()), wrap(sampler.wrap_t())],
            min_filter,
            mag_filter,
        }
    };
    let materials = document
        .materials()
        .map(|m| {
            let pbr = m.pbr_metallic_roughness();
            let normal = m.normal_texture();
            let occlusion = m.occlusion_texture();
            let alpha = match m.alpha_mode() {
                gltf::material::AlphaMode::Opaque => AlphaMode::Opaque,
                gltf::material::AlphaMode::Mask => AlphaMode::Mask(m.alpha_cutoff().unwrap_or(0.5)),
                gltf::material::AlphaMode::Blend => AlphaMode::Blend,
            };
            Material {
                shading: Default::default(),
                name: m.name().unwrap_or_default().to_owned(),
                base_color: pbr.base_color_factor(),
                metallic: pbr.metallic_factor(),
                roughness: pbr.roughness_factor(),
                emissive: m.emissive_factor(),
                emissive_strength: m.emissive_strength().unwrap_or(1.0),
                alpha,
                double_sided: m.double_sided(),
                base_color_texture: pbr
                    .base_color_texture()
                    .map(|t| bind(t.texture(), t.tex_coord(), TextureUsage::Color)),
                metallic_roughness_texture: pbr
                    .metallic_roughness_texture()
                    .map(|t| bind(t.texture(), t.tex_coord(), TextureUsage::Data)),
                normal_texture: normal
                    .as_ref()
                    .map(|t| bind(t.texture(), t.tex_coord(), TextureUsage::Normal)),
                lobes: Default::default(),
                normal_scale: normal.map_or(1.0, |t| t.scale()),
                occlusion_texture: occlusion
                    .as_ref()
                    .map(|t| bind(t.texture(), t.tex_coord(), TextureUsage::Data)),
                occlusion_strength: occlusion.map_or(1.0, |t| t.strength()),
                emissive_texture: m
                    .emissive_texture()
                    .map(|t| bind(t.texture(), t.tex_coord(), TextureUsage::Color)),
            }
        })
        .collect();
    (materials, images)
}
