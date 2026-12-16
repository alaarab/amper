//! File and embedded content lookup with path-aware diagnostics.
use serde::de::DeserializeOwned;
use std::{
    fmt,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

/// Thread-safe boxed failure shared by client loaders and game callbacks.
pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// A directory that content paths are resolved against. A packaged build points it at the
/// install directory; a test can point it at a fixture folder.
#[derive(Clone, Debug, Default)]
pub struct DataRoot(PathBuf);

impl DataRoot {
    /// Choose a base directory without checking its existence.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// Join a relative path to this root without accessing the filesystem.
    ///
    /// # Panics
    ///
    /// Panics for a prefix, root or parent component.
    pub fn path(&self, relative: impl AsRef<Path>) -> DataPath {
        let path = relative.as_ref();
        assert!(
            path.components()
                .all(|p| matches!(p, Component::Normal(_) | Component::CurDir)),
            "data paths must be relative to their root"
        );
        DataPath::new(self.0.join(path))
    }
}

/// A content path, optionally carrying its bytes inline. Loaders take one so the same entry
/// point works for a real file and for `include_bytes!` data in tests and examples.
#[derive(Clone, Debug)]
pub struct DataPath {
    path: PathBuf,
    bytes: Option<Arc<[u8]>>,
    reload_id: u64,
}

impl DataPath {
    /// Describe a file without opening it, with reload identifier zero.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            bytes: None,
            reload_id: 0,
        }
    }

    /// Associate a logical path and reload identifier with shared bytes that take precedence over
    /// disk.
    pub fn from_bytes(
        path: impl Into<PathBuf>,
        bytes: impl Into<Arc<[u8]>>,
        reload_id: u64,
    ) -> Self {
        crate::heap_scope!(Assets);
        Self {
            path: path.into(),
            bytes: Some(bytes.into()),
            reload_id,
        }
    }

    /// Logical path for diagnostics and for disk reads when no bytes are embedded.
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    /// Caller-supplied content revision, zero for ordinary file paths.
    pub fn reload_id(&self) -> u64 {
        self.reload_id
    }

    /// Returns the bytes supplied to this path, if present, without reading from disk.
    pub fn embedded_bytes(&self) -> Option<&Arc<[u8]>> {
        self.bytes.as_ref()
    }

    /// Borrow embedded bytes or read an owned buffer from disk.
    ///
    /// # Errors
    ///
    /// Includes the path if the file cannot be read.
    pub fn read(&self) -> Result<std::borrow::Cow<'_, [u8]>, Error> {
        crate::heap_scope!(Assets);
        if let Some(bytes) = &self.bytes {
            return Ok(std::borrow::Cow::Borrowed(bytes));
        }
        std::fs::read(&self.path)
            .map(Into::into)
            .map_err(|e| self.error(e))
    }

    /// Deserialize the content into the requested type.
    ///
    /// # Errors
    ///
    /// Includes the path on read failures, invalid JSON or type mismatches.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, Error> {
        crate::heap_scope!(Assets);
        serde_json::from_slice(&self.read()?).map_err(|e| self.error(e))
    }

    /// Prefix a diagnostic with the displayed data path.
    pub fn error(&self, error: impl fmt::Display) -> Error {
        format!("{}: {error}", self.path.display()).into()
    }
}
