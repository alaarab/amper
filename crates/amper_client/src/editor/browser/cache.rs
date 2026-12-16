use super::*;
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// One visible preview in flight. Keep the UI thread out of file reads,
/// decompression and rasterization. A removed entry invalidates its pending result.
pub(super) struct Pending {
    path: PathBuf,
    pixels: Receiver<Vec<u8>>,
}
impl Pending {
    #[cfg(test)]
    pub(super) fn wait_for_test(self) -> Vec<u8> {
        self.pixels
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("preview failed or timed out after 60s")
    }
    pub(super) fn start(project: PathBuf, roots: Vec<PathBuf>, item: Item) -> io::Result<Self> {
        let (send, pixels) = mpsc::channel();
        let path = item.path.clone();
        std::thread::Builder::new()
            .name("asset preview".into())
            .spawn(move || {
                if let Ok((_, rgba)) = load(&project, &roots, &item) {
                    let _ = send.send(rgba);
                }
            })?;
        Ok(Self { path, pixels })
    }
    pub(super) fn poll(
        &self,
        previews: &mut BTreeMap<PathBuf, Option<String>>,
        uploads: &mut Vec<(String, Vec<u8>)>,
    ) -> bool {
        let rgba = match self.pixels.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => return true,
            Ok(data) => data,
        };
        if previews.contains_key(&self.path) {
            // Reuse atlas regions when the user scrolls through large projects.
            let key = (0..=previews.len())
                .map(|i| format!("editor/browser/{i}"))
                .find(|key| !previews.values().flatten().any(|used| used == key))
                .unwrap();
            uploads.push((key.clone(), rgba));
            previews.insert(self.path.clone(), Some(key));
        }
        true
    }
}

use amper_assets::{Texture, TextureUsage};
use amper_render::thumbnail::{SIDE, render};
use sha2::{Digest, Sha256};

fn key(kind: Kind, bytes: &[u8], mesh: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(format!("thumb-v4-{SIDE}-{kind:?}"));
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
    hash.update(mesh);
    use std::fmt::Write;
    let mut id = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(id, "{byte:02x}").unwrap();
    }
    id
}

fn texture(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let usage = if bytes.starts_with(b"\xabKTX")
        && !amper_assets::Ktx2::new(bytes)
            .map_err(io::Error::other)?
            .format()
            .is_srgb()
    {
        TextureUsage::Data
    } else {
        TextureUsage::Color
    };
    let tex = Texture::from_bytes(String::new(), usage, bytes).map_err(io::Error::other)?;
    let src = tex.rgba8_mip(0).map_err(io::Error::other)?;
    let mut pixels = vec![0; SIDE * SIDE * 4];
    let (w, h) = (src.width as usize, src.height as usize);
    let width = (w * SIDE / w.max(h)).max(1);
    let height = (h * SIDE / w.max(h)).max(1);
    for y in 0..height {
        for x in 0..width {
            let i = ((y + (SIDE - height) / 2) * SIDE + x + (SIDE - width) / 2) * 4;
            let j = ((y * h / height) * w + x * w / width) * 4;
            pixels[i..i + 4].copy_from_slice(&src.bytes[j..j + 4]);
        }
    }
    Ok(pixels)
}

// A 64px analytic sphere avoids starting a GPU device for each catalogue tile.
// The width of the studio reflection tracks roughness even at thumbnail size.
fn swatch(material: &amper_assets::Material) -> Vec<u8> {
    let mut pixels = vec![0; SIDE * SIDE * 4];
    let [r, g, b, _] = material.base_color;
    let base = Vec3::new(r, g, b);
    let pbr = material.shading == amper_assets::Shading::Pbr;
    let metal = if pbr {
        material.metallic.clamp(0., 1.)
    } else {
        0.
    };
    let rough = material.roughness.clamp(0.05, 1.);
    let key = Vec3::new(-0.8, 0.7, 0.6).normalize();
    let half = (key + Vec3::Z).normalize();
    for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let xy = (Vec2::new((i % SIDE) as f32, (i / SIDE) as f32) + 0.5 - SIDE as f32 / 2.)
            / (SIDE as f32 / 2. - 2.);
        let z = 1. - xy.length_squared();
        if z <= 0. {
            continue;
        }
        let n = Vec3::new(xy.x, -xy.y, z.sqrt());
        let mut color = base * (0.24 + 0.13 * n.y + 0.72 * n.dot(key).max(0.)) * (1. - metal);
        if pbr {
            let sky = 0.35 + 0.3 * (n.y * 2. * n.z / rough).tanh();
            let highlight = n.dot(half).max(0.).powf(12. / rough.powi(2)) * 4. / rough;
            color += Vec3::splat(0.04).lerp(base, metal) * (sky + highlight);
        }
        for (dst, v) in pixel.iter_mut().zip(color.to_array()) {
            *dst = (v.sqrt() * 255.) as u8;
        }
        pixel[3] = (material.base_color[3].clamp(0., 1.) * 255.).round() as u8;
    }
    pixels
}

pub(super) fn load(
    project: &Path,
    roots: &[PathBuf],
    item: &Item,
) -> io::Result<(String, Vec<u8>)> {
    let imported = match item.kind {
        Kind::Mesh => AssetBrowser::imported(project, &item.path, "zpak"),
        Kind::Texture => AssetBrowser::imported(project, &item.path, "ktx2"),
        _ => None,
    };
    let bytes = fs::read(imported.as_ref().unwrap_or(&item.path))?;
    let mut dependency = Sha256::new();
    let mut parts = Vec::new();
    if item.kind == Kind::Prefab {
        let resolved = tree::preview_branch(&item.path, &bytes)?;
        dependency.update(&resolved);
        let (root, children) = tree::parse_branch(&resolved)?;
        dependency.update(b"world-poses-v1");
        for (entity, pose) in branch_poses(&root, &children) {
            let data = studio::mesh_path(project, roots, entity)?
                .map(fs::read)
                .transpose()?;
            if let Some(bytes) = &data {
                dependency.update(Sha256::digest(bytes));
            }
            parts.push((pose, data));
        }
    }
    let dependency = dependency.finalize();
    let id = key(item.kind, &bytes, &dependency);
    let dir = project.join(".amper-cache/thumbs");
    let path = dir.join(&id);
    if let Ok(data) = fs::read(&path)
        && data.len() == SIDE * SIDE * 4
    {
        return Ok((id, data));
    }
    let pixels = if item.kind == Kind::Texture {
        texture(&bytes)?
    } else if item.kind == Kind::Material {
        swatch(&studio::material(&bytes)?)
    } else {
        let model = match item.kind {
            Kind::Prefab => {
                // The thumbnail pass only reads positions and base color.
                let mut combined = amper_render::primitives::cuboid();
                combined.meshes.clear();
                combined.materials.clear();
                for (pose, data) in parts {
                    let mut model = match data {
                        Some(bytes) => studio::decode_mesh(&bytes)?,
                        None => studio::proxy(),
                    };
                    let lod = model.meshes.iter().map(|m| m.lod).min().unwrap_or(0);
                    for mut mesh in model.meshes.drain(..).filter(|m| m.lod == lod) {
                        mesh.lod = 0;
                        mesh.transform = Mat4::from(pose) * mesh.transform;
                        for part in &mut mesh.primitives {
                            if let Some(index) = &mut part.material {
                                *index += combined.materials.len() as u32;
                            }
                        }
                        combined.meshes.push(mesh);
                    }
                    combined.materials.extend(model.materials);
                }
                combined
            }
            _ => studio::decode_mesh(&bytes)?,
        };
        render(&model, Mat4::IDENTITY).ok_or_else(|| io::Error::other("Empty preview geometry"))?
    };
    if fs::create_dir_all(dir).is_ok() {
        let _ = fs::write(path, &pixels);
    }
    Ok((id, pixels))
}

#[test]
fn keys_separate_kind_content_and_prefab_dependency() {
    let a = key(Kind::Mesh, b"a", b"");
    assert_eq!(a, key(Kind::Mesh, b"a", b""));
    assert_ne!(a, key(Kind::Texture, b"a", b""));
    assert_ne!(a, key(Kind::Mesh, b"b", b""));
    assert_ne!(
        key(Kind::Prefab, b"a", b"bc"),
        key(Kind::Prefab, b"ab", b"c")
    );
    assert_ne!(key(Kind::Prefab, b"a", b"b"), key(Kind::Prefab, b"a", b"c"));
}

#[test]
fn previews_linear_and_srgb_ktx() {
    use amper_assets::{Mip, RustBlockEncoder, TextureFormat, encode_texture};
    for (usage, format) in [
        (TextureUsage::Color, TextureFormat::Rgba8Srgb),
        (TextureUsage::Data, TextureFormat::Rgba8),
    ] {
        let source = Texture {
            name: String::new(),
            usage,
            format,
            mips: vec![Mip {
                width: 4,
                height: 4,
                bytes: [255, 0, 0, 255].repeat(16),
            }],
        };
        let encoded = encode_texture(&source, 4, &RustBlockEncoder).unwrap();
        let preview = texture(&encoded).unwrap();
        assert!(preview[0] > 240 && preview[1] < 15);
    }
}

#[test]
fn round6_thumbnail_and_preview_share_prefab_placement() {
    let mut root = Entity::default();
    root.transform.translation.x = 10.;
    let mut children = Document::new();
    let row = children.entry("folder/prop".into()).or_default();
    row.local = true;
    row.transform.translation.x = 2.;
    assert_eq!(
        branch_poses(&root, &children)
            .nth(1)
            .unwrap()
            .1
            .translation
            .x,
        12.
    );
}
