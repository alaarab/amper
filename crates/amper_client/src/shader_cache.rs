//! Per-settings-key DX12 bytecode storage. Invalidate on any envelope mismatch.
use crate::{
    Error,
    pipeline_cache::{Policy, create_private_dir, read_path, write_path},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::ErrorKind,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::{Duration, SystemTime},
};

const MAGIC: &[u8; 8] = b"AMPDX12S";
const VERSION: u32 = 1;
const HEADER: usize = 8 + 4 + 32 + 32 + 4;
const FILE_LIMIT: usize = 8 * 1024 * 1024;
const DIR_LIMIT: u64 = 128 * 1024 * 1024;
/// What a full directory is brought down to, so that not every new shader has to make room.
const DIR_ROOM: u64 = DIR_LIMIT / 4 * 3;
/// The age at which a temporary file is one that a crash left behind.
const ABANDONED: Duration = Duration::from_secs(60 * 60);

pub(crate) struct Store {
    dir: PathBuf,
    hits: AtomicUsize,
    misses: AtomicUsize,
}

impl Store {
    fn new(policy: &Policy) -> Result<Self, Error> {
        Ok(Self {
            dir: policy.directory()?.join("shader-cache-dx12"),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
        })
    }

    pub(crate) fn stats(&self) -> (usize, usize) {
        (self.hits.load(Relaxed), self.misses.load(Relaxed))
    }

    fn path(&self, digest: &[u8]) -> PathBuf {
        use std::fmt::Write;
        let mut name = String::with_capacity(64);
        for byte in digest {
            write!(name, "{byte:02x}").expect("writing to a String");
        }
        self.dir.join(name)
    }

    fn load(&self, key: &[u8]) -> Option<Vec<u8>> {
        let digest = Sha256::digest(key);
        let path = self.path(&digest);
        let payload = match read_path(&path, FILE_LIMIT as u64) {
            Ok(Some(bytes)) => {
                if let Some(payload) = decode(&bytes, &digest) {
                    Some(payload.to_vec())
                } else {
                    log::debug!("Rejected DX12 shader cache envelope");
                    let _ = fs::remove_file(path);
                    None
                }
            }
            Ok(None) => None,
            Err(error) => {
                log::debug!("DX12 shader cache read failed: {error}");
                if fs::symlink_metadata(&path)
                    .is_ok_and(|m| m.is_file() && m.len() > FILE_LIMIT as u64)
                {
                    let _ = fs::remove_file(path);
                }
                None
            }
        };
        if payload.is_some() {
            &self.hits
        } else {
            &self.misses
        }
        .fetch_add(1, Relaxed);
        payload
    }

    /// Whether `needed` more bytes fit. In a full directory it first deletes the files of this
    /// store that were written longest ago. Other files count but always stay.
    fn make_room(
        &self,
        needed: u64,
        remove: impl Fn(PathBuf) -> std::io::Result<()>,
    ) -> Result<bool, Error> {
        let mut total = needed;
        let mut own_total = 0_u64;
        let mut own = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                // Renamed or removed since the directory was read.
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            total = total.saturating_add(metadata.len());
            let written = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            // Another thread may still be writing a young temporary file.
            let finished = |name: &str| {
                !name.starts_with('.') || written.elapsed().is_ok_and(|age| age > ABANDONED)
            };
            if metadata.is_file()
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| own_name(name) && finished(name))
            {
                own_total = own_total.saturating_add(metadata.len());
                own.push((written, metadata.len(), entry));
            }
        }
        if total <= DIR_LIMIT {
            return Ok(true);
        }
        // Without room even then, the shaders that are there are worth more than none.
        if total.saturating_sub(own_total) > DIR_LIMIT {
            return Ok(false);
        }
        own.sort_by_key(|&(written, ..)| written);
        for (_, size, entry) in own {
            if total <= DIR_ROOM {
                break;
            }
            match remove(entry.path()) {
                Ok(()) => total = total.saturating_sub(size),
                // Another thread or copy of the game deleted it first.
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    total = total.saturating_sub(size);
                }
                Err(error) => log::debug!("DX12 shader cache file stays: {error}"),
            }
        }
        Ok(total <= DIR_LIMIT)
    }

    /// Pipelines are built on several threads, and another copy of the game may use the same
    /// directory. Nobody waits for anyone: each shader has a file of its own, written under a
    /// name nobody else uses and then renamed. Shaders written at the same moment do not count
    /// each other, so the directory can end up over its limit by those few.
    fn save(&self, key: &[u8], payload: &[u8]) -> Result<(), Error> {
        if payload.is_empty() || payload.len() > FILE_LIMIT - HEADER {
            return Ok(());
        }
        create_private_dir(&self.dir)?;
        if !self.make_room((HEADER + payload.len()) as u64, fs::remove_file)? {
            return Ok(());
        }
        let digest = Sha256::digest(key);
        let mut bytes = Vec::with_capacity(HEADER + payload.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&digest);
        bytes.extend_from_slice(&Sha256::digest(payload));
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(payload);
        write_path(&self.path(&digest), &bytes)
    }
}

/// Whether this store writes files of that name: a digest, or the temporary file of one, which
/// a crash can leave behind (`.<digest>.<process>.<time>.<number>.tmp`).
fn own_name(name: &str) -> bool {
    let digest = |name: &str| {
        name.len() == 64
            && name
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    };
    let number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let temporary = |name: &str| {
        let parts: Vec<_> = name.split('.').collect();
        parts.len() == 4 && digest(parts[0]) && parts[1..].iter().all(|part| number(part))
    };
    digest(name)
        || name
            .strip_prefix('.')
            .and_then(|name| name.strip_suffix(".tmp"))
            .is_some_and(temporary)
}

fn decode<'a>(bytes: &'a [u8], digest: &[u8]) -> Option<&'a [u8]> {
    let bytes = bytes
        .strip_prefix(MAGIC)?
        .strip_prefix(&VERSION.to_le_bytes())?
        .strip_prefix(digest)?;
    let (checksum, bytes) = bytes.split_at_checked(32)?;
    let (len, payload) = bytes.split_at_checked(4)?;
    (!payload.is_empty()
        && len == (payload.len() as u32).to_le_bytes()
        && checksum == &Sha256::digest(payload)[..])
        .then_some(payload)
}

#[cfg(windows)]
impl wgpu_hal::dx12::PersistentShaderCache for Store {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.load(key)
    }

    fn store(&self, key: &[u8], bytecode: &[u8]) {
        if let Err(error) = self.save(key, bytecode) {
            log::debug!("DX12 shader cache write failed: {error}");
        }
    }
}

#[cfg(windows)]
pub(crate) fn install(policy: Option<&Policy>) -> Option<std::sync::Arc<Store>> {
    use std::sync::Arc;
    use wgpu_hal::dx12::{PersistentShaderCache, set_persistent_shader_cache};
    let store = policy
        .and_then(|p| {
            Store::new(p)
                .inspect_err(|e| log::debug!("DX12 shader cache unavailable: {e}"))
                .ok()
        })
        .map(Arc::new);
    set_persistent_shader_cache(store.clone().map(|s| s as Arc<dyn PersistentShaderCache>));
    store
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{pipeline_cache::tests::TempDir, settings::Settings};
    use std::path::Path;

    fn fixture() -> (TempDir, Store) {
        let root = TempDir::new("shader");
        let policy = Policy::with_root("game", root.0.clone());
        let store = Store::new(&policy).unwrap();
        assert_eq!(store.dir, root.0.join("game/shader-cache-dx12"));
        (root, store)
    }

    fn path(store: &Store, key: &[u8]) -> PathBuf {
        store.path(&Sha256::digest(key))
    }

    #[test]
    fn missing_then_round_trip() -> Result<(), Error> {
        let (root, store) = fixture();
        assert_eq!(store.load(b"key"), None);
        store.save(b"key", b"bytecode")?;
        assert!(
            store
                .dir
                .join("2c70e12b7a0646f92279f427c7b38e7334d8e5389cff167a1dc30e73f826b683")
                .is_file()
        );
        let reopened = Store::new(&Policy::with_root("game", root.0.clone()))?;
        assert_eq!(
            reopened.load(b"key").as_deref(),
            Some(b"bytecode".as_slice())
        );
        assert_eq!(reopened.stats(), (1, 0));
        assert_eq!(store.stats(), (0, 1));
        Ok(())
    }

    #[test]
    fn shaders_finished_at_the_same_time_are_all_kept() {
        let (root, store) = fixture();
        // As a second copy of the game has it: its own store on the same directory.
        let other = Store::new(&Policy::with_root("game", root.0.clone())).unwrap();
        assert_eq!(store.dir, other.dir);
        let stores = [&store, &other];
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for thread in 0..8u8 {
                let (store, start) = (stores[usize::from(thread % 2)], &start);
                scope.spawn(move || {
                    start.wait();
                    for shader in 0..8u8 {
                        store.save(&[thread, shader], b"bytecode").unwrap();
                    }
                });
            }
        });
        for thread in 0..8u8 {
            for shader in 0..8u8 {
                assert!(store.load(&[thread, shader]).is_some());
            }
        }
    }

    #[test]
    fn a_store_that_hangs_holds_nothing_up() -> Result<(), Error> {
        let (_root, store) = fixture();
        store.save(b"first", b"bytecode")?;
        // As an older version does while it writes.
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(store.dir.join(".lock"))?;
        lock.lock()?;
        for key in [b"second".as_slice(), b"third"] {
            store.save(key, b"bytecode")?;
            assert!(store.load(key).is_some());
        }
        lock.unlock()?;
        store.save(b"fourth", b"bytecode")?;
        assert!(store.load(b"fourth").is_some());
        Ok(())
    }

    #[test]
    fn rejects_substitution_and_corruption() -> Result<(), Error> {
        let (_root, store) = fixture();
        store.save(b"key", b"bytecode")?;
        let file = path(&store, b"key");
        let forged = path(&store, b"other");
        fs::copy(&file, &forged)?;
        assert_eq!(store.load(b"other"), None);
        assert!(!forged.exists());
        let bytes = fs::read(&file)?;
        for offset in [0, 8, HEADER - 1, HEADER] {
            let mut corrupt = bytes.clone();
            corrupt[offset] ^= 1;
            fs::write(&file, corrupt)?;
            assert_eq!(store.load(b"key"), None);
            assert!(!file.exists());
        }
        Ok(())
    }

    #[test]
    fn limits_include_header_and_existing_files() -> Result<(), Error> {
        let (_root, store) = fixture();
        let payload = vec![1; FILE_LIMIT - HEADER + 1];
        store.save(b"key", &payload)?;
        let file = path(&store, b"key");
        assert!(!file.exists());
        store.save(b"key", &payload[1..])?;
        assert_eq!(fs::metadata(&file)?.len(), FILE_LIMIT as u64);
        fs::File::options()
            .write(true)
            .open(&file)?
            .set_len(FILE_LIMIT as u64 + 1)?;
        assert_eq!(store.load(b"key"), None);
        assert!(!file.exists());
        fs::File::create(store.dir.join("existing"))?.set_len(DIR_LIMIT - HEADER as u64)?;
        store.save(b"key", b"x")?;
        assert!(!file.exists());
        Ok(())
    }

    /// Fills the store to its limit with 16 files, written one second apart.
    fn fill(store: &Store) -> Result<Vec<PathBuf>, Error> {
        create_private_dir(&store.dir)?;
        (0..16_u8)
            .map(|age| {
                let file = path(store, &[age]);
                sized(&file, FILE_LIMIT as u64, u64::from(age) + 1)?;
                Ok(file)
            })
            .collect()
    }

    fn sized(path: &Path, bytes: u64, written: u64) -> Result<(), Error> {
        let file = fs::File::create(path)?;
        file.set_len(bytes)?;
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(written))?;
        Ok(())
    }

    #[test]
    fn a_full_store_deletes_only_its_own_oldest_files() -> Result<(), Error> {
        let (_root, store) = fixture();
        let files = fill(&store)?;
        let digest = files[0].file_name().unwrap().to_str().unwrap();
        // Older than every shader, but not written by this store.
        let foreign = [
            ".lock".to_owned(),
            "notes.txt".to_owned(),
            format!("{digest}.bak"),
            format!(".{digest}.tmp"),
            "A".repeat(64),
        ]
        .map(|name| store.dir.join(name));
        for file in &foreign {
            sized(file, 1, 0)?;
        }
        let folder = store.dir.join("0".repeat(64));
        fs::create_dir(&folder)?;
        let abandoned = store.dir.join(format!(".{digest}.12.34.0.tmp"));
        sized(&abandoned, 1, 0)?;
        let writing = store.dir.join(format!(".{digest}.12.34.1.tmp"));
        fs::write(&writing, b"x")?;

        store.save(b"new", b"bytecode")?;
        assert_eq!(store.load(b"new").as_deref(), Some(&b"bytecode"[..]));
        assert!(!abandoned.exists() && writing.exists());
        assert!(foreign.iter().all(|file| file.exists()) && folder.exists());
        // Four files are a quarter of the limit; the fifth makes up for the small ones.
        let kept: Vec<_> = files.iter().map(|file| file.exists()).collect();
        assert_eq!(kept, [vec![false; 5], vec![true; 11]].concat());
        Ok(())
    }

    #[test]
    fn files_that_vanish_or_cannot_be_deleted_do_not_stop_the_store() -> Result<(), Error> {
        let (_root, store) = fixture();
        let files = fill(&store)?;
        let room = store.make_room(1, |path| {
            if path == files[0] {
                return Err(ErrorKind::PermissionDenied.into());
            }
            fs::remove_file(&path)?;
            if path == files[1] {
                return Err(ErrorKind::NotFound.into());
            }
            Ok(())
        })?;
        assert!(room);
        let kept: Vec<_> = files.iter().map(|file| file.exists()).collect();
        assert_eq!(kept, [vec![true], vec![false; 5], vec![true; 10]].concat());

        // Nothing can be deleted: the shader is not kept, and that is no error.
        for file in &files {
            sized(file, FILE_LIMIT as u64, 1)?;
        }
        assert!(!store.make_room(1, |_| Err(ErrorKind::PermissionDenied.into()))?);
        assert!(files.iter().all(|file| file.exists()));

        // Other files take up the whole limit: deleting shaders would not help.
        sized(&store.dir.join("existing"), DIR_LIMIT, 0)?;
        assert!(!store.make_room(1, fs::remove_file)?);
        assert!(files.iter().all(|file| file.exists()));
        Ok(())
    }

    #[test]
    fn disabled_or_invalid_settings_prevent_storage() {
        let mut settings = Settings::default();
        assert!(Policy::from_settings(&settings, "game").is_some());
        settings.disable_pipeline_cache = true;
        assert!(Policy::from_settings(&settings, "game").is_none());
        assert!(Store::new(&Policy::new("")).is_err());
    }
}
