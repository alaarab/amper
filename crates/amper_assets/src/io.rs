use std::path::{Path, PathBuf};

use amper_client_core::{DataPath, Error, asset_path::relative_uri};

use crate::{AnimSidecar, Model, TextureSupport, import::ParsedGlb, pack::read_zpak_from};

fn dependency_path(source: &DataPath, uri: &str) -> Result<PathBuf, Error> {
    let directory = source.as_path().parent().unwrap_or_else(|| Path::new(""));
    Ok(directory.join(relative_uri(uri)?))
}

/// External buffers and material images read by a full GLB import, resolved beside the source.
/// The source itself and any animation sidecar are separate inputs.
pub fn glb_dependencies(source: &DataPath) -> Result<Vec<PathBuf>, Error> {
    let glb = ParsedGlb::new(&source.read()?)?;
    glb.dependencies()
        .into_iter()
        .map(|uri| dependency_path(source, uri))
        .collect()
}

/// Synchronous GLB or APAK loading. GLBs use the adjacent .anim.json when no sidecar is given.
pub fn read_model(source: &DataPath, sidecar: Option<&DataPath>) -> Result<Model, Error> {
    read_model_sources(source, sidecar, None, &mut Vec::new(), &|| false).map(|(model, _)| model)
}

/// The error a load ends with when its slot stopped wanting it. Nobody is shown it: the result is dropped.
pub(crate) const SUPERSEDED: &str = "asset request was superseded or unloaded";

/// `superseded` is asked between decode steps of a pack and before a GLB import starts, which then runs to
/// its end: the importer has no step to stop at. With `support`, block textures the device cannot take
/// come as RGBA8 at half resolution, and a pack without the levels it never uses.
pub(crate) fn read_model_sources(
    source: &DataPath,
    sidecar: Option<&DataPath>,
    support: Option<TextureSupport>,
    dependencies: &mut Vec<PathBuf>,
    superseded: &dyn Fn() -> bool,
) -> Result<(Model, Vec<usize>), Error> {
    amper_client_core::heap_scope!(Assets);
    if is_pack(source) {
        if sidecar.is_some() {
            return Err(source.error("APAK already contains its sidecar"));
        }
        let model = match source.embedded_bytes() {
            Some(bytes) => read_zpak_from(bytes.as_ref(), bytes.len(), support, superseded),
            None => std::fs::File::open(source.as_path())
                .map_err(Error::from)
                .and_then(|file| {
                    let len = usize::try_from(file.metadata()?.len())?;
                    read_zpak_from(file, len, support, superseded)
                }),
        };
        return model
            .map(|model| (model, Vec::new()))
            .map_err(|error| source.error(error));
    }
    let bytes = source.read()?;
    let metadata = if let Some(sidecar) = sidecar {
        dependencies.push(sidecar.as_path().to_owned());
        Some(parse_sidecar(sidecar.as_path(), &sidecar.read()?).map_err(|e| sidecar.error(e))?)
    } else {
        let path = default_sidecar(source.as_path());
        dependencies.push(path.clone());
        match std::fs::read(&path) {
            Ok(bytes) => {
                Some(parse_sidecar(&path, &bytes).map_err(|e| DataPath::new(path).error(e))?)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error)
                if cfg!(target_arch = "wasm32")
                    && error.kind() == std::io::ErrorKind::Unsupported =>
            {
                None
            }
            Err(error) => return Err(DataPath::new(path).error(error)),
        }
    };
    if superseded() {
        return Err(source.error(SUPERSEDED));
    }
    ParsedGlb::new(&bytes)
        .and_then(|glb| {
            glb.import(metadata, &mut |uri| {
                let path = dependency_path(source, uri)?;
                if !dependencies.contains(&path) {
                    dependencies.push(path.clone());
                }
                Ok(DataPath::new(path).read()?.into_owned())
            })
        })
        .and_then(|(mut model, pngs)| {
            if let Some(support) = support {
                for texture in &mut model.textures {
                    if !support.takes(texture.format) {
                        *texture = texture.to_rgba8_half()?;
                    }
                }
            }
            Ok((model, pngs))
        })
        .map_err(|error| source.error(error))
}

pub(crate) fn default_sidecar(path: &Path) -> PathBuf {
    path.with_extension("anim.json")
}

pub(crate) fn parse_sidecar(path: &Path, bytes: &[u8]) -> Result<AnimSidecar, Error> {
    if path.to_string_lossy().ends_with(".export-report.json") {
        AnimSidecar::from_export_report(bytes)
    } else {
        AnimSidecar::from_json(bytes)
    }
}

/// The model and either kind of sidecar share a cancellation signal. A
/// response may already be queued when the model is unloaded.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) async fn requested_sidecar<S>(
    path: &Path,
    optional: bool,
    signal: &S,
    cancelled: impl Fn(&S) -> bool,
    fetch: impl AsyncFnOnce(&S, bool) -> Result<Option<Vec<u8>>, Error>,
) -> Result<Option<AnimSidecar>, Error> {
    let bytes = fetch(signal, optional).await?;
    if cancelled(signal) {
        return Err(SUPERSEDED.into());
    }
    bytes.map(|bytes| parse_sidecar(path, &bytes)).transpose()
}

pub(crate) fn is_pack(source: &DataPath) -> bool {
    file_name(source, cfg!(target_arch = "wasm32"))
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zpak") || e.eq_ignore_ascii_case("apak"))
}

/// The path that names the file of `source`. In a browser it is a URL, unless the bytes are embedded.
pub(crate) fn file_name(source: &DataPath, browser: bool) -> &Path {
    without_query(
        source.as_path(),
        browser && source.embedded_bytes().is_none(),
    )
}

/// The part of a source that names the file: a `url` may go on with a query or a fragment.
pub(crate) fn without_query(path: &Path, url: bool) -> &Path {
    path.to_str()
        .filter(|_| url)
        .and_then(|text| text.split_once(['?', '#']))
        .map(|(name, _)| Path::new(name))
        .filter(|name| name.extension().is_some())
        .unwrap_or(path)
}

#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn optional_sidecar_missing(optional: bool, status: u16) -> bool {
    // Private bucket listings can make an absent object appear as Forbidden.
    optional && matches!(status, 403 | 404)
}

#[cfg(any(target_arch = "wasm32", test))]
#[derive(PartialEq)]
pub(crate) struct DownloadVersion {
    pub etag: Option<String>,
    pub modified: Option<String>,
    pub total: Option<u64>,
}

#[cfg(any(target_arch = "wasm32", test))]
impl DownloadVersion {
    /// A matching length alone says nothing about the bytes already decoded.
    /// A weak tag will do: servers that compress on the fly send only those.
    pub fn can_continue(&self, next: &Self, received: u64) -> bool {
        self == next && (received == 0 || self.etag.is_some() || self.modified.is_some())
    }
}

/// Waits before each further try, in milliseconds. `web/load.js` has the same ones.
#[cfg(any(target_arch = "wasm32", test))]
const RETRY_AFTER: [i32; 3] = [500, 1500, 4000];

/// The further tries a download has used. Every try fetches the file from its start, so only one that
/// got a good deal further gives the used ones back.
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Default)]
pub(crate) struct Retries {
    used: usize,
    /// The bytes there were when the used tries were last given back.
    renewed_at: u64,
}

#[cfg(any(target_arch = "wasm32", test))]
impl Retries {
    /// The least new bytes that give the used tries back.
    const RENEW_BYTES: u64 = 1 << 20;
    /// A file that is further along needs this part of what it has.
    const RENEW_PART: u64 = 8;

    /// Takes the next try and returns the wait before it. None when all are used.
    pub fn take(&mut self) -> Option<i32> {
        let wait = RETRY_AFTER.get(self.used).copied()?;
        self.used += 1;
        Some(wait)
    }

    /// Call with the file's bytes so far, without those that were fetched again.
    pub fn received(&mut self, bytes: u64) {
        let needed = Self::RENEW_BYTES.max(self.renewed_at / Self::RENEW_PART);
        if bytes.saturating_sub(self.renewed_at) >= needed {
            self.used = 0;
            self.renewed_at = bytes;
        }
    }
}

/// How long a request may bring nothing before the file is asked for again, in milliseconds. A phone
/// that changes networks can be silent for most of a minute.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) const STALL_AFTER: i32 = 60_000;

/// Finds a request without an answer, or a response that has stopped without an end. It counts only time
/// in which no download got a byte, so a request may wait behind others for as long as those go on.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) struct Stall {
    silent: i32,
    arrivals: u64,
}

#[cfg(any(target_arch = "wasm32", test))]
impl Stall {
    /// The wait between two calls of [Self::waited], in milliseconds. Counting waits and not the clock
    /// leaves out the time a computer slept.
    pub const STEP: i32 = 5_000;

    /// `arrivals` counts the chunks of all downloads.
    pub fn new(arrivals: u64) -> Self {
        Self {
            silent: 0,
            arrivals,
        }
    }

    /// Call after each [Self::STEP] without a chunk. True when the request has stalled.
    pub fn waited(&mut self, arrivals: u64) -> bool {
        if arrivals != self.arrivals {
            *self = Self::new(arrivals);
            return false;
        }
        self.silent += Self::STEP;
        self.silent >= STALL_AFTER
    }
}

/// Whether the same request can succeed a moment later: timeouts, rate limits and server trouble.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn retriable(status: u16) -> bool {
    matches!(status, 408 | 425 | 429 | 500..=599)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_downloads_need_a_matching_tag_or_date() {
        let version = |etag: Option<&str>, modified: Option<&str>| DownloadVersion {
            etag: etag.map(String::from),
            modified: modified.map(String::from),
            total: Some(1024),
        };
        let date = Some("Tue, 01 Dec 2026 10:00:00 GMT");
        let bare = version(None, None);
        assert!(!bare.can_continue(&version(None, None), 512));
        assert!(bare.can_continue(&version(None, None), 0));
        for (etag, modified) in [(Some("\"a\""), None), (Some("W/\"a\""), None), (None, date)] {
            let first = version(etag, modified);
            assert!(first.can_continue(&version(etag, modified), 512));
            assert!(!first.can_continue(&version(Some("\"b\""), modified), 512));
            assert!(!first.can_continue(&bare, 512));
            let mut shorter = version(etag, modified);
            shorter.total = Some(1023);
            assert!(!first.can_continue(&shorter, 512));
        }
        let later = version(None, Some("Wed, 02 Dec 2026 10:00:00 GMT"));
        assert!(!version(None, date).can_continue(&later, 512));
    }

    #[test]
    fn a_url_query_is_no_part_of_the_file_name() {
        let name = |path: &'static str, url| without_query(Path::new(path), url).to_str().unwrap();
        assert_eq!(name("level.zpak?v=7", true), "level.zpak");
        assert_eq!(
            name("a/level.ZPAK?from=x/hero.glb#top", true),
            "a/level.ZPAK"
        );
        assert_eq!(name("hero.glb#level.zpak", true), "hero.glb");
        assert_eq!(name("set#1/level.zpak", true), "set#1/level.zpak");
        // Names of embedded bytes may hold the same characters.
        let embedded = DataPath::from_bytes("a.set#1/level.zpak", &b"pack"[..], 0);
        assert_eq!(file_name(&embedded, true), embedded.as_path());
        let fetched = DataPath::new("level.zpak?v=7");
        assert_eq!(file_name(&fetched, true), Path::new("level.zpak"));
        // On disk they are ordinary characters.
        assert_eq!(name("a.set#1/level.zpak", false), "a.set#1/level.zpak");
    }

    /// Fetches of a file of `total` bytes when each one ends `step` bytes after the one before.
    fn fetches(total: u64, step: u64) -> Option<u64> {
        let mut retries = Retries::default();
        for fetch in 1..10_000 {
            let received = fetch * step;
            retries.received(received.min(total));
            if received >= total {
                return Some(fetch);
            }
            retries.take()?;
        }
        panic!("never gives up");
    }

    #[test]
    fn a_download_gives_up_when_its_tries_bring_little() {
        const MIB: u64 = 1 << 20;
        // A few more bytes each time would fetch the start of the file again for hours.
        assert_eq!(fetches(100 * MIB, 1), None);
        assert_eq!(fetches(500 * MIB, 64 << 10), None);
        // A poor connection that gets on is not cut off.
        assert_eq!(fetches(8 * MIB, MIB / 2), Some(16));
        assert_eq!(fetches(100 * MIB, 5 * MIB), Some(20));

        let mut retries = Retries::default();
        let waits: Vec<_> = std::iter::from_fn(|| retries.take()).collect();
        assert_eq!(waits, RETRY_AFTER);
    }

    #[test]
    fn only_a_minute_without_any_bytes_is_a_stall() {
        let steps = STALL_AFTER / Stall::STEP;
        let mut stall = Stall::new(7);
        assert!((1..steps).all(|_| !stall.waited(7)));
        assert!(stall.waited(7));

        // Another download that still gets bytes starts the count again.
        let mut stall = Stall::new(7);
        assert!((1..steps).all(|_| !stall.waited(7)));
        assert!(!stall.waited(8));
        assert!((1..steps).all(|_| !stall.waited(8)));
        assert!(stall.waited(8));
    }

    #[test]
    fn only_passing_trouble_is_tried_again() {
        assert!([408, 429, 500, 503].into_iter().all(retriable));
        assert!(![200, 403, 404, 410].into_iter().any(retriable));
    }

    #[test]
    fn cancelled_sidecars_discard_even_a_completed_response_before_parsing() {
        use std::{
            cell::Cell,
            task::{Context, Poll, Waker},
        };
        for optional in [true, false] {
            let cancelled = Cell::new(false);
            let load = requested_sidecar(
                Path::new("model.anim.json"),
                optional,
                &cancelled,
                Cell::get,
                async |signal: &Cell<bool>, missing_ok| {
                    assert_eq!(missing_ok, optional);
                    signal.set(true);
                    Ok(Some(b"not JSON".to_vec()))
                },
            );
            let mut cx = Context::from_waker(Waker::noop());
            let Poll::Ready(Err(error)) = std::pin::pin!(load).as_mut().poll(&mut cx) else {
                panic!("cancelled sidecar should fail immediately")
            };
            assert_eq!(error.to_string(), SUPERSEDED);
        }
    }

    #[test]
    fn forbidden_or_absent_responses_only_skip_implicit_sidecars() {
        for status in [403, 404] {
            assert!(optional_sidecar_missing(true, status));
            assert!(!optional_sidecar_missing(false, status));
        }
        assert!(!optional_sidecar_missing(true, 500));
    }
}
