#[cfg(not(target_arch = "wasm32"))]
mod agent;
#[cfg(not(target_arch = "wasm32"))]
mod bake;
#[cfg(not(target_arch = "wasm32"))]
mod export;
#[cfg(not(target_arch = "wasm32"))]
mod profile;
#[cfg(all(
    feature = "editor",
    not(any(target_arch = "wasm32", target_os = "android"))
))]
mod project_manager;
mod scene;
use amper_tools::netsim::{
    Config, LatencySetup, Preset,
    allocations::{AllocationProbe, CountingAllocator},
    run_demo, run_latency,
};
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
mod anim_graph;
#[cfg(not(target_arch = "wasm32"))]
mod art;
#[cfg(not(target_arch = "wasm32"))]
mod audio_check;
#[cfg(not(target_arch = "wasm32"))]
mod bake_probes;
#[cfg(unix)]
mod capture_cli;
#[cfg(not(target_arch = "wasm32"))]
mod motion;
#[cfg(not(target_arch = "wasm32"))]
mod pack;
#[cfg(not(target_arch = "wasm32"))]
mod pins;
#[cfg(not(target_arch = "wasm32"))]
mod retarget;
#[cfg(not(target_arch = "wasm32"))]
mod third_party;
#[cfg(not(target_arch = "wasm32"))]
mod ui_check;
#[cfg(all(feature = "golden", not(target_arch = "wasm32")))]
mod ui_kit;

#[cfg(all(feature = "golden", not(target_arch = "wasm32")))]
mod render_bringup;

#[cfg(all(feature = "golden", not(target_arch = "wasm32")))]
mod vfx_sheet;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    #[cfg(all(feature = "editor", not(target_arch = "wasm32")))]
    if args.first().is_some_and(|a| a == "plugin") {
        return match amper_plugin::command(&args[1..]) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("amper plugin: {e}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    // `golden` reports a regression as exit 1 and an error as exit 2, so it is handled before the table.
    #[cfg(all(feature = "golden", not(target_arch = "wasm32")))]
    if args.first().map(String::as_str) == Some("golden") {
        return match amper_tools::golden::command(args[1..].iter().map(std::ffi::OsString::from)) {
            Ok(Some(report)) if !report.passed() => std::process::ExitCode::FAILURE,
            Ok(_) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("amper golden: {error}");
                std::process::ExitCode::from(2)
            }
        };
    }
    #[cfg(not(target_arch = "wasm32"))]
    if args.first().is_some_and(|arg| arg == "art") {
        return art::command(&args[1..]);
    }
    match run(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("amper: {error}");
            std::process::ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        #[cfg(not(target_arch = "wasm32"))]
        Some("export") if args.get(1).is_some_and(|s| s == "android") => {
            let status = std::process::Command::new("python3")
                .args(["-I", "-c", include_str!("export_android.py")])
                .args(&args[2..])
                .status()
                .map_err(|e| format!("cannot run python3 for Android export: {e}"))?;
            if !status.success() {
                return Err("Android export failed".into());
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        Some("export") => export::run(&args[1..])?,
        #[cfg(not(target_arch = "wasm32"))]
        Some("bake") => bake::run(&args[1..]).map_err(|e|e.to_string())?,
        #[cfg(all(feature = "editor", not(any(target_arch = "wasm32", target_os = "android"))))]
        Some("hot") => amper_tools::editor::hot(&args[1..]).map_err(|e| e.to_string())?,
        #[cfg(all(feature = "editor", not(any(target_arch = "wasm32", target_os = "android"))))]
        Some("new") => project_manager::create::cli(&args[1..]).map_err(|e|e.to_string())?,
        #[cfg(all(feature = "editor", not(any(target_arch = "wasm32", target_os = "android"))))]
        Some("editor") if args.len()==1 => project_manager::run()?,
        #[cfg(all(feature = "editor", not(any(target_arch = "wasm32", target_os = "android"))))]
        Some("editor") => amper_tools::editor::command(&args[1..]).map_err(|e|e.to_string())?,
        #[cfg(not(feature = "editor"))]
        Some(name @ ("plugin" | "hot" | "new" | "editor")) => {
            return Err(format!("this build has no editor: rebuild with `--features editor` to use `amper {name}`"));
        }
        Some("scene") => scene::run(&args[1..]).map_err(|e|e.to_string())?,
        #[cfg(unix)]
        Some("capture") => capture_cli::run(&args[1..]).map_err(|e| e.to_string())?,
        #[cfg(not(target_arch = "wasm32"))]
        Some("pins") => pins::run(&args[1..]).map_err(|e|e.to_string())?,
        #[cfg(all(feature = "golden", not(target_arch = "wasm32")))]
        Some("vfx-sheet") => vfx_sheet::run(&args[1..]).map_err(|error| error.to_string())?,
        #[cfg(all(feature = "golden", not(target_arch = "wasm32")))]
        Some("render-bringup") => render_bringup::run(&args[1..]).map_err(|error| error.to_string())?,
        Some("netsim") if args.get(1).is_some_and(|arg| arg == "latency") => {
            let mut seconds: u64 = 60;
            let mut seed = 7;
            let mut args = args[2..].iter();
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--seconds" => seconds = number(args.next(), "seconds")?,
                    "--seed" => seed = number(args.next(), "seed")?,
                    _ => return Err(format!("unknown netsim latency argument {arg}")),
                }
            }
            if !(15..=u64::from(amper_net::header::MAX_WIRE_TICK / 60)).contains(&seconds) {
                return Err("latency runs need 15 seconds or more within the supported tick range".into());
            }
            println!("| Link | Setup | Presses | Visible p50 / p95 ms | Authoritative p50 / p95 ms | Remote unit p50 / p95 ms | Holds | Mispredicted |");
            println!("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |");
            for preset in [Preset::M2Gate, Preset::Bad] {
                let config = Config::preset(preset, seed, Duration::from_secs(seconds));
                for (name, setup) in [
                    ("before: render clock, 30 Hz, floor 4", LatencySetup::BEFORE),
                    ("keyed prediction, 30 Hz, floor 4", LatencySetup::KEYED),
                    ("keyed, 60 Hz, interval floor", LatencySetup::KEYED_60HZ_FLOOR),
                ] {
                    let r = run_latency(config, setup);
                    println!(
                        "| {preset:?} | {name} | {} | {:.0} / {:.0} | {:.0} / {:.0} | {:.0} / {:.0} | {} | {} |",
                        r.presses, r.visible_ms.p50, r.visible_ms.p95, r.authoritative_ms.p50,
                        r.authoritative_ms.p95, r.remote_ms.p50, r.remote_ms.p95,
                        r.interpolation_holds, r.mispredicted,
                    );
                }
            }
        }
        Some("netsim") => {
            let mut preset = Preset::M2Gate;
            let mut seconds: u64 = 60;
            let mut seed = 7;
            let mut json = false;
            let mut args = args[1..].iter();
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--preset" => {
                        preset = args.next().and_then(|value| Preset::parse(value)).ok_or("unknown or missing preset")?;
                    }
                    "--seconds" => seconds = number(args.next(), "seconds")?,
                    "--seed" => seed = number(args.next(), "seed")?,
                    "--json" | "--report" => json = true,
                    _ => return Err(format!("unknown netsim argument {arg}")),
                }
            }
            if seconds == 0 || seconds > u64::from(amper_net::header::MAX_WIRE_TICK / 60) {
                return Err("duration exceeds the supported tick range".into());
            }
            let mut config = Config::preset(preset, seed, Duration::from_secs(seconds));
            config.allocations = Some(AllocationProbe::THREAD_LOCAL);
            let report = run_demo(config);
            if json {
                println!("{}", serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?);
                eprintln!("{report}");
            } else {
                println!("{report}");
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        Some("agent") => agent::run(&args[1..]).map_err(|error| format!("agent: {error}"))?,
        #[cfg(not(target_arch = "wasm32"))]
        Some("profile") => profile::run(&args[1..]).map_err(|e|format!("profile: {e}"))?,
        #[cfg(not(target_arch = "wasm32"))]
        Some("ui-check") => ui_check::run(&args[1..])?,
        #[cfg(not(target_arch = "wasm32"))]
        Some("audio-check") => audio_check::run(&args[1..]).map_err(|error| format!("audio-check: {error}"))?,
        #[cfg(not(target_arch = "wasm32"))]
        Some("pack") => {
            pack::run(args[1..].iter().map(std::ffi::OsString::from)).map_err(|error| format!("pack: {error}"))?;
        }
        #[cfg(not(target_arch = "wasm32"))]
        Some("anim-graph") => anim_graph::run(&args[1..]).map_err(|error| format!("anim-graph: {error}"))?,
        #[cfg(not(target_arch = "wasm32"))]
        Some("motion") => motion::run(&args[1..]).map_err(|error| format!("motion: {error}"))?,
        #[cfg(not(target_arch = "wasm32"))]
        Some("retarget") => retarget::run(&args[1..]).map_err(|error| format!("retarget: {error}"))?,
        #[cfg(not(target_arch = "wasm32"))]
        Some("third-party") => third_party::run(&args[1..])?,
        #[cfg(all(feature = "golden", not(target_arch = "wasm32")))]
        Some("golden-render") => ui_kit::run(&args[1..])?,
        Some("fuzz") if args.get(1).is_some_and(|arg| arg == "codec") => {
            let mut seed = 7;
            let mut cases = 1_000_000;
            let mut args = args[2..].iter();
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--seed" => seed = number(args.next(), "seed")?,
                    "--cases" => cases = number(args.next(), "cases")?,
                    _ => return Err(format!("unknown codec fuzz argument {arg}")),
                }
            }
            amper_core::wire::fuzz_codec(seed, cases)?;
            let coverage = amper_net::fuzz::fuzz_codec(seed, cases)?;
            println!(
                "{cases} codec cases passed (seed {seed}), including {} snapshots ({} deferred), {} keyframes, {} inputs and {} event overflows",
                coverage.snapshots, coverage.deferred_snapshots, coverage.keyframes,
                coverage.inputs, coverage.overflows,
            );
        }
        _ => return Err("usage: amper agent [--dir DIR] -- GAME [ARGS...]\n       amper profile GAME [--out FILE] [-- ARGS...]\n       amper editor [PROJECT SCENE]\n       amper export <linux|windows|macos|web> --help\n       amper export android --help\n       amper export ios [--release] [--out DIR] (experimental, see amper export ios --help)\n       amper export server [--help]\n       amper hot GAME_DIR PROJECT SCENE\n       amper new NAME [--template TEMPLATE]\n       amper netsim [--preset lan|good|m2-gate|wifi|bad|ws-fallback] [--seconds N] [--seed N] [--json]\n       amper netsim latency [--seconds N] [--seed N]\n       amper fuzz codec [--cases N] [--seed N]\n       amper ui-check --help\n       amper audio-check --help\n       amper pack --help\n       amper motion --help\n       amper anim-graph --help\n       amper retarget --help\n       amper bake --help\n       amper scene --help\n       amper art --help\n       amper capture --help\n       amper pins --help\n       amper third-party [--check]\n       amper golden <scene-dir> --game <adapter> [--out <dir>] [--backend <name>]".into()),
    }
    Ok(())
}

fn number<T: std::str::FromStr>(arg: Option<&String>, name: &str) -> Result<T, String> {
    arg.and_then(|value| value.parse().ok())
        .ok_or_else(|| format!("invalid or missing {name}"))
}
