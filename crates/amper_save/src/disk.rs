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

/// Bytes at the start of a save that hold its whole checksum in either [`Format`].
const HEAD: u64 = 512;

/// In the form a [`Card`] ends with, lowercase hex.
fn checksum(card: &[u8]) -> Vec<u8> {
    let sum: [u8; 32] = Sha256::digest(card).into();
    sum.iter()
        .flat_map(|b| format!("{b:02x}").into_bytes())
        .collect()
}

/// The menu copy of a save's metadata, and what tells whether it still belongs to the save.
#[derive(Serialize, Deserialize)]
struct Card<M> {
    /// Snapshot format, so that an unreadable save is not offered.
    format: u32,
    bytes: u64,
    head: [u8; 32],
    metadata: M,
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
        let load = |name: String| {
            let metadata = self.load(&name).map(|state| state.metadata);
            (name, metadata)
        };
        Ok(self.names()?.into_iter().map(load).collect())
    }
    /// Like [`Self::list`], but reads only a small file per slot that [`Self::save`] writes next
    /// to it. A slot without one, saved by an older version or by another program, is loaded in
    /// full. Damage behind the start of a save shows up only in [`Self::load`], which then falls
    /// back to the previous generation.
    ///
    /// # Errors
    /// Fails if the directory cannot be read. A slot's own failure is in its entry.
    pub fn menu(&self) -> io::Result<BTreeMap<String, io::Result<Metadata>>> {
        let mut entries = BTreeMap::new();
        for name in self.names()? {
            let metadata = self
                .path(&name)
                .and_then(|path| Self::card(&path))
                .or_else(|_| self.load(&name).map(|state| state.metadata));
            entries.insert(name, metadata);
        }
        Ok(entries)
    }
    fn names(&self) -> io::Result<std::collections::BTreeSet<String>> {
        let mut names = std::collections::BTreeSet::new();
        for entry in fs::read_dir(&self.0)? {
            let file = entry?.file_name();
            if let Some((name, "sav" | "bak")) = file
                .to_string_lossy()
                .strip_prefix("slot-")
                .and_then(|s| s.rsplit_once('.'))
            {
                names.insert(name.into());
            }
        }
        Ok(names)
    }
    fn card(path: &Path) -> io::Result<Metadata> {
        let text = read(&path.with_extension("card"))?;
        // The second line has the first one's checksum. Versions up to 0.3.29 wrote one line.
        let mut lines = text.splitn(2, |byte| *byte == b'\n');
        let line = lines.next().unwrap_or_default();
        if lines.next().is_some_and(|sum| sum != checksum(line)) {
            return Err(invalid("the menu copy is damaged"));
        }
        let card: Card<Metadata> = serde_json::from_slice(line)?;
        let file = File::open(path)?;
        let bytes = file.metadata()?.len();
        let mut head = Vec::new();
        file.take(HEAD).read_to_end(&mut head)?;
        if card.format != 1 || card.bytes != bytes || card.head[..] != Sha256::digest(&head)[..] {
            return Err(invalid("the menu copy belongs to another save"));
        }
        Ok(card.metadata)
    }
    /// The save is already safe on disk, so a failure here only makes the menu slower.
    fn write_card(&self, path: &Path, state: &Snapshot, data: &[u8]) -> io::Result<()> {
        let head = &data[..data.len().min(HEAD as usize)];
        let card = serde_json::to_vec(&Card {
            format: state.format,
            bytes: data.len() as u64,
            head: Sha256::digest(head).into(),
            metadata: &state.metadata,
        })?;
        let mut file = tempfile::NamedTempFile::new_in(&self.0)?;
        file.write_all(&card)?;
        file.write_all(b"\n")?;
        file.write_all(&checksum(&card))?;
        file.persist(path.with_extension("card"))?;
        Ok(())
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
        self.replace(path, &bytes)?;
        let _ = self.write_card(path, state, &bytes);
        Ok(())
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
