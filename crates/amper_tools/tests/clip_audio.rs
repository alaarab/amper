//! The built-in cube films a clip with a tone on a tick; the MP4 carries a sound track as long
//! as its video. Needs the golden feature, a Lavapipe ICD, and FFmpeg with ffprobe on PATH.

use std::{path::Path, process::Command};

fn probe(path: &Path, stream: &str, entry: &str) -> String {
    let output = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", stream, "-show_entries"])
        .arg(entry)
        .args(["-of", "default=noprint_wrappers=1:nokey=1"])
        .arg(path)
        .output()
        .expect("ffprobe on PATH");
    assert!(output.status.success(), "ffprobe {}", path.display());
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn lavapipe_cube_clip_carries_a_tone_track_as_long_as_its_video() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("cube.mp4");
    let ticks = 240;
    let clip = serde_json::json!({
        "ticks": [0, ticks], "hz": 60, "fps": 30, "size": [640, 360],
        "camera": {"mode": "follow", "entity": 1, "offset": [3, 2.5, 5], "fov": 42},
        "fixture": {"inputs": [[0, 1.5], [90, -1.5]], "response": 0.08, "tones": [60, 150]},
        "output": output,
    });
    let status = Command::new(env!("CARGO_BIN_EXE_amper"))
        .args(["capture", "clip", "--json", &clip.to_string()])
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "amper capture clip");

    let seconds = f64::from(ticks) / 60.0;
    assert_eq!(probe(&output, "a:0", "stream=codec_name"), "aac");
    assert_eq!(probe(&output, "a:0", "stream=sample_rate"), "48000");
    let audio: f64 = probe(&output, "a:0", "stream=duration").parse().unwrap();
    let video: f64 = probe(&output, "v:0", "stream=duration").parse().unwrap();
    assert!((video - seconds).abs() < 0.01, "video lasts {video} s");
    // AAC works in 1024-sample frames: the track may end up to one frame late.
    assert!(
        (audio - seconds).abs() <= 1024.0 / 48_000.0 + 0.001,
        "audio lasts {audio} s"
    );

    // The tones are at 1 s and 2.5 s: silence before the first, sound right after it.
    let pcm = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&output)
        .args([
            "-map", "0:a", "-f", "s16le", "-ac", "1", "-ar", "48000", "-",
        ])
        .output()
        .unwrap();
    assert!(pcm.status.success());
    let level = |from: f64, to: f64| {
        pcm.stdout[(from * 48_000.0) as usize * 2..(to * 48_000.0) as usize * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| i16::from_le_bytes(pair).unsigned_abs())
            .max()
            .unwrap()
    };
    assert!(level(0.1, 0.95) < 200, "silence before the first tone");
    assert!(level(1.0, 1.2) > 4_000, "the tone at tick 60");
    assert!(level(1.4, 2.45) < 200, "silence between the tones");
    assert!(level(2.5, 2.7) > 4_000, "the tone at tick 150");
}
