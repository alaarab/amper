//! Private, atomic native storage for a game's per-server choice.

use crate::Remembered;
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};

pub(crate) fn path(directory: &Path, authority: &str) -> PathBuf {
    let digest = Sha256::digest(authority.to_ascii_lowercase());
    let filename = format!(
        "{}.json",
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    directory.join(filename)
}

pub fn load(directory: &Path, authority: &str) -> Option<Remembered> {
    serde_json::from_slice(&fs::read(path(directory, authority)).ok()?).ok()
}

pub fn save(directory: &Path, authority: &str, value: Option<&Remembered>) -> io::Result<()> {
    let destination = path(directory, authority);
    let Some(value) = value else {
        return match fs::remove_file(destination) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    };
    write(&destination, value)
}

pub(crate) fn write(destination: &Path, value: &Remembered) -> io::Result<()> {
    let directory = destination.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(directory)?;
    // tempfile creates private files on Unix by default. Persist replaces the old
    // entry in one filesystem operation, including on Windows.
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(file.as_file_mut(), value)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(destination)?;
    Ok(())
}
