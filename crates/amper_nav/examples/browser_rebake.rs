//! Build for wasm32-unknown-unknown, then run node browser_rebake.mjs <wasm path>.
use amper_nav::{Area, Geometry, NavigationRegion, Settings};

fn main() {
    let mut map = NavigationRegion::new(Settings::default());
    map.queue_rebake([0, 0], vec![]);
    map.queue_regions(
        [0, 0],
        vec![(
            7,
            Geometry::Collider {
                min: [0, -1, 0],
                max: [1, 0, 1],
                top: Some(Area::default()),
            },
        )],
    );
    map.queue_rebake([1, 0], vec![]);
    map.unload([1, 0]);
    assert_eq!(map.poll_rebakes(0), 0);
    assert_eq!(map.pending_tiles(), 1);
    #[cfg(target_arch = "wasm32")]
    {
        assert_eq!(map.poll_rebakes(1), 1);
        assert_eq!(map.owner([0; 3]), Some(7));
        assert_eq!(map.pending_tiles(), 0);
    }
}
