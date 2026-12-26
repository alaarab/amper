# Draw a 2D canvas

1. Run `cargo run -p amper_2d --example canvas` from the workspace.
   Open `canvas.png`. The example draws a 320 by 180 landscape into a texture.
   Its readback helper expects a width divisible by 64. A game can draw straight
   to a surface and skip the readback.

2. Create a `Renderer2D` with your device, output format and two texture views.
   Pack sprites into one atlas. Put each normal map in the same rectangle in the
   second atlas. Use a linear format for normals. Red points right, green down
   and blue toward the viewer. Pass the first view twice if you use no normals.

3. Create a `Canvas` with the output size in pixels. Set the camera center to
   half that size to put the origin at the top left. X grows right and Y grows
   down. Call `camera.follow(target, seconds, viewport)` each frame. Set
   `limits` to the minimum and maximum world corners. A positive smoothing
   rate eases toward the target. See [Frame the player](#frame-the-player) for a
   dead zone and look-ahead. Set `pixel_snap` for integer zoom, snapped
   quad origins and nearest sampling. Use whole texel regions and integer scales.

4. Save this as scene.json. The two arrays in the region give its top left
   corner and size in texels. The pivot is a fraction of the drawn size.

   ```json
   {
     "nodes": [
       {
         "name": "coin",
         "transform": { "position": [80, 64] },
         "sprite": {
           "region": [[0, 0], [8, 8]],
           "size": [16, 16],
           "pivot": [0.5, 0.5],
           "tint": [1, 1, 1, 1],
           "normals": false
         }
       }
     ]
   }
   ```

5. Call `scene.reload(text)` on a default `Scene2D`. It keeps the previous
   scene if a reload fails. Each node can have ordered children. Rotation and
   skew use clockwise radians. Child Z adds to parent Z. Use `Node2D::visit`
   to get each absolute transform. To animate a sprite, replace its sprite
   field with an animation containing the sprite, columns, frames, fps and
   looping. Frames run across each row. Negative fps plays backward.
   See [Time each frame](#time-each-frame) for uneven frames and events.

6. Submit the scene each frame. A smaller scroll factor moves distant scenery
   more slowly. Set fixed for a HUD. Give each layer a unique order. Larger
   orders draw last. Within a layer, larger Z draws last. Enable Y sorting
   to draw lower origins last at equal Z. Ties preserve submission order.
   A node with Y sorting enabled sorts its own sprite with its children.
   Nested enabled nodes share the sort. A disabled child keeps attachments
   together at its origin, even when the layer sorts by Y.

   ```rust
   canvas.clear();
   let mut world = canvas.layer(CanvasLayer {
       y_sort: true,
       ..Default::default()
   });
   world.scene(&scene, elapsed_seconds);
   ```

7. Add a light with `world.light`. Lower `canvas.ambient` before borrowing the
   layer to see shadows. Pass a closed outline to `world.occluder` without
   repeating the first point. Lights affect the whole canvas. Use a separate
   canvas for an unlit overlay. Use uniform camera zoom for circular lights.
   High takes 16 lights and 128 edges, Medium 8 and 32.
   Low takes 4 lights and skips shadows. The lights that cover most of the view win. When
   some are left out, the last few that are drawn fade. Check the counts returned by draw.

8. Use `nine_patch` for panels. Margins run left, top, right, bottom.
   Use `polygon` for simple closed outlines and `line` for thick
   segments. Give `burst` an amper_vfx particle recipe, seed, age and sprite.
   The CPU samples a single burst in pixels. The sprite supplies the shape.
   All draws use straight alpha, including particles.

9. Call `renderer.draw` with the device, queue, encoder, target, load operation
   and mutable canvas. Encode multiple canvases before submission. Each draw stages a separate upload.
   After submission the renderer reuses up to four upload buffers as their copies finish.
   It keeps its destination buffers between frames. Use the default WebGPU feature or select
   `--no-default-features --features webgl2` for a WebGL2 build.
   Run `cargo test -p amper_2d --example canvas batch_50k -- --nocapture`
   to measure packing and draw time on your machine.

## Time each frame

1. Give a node a `clip` instead of an animation. Each frame names a cell of the sheet, counted along the
   rows from 0, and its time in milliseconds. A cell can appear more than once.

   ```json
   "clip": {
     "sprite": { "region": [[0, 0], [16, 16]], "size": [16, 16], "pivot": [0.5, 0.5],
                 "tint": [1, 1, 1, 1], "normals": false },
     "columns": 4,
     "frames": [
       { "cell": 0, "ms": 250 },
       { "cell": 1, "ms": 60, "event": "swing" },
       { "cell": 2, "ms": 400 }
     ],
     "looping": false
   }
   ```

2. Read the events in your update. Pass the clip's elapsed seconds before and after the step. A frame's event
   is reported once when the frame starts, also when a long step skips the frame.

   ```rust,ignore
   for event in clip.events(before, now) {
       if event == "swing" { play_swing(); }
   }
   ```

3. Without a scene, draw `clip.at(seconds)` with `painter.sprite`. `clip.duration()` is the length of one pass.

## Frame the player

1. Keep a `CameraFollow2D` beside the canvas and call it instead of `camera.follow`.

   ```rust,ignore
   let mut framing = CameraFollow2D::new(Vec2::new(80., 48.), 0.4);
   framing.update(&mut canvas.camera, player, seconds, canvas.viewport);
   ```

2. The first value is the dead zone in screen pixels. The camera stays still while the player moves inside this
   box. The second value looks ahead: the camera shows where the player will be after 0.4 seconds.
3. `look_ahead_limit` caps the distance at 128 world pixels on each axis. Set its Y to zero for a side view that
   should not move with every jump. `look_ahead_smoothing` is the rate at which the view turns.
4. The camera's `limits` and `smoothing` still apply. Call `framing.reset()` after a teleport.

## Check the browser build

1. Install the wasm32-unknown-unknown Rust target and the wasm-bindgen CLI
   version pinned in the workspace.
2. Build the example and generate its JavaScript bindings.

   ```sh
   cargo build -p amper_2d --example canvas --target wasm32-unknown-unknown
   wasm-bindgen --target web --out-dir demo target/wasm32-unknown-unknown/debug/examples/canvas.wasm
   ```

3. Save this as demo/index.html. Serve the directory on localhost. When the
   frame is submitted the tab title changes to rendered. Check the visible
   canvas separately after the browser composites the frame.

   ```html
   <canvas id="canvas"></canvas>
   <script type="module">
     import init from "./canvas.js"
     await init()
   </script>
   ```

4. For WebGL2, add `--no-default-features --features webgl2` to the Cargo
   command. Regenerate the bindings and refresh the page.

## Measure a frame

Run the canvas example tests with `--nocapture`. The batch test first checks
50,000 separate pixels. It then draws 50,000 overlapping 8 by 8 sprites on
a 256 by 256 target. The lighting test draws the landscape with three lights and 32 occluders
at each preset. Each measurement discards a warm-up frame and reports five
samples. They include upload, drawing and queue completion. Readback runs
separately. The debug regression limit is a median below 250 ms on a shared
software adapter. Measure your release build on target devices for gameplay.

Read `Stats` after drawing. It reports draws, bytes written, buffer capacity
and skipped occluders. A 50,000-sprite batch writes 4,010,784 bytes. Shadow
budgets stop before the first polygon that does not fit. A closed outline
must have at least three vertices.
