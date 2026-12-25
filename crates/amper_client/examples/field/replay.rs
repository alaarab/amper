//! Feed the same actions to the same Game hooks with and without a device.
use super::*;
use amper_client::{
    glam::Vec2,
    headless::{Gpu, Headless, HeadlessConfig, ScriptAction, ScriptFrame},
};
use std::{path::Path, time::Instant};

pub(super) fn scripted<P: Play>(
    gpu: Gpu,
    moves: &[(u64, Key, u64)],
) -> Result<Headless<Round<P>>, Error> {
    let mut client = Headless::new(
        HeadlessConfig {
            app: config::<P>(),
            gpu,
            size: [960, 540],
            step_seconds: 1. / 60.,
            ..Default::default()
        },
        Round::<P>::new,
    )?;
    let actions = client.game().actions;
    // set_frame replaces a whole frame. Group simultaneous presses and releases.
    let mut frames = std::collections::BTreeMap::<u64, ScriptFrame>::new();
    for &(start, key, length) in moves {
        for (frame, held) in [(start, true), (start + length, false)] {
            frames.entry(frame).or_default().actions.push(ScriptAction {
                action: actions[key as usize],
                held,
                axis: Vec2::ZERO,
            });
        }
    }
    for (frame, script) in frames {
        client.input().set_frame(frame, script);
    }
    Ok(client)
}

pub(super) fn run<P: Play>() -> Result<(), Error> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [arg] if arg == "--bench" => {
            measure::<P>(false)?;
            measure::<P>(true)
        }
        [arg, path] if arg == "--screenshot" => {
            let mut client = scripted::<P>(Gpu::Any, P::DEMO)?;
            for _ in 0..90 {
                client.try_step()?;
            }
            client.try_screenshot()?.save_png(Path::new(path))?;
            Ok(())
        }
        _ => Err("expected --bench or --screenshot FILE.png".into()),
    }
}

#[allow(clippy::disallowed_methods)] // Wall time belongs to the benchmark only.
fn measure<P: Play>(render: bool) -> Result<(), Error> {
    let mut client = scripted::<P>(if render { Gpu::Any } else { Gpu::None }, P::DEMO)?;
    for _ in 0..24 {
        client.try_step()?;
    }
    if render {
        client.wait_gpu()?;
        let adapter = client.adapter_info().ok_or("no adapter")?;
        println!("{} {:?}", adapter.name, adapter.backend);
    }
    let mut times = [0.; 180];
    let mut waits = [0.; 180];
    for (time, wait) in times.iter_mut().zip(&mut waits) {
        let start = Instant::now();
        client.try_step()?;
        if render {
            let submitted = Instant::now();
            client.wait_gpu()?;
            *wait = submitted.elapsed().as_secs_f64() * 1000.;
        }
        *time = start.elapsed().as_secs_f64() * 1000.;
        if render && client.frame_stats().draws == 0 {
            return Err("no draws".into());
        }
    }
    times.sort_by(f64::total_cmp);
    let percentile = |p: usize| times[(p * times.len()).div_ceil(100) - 1];
    println!(
        "{} {} n={} p50={:.3} p95={:.3} p99={:.3} ms",
        P::TITLE,
        if render { "render + wait" } else { "no device" },
        times.len(),
        percentile(50),
        percentile(95),
        percentile(99)
    );
    if render {
        waits.sort_by(f64::total_cmp);
        println!("wait alone p50={:.3} ms", waits[waits.len() / 2 - 1]);
    }
    Ok(())
}
