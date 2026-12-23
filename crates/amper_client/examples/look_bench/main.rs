//! A fixed shot. Every pose and particle is a function of the requested tick.
#![allow(clippy::disallowed_methods)] // Presentation trigonometry.
#[cfg(not(target_arch = "wasm32"))]
mod capture;
mod scene;

use amper_client::{
    Error,
    app::{self, AppConfig},
};
use scene::Fight;

const HZ: u32 = 60;
const END: u32 = 10 * HZ;

// Add one name here, then query features.on(name) in setup or presentation.
const FEATURES: &[&str] = &[
    "soft-fade",
    "contact",
    "short-ao",
    "crevices",
    "lights",
    "lights-16",
    "lights-100",
    "shields",
    "hits",
    "pin",
    "shoulder",
    "selective",
    "overlap",
    "no-bloom",
];
#[derive(Clone, Copy, Default)]
struct Features([bool; FEATURES.len()]);
impl Features {
    fn on(self, name: &str) -> bool {
        self.0[FEATURES
            .iter()
            .position(|&key| key == name)
            .expect("registered feature")]
    }
    fn set(&mut self, name: &str, on: bool) -> Result<(), Error> {
        let index = FEATURES
            .iter()
            .position(|&key| key == name)
            .ok_or_else(|| format!("Unknown feature {name}, choose from {FEATURES:?}"))?;
        self.0[index] = on;
        Ok(())
    }
}
fn config() -> AppConfig {
    AppConfig {
        clock: Some(amper_client::clock::Clock::fixed(1. / 60.)),
        title: "Look bench",
        settings_key: "look-bench",
        ..Default::default()
    }
}
fn main() -> Result<(), Error> {
    let mut features = Features::default();
    let mut args = std::env::args().skip(1).peekable();
    #[cfg(not(target_arch = "wasm32"))]
    let mut run = capture::Run::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--on" | "--off" => {
                features.set(&args.next().ok_or("Expected feature name")?, arg == "--on")?
            }
            "--help" => {
                println!(
                    "look_bench [--on NAME | --off NAME] [--frames [SECONDS,...]] [--timing [--interleave off,16,highlights,contact,combined]] [--720p | --native] [--out DIR]\nFeatures {FEATURES:?}"
                );
                return Ok(());
            }
            #[cfg(not(target_arch = "wasm32"))]
            "--frames" => {
                run.frames = Some(capture::ticks(args.next_if(|s| !s.starts_with("--")))?)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "--timing" => run.timing = true,
            #[cfg(not(target_arch = "wasm32"))]
            "--interleave" => {
                run.interleave = Some(args.next().ok_or("Expected configuration list")?)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "--native" => run.native = true,
            #[cfg(not(target_arch = "wasm32"))]
            "--720p" => run.native = false,
            #[cfg(not(target_arch = "wasm32"))]
            "--out" => run.dir = Some(args.next().ok_or("Expected output directory")?.into()),
            _ => return Err(format!("Unknown argument {arg}, see --help").into()),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if run.frames.is_some() || run.timing || run.interleave.is_some() {
        return run.render(features);
    }
    app::run(config(), move |cx| Fight::new(cx, features, false));
    Ok(())
}
