//! Build compressed derivatives off the presentation thread. Only the host publishes
//! completed results, so a timed-out import cannot replace a newer one.
use super::*;
use amper_assets::{RustBlockEncoder, Texture, TextureUsage, encode_texture};

use std::{
    io::Write,
    sync::mpsc,
    time::{Duration, Instant},
};

fn choices(path: &Path) -> &'static [&'static str] {
    match files::ext(path).to_ascii_lowercase().as_str() {
        "png" | "ktx2" => &["Color", "Normal", "Data", "Scalar"],
        "gltf" | "glb" | "zpak" | "apak" => &["4096", "2048", "1024", "512"],
        _ => &[],
    }
}
pub(super) fn rows(w: &Workspace, d: &Desktop) -> Vec<Row> {
    let Some(path) = &d.editor.browser_file else {
        return vec![];
    };
    let name = w.relative(path);
    let modes = choices(path);
    if modes.is_empty() {
        return vec![Row::new("Refresh preview", &name, Op::Import)];
    }
    let mut rows = vec![Row::new(
        if w.importing.is_some() {
            "Importing..."
        } else {
            "Reimport"
        },
        &name,
        Op::Import,
    )];
    for &mode in modes {
        let active = w.settings["imports"][&name].as_str().unwrap_or(modes[0]) == mode;
        rows.push(Row::new(
            mode,
            if active {
                "Selected"
            } else if modes[0] == "Color" {
                "Texture usage"
            } else {
                "Max texture size"
            },
            Op::Usage(mode),
        ));
    }
    rows
}

struct Product {
    extension: &'static str,
    bytes: Vec<u8>,
}
fn build(path: &Path, mode: &str) -> Result<Product, Error> {
    if choices(path).first() == Some(&"Color") {
        let usage = match mode {
            "Normal" => TextureUsage::Normal,
            "Data" => TextureUsage::Data,
            "Scalar" => TextureUsage::Scalar,
            _ => TextureUsage::Color,
        };
        let mut tex = Texture::from_bytes(String::new(), usage, &fs::read(path)?)?;
        tex.generate_mips();
        Ok(Product {
            extension: "ktx2",
            bytes: encode_texture(&tex, 4096, &RustBlockEncoder)?,
        })
    } else {
        let model = amper_assets::read_model(&DataPath::new(path.to_owned()), None)?;
        Ok(Product {
            extension: "zpak",
            bytes: amper_assets::write_zpak(&model, mode.parse()?, &RustBlockEncoder)?,
        })
    }
}
struct Imported {
    product: Product,
    signature: Vec<u8>,
    manifest: String,
}
pub(super) struct Pending {
    start: Instant,
    name: String,
    modified: std::time::SystemTime,
    result: mpsc::Receiver<Result<Imported, String>>,
}
pub(super) fn start(w: &Workspace, d: &mut Desktop) -> Result<Option<Pending>, Error> {
    if w.importing.is_some() {
        return Err("An import is running".into());
    }
    if d.editor.panels.iter().any(|p| p.unsaved()) {
        return Err("Save the resource first".into());
    }
    let path = d
        .editor
        .browser_file
        .clone()
        .ok_or("Select an asset first")?;
    let name = w.relative(&path);
    let Some(default) = choices(&path).first() else {
        d.editor.browser_refresh = true;
        return Ok(None);
    };
    let mode = w.settings["imports"][&name]
        .as_str()
        .unwrap_or(default)
        .to_owned();
    let modified = fs::metadata(&path)?.modified()?;
    let manifest = w.manifest.clone();
    let (send, result) = mpsc::channel();
    std::thread::Builder::new()
        .name("editor import".into())
        .spawn(move || {
            let run = || -> Result<Imported, Error> {
                let signature = AssetBrowser::import_signature(&manifest, &path)?;
                let product = build(&path, &mode)?;
                if AssetBrowser::import_signature(&manifest, &path)? != signature {
                    return Err("Import inputs changed during processing".into());
                }
                Ok(Imported {
                    product,
                    signature,
                    manifest: manifest.file_name().unwrap().to_string_lossy().into_owned(),
                })
            };
            let _ = send.send(run().map_err(|e| e.to_string()));
        })?;
    Ok(Some(Pending {
        start: Instant::now(),
        name,
        modified,
        result,
    }))
}
impl Pending {
    pub(super) fn poll(&self, root: &Path) -> Result<Option<String>, Error> {
        if self.start.elapsed() > Duration::from_secs(120) {
            return Err("Import timed out after two minutes".into());
        }
        let Imported {
            product,
            signature,
            manifest,
        } = match self.result.try_recv() {
            Ok(value) => value?,
            Err(mpsc::TryRecvError::Empty) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let cache = root.join(".imports");
        if cache.is_symlink() {
            return Err("Unsafe import cache".into());
        }
        fs::create_dir_all(&cache)?;
        let source = root.join(&self.name);
        if fs::metadata(&source)?.modified()? != self.modified {
            return Err("Source changed during import. Reimport again".into());
        }
        let target = AssetBrowser::derivative(root, &source, product.extension);
        let stamp = target.with_extension("stamp");
        if stamp.try_exists()? {
            fs::remove_file(&stamp)?;
        }
        amper_edit::replace_file(&target, |file| file.write_all(&product.bytes))?;
        let bytes = serde_json::to_vec(&(manifest, signature))?;
        amper_edit::replace_file(&stamp, |file| file.write_all(&bytes))?;
        Ok(Some(format!("Imported {}", self.name)))
    }
}

#[test]
fn derivative_depends_on_source_settings_and_external_buffers() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let manifest = dir.path().join("project.json");
    let source = dir.path().join("sample.gltf");
    let buffer = dir.path().join("verts.bin");
    fs::write(&manifest, "{}")?;
    fs::write(&source, r#"{"buffers":[{"uri":"verts.bin"}]}"#)?;
    fs::write(&buffer, b"vertices")?;
    let signature = || AssetBrowser::import_signature(&manifest, &source);
    let initial = signature()?;
    fs::write(&buffer, b"changed!")?;
    assert_ne!(initial, signature()?);
    fs::write(&buffer, b"vertices")?;
    assert_eq!(initial, signature()?);
    fs::write(
        &manifest,
        r#"{"editor_settings":{"imports":{"sample.gltf":"1024"}}}"#,
    )?;
    assert_ne!(initial, signature()?);
    Ok(())
}
