use amper_client_core::DataPath;

#[cfg(feature = "heap-scopes")]
use amper_client_core::heap;

#[cfg(feature = "heap-scopes")]
#[global_allocator]
static ALLOCATOR: heap::Scoped<std::alloc::System> = heap::Scoped::new(std::alloc::System);

#[test]
fn embedded_scene_load() {
    let bytes = include_bytes!("../../../tests/art/bobbin/export/bobbin.glb");
    let source = DataPath::from_bytes("bobbin.glb", bytes.as_slice(), 42);
    let model = amper_assets::read_model(&source, None).unwrap();
    assert!(!model.meshes.is_empty());
    assert_eq!(source.read().unwrap().as_ref(), bytes);
    assert_eq!(source.reload_id(), 42);
    #[cfg(feature = "heap-scopes")]
    {
        let snapshot = heap::snapshot();
        assert_eq!(snapshot.unscoped().scope, "unscoped");
        let named: usize = snapshot
            .scopes
            .iter()
            .filter(|entry| entry.scope != "other")
            .map(|entry| entry.bytes.live_bytes)
            .sum();
        assert_eq!(
            named + snapshot.unscoped().bytes.live_bytes,
            snapshot.total.live_bytes
        );
        println!("{named} named of {} live bytes", snapshot.total.live_bytes);
        assert!(named * 10 >= snapshot.total.live_bytes * 9);
    }
    std::hint::black_box((source, model));
}
