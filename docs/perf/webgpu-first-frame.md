# WebGPU's extra time to first frame

Measured on branch `er1/webgpu-first-frame` with the `practice` example, which uses the same client shell,
renderer and browser startup path as the game. The headline: in `practice` the WebGPU build reaches the return
of its first `queue.present` about 0.09 s after the WebGL2 build in both the default and same-saved-preset
configurations, not 1.8 s. The measured difference is a main-thread wait at the startup queue fence after
renderer creation; WebGL2 instead spends that time synchronously translating and linking shaders during renderer
creation. This experiment does not measure the game's 1.8 s gap.

## Method

- Build, per backend:

  ```
  cargo build --locked --release --target wasm32-unknown-unknown -p amper_client \
    --features net,<backend> --example practice
  wasm-bindgen --target web --out-dir .scratch/web-<backend> \
    $CARGO_TARGET_DIR/wasm32-unknown-unknown/release/examples/practice.wasm
  ```

  then serve each output directory with `python3 -m http.server <port> --bind 127.0.0.1`.
- Headless Chrome flags for both: `--enable-unsafe-webgpu --enable-features=Vulkan --use-vulkan=swiftshader
  --use-angle=swiftshader`, window `1920x1080`, a fresh profile per run.
- `.scratch/probe.mjs` (scratch, not committed) starts the DevTools `Profiler` before navigation, waits for
  `amper:first-present`, then reads `performance.getEntriesByType('mark')` plus the `navigation` entry and saves
  a `.cpuprofile`. It fails the run if a mark is missing, duplicated or out of order, if the profile is missing,
  or if the marks change during the later one-second frame-sampling period.
- 5 paired runs per backend, order alternating (WebGPU first on odd rounds, WebGL2 first on even). Each timed run
  held the shared host timing lock used by [the pipeline-cache smoke test](../../ci/pipeline-cache-smoke.sh). The machine is shared, so gaps below are medians of
  the per-round WebGPU-minus-WebGL2 difference; the per-round first-present differences are also listed.
- The practice page's CSS caps the canvas at 1118x628 inside the 1920x1080 window. The measured path is the
  startup path, not a resolution benchmark.
- Marks are milliseconds after `performance.timeOrigin`; each fires once per page and is documented in
  `crates/amper_client/README.md`. `amper:first-present` is the return of the first `queue.present` call, not the
  time the browser displays or reads back the canvas.

### Default configurations

Fresh settings select different render workloads. `DisplaySettings::default` chooses quality preset **Low** for
the WebGL2 build (`msaa: 1`, HDR off, bloom off) and **Medium** for the WebGPU build (`msaa: 4`, HDR on, bloom
on; `render_profile` maps that to render preset High). The shell passes those settings into renderer creation, so
the two builds create different pipeline sets and run different warmup passes. The table below is therefore a
comparison of default configurations, not of the backend alone.

### Same saved preset (Medium), not matched workloads

Both builds were forced to the same saved **Medium** quality preset (`QualityPreset::Medium`). The probe sets the
practice settings key before any page script runs:

```
localStorage.setItem('amper-practice', '{"display":{"preset":"medium"}}')
```

via `Page.addScriptToEvaluateOnNewDocument` (`PROBE_PRESET=medium`). No engine default was changed; this is the
same persisted settings path the example already reads. The saved preset is the same, but the effective renderer
settings are not: the WebGL2 renderer forces render preset Medium with one sample and `Rgba8UnormSrgb`, while
WebGPU uses render preset High with four samples and `Rgba16Float`. These runs are therefore a same-saved-preset
comparison, not a comparison of identical rendered workloads.

## Median marks, default configurations

| Phase | WebGL2 (ms) | WebGPU (ms) |
|---|---:|---:|
| `amper:start` | 178.8 | 169.1 |
| `amper:adapter` | 250.7 | 278.1 |
| `amper:device` | 252.7 | 281.3 |
| `amper:surface` | 256.3 | 281.7 |
| `amper:renderer` | 464.2 | 295.2 |
| `amper:pipelines-ready` | 541.6 | 635.5 |
| `amper:first-present` | 569.7 | 653.6 |

Paired per-round first-present differences: +94, +97, +88, +28, +61 ms (median **+87.5 ms**).

## Median marks, same saved preset (Medium) — effective workloads still differ

| Phase | WebGL2 (ms) | WebGPU (ms) |
|---|---:|---:|
| `amper:start` | 178.2 | 166.1 |
| `amper:adapter` | 260.5 | 301.8 |
| `amper:device` | 262.5 | 305.4 |
| `amper:surface` | 266.3 | 305.9 |
| `amper:renderer` | 482.1 | 322.2 |
| `amper:pipelines-ready` | 567.3 | 669.2 |
| `amper:first-present` | 595.1 | 688.9 |

Paired per-round first-present differences: +133, +87, +409, +92, +94 ms (median **+93.8 ms**); the +409 ms
round is a load outlier. The same-preset gap is close to the default gap, so changing the saved preset preserved
the timing pattern. The rendered workloads still differed per backend, so this does not attribute the phase
difference to the saved preset alone.

## Gap per phase

Median of (WebGPU phase duration - WebGL2 phase duration), 5 paired runs:

| Phase | Default gap (ms) | Same-preset gap (ms) |
|---|---:|---:|
| start → adapter | +39.1 | +67.4 |
| adapter → device | +2.0 | +1.8 |
| device → surface | -2.7 | -3.2 |
| surface → renderer | **-191.1** | **-198.4** |
| renderer → pipelines-ready | **+265.7** | **+279.8** |
| pipelines-ready → first-present | -14.3 | -11.5 |
| **first-present** | **+87.5** | **+93.8** |

`amper:start` is 166-179 ms after `timeOrigin`: module script fetch/eval plus wasm instantiation before the
shell entry. The wasm files were 11.9 MB for WebGL2 and 8.0 MB for WebGPU, so a larger wasm is not the cause.

## Measured result: the startup queue fence

The largest positive phase is `renderer → pipelines-ready`: +265.7 ms default and +279.8 ms same-preset. This is a
measurement of the wait, not of what the GPU process is doing.

The CPU profiles (sampled on the renderer main thread, times approximate because the page timestamp is taken
before the separate `Profiler.stop` request) give these per-run totals inside the WebGPU fence phase:

| Run | Default idle | Default non-idle | Default mark elapsed | Same-preset idle | Same-preset non-idle | Same-preset mark elapsed |
|---|---:|---:|---:|---:|---:|---:|
| 1 | 342.6 ms | 1.1 ms | 343.1 ms | 351.4 ms | 4.3 ms | 355.3 ms |
| 2 | 336.0 ms | 5.4 ms | 340.3 ms | 358.1 ms | 6.4 ms | 365.2 ms |
| 3 | 367.8 ms | 6.4 ms | 373.9 ms | 0.0 ms | 531.8 ms | 526.1 ms |
| 4 | 319.7 ms | 1.1 ms | 320.9 ms | 326.6 ms | 6.7 ms | 333.9 ms |
| 5 | 320.4 ms | 6.8 ms | 327.3 ms | 352.2 ms | 3.4 ms | 355.6 ms |
| **median** | **336.0 ms** | **5.4 ms** | **340.3 ms** | **351.4 ms** | **6.4 ms** | **355.6 ms** |

Individual runs contain short JS and Wasm samples above 0.1 ms: `(program)` 1.1-6.6 ms, `requestAnimationFrame`
about 1.1 ms (for example same-preset run 2), and a wasm-bindgen closure dispatch 1.1 ms in same-preset run 1.
Same-preset run 3 is an outlier: a 348.7 ms `createImageBitmap` sample and a 180.9 ms unnamed entry fall inside
the aligned window, which is why the per-run totals are reported instead of claiming one bucket is the only
non-idle entry. The median run is still mostly idle, parked waiting for the `queue.on_submitted_work_done`
callback that releases the startup gate. The submission it waits for includes the VFX warmup 64x64 render and
uploads, so the fence covers all queued work, not pipeline creation alone.

For WebGL2 the sampled idle time and the elapsed time between the marks differ:

| WebGL2 phase, same preset | Median sampled idle | Median sampled non-idle | Median elapsed between marks |
|---|---:|---:|---:|
| renderer → pipelines-ready | 64.8 ms | 17.3 ms | 81.3 ms |
| surface → renderer | 0.0 ms | 212.5 ms | 212.8 ms |

WebGL2 spends the corresponding time on the main thread during `surface → renderer`. Same-preset top
self-time functions, aggregated within each run and then taking the median across the 5 runs:

| Function | Median self time (ms) |
|---|---:|
| `__wbg_getShaderParameter` | 41.2 |
| `__wbg_getShaderInfoLog` | 19.0 |
| `__wbg_getProgramParameter` | 18.6 |
| `__wbg_getUniformBlockIndex` | 8.8 |
| `__wbg_getProgramInfoLog` | 5.7 |
| `naga::front::wgsl::Frontend::parse` | 3.3 |
| `create_render_pipeline_inner` | 2.2 |

So WebGL2 does the WGSL parse, GLSL generation, GL link and synchronous parameter reflection during renderer
creation, then waits with 64.8 ms of sampled idle time (81.3 ms between the marks) at its own fence. WebGPU
returns from pipeline creation quickly and parks at the fence instead.

## Hypothesis (not proven by these profiles)

The renderer main-thread profiles cannot see the GPU process, so they cannot identify shader translation,
SPIR-V generation, pipeline compilation or serial execution there. The consistent hypothesis is that the fence
wait is Chrome's GPU process doing that work for the pipelines and warmup queued before the gate; the idle main
thread is consistent with it but not proof.

Experiments that would validate it:

1. A GPU-process trace (Chrome tracing with the GPU/Dawn categories) to attribute the fence interval to
   pipeline compilation rather than uploads or raster.
2. An ablation that creates only the first frame's pipelines before the gate, or skips the warmup gate, and
   compares both the fence time and when the canvas actually displays a frame.
3. Measuring display separately from `queue.present` (screenshot/readback or the first rAF after content), since
   `amper:first-present` only says the present call returned.

The async-pipeline-creation and skip-the-warmup-wait ideas are experiments to run with those measurements, not
established fixes. The game's 1.8 s gap remains unmeasured by this practice experiment.

## Checks

All passed before merging this branch:

- `cargo fmt --all -- --check`
- `cargo clippy --locked --workspace --all-targets -- -D warnings`
- `cargo clippy --locked -p amper_client --features webgpu --target wasm32-unknown-unknown -- -D warnings`
- `cargo clippy --locked -p amper_client --features webgl2 --target wasm32-unknown-unknown -- -D warnings`
- `cargo test --locked -p amper_client`
- `git diff Cargo.lock` is empty
- full suite through CI: see [the heavy pipeline](../releases.md#heavy-ci-setup).
