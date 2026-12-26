#![cfg(all(feature = "dev", not(target_arch = "wasm32")))]

use std::{fs, path::PathBuf};

use amper_assets::{Assets, Model, ModelId, RustBlockEncoder, write_zpak};
use amper_client_core::DataRoot;

mod support;
use support::until;

#[test]
fn watched_file_reloads_behind_the_same_id_after_a_failed_update() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("asset-watch-{}", std::process::id()));
    let _clean = Clean(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    let put = |bytes: &[u8]| {
        let tmp = dir.join("pending");
        fs::write(&tmp, bytes).unwrap();
        fs::rename(tmp, dir.join("model.zpak")).unwrap();
    };
    let pack = |warning: &str| {
        write_zpak(
            &Model {
                warnings: vec![warning.into()],
                ..Model::default()
            },
            1024,
            &RustBlockEncoder,
        )
        .unwrap()
    };
    put(&pack("old"));

    let mut assets = Assets::new(DataRoot::new(&dir));
    assets.watch(&dir).unwrap();
    let id = assets.request("model.zpak").unwrap();
    wait_for(&mut assets, id, |assets| assets.model(id).is_some());
    let revision = assets.revision(id).unwrap();

    put(b"partial output");
    wait_for(&mut assets, id, |assets| assets.error(id).is_some());
    assert_eq!(assets.revision(id), Some(revision));
    assert_eq!(assets.model(id).unwrap().warnings, ["old"]);

    // As long as the whole file, but one byte differs.
    let mut damaged = pack("new");
    *damaged.last_mut().unwrap() ^= 1;
    put(&damaged);
    let damage = |assets: &Assets| {
        assets
            .error(id)
            .filter(|e| e.contains("damaged"))
            .map(String::from)
    };
    wait_for(&mut assets, id, |assets| damage(assets).is_some());
    assert!(damage(&assets).unwrap().contains("model.zpak"));
    assert_eq!(assets.revision(id), Some(revision));
    assert_eq!(assets.model(id).unwrap().warnings, ["old"]);

    put(&pack("new"));
    wait_for(&mut assets, id, |assets| {
        assets.revision(id).is_some_and(|r| r > revision)
    });
    assert_eq!(assets.model(id).unwrap().warnings, ["new"]);
    assert_eq!(assets.error(id), None);
}

#[test]
fn never_requested_reservation_watches_silently_until_loaded() {
    use amper_assets::AssetEvent;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("asset-watch-reserved-{}", std::process::id()));
    let _clean = Clean(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    let put = |name: &str, bytes: &[u8]| {
        let tmp = dir.join(format!(".{name}.pending"));
        fs::write(&tmp, bytes).unwrap();
        fs::rename(tmp, dir.join(name)).unwrap();
    };
    let pack = |warning: &str| {
        write_zpak(
            &Model {
                warnings: vec![warning.into()],
                ..Model::default()
            },
            1024,
            &RustBlockEncoder,
        )
        .unwrap()
    };
    put("reserved.zpak", &pack("initial"));
    put("other.txt", b"initial");

    let mut assets = Assets::new(DataRoot::new(&dir));
    assets.watch(&dir).unwrap();
    let path = assets.root.path("reserved.zpak");
    let id = assets.reserve_path(path, None, false).unwrap();
    let reserved = std::path::absolute(dir.join("reserved.zpak")).unwrap();
    let other = std::path::absolute(dir.join("other.txt")).unwrap();

    // An unrelated watched file still reports its change.
    put("other.txt", b"changed");
    let mut other_changes = 0;
    let mut reserved_changed = false;
    let mut watch = |assets: &mut Assets, changes: usize| {
        until("the unrelated file's change", || {
            assets.poll(|event| {
                if let AssetEvent::FileChanged(path) = event {
                    other_changes += usize::from(path == other);
                    reserved_changed |= path == reserved;
                }
            });
            other_changes >= changes
        });
        (other_changes, reserved_changed)
    };
    let (seen, _) = watch(&mut assets, 1);

    // Editing the reservation alone reports nothing while it was never
    // requested. The watcher reports changes in order, so the later edit to
    // the unrelated file arrives after anything the reservation produced.
    put("reserved.zpak", &pack("silent"));
    put("other.txt", b"changed again");
    let (_, reserved_changed) = watch(&mut assets, seen + 1);
    assert!(!reserved_changed, "reserved model change was reported");
    assert_eq!(assets.revision(id), None);
    assert!(assets.model(id).is_none());

    // Once requested, the same path is watched and reloads behind its id.
    assets.load(id).unwrap();
    wait_for(&mut assets, id, |assets| assets.revision(id).is_some());
    let revision = assets.revision(id).unwrap();
    put("reserved.zpak", &pack("watched"));
    let mut reported = false;
    until("the requested model's change and reload", || {
        assets.poll(|event| {
            if let AssetEvent::FileChanged(path) = event {
                reported |= path == reserved;
            }
        });
        reported
            && assets
                .model(id)
                .is_some_and(|model| model.warnings == ["watched"])
    });
    assert!(assets.revision(id).is_some_and(|r| r > revision));
}

fn wait_for(assets: &mut Assets, id: ModelId, reached: impl Fn(&Assets) -> bool) {
    until(&format!("{id:?}"), || {
        assets.poll(|_| {});
        reached(assets)
    });
}

struct Clean(PathBuf);

impl Drop for Clean {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(debug_assertions)]
#[test]
fn data_subscriptions_require_live_reload_and_only_deliver_selected_paths_once() {
    use amper_assets::AssetEvent;
    let dir = std::env::temp_dir().join(format!("amper-data-{}", std::process::id()));
    let _clean = Clean(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    let tuning = dir.join("speed.txt");
    let other = dir.join("notes.txt");
    let mut assets = Assets::new(DataRoot::new(&dir));
    assert!(assets.watch_data(&tuning).is_err());
    assets.watch_assets(&dir).unwrap();
    assets.watch_data(&tuning).unwrap();
    assets.watch_data(&tuning).unwrap();
    fs::write(&other, "notes").unwrap();
    fs::write(&tuning, "7").unwrap();

    let mut data = Vec::new();
    let mut files = std::collections::BTreeSet::new();
    until("both file changes", || {
        assets.poll(|event| match event {
            AssetEvent::DataChanged(path) => data.push(path),
            AssetEvent::FileChanged(path) => {
                files.insert(path);
            }
            AssetEvent::WatchError(error) => panic!("{error}"),
            _ => {}
        });
        files.contains(&other) && files.contains(&tuning)
    });
    assert_eq!(data, [tuning]);
}
