//! Filesystem slots with locking and previous-generation recovery.
use super::*;
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    thread::{self, JoinHandle},
};

#[derive(Clone)]
/// Disk-backed save slots with a previous generation for recovery.
pub struct Slots(PathBuf);

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut data)?;
    Ok(data)
}

impl Slots {
    /// Creates missing directories and uses the given directory for slot files.
    ///
    /// # Errors
    /// Propagates directory creation errors.
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self(root))
    }
    fn path(&self, name: &str) -> io::Result<PathBuf> {
        check_slot(name)?;
        Ok(self.0.join(format!("slot-{name}.sav")))
    }
    /// Loads a verified snapshot, trying the backup for missing or invalid data and recording
    /// recovery in [`Snapshot::recovered_from`].
    ///
    /// # Errors
    /// Fails for invalid names, unsupported formats or unrecoverable read or decode errors.
    pub fn load(&self, name: &str) -> io::Result<Snapshot> {
        let path = self.path(name)?;
        match read(&path).and_then(|b| Snapshot::decode(&b)) {
            Err(e) if matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::NotFound) => {
                match read(&path.with_extension("bak")) {
                    Err(b) if b.kind() == ErrorKind::NotFound => Err(e),
                    bytes => {
                        let mut state = Snapshot::decode(&bytes?)?;
                        state.recovered_from = Some(e.kind());
                        Ok(state)
                    }
                }
            }
            result => result,
        }
    }
    /// One failed slot does not hide the rest of the menu.
    pub fn list(&self) -> io::Result<BTreeMap<String, io::Result<Metadata>>> {
        let mut entries = BTreeMap::new();
        for entry in fs::read_dir(&self.0)? {
            let file = entry?.file_name();
            if let Some((name, "sav" | "bak")) = file
                .to_string_lossy()
                .strip_prefix("slot-")
                .and_then(|s| s.rsplit_once('.'))
            {
                entries
                    .entry(name.into())
                    .or_insert_with(|| self.load(name).map(|s| s.metadata));
            }
        }
        Ok(entries)
    }
    fn replace(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.0)?;
        file.write_all(data)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        #[cfg(unix)]
        File::open(&self.0)?.sync_all()?;
        Ok(())
    }
    /// Locks and publishes a snapshot, preserving the previous valid generation.
    ///
    /// # Errors
    /// Fails on invalid names, lock contention, encoding or file errors, or attempts to drop or
    /// downgrade saved components.
    pub fn save(&self, name: &str, state: &Snapshot, format: Format) -> io::Result<()> {
        let path = self.path(name)?;
        let _guard = self.reserve(&path)?;
        self.publish(&path, state, format)
    }
    fn reserve(&self, path: &Path) -> io::Result<File> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.with_extension("lock"))?;
        lock.try_lock()?;
        Ok(lock)
    }
    fn publish(&self, path: &Path, state: &Snapshot, format: Format) -> io::Result<()> {
        let bytes = state.encode(format)?;
        let backup = path.with_extension("bak");
        match read(&backup).and_then(|bytes| Snapshot::decode(&bytes)) {
            Ok(previous) => state.check_replacement(&previous)?,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => (),
            Err(e) => return Err(e),
        }
        match read(path) {
            Ok(old) => match Snapshot::decode(&old) {
                Ok(previous) => {
                    state.check_replacement(&previous)?;
                    self.replace(&backup, &old)?
                }
                Err(e) if e.kind() == ErrorKind::InvalidData => (),
                Err(e) => return Err(e),
            },
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        self.replace(path, &bytes)
    }
    /// Move an immutable world copy into the closure. Keep one job in flight per slot.
    pub fn save_async(
        &self,
        name: String,
        format: Format,
        capture: impl FnOnce() -> io::Result<Snapshot> + Send + 'static,
    ) -> io::Result<JoinHandle<io::Result<()>>> {
        let path = self.path(&name)?;
        let guard = self.reserve(&path)?;
        let slots = self.clone();
        thread::Builder::new()
            .name("amper-save".into())
            .spawn(move || {
                let _guard = guard;
                slots.publish(&path, &capture()?, format)
            })
    }
}
