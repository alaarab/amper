//! Hash a snapshot before the build script can create or modify inputs.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use super::{
    Result, Unit,
    blender::read_json,
    config,
    kits::{self, Kit},
};

/// Filename of the build input record under the unit's output directory.
pub const FILE: &str = "provenance.json";

/// Tool version and content hashes for unit inputs, resolved kits and any profile.
#[derive(Serialize, Deserialize)]
pub struct Record {
    tool_version: String,
    kits: Vec<Source>,
    profile_sha256: Option<String>,
    unit_sha256: String,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Source {
    name: String,
    version: String,
    sha256: String,
}

/// Fingerprint the unit configuration, build script, extra inputs and kits before running
/// Blender.
///
/// # Errors
///
/// Reports input traversal and file hashing failures.
pub fn snapshot(unit: &Unit, kits: &[Kit]) -> Result<Record> {
    let build = &unit.config.build;
    let mut files = BTreeMap::new();
    for input in [Path::new(config::FILE), &build.script]
        .into_iter()
        .chain(build.inputs.iter().map(PathBuf::as_path))
    {
        collect(&unit.dir, input, &mut files, false, &mut Vec::new())?;
    }
    let kits = kit_sources(kits)?;
    Ok(Record {
        tool_version: env!("CARGO_PKG_VERSION").into(),
        kits,
        profile_sha256: unit.profile.as_ref().map(|p| p.sha256.clone()),
        unit_sha256: hash(files)?,
    })
}

pub(super) fn kit_sources(kits: &[Kit]) -> Result<Vec<Source>> {
    kits.iter()
        .map(|kit| {
            let mut files = BTreeMap::new();
            collect(
                &kit.folder,
                Path::new(""),
                &mut files,
                true,
                &mut Vec::new(),
            )?;
            // A kit may explicitly import a sibling or a hidden folder.
            for import in &kit.imports {
                let relative = import
                    .strip_prefix(&kit.folder)
                    .map_err(|e| e.to_string())?;
                if relative
                    .components()
                    .any(|part| part.as_os_str().to_string_lossy().starts_with('.'))
                {
                    collect(&kit.folder, relative, &mut files, true, &mut Vec::new())?;
                }
            }
            Ok(Source {
                name: kit.name.clone(),
                version: kit.version.clone(),
                sha256: hash(files)?,
            })
        })
        .collect()
}

fn collect(
    root: &Path,
    relative: &Path,
    files: &mut BTreeMap<String, PathBuf>,
    kit: bool,
    parents: &mut Vec<PathBuf>,
) -> Result<()> {
    let path = root.join(relative);
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    let metadata = fs::metadata(&path).map_err(fail)?;
    if metadata.is_file() {
        let name = relative
            .to_str()
            .ok_or_else(|| format!("non-UTF8 source path: {}", path.display()))?;
        files.insert(name.replace(std::path::MAIN_SEPARATOR, "/"), path);
    } else if metadata.is_dir() {
        let real = path.canonicalize().map_err(fail)?;
        if parents.contains(&real) {
            return Err(format!("directory cycle at {}", path.display()));
        }
        parents.push(real);
        for entry in fs::read_dir(&path).map_err(fail)? {
            let entry = entry.map_err(fail)?;
            let name = entry.file_name();
            if entry.path().is_dir()
                && (name == "__pycache__"
                    || (kit && name.to_string_lossy().starts_with('.'))
                    || entry.path().join(super::MARKER).is_file())
            {
                continue;
            }
            collect(root, &relative.join(name), files, kit, parents)?;
        }
        parents.pop();
    }
    Ok(())
}

// Length prefixes keep file boundaries unambiguous even for binary data.
fn hash(files: BTreeMap<String, PathBuf>) -> Result<String> {
    let mut digest = Sha256::new();
    let mut buffer = [0; 16384];
    for (name, path) in files {
        let fail = |e: std::io::Error| format!("{}: {e}", path.display());
        let mut file = fs::File::open(&path).map_err(fail)?;
        digest.update((name.len() as u64).to_le_bytes());
        digest.update(name);
        digest.update(file.metadata().map_err(fail)?.len().to_le_bytes());
        loop {
            let n = file.read(&mut buffer).map_err(fail)?;
            if n == 0 {
                break;
            }
            digest.update(&buffer[..n]);
        }
    }
    Ok(hex(&digest.finalize()))
}

/// List previously recorded kits now missing or at a different version. No previous record means
/// no reported differences.
///
/// # Errors
///
/// Reports unreadable or invalid records and failures resolving the current kits.
pub fn problems(unit: &Unit) -> Result<Vec<String>> {
    let file = unit.out.join(FILE);
    if !file.exists() {
        return Ok(Vec::new());
    }
    let record: Record = read_json(&file)?;
    let current = kits::resolve(&unit.config.build.kits)?;
    let mut problems = Vec::new();
    for source in record.kits {
        match current.iter().find(|k| k.name == source.name) {
            Some(kit) if kit.version != source.version => problems.push(format!(
                "kit {}: built with version {}, current version {}",
                kit.name, source.version, kit.version
            )),
            None => problems.push(format!(
                "kit {} version {} is no longer listed",
                source.name, source.version
            )),
            _ => {}
        }
    }
    Ok(problems)
}
/// Encode bytes as lowercase hexadecimal with two digits per byte.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

/// Same path framing and directory exclusions as the build snapshot.
pub(super) fn paths(paths: &[PathBuf]) -> Result<String> {
    let mut files = BTreeMap::new();
    for path in paths {
        collect(Path::new(""), path, &mut files, false, &mut Vec::new())?;
    }
    hash(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kit_hash_includes_external_imports() {
        let root = std::env::temp_dir().join(format!("kit-imports-{}", std::process::id()));
        let folder = root.join("kit");
        fs::create_dir_all(&folder).unwrap();
        let imports = folder.join("../shared");
        fs::create_dir_all(&imports).unwrap();
        let module = imports.join("helper.py");
        let kits = [Kit {
            name: "kit".into(),
            version: "1".into(),
            folder,
            imports: vec![imports],
        }];
        let hash = || kit_sources(&kits).unwrap().remove(0).sha256;
        fs::write(&module, "one").unwrap();
        let first = hash();
        fs::write(module, "two").unwrap();
        assert_ne!(first, hash());
        fs::remove_dir_all(root).unwrap();
    }
}
