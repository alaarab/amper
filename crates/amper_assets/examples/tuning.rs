//! Run from crates/amper_assets/examples with cargo run --example tuning --features dev.
#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), amper_client_core::Error> {
    use amper_assets::Tuning;
    use std::num::NonZeroU32;

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Units {
        speed: NonZeroU32,
        damage: u32,
        cast: NonZeroU32,
        cooldown: NonZeroU32,
    }

    impl Units {
        fn validate(&self) -> Result<(), String> {
            if self.cooldown < self.cast {
                return Err("cooldown must be at least cast".into());
            }
            Ok(())
        }
    }

    let units = Tuning::load_with("data/tuning/units.json", Units::validate)?;
    let show = |table: &Tuning<Units>| {
        let u = table.get();
        println!(
            "revision {} speed {} damage {} cooldown {}",
            table.revision(),
            u.speed,
            u.damage,
            u.cooldown
        );
    };
    show(&units);

    #[cfg(all(debug_assertions, feature = "dev"))]
    {
        use amper_assets::{AssetEvent, Assets};
        use amper_client_core::DataRoot;
        let mut units = units;
        let mut assets = Assets::new(DataRoot::new("assets"));
        assets.watch_assets("data/tuning")?;
        units.watch(&mut assets)?;
        println!("watching");
        for _ in 0..3600 {
            let before = units.revision();
            assets.poll(|event| {
                if let AssetEvent::DataChanged(path) = event {
                    let result = std::fs::read(&path)
                        .map_err(amper_client_core::Error::from)
                        .and_then(|bytes| units.reload(&path, &bytes));
                    if let Err(error) = result {
                        eprintln!("{}: {error}", path.display());
                    }
                }
            });
            if units.revision() != before {
                show(&units);
            }
            // wall-clock: pace the example's frame loop.
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn main() {}
