//! The files a screen read on disk: its theme, strings and fragments, for live reload (`dev`,
//! native).

use amper_client_core::DataPath;
use std::path::{Path, PathBuf};

/// What a file holds for the screens that read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Theme,
    Strings,
    /// A fragment, by the name screens use for it.
    Fragment(String),
}

/// The files a `ScreenAssets` was read from. Bytes handed over in memory have no file and are
/// not listed.
#[derive(Clone, Debug, Default)]
pub(crate) struct Files(Vec<(Role, PathBuf)>);

impl Files {
    pub(crate) fn note(&mut self, role: Role, path: &DataPath) {
        if path.embedded_bytes().is_some() {
            return;
        }
        let path = path.as_path();
        match self.0.iter_mut().find(|(known, _)| *known == role) {
            // A theme or strings file loaded again replaces the one before it.
            Some((_, file)) => path.clone_into(file),
            None => self.0.push((role, path.to_owned())),
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&Role, &Path)> {
        self.0.iter().map(|(role, path)| (role, path.as_path()))
    }
}
