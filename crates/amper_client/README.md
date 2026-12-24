# amper_client

Game-facing client shell: the `Game` hook, frame driver, window shell, settings and headless clients.

## Model texture pixels

The windowed client and `Headless` drop a model's CPU texture mips once the GPU holds a complete
upload of its current revision. Set `AppConfig::keep_model_pixels` when the game reads
`Assets::model(..).textures[..].mips[..].bytes` or `Assets::cpu_texture_bytes` after the first frame.
`Headless` with `Gpu::None` uploads nothing, so its pixels always stay.

## Animation keyframes

The animation system copies a model's clips when it binds them, so the loaded model holds a second copy.
Set `AppConfig::keep_model_clips` to `false` when the game never reads `Assets::model(..).clips[..].tracks`:
the loaded tracks go empty once the model is animated and uploaded. Clip names, lengths and sample counts stay.

## Browser surface status

On the web the shell marks the game's canvas so a blank page cannot pass silently. The
`data-amper-status` attribute holds one of:

- `starting`: the window and canvas exist and the GPU surface is still being created.
- `failed`: creating the GPU, adapter, device or surface failed, or the browser took the device or the WebGL context
  away later. Nothing more is drawn until the page is loaded again. `data-amper-error` holds the error text.
- `presenting`: the browser presents an opaque canvas; a readback of the canvas centre shows a painted surface.
- `not-presenting`: the canvas renders frames but the browser never presents them, so readbacks stay transparent.
- `unchecked`: WebGL2 (whose drawing buffer may be transparent), a non-WebGPU backend, or a failed readback, so presentation was not checked.

Every change sets the attribute and dispatches a `CustomEvent` named `amper-status` on the canvas. Its
`detail` is the same status string, so page code can react without polling:

```js
document.querySelector('canvas').addEventListener('amper-status', (event) => {
  console.log(event.detail);
});
```

The game also receives `ShellEvent::Surface(SurfaceStatus)` through its `shell_event` hook, with
`SurfaceStatus::{Presenting, NotPresenting, Unchecked}`. Natively the shell reports `Presenting` once the
first frame is presented; there is no readback.

## Startup marks

On the web the shell records one `performance.mark(..)` per startup phase, named `amper:<phase>`. Read them
with `performance.getEntriesByType('mark')`; each mark's `startTime` is relative to `performance.timeOrigin`.
Each phase is marked at most once per page, so reload to measure again.

- `amper:start`: the shell starts (before the event loop, settings and window).
- `amper:adapter`: an adapter was obtained.
- `amper:device`: the device and queue were created.
- `amper:surface`: the surface is configured.
- `amper:renderer` marks scene renderer creation. In a staged start this is the full stage-B renderer.
- `amper:first-present` marks the return of the first `queue.present` call. In a staged start this is the
  clear + UI stage-A frame, in a direct start the first scene frame. The mark carries pipeline counts.
- `amper:pipelines-ready` and `amper:pipelines-warm` mark the end of the stage-B warm-up in a staged start,
  when the gate opens and before a scene is submitted. In a direct start they mark submission of the first
  scene and the material pipelines it used, just before `amper:first-present`.

Browser WebGPU always starts staged. WebGL2 starts staged when the game warms pack materials or registers a
texture with a source (`ModuleTexture::from_source`), and directly otherwise.

The canvas exposes cumulative creation counts and times in `data-amper-pipelines`. A direct start also shows the
initial counts in `data-amper-progress` until the first frame is presented; a staged one never sets it. Game code
reads the same counters through `RenderStatus::pipeline_stats`, and the progress of a staged warm-up through
`RenderStatus::warmup_progress`.

The `amper:first-present`, `amper:pipelines-ready` and `amper:pipelines-warm` detail counts pipelines and shader
modules created by the shell's startup collector, including stage A's UI pipelines and stage B's full renderer,
VFX and shell paths. Read it with `performance.getEntriesByName('amper:pipelines-warm')[0].detail`:

| field | meaning |
| --- | --- |
| `renderPipelines` | render pipelines created |
| `computePipelines` | compute pipelines created |
| `shaderModules` | shader modules created (wgpu does not deduplicate equal sources) |
| `materials` | render pipelines for material permutations (built-in, game and VFX meshes) |
| `post` | render pipelines for post, bloom, SSAO and multiply passes |
| `vfx` | render pipelines for VFX quads |
| `ui` | render pipelines for the UI |
| `shell` | render pipelines created by the shell itself, such as the diagnostic triangle |

The stage-A and stage-B shell renderers share one collector, so the warm mark includes both. A later rebuild for
new display settings starts from zero and cannot affect another renderer's snapshot. Each mark is still recorded
at most once per page.

Readiness describes the eager startup set only: the shell's renderer, its built-in and game pipelines, VFX warmup and
UI. It does not wait for asset loading or for first-use target variants; the game owns asset readiness.

The check reads back a 16x16 region at the canvas centre on the third presented frame. It starts the
bitmap request on that frame, tags the result with the surface generation, and ignores it if a resize,
settings change or surface recreation has happened since. Unfinished checks restart on the new surface.
The result reaches the game through the event loop, so it does not wait for another frame, and the game
only sees a status when it changes. A headless WebGPU runner needs a working adapter and presentation
path, for example:

```
google-chrome --headless=new --enable-unsafe-webgpu \
  --enable-features=Vulkan --use-vulkan=swiftshader --use-angle=swiftshader
```
