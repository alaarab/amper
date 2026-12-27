use std::sync::Arc;

use amper_assets::{Assets, FileState, Model, TexturePacking, write_zpak};
use amper_client_core::{DataPath, DataRoot, Error};

fn file(name: &str) -> DataPath {
    DataPath::from_bytes(name, &b"data"[..], 0)
}

#[test]
fn only_declared_assets_before_playable_present() -> Result<(), Error> {
    let mut assets = Assets::new(DataRoot::new("."));
    let first = assets.request_file(file("first"));
    assert!(matches!(assets.file(first), FileState::Ready(_)));
    let pack = assets.stream_pack(&[], &[first]);
    let audio = assets.defer_file(pack, file("music.ogg"), 1)?;
    let far = assets.defer_file(pack, file("far.ktx2"), 4)?;
    let bytes = write_zpak(&Model::default(), 4, &TexturePacking::default())?;
    let lod = assets.defer_model(pack, DataPath::from_bytes("lod1.zpak", bytes, 0), 4)?;
    assets.finish_stream_frame(true);
    assert!(assets.mark_playable(pack));
    assets.finish_stream_frame(false);
    assets.finish_stream_frame(true);
    assert_eq!(assets.requested_revision(lod), None);
    assert!(matches!(assets.file(audio), FileState::Loading));
    assert!(matches!(assets.file(far), FileState::Loading));
    assert!(assets.mark_playable(pack));
    assets.finish_stream_frame(true);
    assert!(matches!(assets.file(far), FileState::Ready(_)));
    assert_eq!(assets.requested_revision(lod), None);
    assets.finish_stream_frame(true);
    assert_eq!(assets.requested_revision(lod), Some(1));
    assert!(matches!(assets.file(audio), FileState::Loading));
    assets.finish_stream_frame(true);
    assert!(matches!(assets.file(audio), FileState::Ready(_)));
    Ok(())
}

#[test]
fn missing_first_model_blocks_only_its_own_pack() -> Result<(), Error> {
    let mut assets = Assets::new(DataRoot::new("."));
    let first = assets.reserve_path(DataPath::new("missing.zpak"), None, true)?;
    let blocked = assets.stream_pack(&[first], &[]);
    let late = assets.defer_file(blocked, file("later"), 255)?;
    let ready = assets.stream_pack(&[], &[]);
    let canceled = assets.defer_file(ready, file("cancel"), 5)?;
    assets.release_file(canceled);
    let next = assets.defer_file(ready, file("next"), 1)?;
    assert!(!assets.mark_playable(blocked));
    assert!(assets.mark_playable(ready));
    assets.finish_stream_frame(true);
    assert!(matches!(assets.file(late), FileState::Loading));
    assert!(matches!(assets.file(canceled), FileState::Released));
    assert!(matches!(assets.file(next), FileState::Ready(_)));
    Ok(())
}

#[test]
fn bounded_work_and_priority_across_packs() -> Result<(), Error> {
    let mut assets = Assets::new(DataRoot::new("."));
    let first = assets.stream_pack(&[], &[]);
    let second = assets.stream_pack(&[], &[]);
    let low = assets.defer_file(first, file("music.ogg"), 1)?;
    let a = assets.defer_model(second, DataPath::from_bytes("a.zpak", &b"bad"[..], 0), 3)?;
    let b = assets.defer_model(first, DataPath::from_bytes("b.zpak", &b"bad"[..], 0), 2)?;
    assert!(assets.mark_playable(first));
    assert!(assets.mark_playable(first));
    assert!(assets.mark_playable(second));
    assets.finish_stream_frame(true);
    assert_eq!(assets.requested_revision(a), Some(1));
    assert_eq!(assets.requested_revision(b), None);
    assets.finish_stream_frame(true);
    assert_eq!(assets.requested_revision(b), Some(1));
    // Worker results cannot publish before polling. Both slots remain active.
    assets.finish_stream_frame(true);
    assert!(matches!(assets.file(low), FileState::Loading));
    assets.unload(a);
    assets.finish_stream_frame(true);
    assert!(matches!(assets.file(low), FileState::Ready(_)));
    assert!(assets.defer_file(first, file("extra"), 1).is_err());
    Ok(())
}

#[test]
fn releasing_a_dormant_file_frees_its_bytes() -> Result<(), Error> {
    let mut assets = Assets::new(DataRoot::new("."));
    let first = assets.reserve_path(DataPath::new("missing.zpak"), None, true)?;
    let blocked = assets.stream_pack(&[first], &[]);
    let open = assets.stream_pack(&[], &[]);
    let mut defer = |pack, name| -> Result<_, Error> {
        let bytes: Arc<[u8]> = Arc::from(&b"data"[..]);
        let weak = Arc::downgrade(&bytes);
        let id = assets.defer_file(pack, DataPath::from_bytes(name, bytes, 0), 1)?;
        Ok((id, weak))
    };
    let (dormant, dormant_bytes) = defer(blocked, "dormant")?;
    let (kept, kept_bytes) = defer(blocked, "kept")?;
    let (started, _) = defer(open, "started")?;
    let (queued, queued_bytes) = defer(open, "queued")?;
    assert!(assets.mark_playable(open));
    assets.finish_stream_frame(true);
    assert!(matches!(assets.file(started), FileState::Ready(_)));

    assets.release_file(dormant);
    assets.release_file(queued);
    assert!(dormant_bytes.upgrade().is_none(), "its pack never opened");
    assert!(queued_bytes.upgrade().is_none(), "its turn had not come");
    assert!(kept_bytes.upgrade().is_some());
    assert!(matches!(assets.file(kept), FileState::Loading));
    Ok(())
}
