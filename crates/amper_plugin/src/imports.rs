//! Incremental project imports. An output is replaceable only while its digest matches.
use super::*;
use serde::Serialize;
use std::{
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);
impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release)
    }
    fn check(&self) -> Result<()> {
        if self.0.load(Ordering::Acquire) {
            return Err(Error::other("Import cancelled"));
        }
        Ok(())
    }
}
fn file_digest(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::other("Expected regular file"));
    }
    let mut h = Sha256::new();
    use std::io::Read;
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
#[derive(Default, Serialize, Deserialize)]
struct Record {
    #[serde(default)]
    settings: BTreeMap<String, String>,
    #[serde(default)]
    prior: String,
    scale: i32,
    fingerprint: String,
    output: String,
    dependencies: Vec<PathBuf>,
}
#[derive(Clone)]
pub struct Asset {
    pub relative: PathBuf,
    pub options: BTreeMap<String, Vec<String>>,
    pub settings: BTreeMap<String, String>,
    pub path: PathBuf,
    pub scale: i32,
    pub status: String,
}
fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn atomic(path: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    temp.write_all(bytes)?;
    if replace {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(())
}
fn fingerprint(input: &Path, record: &Record, binary: &str) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(binary);
    hash.update(serde_json::to_vec(&record.settings)?);
    hash.update(record.scale.to_le_bytes());
    for path in std::iter::once(input).chain(record.dependencies.iter().map(PathBuf::as_path)) {
        if let Ok(target) = path.canonicalize() {
            hash.update(target.as_os_str().as_encoded_bytes());
        }
        match file_digest(path) {
            Ok(d) => hash.update(d),
            Err(e) if e.kind() == io::ErrorKind::NotFound => hash.update(b"missing"),
            Err(e) => return Err(e),
        }
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
impl Registry {
    pub fn scan(
        &self,
        root: &Path,
        change: Option<&Asset>,
        cancel: &Cancellation,
    ) -> Result<Vec<Asset>> {
        let mut assets = vec![];
        let root = root.canonicalize()?;
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir)? {
                cancel.check()?;
                let entry = entry?;
                let path = entry.path();
                let ty = entry.file_type()?;
                if entry.file_name().to_string_lossy().starts_with('.') || ty.is_symlink() {
                    continue;
                }
                if ty.is_dir() {
                    if !matches!(
                        entry.file_name().to_str(),
                        Some("addons" | "target" | "node_modules")
                    ) {
                        dirs.push(path)
                    }
                    continue;
                }
                if !ty.is_file() {
                    continue;
                }
                let Some(ext) = path.extension().and_then(|v| v.to_str()) else {
                    continue;
                };
                let Some((name, plugin)) = self
                    .active
                    .iter()
                    .find(|(_, p)| p.imports.contains(&ext.to_ascii_lowercase()))
                else {
                    continue;
                };
                if ext.eq_ignore_ascii_case("json") {
                    continue;
                }
                let mut asset = Asset {
                    relative: path.strip_prefix(&root).unwrap().into(),
                    options: plugin.options.clone(),
                    settings: BTreeMap::new(),
                    path,
                    scale: 0,
                    status: String::new(),
                };
                let scale = change.filter(|a| a.path == asset.path);
                if let Err(e) = self.libraries[name].convert(
                    &root,
                    &mut asset,
                    scale,
                    plugin.import_options,
                    cancel,
                ) {
                    asset.status = e.to_string()
                }
                assets.push(asset);
            }
        }
        assets.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(assets)
    }
}
impl Snapshot {
    fn convert(
        &self,
        root: &Path,
        asset: &mut Asset,
        scale: Option<&Asset>,
        options: bool,
        cancel: &Cancellation,
    ) -> Result<()> {
        let path = &asset.path;
        let output = path.with_added_extension("scene.json");
        let meta = path.with_added_extension("import.json");
        if meta.is_symlink()
            || meta
                .metadata()
                .is_ok_and(|m| !m.is_file() || m.len() > 1024 * 1024)
        {
            return Err(Error::other("Invalid import metadata"));
        }
        let mut record: Record = match fs::read(&meta) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Record::default(),
            Err(e) => return Err(e),
        };
        if let Some(change) = scale {
            record.settings = change.settings.clone();
            record.scale = change.scale;
        }
        record
            .settings
            .retain(|k, v| asset.options.get(k).is_some_and(|list| list.contains(v)));
        for (k, list) in &asset.options {
            record
                .settings
                .entry(k.clone())
                .or_insert_with(|| list[0].clone());
        }
        asset.settings = record.settings.clone();
        record.scale = record.scale.clamp(-10, 10);
        asset.scale = record.scale;
        let factor = (1u32 << (record.scale + 10)) as f32 / 1024.;
        let previous = if output.try_exists()? {
            let current = file_digest(&output)?;
            if output.is_symlink() || (current != record.output && current != record.prior) {
                return Err(Error::other("Output edited externally"));
            }
            current
        } else {
            String::new()
        };
        for dep in &mut record.dependencies {
            *dep = root.join(&*dep);
            if dep.exists() && !dep.canonicalize()?.starts_with(root) {
                return Err(Error::other("Dependency outside project"));
            }
        }

        let before = fingerprint(path, &record, &self.digest).ok();
        if scale.is_none()
            && previous == record.output
            && !previous.is_empty()
            && before.as_ref() == Some(&record.fingerprint)
        {
            asset.status = match record.dependencies.len() {
                1 => "Ready • 1 dependency".into(),
                n => format!("Ready • {n} dependencies"),
            };
            return Ok(());
        }
        let mut verified = None;
        for _ in 0..3 {
            cancel.check()?;
            let before = fingerprint(path, &record, &self.digest)?;
            let mut deps = vec![];
            let bytes = if options {
                let reply: serde_json::Value = serde_json::from_slice(
                &self
                    .request(serde_json::json!({"event":"import","source":path,"scale":factor,"settings":record.settings}))?,
            )?;
                for p in serde_json::from_value::<Vec<PathBuf>>(reply["dependencies"].clone())? {
                    let dep = path.parent().unwrap().join(p);
                    let resolved = if dep.try_exists()? {
                        dep.canonicalize()?
                    } else {
                        dep.parent()
                            .ok_or_else(|| Error::other("Missing parent"))?
                            .canonicalize()?
                            .join(
                                dep.file_name()
                                    .ok_or_else(|| Error::other("Missing name"))?,
                            )
                    };
                    if !resolved.starts_with(root) || resolved == output || resolved == meta {
                        return Err(Error::other("Invalid dependency target"));
                    }
                    if !dep.starts_with(root)
                        || (dep.exists() && !dep.is_file())
                        || dep == output
                        || dep == meta
                    {
                        return Err(Error::other("Invalid dependency"));
                    }
                    deps.push(dep);
                }
                serde_json::to_vec(&reply["scene"])?
            } else {
                let raw = invoke(
                    &self.path,
                    path.to_str()
                        .ok_or_else(|| Error::other("Expected UTF-8 path"))?,
                )?;
                if record.scale == 0 {
                    raw
                } else {
                    let mut scene: amper_edit::Document = serde_json::from_slice(&raw)?;
                    for node in scene.values_mut() {
                        node.transform.translation *= factor;
                    }
                    serde_json::to_vec_pretty(&scene)?
                }
            };
            amper_edit::JsonScene::parse(output.clone(), &bytes)?;
            if before != fingerprint(path, &record, &self.digest)? {
                return Err(Error::other("Input changed during import"));
            }
            deps.sort();
            deps.dedup();
            let discovered = deps != record.dependencies;
            record.dependencies = deps;
            if !discovered {
                record.fingerprint = before;
                verified = Some(bytes);
                break;
            }
        }
        let bytes = verified.ok_or_else(|| Error::other("Unstable import dependencies"))?;
        record.prior = previous;
        record.output = digest(&bytes);
        for dep in &mut record.dependencies {
            *dep = dep.strip_prefix(root).map_err(Error::other)?.to_path_buf();
        }
        cancel.check()?;
        // Journal both acceptable digests before changing the scene. An interrupted
        // publication can be retried without taking ownership of a third version.
        atomic(&meta, &serde_json::to_vec_pretty(&record)?, true)?;
        if record.output != record.prior {
            if record.prior.is_empty() {
                atomic(&output, &bytes, false)?;
            } else {
                let backup = tempfile::tempdir_in(output.parent().unwrap())?;
                let saved = backup.path().join("previous");
                fs::rename(&output, &saved)?;
                let result = (|| -> Result<()> {
                    if saved.is_symlink() || file_digest(&saved)? != record.prior {
                        return Err(Error::other("Concurrent scene edit"));
                    }
                    cancel.check()?;
                    atomic(&output, &bytes, false)
                })();
                if let Err(e) = result {
                    if fs::hard_link(&saved, &output).is_err() {
                        return Err(Error::other(format!(
                            "{e}. Previous scene retained at {}",
                            backup.keep().display()
                        )));
                    }
                    return Err(e);
                }
            }
        }
        record.prior.clear();
        atomic(&meta, &serde_json::to_vec_pretty(&record)?, true)?;
        asset.status = "Imported".into();
        Ok(())
    }
}
pub fn watch(root: &Path) -> Result<Vec<Option<std::time::SystemTime>>> {
    let mut files = vec![root.join("plugins.json")];
    for name in installed(root)? {
        let dir = root.join("addons").join(name);
        files.push(dir.join("plugin.json"));
        if let Ok(m) = manifest(&dir)
            && let Some(lib) = m.library
        {
            files.push(dir.join(lib));
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        files.push(PathBuf::from(home).join(".config/amper/trusted-plugins"));
    }
    Ok(files
        .iter()
        .map(|p| p.metadata().and_then(|m| m.modified()).ok())
        .collect())
}

#[test]
fn source_dependency_option_and_library_invalidate_cache() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("level.xyz");
    let dep = dir.path().join("texture");
    fs::write(&source, "1 2 3")?;
    fs::write(&dep, "abc")?;
    let mut record = Record {
        dependencies: vec![dep.clone()],
        ..Default::default()
    };
    let initial = fingerprint(&source, &record, "one")?;
    assert_eq!(initial, fingerprint(&source, &record, "one")?);
    assert_ne!(initial, fingerprint(&source, &record, "two")?);
    record.scale = 1;
    assert_ne!(initial, fingerprint(&source, &record, "one")?);
    record.scale = 0;
    fs::write(&dep, "def")?;
    assert_ne!(initial, fingerprint(&source, &record, "one")?);
    fs::write(&dep, "abc")?;
    fs::write(&source, "3 2 1")?;
    assert_ne!(initial, fingerprint(&source, &record, "one")?);
    Ok(())
}
