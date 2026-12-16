//! A conservative inventory. Only explicit path strings in shipped text
//! files are evidence. Dynamic references and binary manifests are opaque.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Report {
    pub(super) png_saved: Option<(u64, u64)>,
    files: BTreeMap<&'static str, Vec<(u64, PathBuf)>>,
    references: BTreeSet<PathBuf>,
}

impl Report {
    pub(super) fn record(&mut self, root: &Path, path: &Path) -> io::Result<()> {
        let relative = path.strip_prefix(root).unwrap();
        let extension = path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        let kind = match extension.as_str() {
            "glb" | "gltf" => {
                self.references.insert(relative.with_extension("anim.json"));
                // GLBs can reference external texture files. Read only the JSON chunk.
                let mut file = fs::File::open(path)?;
                let mut header = [0u8; 20];
                let mut text = String::new();
                if extension == "gltf" {
                    if file.read_to_string(&mut text).is_ok() {
                        self.scan(relative, &text)
                    }
                } else if file.read_exact(&mut header).is_ok()
                    && &header[..4] == b"glTF"
                    && &header[16..] == b"JSON"
                {
                    let count = u32::from_le_bytes(header[12..16].try_into().unwrap());
                    if file.take(count.into()).read_to_string(&mut text).is_ok() {
                        self.scan(relative, &text)
                    }
                }
                "model"
            }
            "apak" | "zpak" => "pack",
            "png" | "jpeg" | "jpg" | "exr" | "ktx2" | "webp" => "texture",
            "wav" | "ogg" | "mp3" | "flac" => "audio",
            "ttf" | "otf" => "font",
            "json" | "toml" | "ron" | "txt" | "lua" | "wgsl" | "xml" | "yaml" | "yml" | "csv" => {
                if let Ok(text) = fs::read_to_string(path) {
                    self.scan(relative, &text)
                }
                "text"
            }
            _ => "other",
        };
        self.files
            .entry(kind)
            .or_default()
            .push((fs::metadata(path)?.len(), relative.to_owned()));
        Ok(())
    }
    fn scan(&mut self, relative: &Path, text: &str) {
        for token in text.split(['"', '\'', '\n', '\r', ',', '<', '>']) {
            let normalized = token.trim().replace('\\', "/");
            if !normalized.contains('.') || normalized.starts_with("data:") {
                continue;
            }
            let file = Path::new(&normalized);
            // Resolve ordinary ../ paths lexically, without reading outside the staged tree.
            let mut local = relative.parent().unwrap().to_owned();
            for component in file.components() {
                match component {
                    std::path::Component::Normal(segment) => local.push(segment),
                    std::path::Component::ParentDir => {
                        local.pop();
                    }
                    _ => {}
                }
            }
            self.references.insert(local);
            if let Ok(local) = file.strip_prefix("assets") {
                self.references.insert(local.to_owned());
            }

            self.references.insert(file.to_owned());
        }
    }
    pub(super) fn print(mut self) {
        if let Some((loose, embedded)) = self.png_saved {
            eprintln!(
                "PNG optimization saved {loose} bytes in loose images and {embedded} bytes in GLBs"
            );
        }
        for (kind, files) in &mut self.files {
            files.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            eprintln!(
                "{kind}  {} bytes in {} files",
                files.iter().map(|f| f.0).sum::<u64>(),
                files.len()
            );
            for (size, path) in files.iter().take(3) {
                eprintln!("  {size}  {}", path.display())
            }
        }
        eprintln!(
            "No visible reference in exported assets (dynamic and binary references may still load these files)"
        );
        for (_, path) in self.files.values().flatten() {
            if !self.references.contains(path) {
                eprintln!("  {}", path.display())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_root_and_relative_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("levels");
        fs::create_dir(&dir).unwrap();
        let manifest = dir.join("manifest.json");
        fs::write(
            &manifest,
            br#"["assets/sound.ogg","local.png","../sibling.png"]"#,
        )
        .unwrap();
        let mut report = Report::default();
        report.record(tmp.path(), &manifest).unwrap();
        assert!(report.references.contains(Path::new("sound.ogg")));
        assert!(report.references.contains(Path::new("levels/local.png")));
        assert!(report.references.contains(Path::new("sibling.png")));
        assert!(!report.references.contains(Path::new("unused.png")));
    }
}
