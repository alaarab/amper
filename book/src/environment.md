# Share an environment

1. Open **Environment** below the viewport. Choose **Physical**. Use **-1h** and **+1h** to move the sun. Click the time to follow the scene light.
2. In the right inspector, click a section. Use **−** and **+** to edit a value. Try **Tonemap** and set **Exposure EV** to −1 to halve the light. Open **Fog** and set **Density** to zero to see the sky without haze.
3. Click **Save** in the inspector. For `studio.json`, this writes `studio.environment.json` beside the scene. **Reload** discards the preview and reloads the file. Save refuses to overwrite a newer edit. Old `.sky.json` files load when the new file is absent.
4. To share the file, select a node in another scene in the same folder. Choose **Add component** and **WorldEnvironment**. Set **environment** to `studio.environment.json`. Save the scene and reopen it. Use one world component per scene. Saving edits to a shared resource changes it for every user of the file.
5. To override the world, add **Camera** to a node. Give each camera a different `.environment.json` filename. Select the node to preview it automatically. Open **Environment**, choose a sky and save. Enable **current** on one camera and save the scene to use that camera on startup. A missing camera file inherits the world. Click **Edit world** to return. Switching resources keeps drafts until you close the editor. Reload discards the current draft.
6. Reopen the scene after changing auto exposure, bloom allocation, SSR, occlusion, SSIL or volumetric fog. The editor builds these passes from the current camera at startup, or from the world when no override is active. Selecting another camera previews its sky, fog, ambient light and grading using those passes. SSIL needs GTAO. GI and SDFGI store intent for future backends.
   Turn off `reflected_light` to stop surfaces from mirroring the sky. Local reflection probes and screen-space hits stay.
7. In a game, deserialize the file as `amper_render::environment::Environment`. Put it in an `Arc` on `WorldEnvironment`. Call `world.resolve(camera_override)` for each view. Call `effects.configure(&mut setup)` before creating its renderer. Cache the source from `background.sky.clone().load(...)`. Each frame call `submit` with a fresh sun before setting frame inputs.

## Reflect the sky in your own shader

A custom material can call `image_reflection(ray, roughness)` for sky radiance
along a unit ray, or `image_specular(normal, view, f0, roughness)` for the share
a surface sends to the eye. Use 0.04 for the `f0` of paint, stone and cloth, and
the base colour for metal. `sample_sh(normal)` gives diffuse light from the same
sky. The engine adds these functions, and one texture slot, only to shaders that
call them. They work on every quality level and on WebGL2.

High supports the volumetric grid on capable devices. Medium and Mobile use analytic fog. WebGL2 uses analytic sky scattering, SSAO in place of GTAO and probe reflections in place of screen tracing.
