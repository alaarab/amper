# Paint a terrain

1. Save a grayscale PNG with 33, 65, 97 or more samples on each axis.
   Use 32 times the chunk count plus one, up to 4097. Use 16 bits for smooth hills.
   Columns run along +X and rows along +Z. The first pixel sits at the world origin.
2. Paint an RGBA PNG for every four layers. Red paints the first layer, green
   the second, blue the third and alpha the fourth. Use a second image for
   layers five through eight. Use up to eight images for 32 layers.
   Match their sizes above eight layers. Keep each within 2048 by 2048 pixels.
   Paint at least one of the first four layers everywhere for low quality.
   Empty pixels use the first layer.
3. Make a repeating RGBA tile for each layer. Use the same size for all tiles,
   up to 510 by 510. RGB is sRGB colour. Alpha is relief. Raised details
   win more of the blend where two painted weights overlap.
4. Save a JSON file beside the images. Keep the layer order fixed.
   Here each sample is half a metre apart. Black is two metres below zero.
   White is 30 metres above it. Each tile repeats every four metres.

   ```json
   {
     "heightmap": "hills.png",
     "spacing": 0.5,
     "elevation": [-2.0, 30.0],
     "splats": ["paint.png"],
     "layers": ["grass.png", "stone.png"],
     "tile_metres": 4.0
   }
   ```

   For WebGPU PBR, optionally add `"detail": ["grass-n.png", "stone-n.png"]`.
   Supply a matching linear RGBA tile for each layer. Put the tangent
   normal in RGB and roughness in alpha. The shader reads the normal's
   red and green channels. Mobile and WebGL2 skip these maps.
5. Load the file before you build the renderer. Give the terrain three unused
   model IDs per chunk. Pass `true` for `webgl2` on the fallback backend.
   All chunks and detail levels of a field share one shader.
   Use `manifest.json()?` to save edits with stable field order.

   ```rust,ignore
   use amper_assets::terrain::Manifest;
   use amper_render::{ModelId, terrain::{Landscape, Shading}};

   let manifest: Manifest = serde_json::from_slice(&bytes)?;
   let field = manifest.load(|name| Ok(std::fs::read(folder.join(name))?))?;
   let land = Landscape::register(&mut setup, &field, ModelId(100), Shading::Pbr, webgl2);
   ```

6. Call `land.draw(&mut scene, projection * view, eye)` after clearing the scene
   each frame. It skips chunks outside the camera and uses coarser triangles
   farther away. Skirts cover the gaps. For collision, call
   `field.height_at(x, z)`. It follows the full detail triangles and returns
   `None` outside the map.
7. Try `Shading::Stylized` for bands of sunlight. Set `setup.preset` before
   registration. High keeps full detail for three chunk widths, Medium for
   two and Mobile for one. At twice that distance the mesh takes every fourth
   sample. Mobile and WebGL2 use four layers and project from above.
   High and Medium on WebGPU blend three projections on steep slopes.
8. Run `cargo run -p amper_render --example terrain` on a desktop with a GPU
   adapter. Open `terrain.png` in the working directory. Add `-- --pbr` for
   physical shading or `-- --gl` to preview the reduced layer set.
