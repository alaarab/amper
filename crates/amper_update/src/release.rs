use crate::{FILES_PREFIX, MANIFEST_PATH, Manifest, manifest::is_sha256, safe_path};
use std::{
    collections::BTreeMap,
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::SystemTime,
};

/// A release directory as the server offers it: `manifest.json` and the files it lists under
/// `files/`, and optionally `regions.json`, the region list players should see. The manifest is read again whenever it changes on disk, so a publish needs no
/// restart to be offered; a file replaced halfway is caught by the client's hash check.
pub struct Release {
    dir: PathBuf,
    loaded: Mutex<Option<Loaded>>,
}

struct Loaded {
    stamp: (SystemTime, u64),
    manifest: Arc<Manifest>,
}

/// What to send for a request.
#[derive(Debug, PartialEq, Eq)]
pub enum Response {
    /// The manifest, as JSON.
    Json(Vec<u8>),
    /// A listed file: exactly `size` bytes of it.
    File { path: PathBuf, size: u64 },
}

impl Release {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            loaded: Mutex::new(None),
        }
    }

    /// The current manifest, read again when `manifest.json` changed.
    pub fn manifest(&self) -> io::Result<Arc<Manifest>> {
        let file = self.dir.join("manifest.json");
        let meta = fs::metadata(&file)?;
        let stamp = (meta.modified()?, meta.len());
        let mut loaded = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(loaded) = loaded.as_ref().filter(|l| l.stamp == stamp) {
            return Ok(loaded.manifest.clone());
        }
        let manifest = Arc::new(Manifest::parse(&fs::read(&file)?)?);
        *loaded = Some(Loaded {
            stamp,
            manifest: manifest.clone(),
        });
        Ok(manifest)
    }

    /// The answer to `GET path`, or `None` (not found) for anything but the manifest and the
    /// hash of a listed file. `pins` (this server's, current first) replace the manifest's own
    /// and renew the region in `regions.json` that already trusts this server.
    pub fn get(&self, path: &str, pins: &[String]) -> Option<Response> {
        let manifest = self.manifest().ok()?;
        if path == MANIFEST_PATH {
            let mut manifest = (*manifest).clone();
            if !pins.is_empty() {
                manifest.pins = pins.to_vec();
            }
            if let Some(mut regions) = fs::read_to_string(self.dir.join("regions.json"))
                .ok()
                .and_then(|json| crate::parse_regions(&json).ok())
            {
                for region in &mut regions {
                    region.renew(pins);
                }
                manifest.regions = regions;
            }
            return Some(Response::Json(manifest.to_json()));
        }
        let hash = path.strip_prefix(FILES_PREFIX).filter(|h| is_sha256(h))?;
        let entry = manifest.files.iter().find(|f| f.sha256 == hash)?;
        Some(Response::File {
            path: self.dir.join("files").join(safe_path(&entry.path)?),
            size: entry.size,
        })
    }
}

/// One [Release] per platform, for a game whose builds differ by platform: `dir/<platform>` is
/// that platform's release directory, answered under `/update/<platform>/`
/// ([crate::manifest_path], [crate::file_path]). A platform is its directory's name, lowercase
/// letters and digits; one without a `manifest.json` is not found.
pub struct Releases {
    dir: PathBuf,
    releases: Mutex<BTreeMap<String, Arc<Release>>>,
}

impl Releases {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            releases: Mutex::new(BTreeMap::new()),
        }
    }

    /// The answer to `GET path` from the release of the platform it names ([Release::get]).
    pub fn get(&self, path: &str, pins: &[String]) -> Option<Response> {
        let (platform, rest) = path.strip_prefix("/update/")?.split_once('/')?;
        let named = (1..=16).contains(&platform.len())
            && platform
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if !named {
            return None;
        }
        let release = {
            let mut releases = self.releases.lock().unwrap_or_else(|e| e.into_inner());
            match releases.get(platform) {
                Some(release) => release.clone(),
                None => {
                    let dir = self.dir.join(platform);
                    if !dir.join("manifest.json").is_file() {
                        return None;
                    }
                    let release = Arc::new(Release::new(dir));
                    releases.insert(platform.to_owned(), release.clone());
                    release
                }
            }
        };
        release.get(&format!("/update/{rest}"), pins)
    }
}
