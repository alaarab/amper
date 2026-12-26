# Light a scene with a sky

1. Open **Environment** below the editor viewport. Choose **Physical**. Raise **Mie** to brighten the halo or **Rayleigh** to strengthen blue scattering. Both controls multiply Earth defaults from 0 to 20. Rayleigh uses an 8 km molecular column. Mie uses a 1.2 km aerosol column. The renderer applies exposure and tonemapping in linear light before the display conversion. Older gradient and HDR skies may look darker.
2. Rotate the first visible directional light. The sun follows its local +Y axis and uses its linear colour and power. Click **-1h** or **+1h** to take over the light. Noon is overhead. Click the hour to follow the light again.
3. Try **Gradient** to set the disk radius and zenith brightness. For **HDR**, put a 2:1 Radiance file directly in a project asset root. Use **+** to choose a file and **Reload** after replacing it. The map centre faces -Z and the top points up. The largest input is 8192 by 4096.
4. Click **Reload** to discard the preview. Click **Save** in the inspector to keep it. See [Share an environment](environment.md). The examples below show the `background` field of that file. Include the file and any panorama in your build.

   A physical sky at four in the afternoon looks like this.

   ```json
   {
     "sky": { "mode": "physical", "rayleigh": 1.0, "mie": 1.0 },
     "hour": 16
   }
   ```

   Omit the hour to follow the light. For a panorama use `{"sky":{"mode":"panorama","path":"courtyard.hdr"}}`. A gradient uses linear RGB values.

   ```json
   {
     "sky": {
       "mode": "procedural",
       "zenith": [0.05, 0.18, 0.55],
       "horizon": [0.84, 0.9, 1.0],
       "ground": [0.12, 0.09, 0.08],
       "radius_degrees": 2.0
     }
   }
   ```

5. Read the file once. Resolve panorama paths within your asset pack. Keep the loaded source between frames.

   ```rust,ignore
   use amper_render::{FrameInputs, LightingFrame, sky::SkyAsset};
   let asset: SkyAsset = serde_json::from_slice(&json)?;
   let source = asset.sky.clone().load(|path| pack.read(path).map_err(|e| e.to_string()))?;

   // After clearing the scene each frame
   let mut lighting = LightingFrame::default();
   lighting.sun.color = glam::Vec3::ONE;
   asset.apply_hour(&mut lighting.sun);
   scene.set_frame_inputs(FrameInputs {
       lighting: Some(lighting),
       ..Default::default()
   });
   scene.set_sky(&source);
   ```

   Target lighting takes precedence over scene lighting. If neither is set,
   the renderer uses its current frame inputs. Clearing the lighting override in
   `Renderer::set_frame_inputs` restores the setup lighting.

   For a scene with its own light and background, call `scene.set_reflection_sky(&source)` instead. Surfaces mirror the sky; the ambient light, background and fog stay yours. Extra views with their own target still show it as a normal sky.

6. Enable fog in the render setup for aerial perspective. Put a smooth metallic sphere against the horizon. Leave one of the four PBR probe slots free for the sky. With four local probes reflected sky uses spherical harmonics. An extra view with its own target reflects the sky of its own scene, on WebGL2 also through spherical harmonics.

High uses 64-pixel faces and up to 256 KiB for radiance. Medium uses 32 and 64 KiB. Mobile and WebGL2 use 16 and 16 KiB and evaluate scattering without the optical table. Panoramas use a separate background texture up to 4096, 2048 or 1024 pixels wide respectively. Views that show the same loaded source share it. Large HDR images can use hundreds of MiB during import.

A new resource bakes immediately. For animation, set the sun direction each frame with `amper_render::sky::sun(hour)`. The background follows immediately. Reflections and ambient light update together after six frames. When the sun moves over 15 degrees at once, as in a cut to another hour, they update in the same frame.

To fade a gradient or physical sky, load it again with slightly changed values each frame. The background follows immediately. Reflections, ambient light and the sky’s contribution to fog colour update together after six frames. A large jump updates all three immediately, even if the fade reverses.

The renderer compares the new sky with the previous frame. For a gradient, a jump is large if any colour channel changes by more than a quarter of the brightest channel in either sky, with a minimum threshold of 0.25. For the sun radius, `rayleigh` and `mie`, the threshold is a quarter of the larger of the two values, again with a minimum of 0.25. It also compares the new sky with the lighting in use and with a bake in progress, at twice these thresholds. A fade that lasts a second stays below them at 30 frames per second.
