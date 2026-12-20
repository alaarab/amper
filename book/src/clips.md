# Replay clips

On Unix, use `amper capture clip` to film a range of simulation ticks.
The output path selects an MP4, with or without a sound track, or a looping
GIF. Use an absolute path
in an existing directory. Finishing a clip replaces the file at that path.

## Check a change in movement

Build the `amper` binary from `amper_tools` with the `golden` feature.
The built-in cube uses a headless Vulkan adapter. Select the Lavapipe ICD
with `VK_DRIVER_FILES` if the loader needs its location.

```sh
amper capture clip --json '{
  "ticks":[0,180], "hz":60, "fps":24, "size":[320,180],
  "camera":{"mode":"fixed","eye":[3,3,5],"target":[0,0.5,0],"fov":42},
  "fixture":{"inputs":[[0,1.5],[45,-1.5],[105,1.5],[150,0]],"response":0.12},
  "output":"/tmp/cube.gif"
}' > /tmp/cube.json
```

The cube starts at x = 0. Each input sets a new destination before the step
at that tick. Each step closes the specified fraction of the remaining gap.
Use strictly increasing input ticks and a response greater than zero and at
most one. Tick 0 shows the initial state. Add `"tones":[60,150]` to an MP4
fixture to play a short 440 Hz tone at those ticks: the clip then carries an
AAC track as long as the video, with each tone starting on the first frame that
shows its tick. To track the cube, replace the
camera with `{"mode":"follow","entity":1,"offset":[3,2.5,5],"fov":42}`.

Run `python3 scripts/clip-check.py /path/to/amper /tmp/clip-check` from
the checkout with FFmpeg on PATH. It records three seconds twice as MP4 and
once as GIF. It checks all 72 ticks and frame hashes, then lowers the
response to 0.04 and checks for a common starting frame and changed motion.
The directory holds the clips and their JSON manifests. Each manifest lists
`tick` and `sha256` for each frame in order. The first frame also carries
`provenance`, matching the adjacent `provenance.json` for that run. The hash covers the raw RGBA8
bytes before encoding. Compare runs with the same build, assets and driver.

## Choose the shot

Suppose a replay runs at 60 Hz. These examples use world coordinates with
Y up. Set `hz` to 60 in each request and supply the recording through the
game's `fixture`.

- **A ball hits a wall.** For contact at tick 840, film
  `[780,900]` at 60 fps. Aim a fixed camera at the impact point. For a hit
  at the origin, try `{"mode":"fixed","eye":[0,9,4],"target":[0,0,0],"fov":45}`.
  Compare the last visible ball frame and the first impact frame
  across two wall timings. Keep the replay inputs and framing identical.
- **A relay exchange at full speed.** Film `[1320,1500]` at 60 fps for three
  seconds. Follow the second runner with
  `{"mode":"follow","entity":17,"offset":[0,12,7],"fov":55}`.
  Check that both partners stay in view through the handoff.
- **A column falls.** Film `[2100,2340]` at 30 fps. For a column at the
  origin, use `{"mode":"fixed","eye":[10,8,12],"target":[0,3,0],"fov":50}`.
  The camera stays on the rubble after the column entity disappears.

## Connect a game

Pass `--game-cmd /path/to/executable`. The CLI validates the clip and
executes the adapter with `capture-clip JSON`. Parse the JSON as
`amper_tools::capture::clip::Clip`. The adapter defines the fixture format,
such as a path to a journal, a checkpoint and a tuning override. Write the
returned frame list as JSON to stdout and diagnostics to stderr.

For replay, call `clip::record(&clip, |tick, camera| ...)`. Restore the
starting state and seed, apply recorded inputs and host commands through
every intervening step, then resolve the camera and render. For example,
`camera.resolve(|id| world.position(id))?` takes a lookup returning
`Option<[f32; 3]>`. A fixed camera skips the lookup. A follow camera targets
the entity and adds the world-space offset to get the eye. A missing entity
is an error. Use the returned vertical FOV in degrees and the requested
aspect ratio. Return tightly packed, top-to-bottom RGBA8 bytes in a
`Vec<u8>`. A headless client can read them from `try_screenshot()?.rgba`.

A server can collect applied commands with `set_journal`. Its callback sees
the pre-step tick and the world after the step. Check
`journal_truncated_at` before relying on a recording. Keep simulation and
presentation clocks independent of elapsed render time.

To film with sound, create the client with
`HeadlessConfig { offline_audio: true, .. }`. After each `push`, render
`recorder.audio_due()` samples with `Headless::render_audio` and pass them to
`recorder.push_audio`. A driver using `Capture` calls `frame_audio` after
every `push_frame` instead, since its images come back a few frames late.
[Replays and fast-forward](replays.md) explains how the samples line up with
the frames.

For a running game, call `clip::Recorder::start(&clip)` before the first
sample. When `next_tick()` equals the current tick, resolve the camera,
render and call `push(tick, &rgba)`. Once `next_tick()` returns `None`, call
`finish()` for the frame list. Capture and encoding are synchronous.
Both APIs acquire one [capture slot](capture.md) for the whole clip.
Use them outside callbacks that already hold a slot. Set
`AMPER_CAPTURE_SLOTS` consistently on the render host.

## Sampling and output

The first tick is inclusive and the end is exclusive. Frame i samples
`start + floor(i * hz / fps)` until the end. If several frames sample one
tick, the recorder reuses its image. Rates are positive integers. Each
dimension is 1–8192 pixels and a clip can contain up to 10,000 frames.

MP4 streams raw frames to `ffmpeg` on PATH and requires the libx264 encoder.
Sound is 48 kHz stereo. The recorder keeps it in a temporary file beside the
output and muxes it as AAC when the clip finishes; samples missing at the end
are silence. A GIF has no sound track.
GIF needs no external program. It stores two temporary bytes per pixel per
frame to build one palette from the entire clip. GIF accepts up to 100 fps
and rounds frame boundaries to the nearest hundredth of a second.
