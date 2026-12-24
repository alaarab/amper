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
};

const MAGIC: &[u8; 8] = b"AMPDX12S";
const VERSION: u32 = 1;
const HEADER: usize = 8 + 4 + 32 + 32 + 4;
const FILE_LIMIT: usize = 8 * 1024 * 1024;
const DIR_LIMIT: u64 = 128 * 1024 * 1024;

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

    /// Pipelines are built on several threads, and another copy of the game may use the same
    /// directory. Nobody waits for anyone: each shader has a file of its own, written under a
    /// name nobody else uses and then renamed. Shaders written at the same moment do not count
    /// each other, so the directory can end up over its limit by those few.
    fn save(&self, key: &[u8], payload: &[u8]) -> Result<(), Error> {
        if payload.is_empty() || payload.len() > FILE_LIMIT - HEADER {
            return Ok(());
        }
        create_private_dir(&self.dir)?;
        let mut total = (HEADER + payload.len()) as u64;
        for entry in fs::read_dir(&self.dir)? {
            let size = match entry?.metadata() {
                Ok(metadata) => metadata.len(),
                // Renamed or removed since the directory was read.
                Err(error) if error.kind() == ErrorKind::NotFound => 0,
                Err(error) => return Err(error.into()),
            };
            total = total.saturating_add(size);
            if total > DIR_LIMIT {
                return Ok(());
            }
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

    #[test]
    fn disabled_or_invalid_settings_prevent_storage() {
        let mut settings = Settings::default();
        assert!(Policy::from_settings(&settings, "game").is_some());
        settings.disable_pipeline_cache = true;
        assert!(Policy::from_settings(&settings, "game").is_none());
        assert!(Store::new(&Policy::new("")).is_err());
    }
}
