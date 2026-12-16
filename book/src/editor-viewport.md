# Preview a scene

1. Run `amper editor examples/editor/project.json studio.json` from the repository root.
2. Click a striped model. The yellow edge follows the selected mesh. Click beside an antenna to pick through the empty space. Select its tree row and press Enter to frame it.
3. Click **Perspective** to switch to **Ortho**. Choose **Top**, **Front** or **Side**. Drag with the middle mouse button to orbit. Hold Shift while dragging to pan. Roll the wheel over the scene to zoom. The arrow keys also orbit after leaving tree focus.
4. Click **Grid** to hide or restore the construction plane. Its spacing follows the zoom level. Red, green and blue mark X, Y and Z. Click **Lit** to cycle through unlit shading, triangle edges and lit shading. Wireframe shows back edges too. Large scenes share a triangle budget. Selected objects get twice the share. A message appears when the editor samples fewer triangles.
5. Switch **Environment** off to disable the scene background, ambient override and fog. Authored lights stay active. A preview sun lights scenes without a directional light.
6. Add an asset directory to `asset_roots` in your project file. Paths are relative to that file. Copy a glTF, GLB or ZPAK model there. Drag it from the browser or set the **Mesh** component's **asset** field. Save a new version of the model. The editor updates the drawing and pick triangles together.

## Connect a custom scene

1. Implement `SceneAdapter::render` for the entities you want to preview. Return a `RenderDescription` with a model path relative to an asset root. Set `tint` to multiply the material by an RGBA color. A missing model falls back to a box. A light on its own has a small gold marker.
2. Set `light` to a `SceneLight`. Give it a color, power and range. Directional lights shine along local negative Y. Spotlights shine along local negative Z. Set the cone half angle in radians. The first directional light casts shadows.
3. Return an `Environment` from `SceneAdapter::environment` to set the sky color, ambient light and fog density. Supply the environment at startup so the renderer allocates the fog resources. Changes to density and ambient light then appear as you edit.
4. Set `AMPER_EDITOR_PRESET` to `low`, `medium` or `high` before starting the editor. High is the default. Lower tiers reduce the light, shadow and wireframe budgets. The standalone host runs on desktop. Wireframe uses projected triangle edges and requires no GPU polygon mode. The desktop editor itself does not run in a browser. A WebGL2 host should disable volumetric fog and use the low edge budget.

## Try an adapter

1. Put `bobbin.glb` in a declared asset root. Add these methods inside your existing `SceneAdapter` implementation. Replace `stage/block` with your entity ID.

   ```rust
   fn render(&self, id: &str) -> Option<amper_edit::RenderDescription> {
       (id == "stage/block").then(|| amper_edit::RenderDescription {
           model: Some("bobbin.glb".into()),
           tint: Some([0.8, 1.0, 1.0, 1.0]),
           ..Default::default()
       })
   }

   fn environment(&self) -> Option<amper_edit::Environment> {
       Some(amper_edit::Environment {
           sky: [0.055, 0.08, 0.12],
           ambient: [0.42, 0.45, 0.52],
           fog_density: 0.004,
       })
   }
   ```

2. For JSON scenes, follow `examples/editor/scenes/studio.json`. Set `Mesh.asset` to an asset reference and `Mesh.tint` to a color. A `Light` takes a text `kind` of `point`, `directional` or `spot`, a color, numeric power and range, and a numeric `cone` for spots. Put one `Environment` on the root. Use colors for `sky` and `ambient` and a number for `fog_density`.
3. Use baked glTF, GLB or ZPAK geometry for a terrain or decal reference. A model takes precedence. The viewport does not generate height fields or project textures from these references.
4. If a box persists, check the message below the scene. Verify the path and its case inside the asset root. Check external glTF buffers and textures too. If the console reports a watcher failure, restore directory access and reopen the project. Copies share one loaded model. Removing the last reference releases the geometry and makes its slot available to another asset.
