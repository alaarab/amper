use crate::scenes::{Point, Points, SWITCHES, Switches};
use amper_client::{
    Error,
    app::AppConfig,
    headless::{Gpu, Headless, HeadlessConfig},
    render::Preset,
};
use std::path::PathBuf;

/// Frames drawn before a still or a timing, so histories and pipelines have settled.
const WARM: u32 = 24;

pub fn run(mut args: impl Iterator<Item = String>) -> Result<(), Error> {
    let mut points = Point::ALL.to_vec();
    let mut presets = vec![Preset::High];
    let mut size = [1920, 1080];
    let mut out = PathBuf::from(".scratch/points");
    let mut on = Switches::default();
    let mut frames = 0;
    let mut clip = 0;
    let mut software = false;
    while let Some(arg) = args.next() {
        if arg == "--software" {
            software = true;
            continue;
        }
        if arg == "--help" {
            println!(
                "look_points [--point NAME,...] [--preset high,medium,mobile] [--size WxH] \
                 [--on SWITCH,...] [--timing FRAMES] [--clip FRAMES] [--software] [--out DIR]\n\
                 Points {:?}\nSwitches {SWITCHES:?}",
                Point::ALL.map(Point::name)
            );
            return Ok(());
        }
        let value = args.next().ok_or_else(|| format!("{arg} needs a value"))?;
        match arg.as_str() {
            "--point" => {
                points = value
                    .split(',')
                    .map(Point::named)
                    .collect::<Result<_, _>>()?;
            }
            "--preset" => {
                presets = value
                    .split(',')
                    .map(|name| match name {
                        "high" => Ok(Preset::High),
                        "medium" => Ok(Preset::Medium),
                        "mobile" => Ok(Preset::Mobile),
                        _ => Err(format!("unknown preset {name}")),
                    })
                    .collect::<Result<_, _>>()?;
            }
            "--size" => {
                let (w, h) = value.split_once('x').ok_or("expected WIDTHxHEIGHT")?;
                size = [w.parse()?, h.parse()?];
            }
            "--on" => on = Switches::parse(&value)?,
            "--timing" => frames = value.parse()?,
            "--clip" => clip = value.parse()?,
            "--out" => out = value.into(),
            _ => return Err(format!("unknown argument {arg}, see --help").into()),
        }
    }
    std::fs::create_dir_all(&out)?;
    for &point in &points {
        for &preset in &presets {
            let mut app = Headless::new(
                HeadlessConfig {
                    app: AppConfig {
                        title: "Look points",
                        settings_key: "look-points",
                        clock: Some(amper_client::clock::Clock::fixed(1. / 60.)),
                        ..Default::default()
                    },
                    gpu: if software { Gpu::Lavapipe } else { Gpu::Any },
                    size,
                    ..Default::default()
                },
                |cx| Points::new(cx, point, preset, on, frames > 0),
            )?;
            if let Some(info) = app.adapter_info().filter(|_| frames > 0) {
                println!("{} {:?}", info.name, info.device_type);
            }
            for _ in 0..WARM {
                app.try_step()?;
            }
            app.wait_gpu()?;
            let name = format!("{}-{preset:?}", point.name()).to_lowercase();
            let shot = app.try_screenshot()?;
            shot.save_png(out.join(format!("{name}.png")))?;
            for i in 0..clip {
                app.try_step()?;
                app.try_screenshot()?
                    .save_png(out.join(format!("{name}-{i:04}.png")))?;
            }
            if frames == 0 {
                continue;
            }
            // Median per pass and of the sum. Other work on the card moves the mean.
            let mut passes = std::collections::BTreeMap::<&str, Vec<f64>>::new();
            let mut sums = Vec::new();
            for _ in 0..frames {
                app.try_step()?;
                let mut frame = std::collections::BTreeMap::<&str, f64>::new();
                for (pass, ms) in app.render_timings()? {
                    *frame.entry(pass).or_default() += ms;
                }
                sums.push(frame.values().sum());
                for (pass, ms) in frame {
                    passes.entry(pass).or_default().push(ms);
                }
            }
            let median = |mut v: Vec<f64>| {
                v.sort_by(f64::total_cmp);
                v.get(v.len() / 2).copied().unwrap_or(0.)
            };
            let split: Vec<_> = passes
                .into_iter()
                .map(|(pass, v)| format!("{pass}={:.3}", median(v)))
                .collect();
            println!("{name} total={:.3} {}", median(sums), split.join(" "));
        }
    }
    Ok(())
}
