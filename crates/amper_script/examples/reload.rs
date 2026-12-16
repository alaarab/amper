//! Real save through first executed tick, excluding host scheduling and rendering.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::disallowed_methods, reason = "file reload benchmark")]
fn main() {
    use amper_edit::{Entity, JsonScene};
    use amper_script::{Effect, Host, Runtime, SAMPLE};
    struct Input;
    impl Host for Input {
        fn input(&self, _: &str) -> i64 {
            1
        }
        fn effect(&mut self, _: &str, _: Effect) {}
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.amp");
    let mut r = Runtime::default();
    r.reload(SAMPLE).unwrap();
    let mut player = Entity::default();
    r.program().attach(&mut player);
    let mut scene = JsonScene::new(
        path.with_extension("json"),
        [("player".into(), player)].into(),
    );
    let mut worst = std::time::Duration::ZERO;
    for i in 1..=100 {
        let source = format!(
            "{SAMPLE}\nfn physics_process(dt) {{ translate(Vec3(0.0, {i}.0 * 0.001, 0.0)); }}"
        );
        let start = std::time::Instant::now();
        std::fs::write(&path, source).unwrap();
        assert!(r.poll(&path).unwrap());
        r.tick(&mut scene, &mut Input).unwrap();
        worst = worst.max(start.elapsed());
    }
    assert!((scene.entities["player"].transform.translation.y - 5.05).abs() < 0.001);
    println!("100 saves through first tick, worst {worst:?}");
    assert!(worst.as_millis() < 100);
}
#[cfg(target_arch = "wasm32")]
fn main() {}
