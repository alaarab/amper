# Grab a ball in VR

## Try the PC scene

1. Install a Vulkan driver and an OpenXR loader. Select your headset's active
   runtime. It needs Vulkan 1.2, `XR_KHR_vulkan_enable2`, stereo views and
   an sRGB color swapchain. The Rust `openxr` crate uses MIT or Apache-2.0.
   The headset runtime, `amper_xr::native`, is not available on macOS and iOS,
   where Amper draws with Metal. The other types of `amper_xr` compile there.
2. Start the headset. Run `cargo run -p amper_xr --example grab`.
3. Reach for the orange ball. The cyan and purple markers follow your grips.
   Squeeze either controller within 18 cm of the center. Use select on a
   simple controller. Move your hand and release. The ball falls and bounces.
   The example ends after ten minutes or when the runtime exits.

## Connect a scene

1. Open `amper_xr::native::Headset` with a preset. Low, medium and high use
   50%, 75% and 100% of the recommended width and height. Pass `true` for
   alpha passthrough. Unsupported blend modes return an error. Draw transparent
   backgrounds for this mode. Vendor camera layers are separate.
2. Use `headset.device()` and `headset.format()` for your pipeline. Set
   `multiview_mask` to `amper_xr::multiview(device)`. With a mask, index the
   two camera matrices by WGSL `view_index`. Otherwise use the eye passed
   to `Scene::draw`. The example shows both paths.
3. Set `headset.origin.0` to a rigid world transform. One unit is a metre.
   Y points up. Forward is negative Z. Stage space uses the floor. Local
   fallback uses the runtime's tracking origin. Check `floor_relative()`.
   The sample adds 1.55 m for local space. Use the player's measured height.
   The headset applies valid origin changes at their predicted display time.
   Handle `Scene::recentered` to recalibrate when the transform is missing.
4. Implement `Scene::update`. Read `frame.camera.head` and the left and
   right controllers. Invalid poses are absent. The 26 optional joints use
   OpenXR hand order. Call `frame.apply(input, [left, right])` with two
   dedicated Amper action IDs on every update. This also releases lost grips.
   Read `focused` before accepting gameplay input. Only upload GPU data when
   `renderable` is true. For depth testing create a two-layer depth texture
   with `headset.size()`. Wrap it with `StereoTarget::new` for `Scene::depth`.
5. Call `tick` each frame. Yield briefly on Idle. On Exit or error drop the
   headset. For shutdown call `request_exit` while running and keep ticking
   through STOPPING. The runtime controls frame pacing.

## Define game actions

1. Use `Headset::open_with_actions` instead of `open` to replace the demo set.
   Give each action a unique lowercase name. Bind a profile, action, hand
   and component. The engine adds `/interaction_profiles/` and
   `/user/hand/left/` or `/user/hand/right/`. Use `both` for a shared binding.

   ```rust
   use amper_xr::{Preset, native::{ActionMap, Headset, Kind}};
   let touch = "oculus/touch_controller";
   let simple = "khr/simple_controller";
   let map = ActionMap {
       name: "travel",
       actions: &[("move", Kind::Vector2), ("power", Kind::Float),
                  ("jump", Kind::Boolean), ("aim", Kind::Pose),
                  ("grip", Kind::Pose), ("buzz", Kind::Haptic)],
       bindings: &[
           (touch, "move", "left", "input/thumbstick"),
           (touch, "power", "right", "input/trigger/value"),
           (touch, "jump", "right", "input/a/click"),
           (touch, "aim", "both", "input/aim/pose"),
           (touch, "grip", "both", "input/grip/pose"),
           (touch, "buzz", "both", "output/haptic"),
           (simple, "jump", "right", "input/select/click"),
           (simple, "aim", "both", "input/aim/pose"),
           (simple, "grip", "both", "input/grip/pose"),
           (simple, "buzz", "both", "output/haptic"),
       ],
   };
   let mut headset = Headset::open_with_actions(Preset::Medium, false, map)?;
   ```

2. `Frame` now owns its action maps. Borrow it or call `clone()` where you
   previously copied it. Use `..Frame::default()` in mock frame literals.
   In `Scene::update`, match `frame.actions[0].get("move")` against
   `Some(amper_xr::Value::Vector2(stick))`. Use index 1 for the right hand.
   Read `Value::Boolean`, `Value::Float` and `Value::Pose` the same way.
   Poses include the world origin. Treat missing inputs as inactive each
   frame. The demo reads a Boolean named `grab` and a pose named `grip`.
3. After a focused tick, call `headset.pulse("buzz", 1, 0.4, 50)?` for
   50 ms on the right hand. Amplitude runs from 0 to 1. Use zero ms to stop.

## Enter VR in a browser

1. Serve `crates/amper_xr/webxr.mjs` and your page over HTTPS or localhost.
   Reserve a canvas for WebGL2. The normal page can keep using WebGPU.
2. Import `enterVR` and call it directly from a button handler.

   ```js
   import { enterVR } from "./webxr.mjs";
   button.onclick = async () => {
     const session = await enterVR(canvas, {
       preset: "medium",
       update({ head, controllers }) {
         game.track(head, controllers);
       },
       draw(gl, eye, projection, view) {
         game.drawEye(gl, eye, projection, view);
       },
     });
     stop.onclick = () => session.end();
   };
   ```

3. Supply your game's tracking and draw functions. Each eye has a viewport
   and WebGL projection. Poses are column-major matrices in local-floor or
   local space. Read `floorRelative` to tell which one. A disconnected side is null. Hand joints follow WebXR order.
   Forward grip and grab to your game's input bridge. Use `onReset` for
   reference-space changes. The callback receives a matrix or null. Each eye
   gets its own scissor. Set other GL state in your draw callback. In an
   iframe grant the page `xr-spatial-tracking`. Handle rejected entry
   by leaving the regular page active.

4. To replace the browser demo set, pass `profiles` to `enterVR`.
   Keys are WebXR input profile IDs. The first match in the source's
   preference order wins. For separate sides, wrap the bindings in
   `{ left: { ... }, right: { ... } }` inside a profile. Use `"*"` as a fallback. For example, map
   an xr-standard gamepad as follows.

   ```js
   const profiles = {
     "oculus-touch-v3": {
       move: ["vector2", 2], power: ["float", 0], jump: ["boolean", 4],
       aim: ["aim"], grip: ["grip"], buzz: ["haptic", 0],
     },
     "*": { jump: ["boolean", 0], aim: ["aim"] },
   };
   ```

5. Read `controllers[0]?.actions.move` for axes 2 and 3. WebXR returns raw
   axes, usually negative Y for forward. Boolean and float use a button
   index. Aim uses target ray space. Grip uses grip space. On a jump,
   call `controllers[1]?.actions.buzz?.(0.4, 50)`. The promise returns
   false if no actuator is available. Handle browser rejections.
6. For AR pass `mode: "immersive-ar"`. Set `requiredFeatures` and
   `optionalFeatures` to arrays of feature names. List preferred spaces
   in order, such as `referenceSpaces: ["bounded-floor", "local"]`.
   Request the corresponding features when entering. Entry fails if
   no listed space is available.

## Check a build

1. Run `cargo test -p amper_xr --all-targets` on a Vulkan machine. A software
   Vulkan adapter works. Mock frames exercise tracking loss, asymmetric
   projection, grabbing and eye readback. Run `node --test crates/amper_xr/webxr.test.mjs`
   for browser lifecycle checks. To capture the software render, set
   `XR_CAPTURE` to an absolute directory before running the Rust tests.
   Each RGBA file holds two 384 × 384 images with the left eye first.
   The near ball should sit farther right in the left image.
2. On a headset verify the floor, eye order, scale, focus loss, recentering,
   both bindings, hand joints and restart. Check passthrough on a runtime
   advertising alpha blending. Repeat browser entry and exit on a WebXR device.
3. Check compositor timing against the refresh rate. At 90 Hz the budget is
   11.1 ms. Each stereo color image costs width × height × 8 bytes before
   driver padding. Multiply by the runtime's image count. Lower the preset
   if memory or time runs short.

## Recover after a frame error

1. Stop drawing if `tick` reports an error. A timeout can leave a swapchain image waiting. The headset rejects further frames.
2. Drop the headset and resources tied to its device. Check the active runtime, then open a new headset and rebuild the scene resources.
