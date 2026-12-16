//! A kit name must identify exactly one folder on the host search path.
use super::{Result, absolute, blender::read_json};
use serde::Deserialize;
use std::{
    env,
    path::{Path, PathBuf},
};

/// Shared build kit selected by folder name and optionally pinned to a version.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Single folder name that must match the kit manifest.
    pub name: String,
    /// Exact required version string, or any declared version when absent.
    pub version: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    name: String,
    version: String,
    #[serde(default = "default_path")]
    python_path: Vec<PathBuf>,
}

fn default_path() -> Vec<PathBuf> {
    vec![".".into()]
}

/// Resolved build dependency with its manifest identity and Python search paths.
pub struct Kit {
    /// Verified kit folder and manifest name.
    pub name: String,
    /// Version declared in `kit.json` for build provenance.
    pub version: String,
    /// Absolute directory holding the matching kit manifest.
    pub folder: PathBuf,
    /// Python import paths resolved against the kit directory, defaulting to the directory
    /// itself.
    pub imports: Vec<PathBuf>,
}

/// Locate each requested kit under `AMPER_ART_KIT_ROOTS` in request order.
///
/// # Errors
///
/// Reports missing or ambiguous folders, malformed manifests, version mismatches and rooted
/// import paths.
pub fn resolve(requests: &[Request]) -> Result<Vec<Kit>> {
    let roots: Vec<_> = env::var_os("AMPER_ART_KIT_ROOTS")
        .map(|s| {
            env::split_paths(&s)
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default();
    requests
        .iter()
        .map(|request| {
            request.find(&roots).map_err(|e| {
                format!(
                    "kit {:?}: {e} (searched AMPER_ART_KIT_ROOTS: {roots:?})",
                    request.name
                )
            })
        })
        .collect()
}

impl Request {
    fn find(&self, roots: &[PathBuf]) -> Result<Kit> {
        if roots.is_empty() {
            return Err("no roots set".into());
        }
        if Path::new(&self.name).file_name() != Some(self.name.as_ref()) {
            return Err("expected a single folder name".into());
        }
        let matches: Vec<_> = roots
            .iter()
            .map(|root| root.join(&self.name))
            .filter(|p| p.is_dir())
            .collect();
        let folder = match matches.as_slice() {
            [] => return Err("not found".into()),
            [path] => absolute(path)?,
            _ => return Err("found under multiple roots".into()),
        };
        let path = folder.join("kit.json");
        let manifest: Manifest = read_json(&path)?;
        if manifest.name != self.name {
            return Err(format!("{} names {:?}", path.display(), manifest.name));
        }
        if let Some(expected) = &self.version
            && *expected != manifest.version
        {
            return Err(format!(
                "expected version {expected}, found {}",
                manifest.version
            ));
        }
        let mut imports = Vec::new();
        for dir in manifest.python_path {
            if dir.has_root() {
                return Err(format!("{}: python_path must be relative", path.display()));
            }
            imports.push(if dir == Path::new(".") {
                folder.clone()
            } else {
                folder.join(dir)
            });
        }
        Ok(Kit {
            name: manifest.name,
            version: manifest.version,
            folder,
            imports,
        })
    }
}
