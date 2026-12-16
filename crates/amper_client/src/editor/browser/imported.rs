//! Derivative names are shared by the import worker and catalogue.
use super::*;
use sha2::{Digest, Sha256};
use std::fmt::Write;

impl AssetBrowser {
    pub fn derivative(project: &Path, source: &Path, extension: &str) -> PathBuf {
        let name = source
            .strip_prefix(project)
            .unwrap_or(source)
            .to_string_lossy()
            .replace('\\', "/");
        let mut key = String::with_capacity(64);
        for byte in Sha256::digest(name.as_bytes()) {
            write!(key, "{byte:02x}").unwrap();
        }
        project.join(".imports").join(key).with_extension(extension)
    }
    pub fn imported(project: &Path, source: &Path, extension: &str) -> Option<PathBuf> {
        let path = Self::derivative(project, source, extension);
        if path.is_symlink() || path.parent()?.is_symlink() {
            return None;
        }
        if !path.is_file() {
            return None;
        }
        let stamp = fs::read(path.with_extension("stamp")).ok()?;
        let (manifest, signature): (String, Vec<u8>) = serde_json::from_slice(&stamp).ok()?;
        if Path::new(&manifest).file_name()?.to_str()? != manifest {
            return None;
        }
        (Self::import_signature(&project.join(manifest), source).ok()? == signature).then_some(path)
    }

    /// Include external glTF buffers, images, animation metadata and the chosen
    /// settings. Restoring an older file must also invalidate the cache.
    pub fn import_signature(
        manifest: &Path,
        source: &Path,
    ) -> Result<Vec<u8>, amper_client_core::Error> {
        let project = manifest.parent().ok_or("Missing project folder")?;
        let doc: serde_json::Value = serde_json::from_slice(&fs::read(manifest)?)?;
        let name = source
            .strip_prefix(project)
            .unwrap_or(source)
            .to_string_lossy()
            .replace('\\', "/");
        let mut hash = Sha256::new();
        hash.update(b"editor-import-v1");
        hash.update(doc["editor_settings"]["imports"][name].to_string());
        let bytes = fs::read(source)?;
        hash.update(Sha256::digest(&bytes));
        let ext = source
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if matches!(ext.as_str(), "glb" | "gltf") {
            let json = if bytes.starts_with(b"glTF") {
                let n =
                    u32::from_le_bytes(bytes.get(12..16).ok_or("Missing GLB header")?.try_into()?)
                        as usize;
                bytes
                    .get(20..20usize.saturating_add(n))
                    .ok_or("Truncated GLB JSON")?
            } else {
                &bytes
            };
            let data: serde_json::Value = serde_json::from_slice(json)?;
            for group in ["buffers", "images"] {
                for entry in data[group].as_array().into_iter().flatten() {
                    if let Some(uri) = entry["uri"].as_str()
                        && !uri.starts_with("data:")
                    {
                        let file = source
                            .parent()
                            .ok_or("Missing asset folder")?
                            .join(amper_client_core::asset_path::relative_uri(uri)?);
                        hash.update(Sha256::digest(fs::read(file)?));
                    }
                }
            }
            let sidecar = source.with_extension("anim.json");
            if sidecar.try_exists()? {
                hash.update(Sha256::digest(fs::read(sidecar)?));
            }
        }
        Ok(hash.finalize().to_vec())
    }
}
