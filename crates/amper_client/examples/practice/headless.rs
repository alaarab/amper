use super::{Practice, app, config, rules::Moves};
use amper_client::{
    Error,
    glam::Vec2,
    headless::{Gpu, Headless, HeadlessConfig, ScriptAction, ScriptFrame},
    net::{DueSource, LinkState, NetsimProfile, transport::TransportKind},
};
use std::path::PathBuf;

const WARM_UP: u32 = 240;
const FRAMES: u32 = 2400;
const HZ: f64 = 120.0;

pub fn run(moves: Moves) -> Result<(), Error> {
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref().and_then(|arg| arg.to_str()) {
        None => app::run(config(), move |cx| Practice::new(cx, None, moves)),
        Some("--headless") => {
            let profile = match args.next().as_deref().and_then(|arg| arg.to_str()) {
                None => NetsimProfile::default(),
                Some("--loss") => lossy(),
                _ => return Err("expected --headless [--loss]".into()),
            };
            let report = measure(profile, moves)?;
            println!(
                "{} frames, {} authority ticks, {} predicted ticks, {} snapshots, {} receipts, {} remote cues",
                report.frames,
                report.authority_ticks,
                report.predicted_ticks,
                report.snapshots,
                report.receipts,
                report.remote_cues
            );
            println!(
                "corrections >5 cm [substituted, external, contact, unexplained] = {:?}, {} snaps, {} clock resyncs",
                report.corrections, report.snaps, report.clock_resyncs
            );
            println!(
                "CPU frame p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms, {} allocations after warm-up",
                report.p50_ms, report.p99_ms, report.max_ms, report.allocations
            );
        }
        Some("--screenshot") => {
            let path = PathBuf::from(args.next().ok_or("expected --screenshot <file.png>")?);
            let frames = 48;
            let mut client = scripted(NetsimProfile::default(), Gpu::Any, frames, moves)?;
            client.step(frames);
            client.try_screenshot()?.save_png(path)?;
        }
        #[cfg(all(feature = "agent", debug_assertions))]
        Some("--agent") => Headless::new(
            HeadlessConfig {
                app: config(),
                gpu: Gpu::Any,
                step_seconds: 1.0 / HZ,
                size: [960, 540],
                ..HeadlessConfig::default()
            },
            |cx| Practice::new(cx, Some(NetsimProfile::default()), moves),
        )?
        .run_agent()?,
        _ => return Err("expected --headless [--loss], --screenshot <file.png> or --agent".into()),
    }
    Ok(())
}

fn lossy() -> NetsimProfile {
    NetsimProfile {
        latency_ms: 50,
        loss: 0.08,
    }
}

fn scripted(
    profile: NetsimProfile,
    gpu: Gpu,
    frames: u32,
    moves: Moves,
) -> Result<Headless<Practice>, Error> {
    let mut client = Headless::new(
        HeadlessConfig {
            app: config(),
            gpu,
            step_seconds: 1.0 / HZ,
            size: [960, 540],
            trace_capacity: frames as usize,
            ..HeadlessConfig::default()
        },
        |cx| Practice::new(cx, Some(profile), moves),
    )?;
    let actions = client.game().actions;
    for frame in 0..frames {
        let mut script = ScriptFrame {
            cursor_ground: Some(Vec2::new(4.0, -3.0)),
            ..ScriptFrame::default()
        };
        if frame == WARM_UP || (frame > WARM_UP && (frame - WARM_UP).is_multiple_of(181)) {
            let direction = ((frame - WARM_UP) / 181) as usize % 4;
            script.actions.push(ScriptAction {
                action: actions.movement,
                held: true,
                axis: [Vec2::X, Vec2::Y, Vec2::NEG_X, Vec2::NEG_Y][direction],
            });
        }
        for (action, offset) in [(actions.ability, 31), (actions.dodge, 47)] {
            let phase = frame.wrapping_sub(WARM_UP + offset) % 113;
            if frame >= WARM_UP + offset && phase <= 1 {
                script.actions.push(ScriptAction {
                    action,
                    held: phase == 0,
                    axis: Vec2::ZERO,
                });
            }
        }
        if frame == 0 || !script.actions.is_empty() {
            client.input().set_frame(u64::from(frame), script);
        }
    }
    Ok(client)
}

#[derive(Default)]
struct Report {
    frames: u32,
    snapshots: u64,
    authority_ticks: u64,
    predicted_ticks: u64,
    receipts: u64,
    predicted_presses: u64,
    remote_cues: u64,
    corrections: [u64; 4],
    snaps: u64,
    clock_resyncs: u64,
    p50_ms: f64,
    p99_ms: f64,
    max_ms: f64,
    allocations: u64,
    position_range: f32,
    zero_tick_frames: u32,
    two_tick_frames: u32,
    /// Frames the scripted cursor was over the HUD button, and the clicks it took.
    #[cfg(test)]
    ui_hovered: u32,
    #[cfg(test)]
    ui_clicks: u32,
}

fn measure(profile: NetsimProfile, moves: Moves) -> Result<Report, Error> {
    let mut client = scripted(profile, Gpu::None, WARM_UP + FRAMES, moves)?;
    client.traces_mut().set_allocation_counter(allocator::count);
    let mut report = Report {
        frames: FRAMES,
        ..Report::default()
    };
    let mut last_receipt = None;
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    for frame in 0..WARM_UP + FRAMES {
        client.try_step()?;
        let row = client
            .traces()
            .rows()
            .last()
            .expect("trace for every frame");
        if frame >= WARM_UP {
            report.allocations += row
                .allocations
                .expect("allocator enabled")
                .iter()
                .sum::<u64>();
        }
        // The HUD is laid out without a GPU. From the first scripted frame on, the cursor rests
        // on its button, so every ability press is also a click on it.
        #[cfg(test)]
        if frame + 1 == WARM_UP {
            let button = client.game().probe.rect.expect("the HUD is laid out");
            client
                .input()
                .set_cursor_pixels(u64::from(WARM_UP), button.center());
        }
        let game = client.game();
        let view = game.link.view();
        assert!(view.stats.predicted_ticks <= 2);
        report.zero_tick_frames += u32::from(view.stats.predicted_ticks == 0);
        report.two_tick_frames += u32::from(view.stats.predicted_ticks == 2);
        report.predicted_ticks += u64::from(view.stats.predicted_ticks);
        report.predicted_presses += view.predicted.len() as u64;
        for event in view.events {
            match event.source {
                DueSource::Receipt => {
                    assert_eq!(event.event.seat, 0);
                    assert!(last_receipt.is_none_or(|last| last < event.tick));
                    last_receipt = Some(event.tick);
                    report.receipts += 1;
                }
                DueSource::Remote => {
                    assert_ne!(event.event.seat, 0);
                    assert!(f64::from(event.tick) <= view.render_tick);
                    report.remote_cues += 1;
                }
                _ => unreachable!("practice keys no predictions"),
            }
        }
        if frame >= WARM_UP {
            let unit = view
                .local
                .as_ref()
                .expect("practice checkpoint after warm-up");
            assert_eq!(view.remote.units.iter().flatten().count(), super::BOTS);
            assert_eq!(game.link.state(), LinkState::Live);
            assert_eq!(view.stats.transport, Some(TransportKind::Memory));
            assert!((0.0..1.0).contains(&unit.frac));
            let x = unit.curr.position().x;
            min_x = min_x.min(x);
            max_x = max_x.max(x);
        }
    }
    #[cfg(test)]
    {
        report.ui_hovered = client.game().probe.hovered;
        report.ui_clicks = client.game().probe.clicks;
    }
    let link = &client.game().link;
    report.authority_ticks = link.stats().authority_ticks;
    report.corrections = link.stats().corrections_by_cause;
    report.snaps = link.stats().snaps;
    report.clock_resyncs = link.stats().clock_resyncs;
    report.snapshots = link.session().counters().snapshots;
    report.position_range = max_x - min_x;
    let mut times: Vec<_> = client.traces().rows()[WARM_UP as usize..]
        .iter()
        .map(|row| row.phase_ms.iter().sum::<f64>())
        .collect();
    times.sort_unstable_by(f64::total_cmp);
    report.p50_ms = times[times.len().div_ceil(2) - 1];
    report.p99_ms = times[(times.len() * 99).div_ceil(100) - 1];
    report.max_ms = times[times.len() - 1];
    Ok(report)
}

#[test]
fn practice_delivers_latched_commands_and_render_timed_cues() {
    let measure = |profile| measure(profile, super::rules::BUILT_IN).unwrap();
    let clean = measure(NetsimProfile::default());
    let delayed = measure(NetsimProfile {
        loss: 0.0,
        ..lossy()
    });
    let impaired = measure(lossy());
    for report in [&clean, &delayed, &impaired] {
        assert_eq!(report.authority_ticks, u64::from((WARM_UP + FRAMES) / 2));
        assert!(report.predicted_ticks >= report.authority_ticks - 30);
        assert!(report.zero_tick_frames > 1000 && report.two_tick_frames > 0);
        assert!(report.remote_cues > 20);
        assert!(report.position_range > 3.0);
        assert_eq!(report.predicted_presses, 42);
        assert_eq!(report.receipts, report.predicted_presses);
        assert_eq!(report.allocations, 0);
        // The cursor reached the button at the first scripted frame and stayed on it: all 21
        // ability presses (the other 21 are dodges) clicked it.
        assert_eq!(report.ui_hovered, FRAMES);
        assert_eq!(report.ui_clicks, 21);
        assert!(report.p50_ms > 0.0 && report.p99_ms >= report.p50_ms);
    }
    assert_eq!(clean.corrections, [0; 4]);
    assert_eq!(delayed.corrections, [0; 4]);
    assert_eq!(impaired.corrections[3], 0);
    assert!(impaired.snapshots < delayed.snapshots);
}

#[allow(unsafe_code)]
mod allocator {
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        cell::Cell,
    };

    thread_local! {
        static COUNT: Cell<u64> = const { Cell::new(0) };
    }

    pub fn count() -> u64 {
        COUNT.with(Cell::get)
    }

    fn record() {
        let _ = COUNT.try_with(|count| count.set(count.get() + 1));
    }

    struct CountingAllocator;

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    // SAFETY: Each operation forwards the original pointer and layout to System.
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            record();
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            record();
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            record();
            unsafe { System.realloc(ptr, layout, size) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }
}
