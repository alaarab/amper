#![cfg(all(feature = "heap-scopes", not(target_arch = "wasm32")))]

use amper_client::{
    DataPath,
    app::{Game, PresentCx, SimCx, UiCx},
    core::{heap, heap_scope},
    glam::{Mat4, Vec3},
    headless::{Headless, HeadlessConfig},
    render::{TargetId, TargetView, wgpu::Color},
    ui::Kind,
};
use std::{alloc::System, sync::Arc};

#[global_allocator]
static ALLOCATOR: heap::Scoped<System> = heap::Scoped::new(System);

struct Scene {
    file: Option<DataPath>,
}

impl Game for Scene {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        if let Some(file) = self.file.take() {
            cx.assets.request_file(file);
            cx.render_target(
                TargetId(1),
                [64, 64],
                TargetView {
                    view: Mat4::IDENTITY,
                    projection: Mat4::IDENTITY,
                    eye: Vec3::ZERO,
                    clear: Color::TRANSPARENT,
                    lighting: None,
                },
            );
        }
    }

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        heap_scope!(Game("hud"));
        cx.ui.model().declare("title", Kind::Text);
    }
}

#[test]
fn engine_allocations_from_game_callbacks_leave_game_buckets_unchanged() {
    let file = DataPath::from_bytes("scene.json", Arc::<[u8]>::from(&b"{}"[..]), 0);
    let mut scene = Headless::new(HeadlessConfig::default(), |_| {
        Ok(Scene { file: Some(file) })
    })
    .unwrap();
    let before = heap::snapshot();
    scene.step(1);
    #[cfg(feature = "net")]
    let _link = heap_scope!(Game, {
        let mut server = amper_net::transport::MemServer::for_attached_sessions();
        let (_, client) = server.connect_attached();
        (server, client)
    });
    let after = heap::snapshot();

    let bytes = |snapshot: &heap::Snapshot, name: &str| {
        snapshot
            .scopes
            .iter()
            .find(|row| row.scope == name)
            .map_or(0, |row| row.bytes.live_bytes)
    };
    for name in [
        "assets",
        "render",
        "ui",
        #[cfg(feature = "net")]
        "net",
    ] {
        let growth = bytes(&after, name) - bytes(&before, name);
        assert!(growth > 0, "{name} should grow inside the callbacks");
        println!("{name}: +{growth} live bytes");
    }
    assert_eq!(bytes(&after, "game"), bytes(&before, "game"));
    assert_eq!(bytes(&after, "game/hud"), 0);
    println!(
        "game: {} live bytes, +0 in the frame",
        bytes(&after, "game")
    );
    assert_eq!(
        after
            .scopes
            .iter()
            .map(|row| row.bytes.live_bytes)
            .sum::<usize>(),
        after.total.live_bytes
    );
}
