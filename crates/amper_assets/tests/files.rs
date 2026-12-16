#![cfg(not(target_arch = "wasm32"))]

use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

mod support;

use amper_assets::{Assets, FileId, FileState};
use amper_client_core::DataPath;

#[test]
fn reads_disk_bytes_at_poll_and_discards_a_released_request() {
    let dir = TempDir::new("read");
    let path = dir.0.join("clip.ogg");
    fs::write(&path, b"clip bytes").unwrap();

    let mut assets = Assets::default();
    let released = assets.request_file(DataPath::new(&path));
    let id = assets.request_file(DataPath::new(&path));
    assert_ne!(released, id);
    assert!(matches!(assets.file(id), FileState::Loading));
    assets.release_file(released);

    match wait_for_file(&mut assets, id) {
        FileState::Ready(bytes) => assert_eq!(bytes.as_ref(), b"clip bytes"),
        state => panic!("expected file bytes, got {state:?}"),
    }
    assert!(matches!(assets.file(released), FileState::Released));
}

#[test]
fn missing_file_reports_its_path() {
    let dir = TempDir::new("missing");
    let path = dir.0.join("absent.ogg");
    let mut assets = Assets::default();
    let id = assets.request_file(DataPath::new(&path));

    match wait_for_file(&mut assets, id) {
        FileState::Failed(error) => assert!(error.contains(&path.display().to_string()), "{error}"),
        state => panic!("expected a missing-file error, got {state:?}"),
    }
}

#[test]
fn embedded_bytes_stay_released_after_polling() {
    let mut assets = Assets::default();
    let id = assets.request_file(DataPath::from_bytes(
        "embedded.ogg",
        b"embedded".as_slice(),
        0,
    ));
    assert!(matches!(assets.file(id), FileState::Ready(bytes) if bytes.as_ref() == b"embedded"));
    assets.poll(|_| {});
    assert!(matches!(assets.file(id), FileState::Ready(bytes) if bytes.as_ref() == b"embedded"));
    assets.release_file(id);
    assert!(matches!(assets.file(id), FileState::Released));
    assets.poll(|_| {});
    assert!(matches!(assets.file(id), FileState::Released));
}

#[test]
fn another_assets_rejects_a_file_id_even_with_its_own_request() {
    let path = DataPath::from_bytes("embedded.ogg", b"embedded".as_slice(), 0);
    let mut owner = Assets::default();
    let mut other = Assets::default();
    let foreign = owner.request_file(path.clone());
    let local = other.request_file(path);
    other.release_file(foreign);
    other.poll(|_| {});

    assert!(matches!(other.file(foreign), FileState::Failed(_)));
    assert!(matches!(other.file(local), FileState::Ready(_)));
}

fn wait_for_file(assets: &mut Assets, id: FileId) -> FileState<'_> {
    support::until(&format!("{id:?}"), || {
        assets.poll(|_| {});
        !matches!(assets.file(id), FileState::Loading)
    });
    assets.file(id)
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(test: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "amper-files-{test}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create temp dir {}: {error}", path.display()),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
