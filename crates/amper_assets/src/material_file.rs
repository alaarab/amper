//! Standalone material files shared by the native inspector and model import.
use super::{Material, Model, Texture, TextureRef, TextureUsage, Wrap};
use amper_client_core::Error;
use std::{
    io,
    path::{Path, PathBuf},
};

/// Material JSON keys in the order used by the eight texture slots.
pub const MAPS: [&str; 8] = [
    "base_color_texture",
    "metallic_texture",
    "roughness_texture",
    "metallic_roughness_texture",
    "normal_texture",
    "emissive_texture",
    "occlusion_texture",
    "coat_normal_texture",
];

#[derive(Clone, PartialEq)]
/// Texture paths and the UV transform for a standalone material.
pub struct Surface {
    /// Optional texture paths in [`MAPS`] order.
    pub maps: [Option<PathBuf>; 8],
    /// Multipliers for U and V, both 1 by default.
    pub scale: [f32; 2],
    /// Translation in UV units after scaling, zero by default.
    pub offset: [f32; 2],
}
impl Default for Surface {
    fn default() -> Self {
        Self {
            maps: Default::default(),
            scale: [1.; 2],
            offset: [0.; 2],
        }
    }
}
impl Surface {
    /// Reads UV settings and joins relative texture paths to `project`, allowing `..` components.
    ///
    /// # Errors
    /// Returns an error for invalid JSON, malformed UV pairs, or empty, rooted or prefixed paths.
    pub fn read(bytes: &[u8], project: &Path) -> io::Result<Self> {
        let doc: serde_json::Value = serde_json::from_slice(bytes)?;
        let mut result = Self::default();
        for (key, field) in [
            ("uv_scale", &mut result.scale),
            ("uv_offset", &mut result.offset),
        ] {
            if let Some(value) = doc.get(key) {
                *field = serde_json::from_value(value.clone())?;
            }
        }
        for key in MAPS {
            if let Some(path) = doc[key].as_str()
                && !inside(Path::new(path))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{key} must be a relative path: {path}"),
                ));
            }
        }
        result.maps = MAPS.map(|key| doc[key].as_str().map(|path| project.join(path)));
        Ok(result)
    }
}

/// Texture paths are relative to the project. `..` stays allowed because the editor
/// writes it for textures under an external asset root; empty, rooted and
/// drive-prefixed paths are refused. This check is lexical: the editor's file
/// access applies its own root and symlink checks.
fn inside(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && !path.has_root()
        && !path.components().any(|c| {
            matches!(
                c,
                std::path::Component::Prefix(_) | std::path::Component::RootDir
            )
        })
}

/// Reads material properties from JSON without loading textures, defaulting metallic to 0 and roughness to 0.5.
///
/// # Errors
/// Returns an error for invalid JSON, missing `base_color` or malformed material properties.
pub fn material(bytes: &[u8]) -> io::Result<Material> {
    let doc: serde_json::Value = serde_json::from_slice(bytes)?;
    let mut defaults = serde_json::to_value(Material {
        metallic: 0.,
        roughness: 0.5,
        ..Default::default()
    })?;
    if doc.get("base_color").is_none() {
        return Err(io::Error::other("Missing base_color"));
    }
    for key in [
        "base_color",
        "shading",
        "metallic",
        "roughness",
        "emissive",
        "emissive_strength",
        "alpha",
        "double_sided",
        "lobes",
        "normal_scale",
        "occlusion_strength",
    ] {
        if let Some(value) = doc.get(key) {
            defaults[key] = value.clone();
        }
    }
    Ok(serde_json::from_value(defaults)?)
}

// Filter in linear tangent space, wrapping at the shared UV seam.
fn sample_xy(m: &super::Mip, i: usize, width: u32, height: u32) -> [u8; 2] {
    if (width, height) == (m.width, m.height) {
        return [m.bytes[4 * i], m.bytes[4 * i + 1]];
    }
    let axis = |p: usize, n: u32, out: u32| {
        let f = (p as f32 + 0.5) * n as f32 / out as f32 - 0.5;
        let lo = (f.floor() as i32).rem_euclid(n as i32) as usize;
        (lo, (lo + 1) % n as usize, f - f.floor())
    };
    let (x, u, fx) = axis(i % width as usize, m.width, width);
    let (y, v, fy) = axis(i / width as usize, m.height, height);
    std::array::from_fn(|channel| {
        let read =
            |a: usize, b: usize| f32::from(m.bytes[4 * (b * m.width as usize + a) + channel]);
        let row = |b| read(x, b) * (1. - fx) + read(u, b) * fx;
        (row(y) * (1. - fy) + row(v) * fy).round() as u8
    })
}

/// Load the referenced maps through the caller's asset resolver. Single-channel
/// metallic and roughness maps are packed into B and G respectively.
pub fn resolve(
    maps: &[Option<PathBuf>; 8],
    material: &mut Material,
    base: u32,
    mut load: impl FnMut(&Path, TextureUsage) -> Result<Texture, Error>,
) -> Result<Vec<Texture>, Error> {
    use TextureUsage::*;
    let mut textures = Vec::new();
    for (i, usage, field) in [
        (0, Color, &mut material.base_color_texture),
        (3, Data, &mut material.metallic_roughness_texture),
        (4, Normal, &mut material.normal_texture),
        (5, Color, &mut material.emissive_texture),
        (6, Data, &mut material.occlusion_texture),
    ] {
        let texture = if i == 3 && maps[3].is_none() && (maps[1].is_some() || maps[2].is_some()) {
            let mut packed = None;
            for (index, channel) in [(1, 2), (2, 1)] {
                let Some(path) = &maps[index] else { continue };
                let mut source = load(path, Data)?;
                let mip = source.rgba8_mip(0)?.into_owned();
                source.mips = vec![mip];
                source.format = super::TextureFormat::Rgba8;
                let dest = packed.get_or_insert_with(|| {
                    let mut d = source.clone();
                    d.mips[0].bytes.fill(255);
                    d
                });
                let src = &source.mips[0];
                let out = &mut dest.mips[0];
                for (j, pixel) in out.bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let w = out.width as usize;
                    let x = j % w * src.width as usize / w;
                    let y = j / w * src.height as usize / out.height as usize;
                    pixel[channel] = src.bytes[(y * src.width as usize + x) * 4];
                }
            }
            packed.unwrap()
        } else if let Some(path) = &maps[i] {
            load(path, usage)?
        } else {
            continue;
        };
        *field = Some(TextureRef {
            texture: base + textures.len() as u32,
            uv_set: 0,
            wrap: [Wrap::Repeat; 2],
            min_filter: None,
            mag_filter: None,
        });
        textures.push(texture);
    }

    // Keep the WebGPU binding budget unchanged. Both maps share UVs,
    // but sample independent slopes. Data usage preserves BA during packing.
    material.lobes.packed_coat = maps[7].is_some();
    if let Some(path) = &maps[7] {
        let mut coat = load(path, Data)?;
        let src = coat.rgba8_mip(0)?;
        let normal = maps[4]
            .as_ref()
            .and(material.normal_texture)
            .map(|r| textures[(r.texture - base) as usize].rgba8_mip(0))
            .transpose()?;
        // Preserve every base texel. Upscale only when the coat covers both axes.
        let template = normal
            .as_deref()
            .filter(|n| n.width > src.width || n.height > src.height)
            .unwrap_or(&src);
        let mut packed = template.clone();
        for (i, pixel) in packed.bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let sample = |m: &super::Mip| sample_xy(m, i, packed.width, packed.height);
            let [x, y] = normal.as_deref().map_or([128; 2], sample);
            let [u, v] = sample(&src);
            *pixel = [x, y, u, v];
        }
        coat.format = super::TextureFormat::Rgba8;
        coat.usage = Data;
        coat.mips = vec![packed];
        coat.generate_mips();
        if let Some(r) = maps[4].as_ref().and(material.normal_texture) {
            textures[(r.texture - base) as usize] = coat;
        } else {
            material.normal_texture = Some(TextureRef {
                texture: base + textures.len() as u32,
                uv_set: 0,
                wrap: [Wrap::Repeat; 2],
                min_filter: None,
                mag_filter: None,
            });
            textures.push(coat);
        }
    }
    Ok(textures)
}

/// Apply an editor material to one primitive before registering or packing a model.
/// The resolver receives authored project-relative paths. Validate them against
/// the game's asset roots before opening files. Start with the original model
/// when reloading, since the transform composes with its encoded UV range.
pub fn apply(
    model: &mut Model,
    mesh: usize,
    primitive: usize,
    bytes: &[u8],
    load: impl FnMut(&Path, TextureUsage) -> Result<Texture, Error>,
) -> Result<(), Error> {
    let target = model
        .meshes
        .get_mut(mesh)
        .and_then(|m| m.primitives.get_mut(primitive))
        .ok_or("Missing material target")?;
    let mut m = material(bytes)?;
    let surface = Surface::read(bytes, Path::new(""))?;
    let textures = resolve(&surface.maps, &mut m, model.textures.len() as u32, load)?;
    for i in 0..2 {
        target.uv_offset[i] = target.uv_offset[i] * surface.scale[i] + surface.offset[i];
        target.uv_scale[i] *= surface.scale[i];
    }
    target.material = Some(model.materials.len() as u32);
    model.materials.push(m);
    model.textures.extend(textures);
    Ok(())
}

#[test]
fn material_texture_paths_are_relative() {
    for path in ["/etc/hosts", "C:/outside.png", ""] {
        let bytes = format!(r#"{{"base_color":[1,1,1,1],"metallic_texture":{path:?}}}"#);
        let rooted = Surface::read(bytes.as_bytes(), Path::new("project")).is_err();
        // `C:/` is only a drive prefix on Windows.
        assert!(
            rooted || (cfg!(not(windows)) && path.starts_with("C:")),
            "{path}"
        );
    }
    // Project textures, and textures under an external asset root, which the
    // editor's picker writes as `../` paths.
    for path in ["maps/metal.png", "../shared/metal.png"] {
        let bytes = format!(r#"{{"base_color":[1,1,1,1],"metallic_texture":{path:?}}}"#);
        assert!(
            Surface::read(bytes.as_bytes(), Path::new("project")).is_ok(),
            "{path}"
        );
    }
}

#[test]
fn material_file_resolves_individual_channels_and_paths() -> Result<(), Error> {
    let bytes=br#"{"base_color":[1,0,0,1],"shading":"Pbr","alpha":{"Mask":0.35},"metallic_texture":"metal.png","roughness_texture":"rough.png","uv_scale":[2,3],"uv_offset":[0.25,-0.5]}"#;
    let surface = Surface::read(bytes, Path::new(""))?;
    let mut m = material(bytes)?;
    assert_eq!(m.alpha, super::AlphaMode::Mask(0.35));
    assert_eq!(surface.scale, [2., 3.]);
    assert_eq!(surface.offset, [0.25, -0.5]);
    let textures = resolve(&surface.maps, &mut m, 4, |p, usage| {
        assert_eq!(usage, TextureUsage::Data);
        let value = if p == Path::new("metal.png") { 25 } else { 100 };
        Ok(Texture {
            name: p.to_string_lossy().into_owned(),
            usage,
            format: super::TextureFormat::Rgba8,
            mips: vec![super::Mip {
                width: 1,
                height: 1,
                bytes: vec![value, 0, 0, 255],
            }],
        })
    })?;
    assert_eq!(m.metallic_roughness_texture.unwrap().texture, 4);
    assert_eq!(textures[0].mips[0].bytes, [255, 100, 25, 255]);
    Ok(())
}

#[test]
fn material_lobes_roundtrip() {
    let old = material(br#"{"base_color":[1,1,1,1]}"#).unwrap();
    assert!(serde_json::to_value(old).unwrap().get("lobes").is_none());
    let m=material(br#"{"shading":"Pbr","base_color":[1,1,1,1],"lobes":{"clearcoat":0.5,"flow_degrees":90,"wax_mix":1}}"#).unwrap();
    assert_eq!(m.lobes.coat_roughness, 0.2);
    assert_eq!(m.lobes.clearcoat, 0.5);
    let mut disabled = m.lobes;
    disabled.clearcoat_enabled = false;
    assert_eq!(disabled.active().clearcoat, 0.);
    disabled.clearcoat_enabled = true;
    assert_eq!(disabled.active(), m.lobes);
    assert_eq!(material(&serde_json::to_vec(&m).unwrap()).unwrap(), m);
}

#[test]
fn material_lobes_pack_independent_normals() -> Result<(), Error> {
    let bytes=br#"{"base_color":[1,1,1,1],"normal_texture":"base","coat_normal_texture":"coat","lobes":{"scattering_radius":0.031,"wax_mix":2}}"#;
    let maps = Surface::read(bytes, Path::new(""))?.maps;
    let mut m = material(bytes)?;
    let textures = resolve(&maps, &mut m, 5, |path, usage| {
        let bytes = if path == Path::new("base") {
            vec![100, 123, 255, 255]
        } else {
            vec![45, 88, 229, 255, 173, 111, 199, 255]
        };
        Ok(Texture {
            name: path.display().to_string(),
            usage,
            format: super::TextureFormat::Rgba8,
            mips: vec![super::Mip {
                width: (bytes.len() / 4) as u32,
                height: 1,
                bytes,
            }],
        })
    })?;
    assert_eq!(m.normal_texture.unwrap().texture, 5);
    assert!(m.lobes.packed_coat);
    assert_eq!(m.lobes.scattering_radius, 0.031);
    assert_eq!(
        textures[0].mips[0].bytes,
        [100, 123, 45, 88, 100, 123, 173, 111]
    );
    Ok(())
}

#[test]
fn material_file_preserves_base_detail_under_small_muted_coat() -> Result<(), Error> {
    let maps = Surface::read(
        br#"{"normal_texture":"base","coat_normal_texture":"coat"}"#,
        Path::new(""),
    )?
    .maps;
    let mut m = Material::default();
    m.lobes.clearcoat_enabled = false;
    let textures = resolve(&maps, &mut m, 0, |path, usage| {
        let bytes = if path == Path::new("base") {
            vec![0, 128, 128, 255, 255, 128, 128, 255]
        } else {
            vec![128, 129, 255, 255]
        };
        Ok(Texture {
            name: path.display().to_string(),
            usage,
            format: super::TextureFormat::Rgba8,
            mips: vec![super::Mip {
                width: (bytes.len() / 4) as u32,
                height: 1,
                bytes,
            }],
        })
    })?;
    assert_eq!(
        textures[0].mips[0].bytes,
        [0, 128, 128, 129, 255, 128, 128, 129]
    );
    assert_eq!(textures[0].mips.len(), 2);
    Ok(())
}
