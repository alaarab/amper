//! Measure game-thread time for native playback and retained UI presentation.
#[cfg(not(target_arch = "wasm32"))]
#[allow(
    clippy::disallowed_methods,
    reason = "measure presentation work on the host"
)]
fn main() -> Result<(), amper_client_core::Error> {
    use amper_video::{Preset, VideoPlayer};
    use std::time::{Duration, Instant};
    let path = std::env::args_os().nth(1).ok_or("pass a WebM file")?;
    let mut movie = VideoPlayer::open(path, Preset::High, false)?;
    let mut audio = amper_audio::Audio::null(1, 0);
    let mut ui = amper_ui::Ui::default();
    let mut costs = Vec::new();
    movie.play()?;
    let mut previous = Instant::now();
    let deadline = previous + Duration::from_secs(60);
    for _ in 0..3600 {
        let start = Instant::now();
        let revision = movie.texture().revision();
        movie.tick(start - previous, &mut audio)?;
        movie.present(&mut ui, "movie", None)?;
        previous = start;
        if movie.texture().revision() != revision {
            costs.push(start.elapsed());
        }
        if !movie.playing() || start >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(16).saturating_sub(start.elapsed()));
    }
    if costs.is_empty() {
        return Err("timeout waiting for a decoded frame".into());
    }
    costs.sort_unstable();
    println!(
        "{} frames, p95 tick and presentation {:?}, {} bytes per RGBA texture",
        costs.len(),
        costs[costs.len() * 95 / 100],
        movie.texture().rgba.len()
    );
    Ok(())
}
#[cfg(target_arch = "wasm32")]
fn main() {}
