# Load models on demand

A game with many characters can keep only the ones it needs in memory.

1. At startup, give each model an ID with `assets.reserve_path`. Nothing is read yet. Set its materials here.
2. When a character can appear soon, call `cx.assets.load(id)`, then `cx.render.upload_model(id)`.
3. Draw it once `cx.render.uploaded(cx.assets, id)` is true. Until then, show a stand-in.
4. When it has not been needed for a while, remove its rigs with `cx.anim.remove_rig` and call
   `cx.assets.unload(id)`. A later `load` brings it back under the same ID.

`upload_model` works after each frame, in the order you ask. It uploads meshes and textures. It does not
compile materials.

## The upload budget

A frame uploads up to 8 MiB of models. Change that with `cx.render.set_upload_budget(bytes)`. A larger model
takes several frames: first its textures, in steps of up to 4 MiB, then all its meshes in one frame. The memory of a
texture is freed as soon as that texture is uploaded, so there is usually no full second copy. Two kinds stay until
the whole model is there: the textures of a model you generated, because nothing could load them again, and uncompressed
textures while a scene has [real-time lighting](realtime-gi.md), which reads their colours. Nothing draws the model, and
`uploaded` is false, until all of it is there. A model of up to 4 MiB always goes in one piece.
A model published again before that is done goes in one piece from then on, until you unload it. So keep a model
that changes every few frames small.

A texture that the device cannot take counts with the size it has after its conversion, in browsers too. A model you
ask for or draw that finds no room in a frame goes first in the next one, so other uploads cannot keep it waiting.

Each vertex, normal and index buffer must fit the device’s buffer size limit. The index buffer
includes the indices for all uploaded detail levels. If a buffer is too large, the model fails to upload.

The budget also covers models you draw in the main scene without `upload_model`, including registered
instance groups. Keep submitting the groups each frame. Models that no longer fit appear once a later
frame has room. Forty characters that appear together can take forty frames.

**If nothing may be missing when a match starts,** loading the models first is not enough, and
neither is waiting for `model_complete`. Call `prepare_models` every frame of the loading screen, with every
model the match can show:

```rust
let (ready, total) = cx.render.prepare_models(cx.assets, models.iter().copied());
if ready == total { self.start_match(); }
```

It uploads them ahead and also gives the loading bar its numbers. A model that fails counts as ready, so it cannot
hold the match back. `cx.render.upload_error(cx.assets, id)` says why a loaded model could not be uploaded, and
`cx.assets.error(id)` why it did not load, so you can show something in its place. An uploaded model is never held back by the budget. To upload everything in the frame
that first draws it instead, with the pause that causes, call `cx.render.set_upload_budget(usize::MAX)`.

These upload at once, whatever their size. For a moment that takes memory for about three copies of the model (a
calculated figure), so prepare large ones on the loading screen:

- the models of a static world,
- what a render target draws, because you may draw it only once,
- a new version of a model that is already on screen, or whose last version is not complete yet,
- a model whose textures a material variant uses,
- models you name in `RenderSetup::prewarm_models` or `cx.shell.prewarm_models`,
- everything in a capture, and in a headless run unless the game sets a budget.

Once the complete model is uploaded, the loader frees its copies of the vertices and indices,
including the index lists in `Model::lods`. Reloading the model restores them.

A static world on screen shows models that arrive every 100 ms, and at once when none is missing any more, because
each time the whole world is sorted and uploaded again. A replaced model or world shows in the next frame.

## Textures the device cannot take

A device without the block format of a pack shows its textures as RGBA8 at half resolution. Outside browsers the loading
thread converts them and leaves out the full resolution, so the model that `assets.model(id)` returns has the smaller
textures. The same holds for levels above the largest texture the device allows. Set `AppConfig::keep_model_pixels` to
get the textures of the pack instead. The renderer then converts them in the frame that uploads the model.

RGBA8 at half resolution takes as much graphics memory as BC7 or ASTC with 4×4 blocks at full resolution, and about 1.6
times as much as ASTC with 5×5 blocks (calculated from the bytes per texel). A pack in the right format shows four times
the texels for that. See `amper pack --color-encoding`.

## What unloading frees

- The meshes and textures, in ordinary and in graphics memory.
- The skeleton, clips and graph bindings, once no rig uses the model. A rig that stays keeps them.
- Not the bytes of a pack embedded with `DataPath::from_bytes`. Use files, or point the ID at a
  file path with `cx.assets.replace_source` until you load it again.

After you drop a static world, each view frees its instance buffers the next time it draws, even if it draws
another world right away.

Before the renderer starts, `RenderSetup::upload_ahead` can upload shared material textures.
Changing a registration releases cached uploads whose source has no owners left.
Textures still shared by other materials keep their uploads.

## Portraits

Draw a portrait once with `cx.render_target` and show it with `Ui::register_target_image`. Then stop drawing it.
After 60 frames the target frees its working buffers and keeps the picture, even if the model is unloaded.
`cx.remove_render_target` frees the picture too.

If the window is hidden or the renderer is not ready, the portrait waits for the next frame that is drawn. It then
shows the pose of that frame. Keep its model and its rig, and keep the rig seen, until `cx.render_target_waits`
returns false: a model without them is left out of the picture. The picture stays when the player changes the
quality. If the graphics device is lost, draw the portrait again.

## Find what pauses a game

Start a desktop build with `--trace`, load what you want to measure, and quit. `.scratch/frame-trace/frames.csv`
has a row for each frame. Look at the rows with the highest sum of `phase_1_ms` to `phase_9_ms`:

| Column | What it is |
| --- | --- |
| `phase_1_ms` | Taking loaded models over, with their skeletons and clips |
| `phase_3_ms`, `phase_4_ms` | The game's own `simulate` and `present` |
| `model_upload_ms` | Uploading models, since the last frame |
| `pipelines`, `pipeline_ms` | Graphics pipelines created since the last frame, and the time that took |
| `render_submit_ms` | Handing the frame to the graphics driver |

Setting the environment variable `AMPER_TRACE=1` does the same as `--trace`. On Android, where a game gets no
arguments, set it in `android_main` before `run_android`. A phone app does not quit, so read the rows in the game:
during tracing `cx.previous` in `simulate` is the row of the frame before. Tracing stops after 32,768 frames.

If `pipelines` is above zero in a slow frame, call `cx.render.prewarm(&[])` at startup. Without it, a desktop
game creates the pipelines of render targets when it first draws one.

`cargo run --release -p amper_client --example load_frames` measures the same stages with made-up characters.
