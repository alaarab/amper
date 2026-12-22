# Load models on demand

A game with many characters can keep only the ones it needs in memory.

1. At startup, give each model an ID with `assets.reserve_path`. Nothing is read yet. Set its materials here.
2. When a character can appear soon, call `cx.assets.load(id)`, then `cx.render.upload_model(id)`.
3. Draw it once `cx.render.uploaded(cx.assets, id)` is true. Until then, show a stand-in.
4. When it has not been needed for a while, remove its rigs with `cx.anim.remove_rig` and call
   `cx.assets.unload(id)`. A later `load` brings it back under the same ID.

Without `upload_model`, a model is uploaded by the frame that first draws it, which can pause the game.

`upload_model` works after each frame, in the order you ask, up to 8 MiB a frame. Change that with
`cx.render.set_upload_budget(bytes)`. A model is uploaded whole, so a larger one still has a frame to itself.
It uploads meshes and textures. It does not compile materials.

## What unloading frees

- The meshes and textures, in ordinary and in graphics memory.
- The skeleton, clips and graph bindings, once no rig uses the model. A rig that stays keeps them.
- Not the bytes of a pack embedded with `DataPath::from_bytes`. Use files, or point the ID at a
  file path with `cx.assets.replace_source` until you load it again.

## Portraits

Draw a portrait once with `cx.render_target` and show it with `Ui::register_target_image`. Then stop drawing it.
After 60 frames the target frees its working buffers and keeps the picture, even if the model is unloaded.
`cx.remove_render_target` frees the picture too.
