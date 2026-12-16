# Golden frames

Build the CLI with `cargo build --offline -p amper_tools --features golden --bin amper`.
The feature enables both `amper golden` and `amper render-bringup`.

`amper golden <scene-dir> --game <adapter> [--out <dir>] [--backend lavapipe|gl|any]`

The game executable dispatches its `golden-render` subcommand to
`amper_tools::golden::render_command(&adapter, std::env::args_os().skip(2))`.
The adapter implements `GoldenGame` and returns its regular client `Game` from
`load` after loading the journal, seed, and any named camera rig. Its simulation
hook advances or samples replay and prediction at the frame's shared fixed time.
Games can also call `golden::run` in-process.

The directory contains one `*.scene.json` per scene. Paths are relative to the
manifest. By default the reference is `<id>.png` and the resolution is 1920×1080.

```json
{
  "id": "match-5400",
  "journal": "match.journal.json",
  "tick": 5400,
  "subtick": 0.25,
  "camera": {"sidecar": "match-5400.camera.json"},
  "resolution": [1920, 1080],
  "ui": "off",
  "seed": 42,
  "masks": {
    "runner": {
      "png": "runner-mask.png",
      "thresholds": {"flip_mean": 0.04, "flip_p99": 0.18, "ssim": 0.98}
    }
  },
  "thresholds": {"flip_mean": 0.10, "flip_p99": 0.35, "ssim": 0.90}
}
```

The presentation time is `(tick + subtick) / 60` seconds. `subtick` ranges from
0 inclusive to 1 exclusive. A camera sidecar contains `view` and `projection`
as arrays of four rows of four numbers. The manifest can also put those fields
directly in `camera`. `clip_depth` defaults to `"opengl"` for a
projection with depth from −1 to 1. Use `"wgpu"` for a projection already in wgpu clip
space. Use `"match"` or `{"rig":"match","parameters":{}}` to let the game drive
the camera. Set `ui` to `"on"` to draw HUD and world UI. Optional `reference`
and `notes` fields let the game specify a reference path and describe the scene.

Inputs are sRGB PNGs at the declared resolution. A mask selects non-black
pixels with nonzero alpha. Both metrics use RGB and ignore image alpha. Region
scores pool the selected pixel centers from the full-frame metric maps. FLIP
uses NVIDIA's default viewing parameters and a nearest-rank 99th percentile.
SSIM uses an 11×11 Gaussian window on Rec. 709 luma with edge replication.

The output defaults to `<scene-dir>/golden-report`. Each scene's montage places
the reference, captured frame, and FLIP heat map side by side from left to
right. The command writes `report.json` and `report.md` even when a metric gate
fails. Exit codes are 0 for pass, 1 for a metric regression, and 2 for an error.
Commit `golden-best.json` with the suite to carry blessed scores across runs.
Named backends check each scene and mask against the thresholds and its blessed
scores with a tolerance of 0.001 mean FLIP, 0.005 p99 FLIP and 0.0005 SSIM.
Use `--bless` with a named backend to replace the stored scores after the entire
suite meets its manifest thresholds. Capture references stay in place.
`--backend any` uses manifest thresholds. Missing reference or mask PNGs are
errors. A local run can opt in to skipping missing inputs with `--allow-missing`.
Masks inherit the scene thresholds unless the manifest supplies an override.

Native capture uses the `amper_client/capture` feature. `Capture::push_frame`
queues into a three-slot staging ring and returns an older image when it reuses
a slot. Drain the tail with `Capture::read_frame`. `Image::save_png` writes a PNG
or PNG sequence. `VideoPipe::write_frame` streams the same ordered images to
FFmpeg, and `finish` closes input and checks the encoder's exit status.
