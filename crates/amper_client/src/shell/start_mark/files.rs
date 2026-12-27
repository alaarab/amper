//! Marks as files. Each start has its own, and holds a lock on it for as long as it runs.

use super::ending;
use crate::Error;
use std::{
    fs::{self, File, TryLockError},
    io::{ErrorKind, Read, Seek, Write},
    mem::ManuallyDrop,
    path::{Path, PathBuf},
    time::Duration,
};

/// A phone runs one copy of an app, so any mark it finds is from an app that is gone.
const ONE_COPY: bool = cfg!(any(target_os = "android", target_os = "ios"));
/// How long a lock has to stay taken before it counts as held by a running copy. A program that
/// another thread starts keeps a lock of its parent for some milliseconds after the release.
const HELD: Duration = Duration::from_millis(250);
const RETRY: Duration = Duration::from_millis(10);
/// Far above the size of any real mark.
const MAX_BYTES: u64 = 64 * 1024;

fn folder(key: &str) -> Result<PathBuf, Error> {
    let key = crate::settings::valid_key(key)?;
    #[cfg(test)]
    if let Some(dir) = crate::settings::TEST_CONFIG.with_borrow(Clone::clone) {
        return Ok(dir.join("local").join(key).join("start"));
    }
    let local = crate::settings::data_local_dir().ok_or("no local data folder")?;
    Ok(local.join(key).join("start"))
}

/// The marks of starts that are gone. Each is removed, so it counts once.
pub(super) fn take_dead(key: &str) -> Vec<String> {
    let Ok(entries) = folder(key).and_then(|folder| Ok(fs::read_dir(folder)?)) else {
        return Vec::new();
    };
    let mut left = HELD;
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|kind| kind == "mark"))
        .filter_map(|path| take(&path, &mut left))
        .collect()
}

fn take(path: &Path, left: &mut Duration) -> Option<String> {
    let file = File::options().read(true).write(true).open(path).ok()?;
    while !ONE_COPY {
        match file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if !left.is_zero() => {
                std::thread::sleep(RETRY);
                *left = left.saturating_sub(RETRY);
            }
            // A running copy, or a file system that cannot tell.
            Err(_) => return None,
        }
    }
    let mut bytes = Vec::new();
    let read = (&file).take(MAX_BYTES).read_to_end(&mut bytes);
    // One that cannot be removed would count at every start.
    fs::remove_file(path).ok()?;
    read.ok()?;
    String::from_utf8(bytes).ok()
}

/// The mark of this start. Dropping it leaves the file for the next start.
pub(super) struct Mark {
    path: PathBuf,
    /// Not closed on platforms where a signal handler may still use its number.
    file: ManuallyDrop<File>,
    /// The length without the line of what is tried.
    kept: u64,
}

impl Mark {
    fn create(key: &str, text: &str, kept: u64) -> Result<Self, Error> {
        use std::hash::{BuildHasher, Hasher};
        let folder = folder(key)?;
        fs::create_dir_all(&folder)?;
        // Process numbers repeat, in a sandbox even between running copies.
        let id = std::hash::RandomState::new().build_hasher().finish();
        let temporary = folder.join(format!("{id:016x}.tmp"));
        let path = folder.join(format!("{id:016x}.mark"));
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        // It gets its name only once it is locked, so nobody takes it for a dead one.
        let result = (|| {
            if !ONE_COPY {
                file.try_lock().map_err(std::io::Error::from)?;
            }
            file.write_all(text.as_bytes())?;
            fs::rename(&temporary, &path)
        })();
        if let Err(error) = result {
            drop(file);
            let _ = fs::remove_file(temporary);
            return Err(error.into());
        }
        ending::watch(&file, kept);
        Ok(Self {
            path,
            file: ManuallyDrop::new(file),
            kept,
        })
    }

    fn replace(&mut self, text: &str) -> std::io::Result<()> {
        self.file.rewind()?;
        self.file.write_all(text.as_bytes())?;
        self.file.set_len(text.len() as u64)
    }

    /// Takes back what this start tries.
    pub fn cut(&mut self) {
        if let Err(error) = self.file.set_len(self.kept) {
            log::warn!("could not take back the mark of this start: {error}");
        }
    }

    /// Removes the file, because this start says nothing about its quality any more.
    pub fn remove(self) {
        // Empty first: if the file cannot be removed, it still says nothing.
        let _ = self.file.set_len(0);
        if let Err(error) = fs::remove_file(&self.path)
            && error.kind() != ErrorKind::NotFound
        {
            log::warn!("could not remove the mark of this start: {error}");
        }
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        ending::forget();
        if !ONE_COPY {
            let _ = self.file.unlock();
        }
        if !ending::USES_NUMBER {
            // SAFETY: nothing uses the file after this.
            #[allow(unsafe_code)]
            unsafe {
                ManuallyDrop::drop(&mut self.file);
            }
        }
    }
}

/// Writes the mark, creating it the first time. A failure costs only the mark.
pub(super) fn write(mark: &mut Option<Mark>, key: &str, text: &str, kept: u64) {
    let result = match mark {
        Some(mark) => mark.replace(text).map_err(Error::from),
        None => Mark::create(key, text, kept).map(|made| *mark = Some(made)),
    };
    if let Err(error) = result {
        log::warn!("could not mark this start: {error}");
    }
}

pub(super) fn read_drawn(key: &str) -> Option<String> {
    fs::read_to_string(folder(key).ok()?.join("drawn.json")).ok()
}

pub(super) fn write_drawn(key: &str, text: &str) {
    let result = folder(key).and_then(|folder| {
        fs::create_dir_all(&folder)?;
        crate::settings::replace_file(&folder.join("drawn.json"), text.as_bytes())
    });
    if let Err(error) = result {
        log::warn!("could not remember the graphics quality that works: {error}");
    }
}
