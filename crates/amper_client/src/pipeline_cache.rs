//! Persistent native pipeline-cache store.
//!
//! Only the validated payload returned by [`load`] is handed to wgpu. The store
//! treats it as opaque bytes: the envelope detects corruption and accidental
//! substitution, while wgpu validates the raw driver data before using it.

use crate::{
    Error,
    render::wgpu::{AdapterInfo, util::pipeline_cache_key},
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Largest cache file, envelope included.
pub const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;

const MAGIC: &[u8; 8] = b"AMPPLC01";
const VERSION: u32 = 1;
const DIGEST_BYTES: usize = 32;

/// Identity fields that an envelope must match.
#[derive(Clone, Debug)]
pub(crate) struct Identity {
    pub adapter: String,
    pub driver: String,
    pub driver_info: String,
}

impl Identity {
    fn new(info: &AdapterInfo) -> Option<Self> {
        Some(Self {
            adapter: pipeline_cache_key(info)?,
            driver: info.driver.clone(),
            driver_info: info.driver_info.clone(),
        })
    }
}

/// Persistence policy for one settings namespace.
#[derive(Clone, Debug)]
pub struct Policy {
    settings_key: String,
    #[cfg(test)]
    root: Option<PathBuf>,
}

impl Policy {
    /// Scope cache files to the game’s settings key, validated when resolving a path.
    pub fn new(settings_key: &str) -> Self {
        Self {
            settings_key: settings_key.into(),
            #[cfg(test)]
            root: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_root(settings_key: &str, root: PathBuf) -> Self {
        Self {
            settings_key: settings_key.into(),
            root: Some(root),
        }
    }

    /// Resolve the cache file for this game and graphics adapter.
    ///
    /// # Errors
    ///
    /// Reports unavailable adapter identity, invalid settings keys or directory lookup failures.
    pub fn path(&self, info: &AdapterInfo) -> Result<PathBuf, Error> {
        let identity = Identity::new(info).ok_or("adapter has no pipeline cache key")?;
        self.path_for(&identity)
    }

    pub(crate) fn from_settings(settings: &crate::settings::Settings, key: &str) -> Option<Self> {
        (!settings.disable_pipeline_cache).then(|| Self::new(key))
    }

    pub(crate) fn directory(&self) -> Result<PathBuf, Error> {
        let key = crate::settings::valid_key(&self.settings_key)?;
        #[cfg(test)]
        let data = match &self.root {
            Some(root) => root.clone(),
            None => cache_root()?,
        };
        #[cfg(not(test))]
        let data = cache_root()?;
        Ok(data.join(key))
    }

    fn path_for(&self, identity: &Identity) -> Result<PathBuf, Error> {
        Ok(self
            .directory()?
            .join("pipeline-cache")
            .join(format!("{}.bin", identity.adapter)))
    }

    /// Read the validated adapter payload, yielding `None` for a missing file.
    ///
    /// # Errors
    ///
    /// Reports key, path, read or cache envelope validation failures.
    pub fn load(&self, info: &AdapterInfo) -> Result<Option<Vec<u8>>, Error> {
        let identity = Identity::new(info).ok_or("adapter has no pipeline cache key")?;
        let path = self.path_for(&identity)?;
        load_from(&path, &self.settings_key, &identity)
    }

    /// Persist a nonempty adapter payload with its validation envelope.
    ///
    /// # Errors
    ///
    /// Rejects empty payloads and files larger than 64 MiB including the validation envelope.
    /// Also reports identity, path or storage failures.
    pub fn save(&self, info: &AdapterInfo, payload: &[u8]) -> Result<(), Error> {
        if payload.is_empty() {
            return Err("refusing an empty pipeline cache payload".into());
        }
        let identity = Identity::new(info).ok_or("adapter has no pipeline cache key")?;
        let path = self.path_for(&identity)?;
        save_to(&path, &self.settings_key, &identity, payload)
    }
}

fn cache_root() -> Result<PathBuf, Error> {
    crate::settings::data_local_dir().ok_or_else(|| "no platform local data directory".into())
}

fn load_from(
    path: &Path,
    settings_key: &str,
    identity: &Identity,
) -> Result<Option<Vec<u8>>, Error> {
    let Some(bytes) = read_path(path, MAX_CACHE_BYTES)? else {
        return Ok(None);
    };
    decode(&bytes, settings_key, identity)
        .map(Some)
        .ok_or_else(|| "pipeline cache envelope was rejected".into())
}

fn save_to(
    path: &Path,
    settings_key: &str,
    identity: &Identity,
    payload: &[u8],
) -> Result<(), Error> {
    let bytes = encode(settings_key, identity, payload).ok_or("pipeline cache exceeds 64 MiB")?;
    write_path(path, &bytes)
}

pub(crate) fn read_path(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, Error> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.file_type().is_file() {
        return Err("pipeline cache is not a regular file".into());
    }
    let file = File::open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() {
        return Err("pipeline cache is not a regular file".into());
    }
    if opened.len() > limit {
        return Err("pipeline cache file is oversized".into());
    }
    let mut bytes = Vec::with_capacity(opened.len().min(limit) as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("pipeline cache file is oversized".into());
    }
    Ok(Some(bytes))
}

pub(crate) fn write_path(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    write_path_with(path, bytes, |from, to| fs::rename(from, to))
}

fn write_path_with<R>(path: &Path, bytes: &[u8], replace: R) -> Result<(), Error>
where
    R: FnOnce(&Path, &Path) -> std::io::Result<()>,
{
    let dir = path.parent().ok_or("pipeline cache path has no parent")?;
    create_private_dir(dir)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let (tmp, mut file) = {
        let mut opened = None;
        for _ in 0..8 {
            let candidate = temp_path(path);
            match options.open(&candidate) {
                Ok(file) => {
                    opened = Some((candidate, file));
                    break;
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        opened.ok_or("could not create a unique pipeline cache temp file")?
    };
    let result = (|| -> Result<(), Error> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub(crate) fn create_private_dir(dir: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(dir)?;
    Ok(())
}

fn temp_path(path: &Path) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("pipeline-cache");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    path.with_file_name(format!(
        ".{name}.{}.{}.{}.tmp",
        std::process::id(),
        nanos,
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn encode(settings_key: &str, identity: &Identity, payload: &[u8]) -> Option<Vec<u8>> {
    let total = encoded_len(settings_key, identity, payload.len())?;
    if total as u64 > MAX_CACHE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(total);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&VERSION.to_le_bytes());
    put_str(&mut bytes, settings_key)?;
    put_str(&mut bytes, &identity.adapter)?;
    put_str(&mut bytes, &identity.driver)?;
    put_str(&mut bytes, &identity.driver_info)?;
    let payload_len = u64::try_from(payload.len()).ok()?;
    bytes.extend_from_slice(&payload_len.to_le_bytes());
    bytes.extend_from_slice(payload);
    let digest = Sha256::digest(&bytes);
    bytes.extend_from_slice(&digest);
    Some(bytes)
}

fn encoded_len(settings_key: &str, identity: &Identity, payload_len: usize) -> Option<usize> {
    let mut total = MAGIC.len().checked_add(size_of::<u32>())?;
    for value in [
        settings_key,
        identity.adapter.as_str(),
        identity.driver.as_str(),
        identity.driver_info.as_str(),
    ] {
        u32::try_from(value.len()).ok()?;
        total = total
            .checked_add(size_of::<u32>())?
            .checked_add(value.len())?;
    }
    total
        .checked_add(size_of::<u64>())?
        .checked_add(payload_len)?
        .checked_add(DIGEST_BYTES)
}

fn put_str(bytes: &mut Vec<u8>, value: &str) -> Option<()> {
    let length = u32::try_from(value.len()).ok()?;
    bytes.extend_from_slice(&length.to_le_bytes());
    bytes.extend_from_slice(value.as_bytes());
    Some(())
}

fn decode(bytes: &[u8], settings_key: &str, identity: &Identity) -> Option<Vec<u8>> {
    if bytes.len() as u64 > MAX_CACHE_BYTES || bytes.len() < MAGIC.len() + DIGEST_BYTES {
        return None;
    }
    let (body, digest) = bytes.split_at(bytes.len() - DIGEST_BYTES);
    if Sha256::digest(body).as_slice() != digest {
        return None;
    }
    let mut cursor = Cursor::new(body);
    if cursor.take(MAGIC.len())? != MAGIC {
        return None;
    }
    if cursor.u32()? != VERSION {
        return None;
    }
    if cursor.string()? != settings_key {
        return None;
    }
    if cursor.string()? != identity.adapter {
        return None;
    }
    if cursor.string()? != identity.driver {
        return None;
    }
    if cursor.string()? != identity.driver_info {
        return None;
    }
    let payload_len = usize::try_from(cursor.u64()?).ok()?;
    if cursor.remaining() != payload_len {
        return None;
    }
    Some(cursor.take(payload_len)?.to_vec())
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.offset
    }

    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(count)?;
        let slice = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(slice)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<String> {
        let length = usize::try_from(self.u32()?).ok()?;
        String::from_utf8(self.take(length)?.to_vec()).ok()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    fn info(driver: &str) -> Identity {
        Identity {
            adapter: "vulkan-10de-1234".into(),
            driver: driver.into(),
            driver_info: "driver 1".into(),
        }
    }

    pub(crate) struct TempDir(pub(crate) PathBuf);

    impl TempDir {
        pub(crate) fn new(name: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "amper-pipeline-cache-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("test directory");
            Self(path)
        }

        fn path(&self) -> PathBuf {
            self.0.join("cache.bin")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn round_trip_keeps_the_payload() {
        let dir = TempDir::new("round-trip");
        let adapter = info("driver 1");
        save_to(&dir.path(), "game", &adapter, b"payload").expect("save");
        assert_eq!(
            load_from(&dir.path(), "game", &adapter).expect("load"),
            Some(b"payload".to_vec())
        );
    }

    #[test]
    fn payload_corruption_and_truncation_are_rejected() {
        let dir = TempDir::new("corrupt");
        let adapter = info("driver 1");
        save_to(&dir.path(), "game", &adapter, b"payload").expect("save");
        let mut bytes = fs::read(dir.path()).expect("read");

        let payload = bytes.len() - DIGEST_BYTES - 1;
        bytes[payload] ^= 0xff;
        fs::write(dir.path(), &bytes).expect("write");
        assert!(load_from(&dir.path(), "game", &adapter).is_err());

        save_to(&dir.path(), "game", &adapter, b"payload").expect("save");
        let mut bytes = fs::read(dir.path()).expect("read");
        bytes.pop();
        fs::write(dir.path(), &bytes).expect("write");
        assert!(load_from(&dir.path(), "game", &adapter).is_err());
    }

    #[test]
    fn foreign_game_adapter_and_driver_are_rejected() {
        let dir = TempDir::new("foreign");
        let adapter = info("driver 1");
        save_to(&dir.path(), "game", &adapter, b"payload").expect("save");

        assert!(load_from(&dir.path(), "other-game", &adapter).is_err());

        let mut other = adapter.clone();
        other.adapter = "vulkan-10de-9999".into();
        assert!(load_from(&dir.path(), "game", &other).is_err());

        let mut other = adapter;
        other.driver = "driver 2".into();
        assert!(load_from(&dir.path(), "game", &other).is_err());
    }

    #[test]
    fn cap_is_enforced_before_replacing_the_previous_file() {
        let dir = TempDir::new("cap");
        let adapter = info("driver 1");
        save_to(&dir.path(), "game", &adapter, b"previous").expect("save");
        assert_eq!(
            load_from(&dir.path(), "game", &adapter).expect("load"),
            Some(b"previous".to_vec())
        );

        assert!(encode("game", &adapter, &vec![0; MAX_CACHE_BYTES as usize]).is_none());
        assert!(
            save_to(
                &dir.path(),
                "game",
                &adapter,
                &vec![0; MAX_CACHE_BYTES as usize]
            )
            .is_err()
        );
        assert_eq!(
            load_from(&dir.path(), "game", &adapter).expect("load"),
            Some(b"previous".to_vec())
        );
    }

    #[test]
    fn a_failed_replacement_keeps_the_previous_file_and_removes_its_temp() {
        use std::io::Error;
        let dir = TempDir::new("failed-replace");
        let adapter = info("driver 1");
        let path = dir.path();
        save_to(&path, "game", &adapter, b"previous").expect("save");
        let previous = fs::read(&path).expect("previous bytes");

        let bytes = encode("game", &adapter, b"replacement").expect("envelope");
        let error = write_path_with(&path, &bytes, |_, _| Err(Error::other("injected rename")));
        assert!(error.is_err());
        assert_eq!(fs::read(&path).expect("cache bytes"), previous);
        let temps: Vec<_> = fs::read_dir(&dir.0)
            .expect("directory")
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(".cache.bin."))
            })
            .collect();
        assert!(temps.is_empty(), "temporary files left: {temps:?}");
        assert_eq!(
            load_from(&path, "game", &adapter).expect("load"),
            Some(b"previous".to_vec())
        );
    }

    #[cfg(unix)]
    #[test]
    fn cache_directories_are_created_with_mode_0700() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("directory-mode");
        let adapter = info("driver 1");
        let path = dir.0.join("game/pipeline-cache/cache.bin");
        save_to(&path, "game", &adapter, b"payload").expect("save");
        for directory in [dir.0.join("game"), dir.0.join("game/pipeline-cache")] {
            let mode = fs::metadata(&directory)
                .expect("directory")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "{}", directory.display());
        }
    }

    #[test]
    fn concurrent_writers_leave_one_complete_snapshot() {
        let dir = TempDir::new("concurrent");
        let adapter = info("driver 1");
        let path = Arc::new(dir.path());
        let barrier = Arc::new(Barrier::new(2));
        let mut threads = Vec::new();
        for index in 0..2 {
            let path = Arc::clone(&path);
            let barrier = Arc::clone(&barrier);
            let adapter = adapter.clone();
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..8 {
                    let payload = vec![index as u8 + 1; 1024 + index];
                    save_to(&path, "game", &adapter, &payload).expect("save");
                }
            }));
        }
        for thread in threads {
            thread.join().expect("writer");
        }
        let loaded = load_from(&path, "game", &adapter)
            .expect("load")
            .expect("snapshot");
        assert!(loaded == vec![1; 1024] || loaded == vec![2; 1025]);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_rejected_and_replacement_does_not_follow_them() {
        let dir = TempDir::new("symlink");
        let adapter = info("driver 1");
        let outside = dir.0.join("outside.bin");
        fs::write(&outside, b"outside").expect("outside file");
        std::os::unix::fs::symlink(&outside, dir.path()).expect("symlink");
        assert!(load_from(&dir.path(), "game", &adapter).is_err());

        save_to(&dir.path(), "game", &adapter, b"payload").expect("save");
        assert_eq!(fs::read(&outside).expect("outside"), b"outside");
        assert_eq!(
            load_from(&dir.path(), "game", &adapter).expect("load"),
            Some(b"payload".to_vec())
        );
    }

    #[cfg(unix)]
    #[test]
    fn fifo_at_cache_path_is_a_cold_start_without_blocking() {
        use std::process::Command;
        let dir = TempDir::new("fifo");
        let adapter = info("driver 1");
        let path = dir.path();
        assert!(
            Command::new("mkfifo")
                .arg(&path)
                .status()
                .expect("mkfifo")
                .success()
        );
        assert!(load_from(&path, "game", &adapter).is_err());
    }
}
