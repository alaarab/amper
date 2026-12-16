#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
#[allow(
    clippy::disallowed_methods,
    reason = "report throughput outside simulation rules"
)]
fn main() -> std::io::Result<()> {
    use amper_save::{Format, Saved, Slots, Snapshot};
    use std::time::Instant;
    #[derive(serde::Serialize, serde::Deserialize, PartialEq)]
    struct Positions(Vec<(u64, f64)>);
    impl Saved for Positions {
        const NAME: &'static str = "positions";
    }
    let data = Positions((0..100_000).map(|i| (i, i as f64 / 3.)).collect());
    let dir = tempfile::tempdir()?;
    let slots = Slots::open(dir.path())?;
    for (slot, format) in [("binary", Format::Binary), ("json", Format::Json)] {
        let start = Instant::now();
        let mut state = Snapshot::new(1, Default::default());
        state.capture(&data)?;
        slots.save(slot, &state, format)?;
        let first = start.elapsed();
        let start = Instant::now();
        slots.save(slot, &state, format)?;
        let overwrite = start.elapsed();
        let start = Instant::now();
        assert!(slots.load(slot)?.restore::<Positions>()? == data);
        let load = start.elapsed();
        let bytes = std::fs::metadata(dir.path().join(format!("slot-{slot}.sav")))?.len();
        println!(
            "{slot} {bytes} bytes, capture and save {first:?}, overwrite {overwrite:?}, load and restore {load:?}"
        );
    }
    Ok(())
}
