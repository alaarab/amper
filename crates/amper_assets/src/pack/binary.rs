use amper_client_core::Error;
use amper_client_core::glam::{Mat4, Quat, Vec3};
use bytemuck::Pod;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{MAX_PACK_SIZE, TextureEntry};
use crate::{
    AnimSidecar, BoneTrack, Bounds, Clip, Indices, Material, Mesh, Model, Primitive, Skin, Track,
    Vertex,
};

#[cfg(target_endian = "big")]
compile_error!("APAK numeric sections require a little-endian target");

const MAX_COLOR_SETS: usize = 8;

#[derive(Serialize, Deserialize)]
struct Metadata {
    skin: Option<Skin>,
    sidecar: AnimSidecar,
    materials: Vec<Material>,
    textures: Vec<TextureEntry>,
    warnings: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct MeshInfo {
    #[serde(default)]
    name: String,
    lod: u8,
    transform: Mat4,
    skinned: bool,
}

#[derive(Serialize, Deserialize)]
struct PrimitiveInfo {
    material: Option<u32>,
    bounds: Bounds,
    uv_scale: [f32; 2],
    uv_offset: [f32; 2],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    errors: Vec<f32>,
}

#[derive(Serialize, Deserialize)]
struct ClipInfo {
    name: String,
    fps: u16,
    duration: f32,
    sample_count: u32,
}

pub(super) fn write_model(model: &Model) -> Result<Vec<u8>, Error> {
    model.sidecar.validate()?;
    let meta = Metadata {
        skin: model.skin.clone(),
        sidecar: model.sidecar.clone(),
        materials: model.materials.clone(),
        textures: model
            .textures
            .iter()
            .map(|t| TextureEntry {
                name: t.name.clone(),
                usage: t.usage,
            })
            .collect(),
        warnings: model.warnings.clone(),
    };
    let mut writer = Writer(Vec::new());
    writer.json(&meta)?;
    writer.count(model.meshes.len())?;
    for (i, mesh) in model.meshes.iter().enumerate() {
        writer.json(&MeshInfo {
            name: mesh.name.clone(),
            lod: mesh.lod,
            transform: mesh.transform,
            skinned: mesh.skinned,
        })?;
        writer.count(mesh.primitives.len())?;
        for (j, p) in mesh.primitives.iter().enumerate() {
            let levels = model
                .lods
                .get(&(i, j))
                .map(Vec::as_slice)
                .unwrap_or_default();
            writer.json(&PrimitiveInfo {
                material: p.material,
                bounds: p.bounds,
                uv_scale: p.uv_scale,
                uv_offset: p.uv_offset,
                errors: levels.iter().map(|l| l.error).collect(),
            })?;
            writer.array(&p.vertices)?;
            match &p.indices {
                Indices::U16(indices) => {
                    writer.tag(0);
                    writer.array(indices)?;
                }
                Indices::U32(indices) => {
                    writer.tag(1);
                    writer.array(indices)?;
                }
            }
            if let Some(uvs) = &p.uv1 {
                writer.tag(1);
                writer.array(uvs)?;
            } else {
                writer.tag(0);
            }
            if p.colors.len() > MAX_COLOR_SETS {
                return Err("too many APAK vertex color sets".into());
            }
            writer.count(p.colors.len())?;
            for colors in &p.colors {
                if colors.len() != p.vertices.len() {
                    return Err("invalid APAK vertex color count".into());
                }
                writer.array(colors)?;
            }
            for level in levels {
                writer.array(&level.indices)?;
            }
        }
    }
    writer.count(model.clips.len())?;
    for clip in &model.clips {
        model.sidecar.validate_events(&clip.name, clip.duration)?;
        writer.json(&ClipInfo {
            name: clip.name.clone(),
            fps: clip.fps,
            duration: clip.duration,
            sample_count: clip.sample_count,
        })?;
        writer.count(clip.tracks.len())?;
        for track in &clip.tracks {
            writer.count(track.bone as usize)?;
            writer.track(&track.rotation)?;
            writer.track(&track.translation)?;
        }
    }
    Ok(writer.0)
}

pub(super) fn read_model(bytes: &[u8]) -> Result<(Model, Vec<TextureEntry>), Error> {
    let mut reader = Reader::new(bytes);
    let Metadata {
        skin,
        sidecar,
        materials,
        textures,
        warnings,
    } = reader.json()?;
    super::check_texture_count(textures.len())?;
    sidecar.validate()?;
    validate_metadata(skin.as_ref(), &materials, textures.len())?;
    let mut meshes = Vec::new();
    let mut lods = crate::MeshLods::new();
    for _ in 0..reader.count()? {
        let MeshInfo {
            name,
            lod,
            transform,
            skinned,
        } = reader.json()?;
        let joints = if skinned {
            let count = skin.as_ref().map_or(0, |skin| skin.joints.len());
            if count == 0 {
                return Err("APAK skinned mesh has no joints".into());
            }
            count
        } else {
            0
        };
        let primitives = (0..reader.count()?)
            .map(|j| {
                let (primitive, levels) = read_primitive(&mut reader, materials.len(), joints)?;
                if !levels.is_empty() {
                    lods.insert((meshes.len(), j), levels);
                }
                Ok::<_, Error>(primitive)
            })
            .collect::<Result<Vec<_>, Error>>()?;
        if !transform.is_finite() {
            return Err("invalid APAK mesh transform".into());
        }
        meshes.push(Mesh {
            name,
            lod,
            transform,
            skinned,
            primitives,
        });
    }
    let mut clips = Vec::new();
    for _ in 0..reader.count()? {
        let ClipInfo {
            name,
            fps,
            duration,
            sample_count,
        } = reader.json()?;
        if fps != sidecar.fps
            || !duration.is_finite()
            || duration < 0.0
            || !(1..=100_000).contains(&sample_count)
            || !sidecar.clips.contains_key(&name)
            || clips.iter().any(|clip: &Clip| clip.name == name)
        {
            return Err("invalid APAK clip metadata".into());
        }
        let bones = skin.as_ref().map_or(0, |skin| skin.bones.len());
        let mut tracks: Vec<BoneTrack> = Vec::new();
        for _ in 0..reader.count()? {
            let bone = u32::try_from(reader.count()?)?;
            if bone as usize >= bones || tracks.last().is_some_and(|track| track.bone >= bone) {
                return Err("invalid APAK track bone".into());
            }
            let rotation =
                reader.track::<Quat>(sample_count, |q| q.is_finite() && q.is_normalized())?;
            let translation = reader.track::<Vec3>(sample_count, |v| v.is_finite())?;
            tracks.push(BoneTrack {
                bone,
                rotation,
                translation,
            });
        }
        sidecar.validate_events(&name, duration)?;
        clips.push(Clip {
            name,
            fps,
            duration,
            sample_count,
            tracks,
        });
    }
    reader.finish()?;
    Ok((
        Model {
            meshes,
            lods,
            skin,
            clips,
            sidecar,
            materials,
            textures: Vec::new(),
            warnings,
        },
        textures,
    ))
}

fn validate_metadata(
    skin: Option<&Skin>,
    materials: &[Material],
    textures: usize,
) -> Result<(), Error> {
    if let Some(skin) = skin
        && (skin.joints.len() > 255
            || skin.bones.iter().enumerate().any(|(i, bone)| {
                bone.parent.is_some_and(|parent| parent as usize >= i)
                    || !bone.rest.rotation.is_normalized()
                    || !bone.rest.translation.is_finite()
                    || !bone.rest.scale.is_finite()
            })
            || skin.joints.iter().any(|joint| {
                joint.bone as usize >= skin.bones.len() || !joint.inverse_bind.is_finite()
            })
            || skin
                .sockets
                .iter()
                .any(|socket| socket.bone as usize >= skin.bones.len()))
    {
        return Err("invalid APAK skin hierarchy".into());
    }
    for m in materials {
        if [
            m.base_color_texture,
            m.metallic_roughness_texture,
            m.normal_texture,
            m.occlusion_texture,
            m.emissive_texture,
        ]
        .into_iter()
        .flatten()
        .any(|r| r.texture as usize >= textures || r.uv_set > 1)
        {
            return Err("invalid APAK material texture binding".into());
        }
        // JSON has no infinity, but a number too large for an `f32` reads as one.
        let lobes = &m.lobes;
        let cutoff = match m.alpha {
            crate::AlphaMode::Mask(cutoff) => cutoff,
            _ => 0.0,
        };
        let numbers = [
            m.metallic,
            m.roughness,
            m.emissive_strength,
            m.normal_scale,
            m.occlusion_strength,
            cutoff,
            lobes.clearcoat,
            lobes.coat_roughness,
            lobes.coat_x,
            lobes.coat_y,
            lobes.anisotropy,
            lobes.flow_degrees,
            lobes.scattering,
            lobes.transmittance,
            lobes.transmission_depth,
            lobes.scattering_radius,
            lobes.wax_mix,
        ];
        let numbers = numbers.iter().chain(&m.base_color).chain(&m.emissive);
        if numbers.copied().any(|v| !f32::is_finite(v)) {
            return Err("invalid APAK material number".into());
        }
    }
    Ok(())
}

fn read_primitive(
    reader: &mut Reader<'_>,
    materials: usize,
    joints: usize,
) -> Result<(Primitive, Vec<crate::MeshLod>), Error> {
    let PrimitiveInfo {
        material,
        bounds,
        uv_scale,
        uv_offset,
        errors,
    } = reader.json()?;
    if material.is_some_and(|m| m as usize >= materials) {
        return Err("invalid APAK primitive material".into());
    }
    if !bounds.min.is_finite() || !bounds.max.is_finite() || !bounds.min.cmple(bounds.max).all() {
        return Err("invalid APAK primitive bounds".into());
    }
    if uv_scale.iter().chain(&uv_offset).any(|v| !v.is_finite()) {
        return Err("invalid APAK texture coordinate range".into());
    }
    let vertices = reader.array::<Vertex>()?;
    let count = vertices.len();
    if count == 0 {
        return Err("invalid APAK geometry".into());
    }
    let indices = match reader.tag()? {
        0 => Indices::U16(reader.array()?),
        1 => Indices::U32(reader.array()?),
        _ => return Err("unknown APAK index type".into()),
    };
    let uv1: Option<Vec<[f32; 2]>> = match reader.tag()? {
        0 => None,
        1 => Some(reader.array()?),
        _ => return Err("invalid APAK UV1 flag".into()),
    };
    let sets = reader.count()?;
    if sets > MAX_COLOR_SETS {
        return Err("too many APAK vertex color sets".into());
    }
    let mut colors = Vec::with_capacity(sets);
    for _ in 0..sets {
        let (rgba, tail) = reader.blob()?.as_chunks::<4>();
        if !tail.is_empty() || rgba.len() != count {
            return Err("invalid APAK vertex color count".into());
        }
        colors.push(rgba.to_vec());
    }
    if indices.is_empty()
        || !indices.len().is_multiple_of(3)
        || indices.iter().any(|i| i as usize >= count)
        || uv1
            .as_ref()
            .is_some_and(|uv| uv.len() != count || uv.iter().flatten().any(|v| !v.is_finite()))
        || vertices.iter().any(|v| {
            let sum: u16 = v.weights.iter().copied().map(u16::from).sum();
            let skin_invalid = if joints == 0 {
                sum != 0
            } else {
                sum != 255 || v.joints.iter().any(|&joint| joint as usize >= joints)
            };
            skin_invalid || v.position.iter().any(|v| !v.is_finite())
        })
    {
        return Err("invalid APAK geometry".into());
    }
    let mut levels = Vec::new();
    let mut previous = indices.len();
    let mut last = 0.;
    let mut budget = previous;
    if errors.len() > 4 {
        return Err("too many APAK LODs".into());
    }
    for error in errors {
        let data = reader.array::<u32>()?;
        if !error.is_finite()
            || error <= 0.
            || error < last
            || data.is_empty()
            || data.len() >= previous
            || data.len() > budget
            || !data.len().is_multiple_of(3)
            || data.iter().any(|&i| i as usize >= count)
        {
            return Err("invalid APAK LOD".into());
        }
        previous = data.len();
        budget -= previous;
        last = error;
        levels.push(crate::MeshLod {
            error,
            indices: data,
        });
    }
    Ok((
        Primitive {
            material,
            bounds,
            vertices,
            indices,
            uv_scale,
            uv_offset,
            uv1,
            colors,
        },
        levels,
    ))
}

struct Writer(Vec<u8>);

impl Writer {
    fn count(&mut self, count: usize) -> Result<(), Error> {
        self.0.extend(u32::try_from(count)?.to_le_bytes());
        Ok(())
    }

    fn tag(&mut self, tag: u8) {
        self.0.push(tag);
    }

    fn blob(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if self.0.len().saturating_add(bytes.len() + 4) > MAX_PACK_SIZE {
            return Err("APAK model section exceeds the size limit".into());
        }
        self.count(bytes.len())?;
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn json(&mut self, value: &impl Serialize) -> Result<(), Error> {
        self.blob(&serde_json::to_vec(value)?)
    }

    fn array<T: Pod>(&mut self, values: &[T]) -> Result<(), Error> {
        self.blob(bytemuck::cast_slice(values))
    }

    fn track<T: Pod>(&mut self, track: &Option<Track<T>>) -> Result<(), Error> {
        match track {
            None => self.tag(0),
            Some(Track::Constant(value)) => {
                self.tag(1);
                self.0.extend_from_slice(bytemuck::bytes_of(value));
            }
            Some(Track::Samples(values)) => {
                self.tag(2);
                self.array(values)?;
            }
        }
        Ok(())
    }
}

pub(super) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], Error> {
        let (head, tail) = self
            .0
            .split_at_checked(len)
            .ok_or("truncated APAK section")?;
        self.0 = tail;
        Ok(head)
    }

    pub(super) fn count(&mut self) -> Result<usize, Error> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?) as usize)
    }

    fn tag(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    pub(super) fn blob(&mut self) -> Result<&'a [u8], Error> {
        let len = self.count()?;
        self.take(len)
    }

    pub(super) fn finish(self) -> Result<(), Error> {
        if !self.0.is_empty() {
            return Err("trailing bytes in APAK".into());
        }
        Ok(())
    }

    fn json<T: DeserializeOwned>(&mut self) -> Result<T, Error> {
        Ok(serde_json::from_slice(self.blob()?)?)
    }

    fn array<T: Pod>(&mut self) -> Result<Vec<T>, Error> {
        let bytes = self.blob()?;
        if !bytes.len().is_multiple_of(std::mem::size_of::<T>()) {
            return Err("misaligned APAK array".into());
        }
        Ok(bytes
            .chunks_exact(std::mem::size_of::<T>())
            .map(bytemuck::pod_read_unaligned)
            .collect())
    }

    fn track<T: Pod>(
        &mut self,
        expected: u32,
        valid: impl Fn(T) -> bool,
    ) -> Result<Option<Track<T>>, Error> {
        match self.tag()? {
            0 => Ok(None),
            1 => {
                let value = bytemuck::pod_read_unaligned(self.take(std::mem::size_of::<T>())?);
                if !valid(value) {
                    return Err("invalid APAK constant track value".into());
                }
                Ok(Some(Track::Constant(value)))
            }
            2 => {
                let values: Vec<T> = self.array()?;
                if values.len() != expected as usize || !values.iter().copied().all(valid) {
                    return Err("invalid APAK sampled track values".into());
                }
                Ok(Some(Track::Samples(values)))
            }
            _ => Err("unknown APAK track encoding".into()),
        }
    }
}
