use super::*;
use amper_client::headless::{Gpu, Headless, HeadlessConfig};
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct Run {
    pub frames: Option<Vec<u32>>,
    pub timing: bool,
    pub interleave: Option<String>,
    pub native: bool,
    pub dir: Option<PathBuf>,
}

pub(super) fn ticks(seconds: Option<String>) -> Result<Vec<u32>, Error> {
    let Some(seconds) = seconds else {
        return Ok([2, 6, 9]
            .map(|s| s * HZ)
            .into_iter()
            .flat_map(|t| [t - 1, t, t + HZ / 2])
            .collect());
    };
    let mut ticks = Vec::new();
    for s in seconds.split(',') {
        let t = s.parse::<f64>()? * f64::from(HZ);
        if !(0.0..f64::from(END)).contains(&t) {
            return Err("Expected seconds in [0,10)".into());
        }
        ticks.push((t.round() as u32).min(END - 1));
    }
    ticks.sort_unstable();
    ticks.dedup();
    Ok(ticks)
}

fn client(
    features: Features,
    gpu: Gpu,
    size: [u32; 2],
    timing: bool,
) -> Result<Headless<Fight>, Error> {
    Headless::new(
        HeadlessConfig {
            app: config(),
            gpu,
            size,
            step_seconds: 1. / f64::from(HZ),
            ..Default::default()
        },
        move |cx| Fight::new(cx, features, timing),
    )
}

impl Run {
    pub fn render(self, features: Features) -> Result<(), Error> {
        let size = if self.native {
            [1920, 1080]
        } else {
            [1280, 720]
        };
        if let Some(list) = self.interleave {
            if !self.timing || self.frames.is_some() {
                return Err("--interleave requires --timing and excludes --frames".into());
            }
            return interleave(features, &list, size);
        }
        let mut bench = client(features, Gpu::Any, size, self.timing)?;
        eprintln!("{:?} {size:?}", bench.adapter_info());
        let dir = self.dir.unwrap_or_else(|| ".scratch/proof".into());
        if self.frames.is_some() {
            std::fs::create_dir_all(&dir)?;
        }
        let frames = self.frames.unwrap_or_default();
        let mut samples = Vec::new();
        for tick in 0..END {
            let save = frames.contains(&tick);
            // Rebuild the admission and fade history before sparse captures.
            let warm = ["lights", "lights-16", "lights-100"]
                .iter()
                .any(|name| features.on(name))
                && frames.iter().any(|&t| tick < t && t - tick <= 10);
            if !save && !self.timing && !warm {
                continue;
            }
            bench.game().tick = tick;
            bench.try_step()?;
            if self.timing {
                let ms = gpu_ms(&bench)?;
                println!("tick={tick} gpu_ms={ms:.4}");
                samples.push((ms, tick));
            }
            if save {
                let path = dir.join(format!("{}p-{tick:03}.png", size[1]));
                bench.try_screenshot()?.save_png(&path)?;
                eprintln!("{}", path.display());
            }
        }
        if !samples.is_empty() {
            samples.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mean = samples.iter().map(|s| s.0).sum::<f64>() / samples.len() as f64;
            let p95 = samples[(samples.len() * 95).div_ceil(100) - 1].0;
            let (worst, tick) = samples[samples.len() - 1];
            println!("GPU ms mean={mean:.4} p95={p95:.4} worst={worst:.4} tick={tick}");
        }
        Ok(())
    }
}

#[test]
fn contacts() -> Result<(), Error> {
    assert_eq!(ticks(None)?, [119, 120, 150, 359, 360, 390, 539, 540, 570]);
    assert_eq!(ticks(Some("6.5,6,6".into()))?, [360, 390]);
    assert!(ticks(Some("NaN".into())).is_err());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires Lavapipe"]
fn repeat_clip() -> Result<(), Error> {
    let mut features = Features::default();
    features.set("contact", true)?;
    features.set("short-ao", true)?;
    check_repeat(features)
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires Lavapipe"]
fn repeat_effect_lights() -> Result<(), Error> {
    let mut features = Features::default();
    features.set("lights-16", true)?;
    check_repeat(features)
}

#[cfg(all(test, target_os = "linux"))]
fn check_repeat(features: Features) -> Result<(), Error> {
    use sha2::{Digest, Sha256};
    let record = || -> Result<Vec<_>, Error> {
        let mut bench = client(features, Gpu::Lavapipe, [320, 180], false)?;
        let mut digests = Vec::new();
        for tick in ticks(None)? {
            if features.on("lights-16") {
                for warm in tick - 10..tick {
                    bench.game().tick = warm;
                    bench.try_step()?;
                }
            }
            bench.game().tick = tick;
            bench.try_step()?;
            if features.on("lights-16") {
                assert_eq!(bench.frame_stats().local_lights() > 0, tick % HZ != HZ - 1);
            }
            // Clip recorder hashes top-to-bottom RGBA8 before encoding.
            digests.push(Sha256::digest(bench.try_screenshot()?.rgba));
        }
        Ok(digests)
    };
    let a = record()?;
    assert!(a.windows(2).all(|w| w[0] != w[1]));
    assert_eq!(a, record()?);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires Lavapipe"]
fn open_ground() -> Result<(), Error> {
    let shot = |enabled| -> Result<_, Error> {
        let mut features = Features::default();
        features.set("contact", enabled)?;
        features.set("short-ao", enabled)?;
        let mut bench = client(features, Gpu::Lavapipe, [320, 180], false)?;
        bench.game().flat = true;
        bench.try_step()?;
        Ok(bench.try_screenshot()?.rgba)
    };
    assert!(shot(false)? == shot(true)?);
    Ok(())
}

fn gpu_ms(bench: &Headless<Fight>) -> Result<f64, Error> {
    let passes = bench.render_timings()?;
    if passes.is_empty() {
        return Err("GPU timestamp queries unavailable".into());
    }
    Ok(passes.iter().map(|(_, ms)| ms).sum())
}

fn configurations(base: Features, list: &str) -> Result<Vec<(&str, Features)>, Error> {
    let mut cases = Vec::new();
    for label in list.split(',').map(str::trim) {
        let mut features = base;
        for key in ["lights", "lights-16", "lights-100"] {
            features.set(key, false)?;
        }
        match label {
            "off" => (),
            "1" => features.set("lights", true)?,
            "16" => features.set("lights-16", true)?,
            "100" => features.set("lights-100", true)?,
            "contact-only" => features.set("contact", true)?,
            "contact" | "contact+short-ao" | "highlights" | "combined" => {
                if matches!(label, "highlights" | "combined") {
                    for key in ["hits", "pin", "shoulder", "selective", "overlap"] {
                        features.set(key, true)?;
                    }
                }
                if label != "highlights" {
                    features.set("contact", true)?;
                    features.set("short-ao", true)?;
                }
                features.set("lights-16", label == "combined")?;
            }
            name => features.set(name, true)?,
        }
        if cases
            .iter()
            .any(|(_, f): &(&str, Features)| f.0 == features.0)
        {
            return Err(format!("Duplicate configuration {label}").into());
        }
        cases.push((label, features));
    }
    if cases.len() < 2 {
        return Err("Expected at least two configurations".into());
    }
    Ok(cases)
}

fn summary(samples: &mut [f64]) -> (f64, f64) {
    samples.sort_unstable_by(f64::total_cmp);
    let n = samples.len();
    let median = (samples[(n - 1) / 2] + samples[n / 2]) * 0.5;
    (median, samples[(n * 95).div_ceil(100) - 1])
}

fn interleave(base: Features, list: &str, size: [u32; 2]) -> Result<(), Error> {
    // Keep each camera, fade history, GPU resources and clock alive between blocks.
    let mut clients = Vec::new();
    for (label, features) in configurations(base, list)? {
        let mut bench = client(features, Gpu::Any, size, true)?;
        eprintln!("config={label} {:?} {size:?}", bench.adapter_info());
        bench.try_step()?;
        gpu_ms(&bench)?;
        clients.push((label, bench, Vec::new()));
    }
    for round in 0..END / HZ {
        for (label, bench, medians) in &mut clients {
            let start = std::time::Instant::now();
            let mut samples = [0.; HZ as usize];
            for (offset, sample) in samples.iter_mut().enumerate() {
                let tick = round * HZ + offset as u32;
                bench.game().tick = tick;
                bench.try_step()?;
                *sample = gpu_ms(bench)?;
                let used = bench.frame_stats().local_lights();
                let effects = bench.frame_stats().effect_lights();
                println!(
                    "config={label} round={round} tick={tick} used={used} winners={} retiring={} tile_rejections={} merged={} gpu_ms={sample:.6}",
                    effects.winners, effects.retiring, effects.tile_rejections, effects.merged
                );
            }
            let (median, _) = summary(&mut samples);
            medians.push(median);
            println!(
                "config={label} round={round} median_ms={median:.6} wall_ms={:.2}",
                start.elapsed().as_secs_f64() * 1000.
            );
        }
    }
    for (label, _, mut medians) in clients {
        let (median, p95) = summary(&mut medians);
        println!(
            "config={label} rounds={} median_ms={median:.6} p95_ms={p95:.6}",
            medians.len()
        );
    }
    Ok(())
}

#[test]
fn matched_blocks_and_statistics() -> Result<(), Error> {
    let mut base = Features::default();
    base.set("shields", true)?;
    let cases = configurations(base, "off,1,16,100,soft-fade")?;
    assert!(cases.iter().all(|(_, f)| f.on("shields")));
    for ((_, case), key) in
        cases[1..]
            .iter()
            .zip(["lights", "lights-16", "lights-100", "soft-fade"])
    {
        assert!(case.on(key));
    }
    assert!(configurations(base, "1,lights").is_err());
    assert!(configurations(base, "off,").is_err());
    assert_eq!(summary(&mut [4., 2., 3., 1.]), (2.5, 4.));
    assert_eq!(
        summary(&mut (1..=20).map(f64::from).collect::<Vec<_>>()),
        (10.5, 19.)
    );
    Ok(())
}

#[test]
fn grouped_cases_keep_each_effect_independent() -> Result<(), Error> {
    let cases = configurations(Features::default(), "off,16,highlights,contact,combined")?;
    for (name, features) in cases {
        assert_eq!(features.on("lights-16"), matches!(name, "16" | "combined"));
        for key in ["hits", "pin", "shoulder", "selective", "overlap"] {
            assert_eq!(features.on(key), matches!(name, "highlights" | "combined"));
        }
        for key in ["contact", "short-ao"] {
            assert_eq!(features.on(key), matches!(name, "contact" | "combined"));
        }
        assert!(!features.on("crevices"));
        assert!(!features.on("no-bloom"));
    }
    Ok(())
}
