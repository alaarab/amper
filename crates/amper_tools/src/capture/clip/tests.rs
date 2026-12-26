use super::*;

fn example() -> Clip {
    Clip {
        ticks: [7, 14],
        hz: 5,
        fps: 3,
        size: [2, 2],
        camera: Camera::Follow {
            entity: 9,
            offset: [0., 2., 3.],
            fov: 55.,
        },
        output: "/tmp/test.gif".into(),
        fixture: serde_json::Value::Null,
    }
}

#[test]
fn sampling_starts_at_in_and_excludes_out() {
    let mut clip = example();
    let ticks = |c: &Clip| {
        (0..c.frame_count().unwrap())
            .map(|i| c.tick(i))
            .collect::<Vec<_>>()
    };
    assert_eq!(ticks(&clip), [7, 8, 10, 12, 13]);
    clip.fps = 10;
    clip.ticks = [u32::MAX - 2, u32::MAX];
    assert_eq!(
        ticks(&clip),
        [u32::MAX - 2, u32::MAX - 2, u32::MAX - 1, u32::MAX - 1]
    );
}

#[test]
fn follow_uses_current_position() {
    let camera = example().camera;
    assert!(camera.resolve(|_| None).is_err());
    let view = camera
        .resolve(|id| (id == 9).then_some([2., 3., 4.]))
        .unwrap();
    assert_eq!(view.eye, [2., 5., 7.]);
    assert_eq!(view.target, [2., 3., 4.]);
}

#[test]
fn invalid_ranges_and_rates_fail_before_sampling() {
    let mut c = example();
    c.hz = 0;
    assert!(c.frame_count().is_err());
    c.hz = 1;
    c.ticks = [7, 7];
    assert!(c.frame_count().is_err());
    c.ticks = [0, u32::MAX];
    c.fps = u32::MAX;
    c.output = "/tmp/test.mp4".into();
    assert!(c.frame_count().is_err());
}

#[test]
fn global_palette_includes_late_colors_and_preserves_total_delay() {
    let dir = tempfile::tempdir().unwrap();
    let mut clip = example();
    clip.output = dir.path().join("colors.gif");
    clip.ticks = [0, 2];
    clip.hz = 2;
    clip.fps = 3;
    let mut calls = Vec::new();
    let frames = record(&clip, |tick, _| {
        calls.push(tick);
        Ok(if tick == 0 {
            [255, 0, 0, 255]
        } else {
            [0, 255, 0, 255]
        }
        .repeat(4))
    })
    .unwrap();
    assert_eq!(calls, [0, 1]);
    assert!(dir.path().join("provenance.json").is_file());
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0].sha256, frames[1].sha256);
    assert_ne!(frames[0].sha256, frames[2].sha256);
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut reader = options
        .read_info(std::fs::File::open(clip.output).unwrap())
        .unwrap();
    assert!(reader.global_palette().is_some());
    let mut delay = 0;
    for color in [[255, 0, 0, 255], [255, 0, 0, 255], [0, 255, 0, 255]] {
        let frame = reader.read_next_frame().unwrap().unwrap();
        assert!(frame.palette.is_none());
        assert_eq!(&*frame.buffer, color.repeat(4));
        delay += frame.delay;
    }
    assert_eq!(delay, 100);
    assert!(reader.read_next_frame().unwrap().is_none());
}

#[test]
fn incomplete_recording_keeps_previous_output() {
    let dir = tempfile::tempdir().unwrap();
    let mut clip = example();
    clip.output = dir.path().join("keep.gif");
    std::fs::write(&clip.output, b"old").unwrap();
    let mut recorder = Recorder::start(&clip).unwrap();
    assert!(recorder.push(8, &[0; 16]).is_err());
    assert!(recorder.push(7, &[0; 15]).is_err());
    recorder.push(7, &[0; 16]).unwrap();
    assert_eq!(recorder.next_tick(), Some(8));
    assert!(recorder.finish().is_err());
    assert_eq!(std::fs::read(clip.output).unwrap(), b"old");
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[test]
fn live_frames_use_the_same_ticks_and_digests_as_replay() {
    let dir = tempfile::tempdir().unwrap();
    let mut clip = example();
    clip.output = dir.path().join("live.gif");
    clip.size = [32, 32];
    let pixels = |tick: u32| {
        (0..1024)
            .flat_map(|i| [(i % 32 * 8) as u8, (i / 32 * 8) as u8, tick as u8, 255])
            .collect::<Vec<_>>()
    };
    let mut live = Recorder::start(&clip).unwrap();
    for tick in 0..clip.ticks[1] {
        if live.next_tick() == Some(tick) {
            live.push(tick, &pixels(tick)).unwrap();
        }
    }
    let digests = live.finish().unwrap();
    let live_bytes = std::fs::read(&clip.output).unwrap();
    let replay = record(&clip, |tick, _| Ok(pixels(tick))).unwrap();
    assert_eq!(digests, replay);
    assert_eq!(live_bytes, std::fs::read(clip.output).unwrap());
}

#[test]
fn mp4_colors_use_the_matrix_that_the_file_names() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let mut clip = example();
    clip.output = dir.path().join("red.mp4");
    clip.size = [64, 64];
    record(&clip, |_, _| Ok([255, 0, 0, 255].repeat(64 * 64))).unwrap();

    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-of", "json", "-show_entries"])
        .arg("stream=color_range,color_space,color_transfer,color_primaries")
        .arg(&clip.output)
        .output()
        .expect("ffprobe on PATH");
    let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    let stream = &info["streams"][0];
    assert_eq!(stream["color_range"], "tv", "{stream}");
    assert_eq!(stream["color_space"], "bt709", "{stream}");
    assert_eq!(stream["color_transfer"], "iec61966-2-1", "{stream}");
    assert_eq!(stream["color_primaries"], "bt709", "{stream}");

    // The stored planes themselves, without a conversion back.
    let stored = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(&clip.output)
        .args(["-frames:v", "1", "-pix_fmt", "yuv420p"])
        .args(["-f", "rawvideo", "pipe:1"])
        .output()
        .unwrap()
        .stdout;
    let pixels = 64 * 64;
    assert_eq!(stored.len(), pixels * 3 / 2);
    let red = [stored[0], stored[pixels], stored[pixels * 5 / 4]];
    for (value, expected) in red.into_iter().zip([63, 102, 240]) {
        assert!(value.abs_diff(expected) <= 3, "{red:?}");
    }
}

#[test]
fn fixed_camera_needs_no_entity_and_rejects_degenerate_views() {
    let camera = |eye, fov| Camera::Fixed {
        eye,
        target: [0.; 3],
        fov,
    };
    let eye = [1., 2., 3.];
    let view = camera(eye, 45.).resolve(|_| unreachable!()).unwrap();
    assert_eq!(view.eye, eye);
    assert!(camera([0.; 3], 45.).resolve(|_| None).is_err());
    assert!(camera(eye, 180.).resolve(|_| None).is_err());
}
