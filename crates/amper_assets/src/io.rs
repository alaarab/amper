use std::path::{Path, PathBuf};

use amper_client_core::{DataPath, Error, asset_path::relative_uri};

use crate::{AnimSidecar, Model, import, pack::read_zpak_from};

/// Synchronous GLB or APAK loading. GLBs use the adjacent .anim.json when no sidecar is given.
pub fn read_model(source: &DataPath, sidecar: Option<&DataPath>) -> Result<Model, Error> {
    read_model_tracking(source, sidecar, &mut Vec::new(), &|| false)
}

/// The error a load ends with when its slot stopped wanting it. Nobody is shown it: the result is dropped.
pub(crate) const SUPERSEDED: &str = "asset request was superseded or unloaded";

/// `superseded` is asked between decode steps of a pack and before a GLB import starts, which then runs to
/// its end: the importer has no step to stop at.
pub(crate) fn read_model_tracking(
    source: &DataPath,
    sidecar: Option<&DataPath>,
    dependencies: &mut Vec<PathBuf>,
    superseded: &dyn Fn() -> bool,
) -> Result<Model, Error> {
    amper_client_core::heap_scope!(Assets);
    if is_pack(source.as_path()) {
        if sidecar.is_some() {
            return Err(source.error("APAK already contains its sidecar"));
        }
        let model = match source.embedded_bytes() {
            Some(bytes) => read_zpak_from(bytes.as_ref(), bytes.len(), superseded),
            None => std::fs::File::open(source.as_path())
                .map_err(Error::from)
                .and_then(|file| {
                    let len = usize::try_from(file.metadata()?.len())?;
                    read_zpak_from(file, len, superseded)
                }),
        };
        return model.map_err(|error| source.error(error));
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
    let directory = source.as_path().parent().unwrap_or_else(|| Path::new(""));
    if superseded() {
        return Err(source.error(SUPERSEDED));
    }
    import(&bytes, metadata, |uri| {
        let path = directory.join(relative_uri(uri)?);
        if !dependencies.contains(&path) {
            dependencies.push(path.clone());
        }
        Ok(DataPath::new(path).read()?.into_owned())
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

pub(crate) fn is_pack(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zpak") || e.eq_ignore_ascii_case("apak"))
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
    pub total: Option<u64>,
}

#[cfg(any(target_arch = "wasm32", test))]
impl DownloadVersion {
    pub fn can_continue(&self, next: &Self, received: u64) -> bool {
        // A matching length alone says nothing about a prefix already decoded.
        self == next
            && (received == 0
                || self
                    .etag
                    .as_deref()
                    .and_then(|tag| tag.strip_prefix('"')?.strip_suffix('"'))
                    .is_some_and(|tag| {
                        tag.bytes()
                            .all(|b| b == b'!' || (0x23..=0x7e).contains(&b) || b >= 0x80)
                    }))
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
    fn partial_downloads_need_the_same_strong_validator() {
        let version = |tag: Option<&str>| DownloadVersion {
            etag: tag.map(String::from),
            total: Some(1024),
        };
        for tag in [
            None,
            Some("W/\"a\""),
            Some("unquoted"),
            Some("\"a\", \"b\""),
        ] {
            assert!(!version(tag).can_continue(&version(tag), 512));
            assert!(version(tag).can_continue(&version(tag), 0));
        }
        let first = version(Some("\"a\""));
        assert!(first.can_continue(&version(Some("\"a\"")), 512));
        assert!(!first.can_continue(&version(Some("\"b\"")), 512));
        let mut shorter = version(Some("\"a\""));
        shorter.total = Some(1023);
        assert!(!first.can_continue(&shorter, 512));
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
