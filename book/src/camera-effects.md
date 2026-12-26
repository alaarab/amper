# Focus, motion and scaling

1. Set the main camera's view matrix in `FrameGpu.view`. Use metres for world
   distances. Set `FrameGpu.render_scale` to 0.75 to draw the scene at three
   quarters of the display width and height. The renderer clamps the scale
   between 0.5 and the preset ceiling (1, 0.85 or 0.7). UI stays full size.
2. Set the effects on your scene. They start disabled and stay set until you
   change them, so set them once and again when a player changes a setting.
   `RenderSetup::camera_effects` holds the starting values.

   ```rust,ignore
   use amper_client::render::{CameraEffects, DepthOfField, Preset};

   cx.scene.set_camera_effects(CameraEffects {
       dof: Some(DepthOfField {
           focus_distance: 4.0,
           aperture_f_number: 2.0,
           focal_length_mm: 50.0,
           bokeh_quality: Preset::Medium,
       }),
       shutter_angle: 180.0,
       taa: true,
       sharpening: 0.25,
       spatial_upscale: true,
       object_blur_only: false,
   });
   ```

3. Put a subject four metres in front of the camera. Move another object
   closer or farther away. Lower the f-number to soften out-of-focus edges.
   The lens assumes a 24 mm sensor height. Match the focal length to your
   projection. The preset caps disk samples at 6, 12 or 24 on Mobile, Medium
   or High.
4. Pan across an edge. A 180 degree shutter covers half a frame of motion.
   Set it to zero to stop blur. Set `object_blur_only` to keep the scene
   sharp while the camera moves and blur only draws inside
   `scene.with_motion_id` ([Animated motion](animated-motion.md)). Call
   `cx.scene.cut_camera()` on the first frame after cuts and teleports.
   This clears motion, temporal anti-aliasing, ambient occlusion and volumetric
   fog history even when the resolution stays the same, but automatic exposure
   goes on adapting from the shot before. A cut during a debug view also clears
   history before the next normal frame.
   Rigid transforms and skinned poses supply object motion. Custom
   vertex offsets and transparent layers have no separate
   vectors and use the opaque surface behind them.
5. Turn on TAA for subpixel jitter and history rejection. Adjust sharpening
   between zero and one. Spatial upscale uses edge-directed sampling and
   contrast sharpening inspired by FSR1. It works without TAA.
6. Read `renderer.camera_texture_bytes()` after a frame to check the extra
   texture budget. WebGL2 caps focus blur at six samples, skips motion blur
   and uses FXAA without jitter when you request TAA.
   When more animated characters need a larger pose texture, the browser shell
   frees the old texture after submitting the frame.

## Tune a shot

1. Set a 50 mm lens with a 24 mm sensor height. For a perspective projection,
   use a vertical field of view of `2.0 * (12.0_f32 / 50.0).atan()` radians.
   Aperture changes focus blur only. Set exposure separately.
2. Place three objects at 2, 4 and 8 metres. Move focus from 2 to 8 metres
   over several frames. Changing focus preserves history. The blur radius
   stops at 12 internal pixels or 9 percent of the scene height, whichever
   is smaller. Thin surfaces can show gaps at a depth discontinuity.
3. Move an opaque mesh across the frame. Shutter travel stops at 32 internal
   pixels. Reset history before drawing the first frame after a cut. That
   frame gets no motion blur or history blending.
4. Start with sharpening at zero. When both TAA and spatial reconstruction
   are enabled, the renderer sharpens only during reconstruction.
5. Use [motion IDs](animated-motion.md) when characters enter or leave.
   The shutter tracks two directions per 16-pixel tile. Crowded crossings
   with more directions can lose part of a streak. Changing resolution
   clears history. At native resolution spatial scaling skips sharpening
   unless TAA is active.
