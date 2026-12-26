# Cull hidden meshes

1. Pick solid walls that stay opaque. Leave doors, glass, foliage and moving props out. A proxy must fit inside the wall from every camera angle.
2. In the editor, select a wall. Choose **Add component** and pick **OccluderBox** or **OccluderQuad**. Set **Size** and **Offset** in local metres. The default centre is half a metre above the pivot to fit the built-in box. Set Offset to zero for a centred mesh. A quad lies in XY and ignores Z. The node transform moves and scales the shape. Clear **Enabled** to compare.
3. Cycle the viewport's **Lit** button through **Unlit** and **Wireframe** to **Occlusion**. Green lines outline the shapes. Shaded cells show where the CPU found full coverage. Check windows and doorways from both sides.
4. In game code, build the occluders once from a static world. Supply only permanent models with stock materials. This example takes models from a map keyed by model ID.

   ```rust,ignore
   let walls = world.bake_occluders(|_placement, id| models.get(&id));
   // After scene.clear() on each frame
   scene.occluders.append(&walls);
   ```

5. Rebuild after editing the world, changing opacity or reloading a model. The bake skips skinned models, multiple LODs and nonopaque materials. For a simpler wall, call `scene.occluders.cuboid(matrix)` or `quad(matrix)` with the world transform of a unit shape. To load saved editor shapes, call the scene reader with the IDs you draw. It skips hidden branches and disabled shapes.

   ```rust,ignore
   let proxies = amper_assets::occlusion::Occluders::from_scene_json(
       &scene_bytes, |id| visible_nodes.contains(id),
   )?;
   scene.occluders.append(&proxies);
   ```
6. Compare frame time and draw counts with and without the walls. Open landscapes can cost more to test than they save. `renderer.occlusion_view()` returns width, height and grayscale bytes. Black means unknown. High uses 160 by 90 cells, Medium and the WebGL2 fallback use 112 by 63, and Mobile uses 80 by 45. The buffer uses CPU memory only. The exported WebGPU build uses SIMD for this test and the WebGL2 build is scalar. See [Building for the browser](browser.md#one-target-two-graphics-backends).

Use forward depth with near at zero and far at one. The renderer keeps clipped bounds and skinned instances visible and tests shadows separately.

## Check a problem wall

1. If an object vanishes in a doorway, disable the proxy. Check its offset and shrink it inside the solid wall. Remove stale shapes after a model changes. Use the placement index in the bake callback to skip individual walls.
2. If a wall saves few draws, check the debug view. Faces crossing the near plane and cells spanning triangle seams leave gaps. Try smaller quads. Keep the triangles of detailed props out of the bake.
3. Check the material. Through-wall depth comparisons, stencil operations and depth bias bypass rejection. For custom vertex motion, declare enough vertex slack to enclose the whole effect.
4. Ship the [launcher](web-launcher.md) with both builds. It sends a browser without SIMD to the scalar WebGL2 build, which runs the same cell tests.

## Bake a scene

1. Select a permanent wall. Add **Occlusion** and leave **Static mesh** on. This opts the mesh into the scene bake. You can also use an enabled **OccluderBox** or **OccluderQuad** on its own. Leave moving objects out.
2. Save the scene. Click **Bake Occluders** below the viewport. With another node selected, open **Scene** and choose the same command. Watch the node count. Click **Cancel** during baking to keep the previous file.
3. Check the coverage in **Occlusion** view. The editor writes a text file beside your scene. For example, baking `room.json` creates `room.json.occ`. Keep the pair together.
4. Move a wall. The **Stale** badge warns you that the editor has stopped using the old bake. Live box and quad proxies still follow their nodes. Bake again or open **Scene** and turn **On save** on. This stores the project preference in `occlusion-on-save.txt` in the first scene root. Save the scene and let the bake finish before closing.
5. For a marker that must remain visible, clear **Static mesh** and enable **Ignore occlusion**. For an invisible wall that should still block visibility, enable **Occluder only**. Fit it inside solid scenery.
6. Load the saved scene and its prefabs with `JsonScene::load_checked`. Read the sidecar. Resolve imported models by scene node ID. The loader rejects a changed scene or model. On failure, keep drawing the original meshes and rebuild the bake.
7. Apply the bake after clearing each frame. Submit meshes by node ID. For static worlds, pass the mode for each placement after setting the world.

   ```rust,ignore
   let resolved = amper_edit::occlusion_inputs(&document)?;
   let bake = amper_render::occlusion::SceneBake::load(
       &resolved, &bake_bytes, |id| models.get(id),
   )?;
   // Each frame
   bake.apply(&mut scene);
   bake.mesh(&mut scene, "hall/marker", marker, transform, &look);
   scene.set_world(world);
   scene.set_world_occlusion(wall_index, bake.mode("hall/wall"));
   ```

Rebake scenes that use imported geometry after upgrading from 0.3.25 or earlier. Older bakes can hide objects through the back of a mirrored wall. Bakes made only from proxy shapes still work.

The resolved document is the bake boundary. Even unrelated edits can mark it stale. Save and bake again before exporting. A missing mesh or an occluder-only node without opaque faces stops publication. The editor keeps the old file and draws the original mesh while the bake is stale.
