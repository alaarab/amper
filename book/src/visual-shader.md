# Build a visual shader

1. To start empty, use a new file name in step 2. To follow this tutorial, copy `examples/editor/opal.shader.json` to `examples/editor/my.shader.json`.
2. From the checkout, run `cargo run -p amper_tools --bin amper -- editor examples/editor/project.json my.shader.json`.
3. Select Jade in the inspector. Drag the hue strip and then the colour square. Watch the sphere change. Scroll in the inspector to reach more parameters. The sphere runs the generated shader on the engine's PBR renderer. Set `AMPER_EDITOR_PRESET` to `low`, `medium` or `high` before launch to change its resolution.
4. Press Space, type Multiply and press Enter. Drag its header to move it. Drag empty space to pan. Roll the wheel to zoom around the pointer. Press Home to fit the graph or F to fit your selection.
5. Drag the output of Mix to A on Multiply. Add a Color node. Select it to set its RGB value, then connect it to B. Drag Multiply to Albedo on PBR Output. This replaces the old wire. Click an input to disconnect it.
6. Use Z to undo or Y to redo. Press S to save. Each node takes one line. Moving one changes only its position.
7. Load the JSON with `serde_json` and register the material at setup. Replace `id` with the model ID.

```rust,ignore
let graph: amper_render::shader_graph::Graph = serde_json::from_slice(bytes)?;
cx.render.set_material_module(id, graph.material()?);
```

Signals carry linear RGB. UV uses the first two channels. Texture samples the model's base map. For an unconnected UV socket it uses the mesh UVs. Time gives seconds on the engine clock. Connect unpacked tangent normals to Normal. Metallic, roughness and mix weight read red.

The generated shader uses the source material's alpha mode and sidedness with PBR shading on both WebGPU and WebGL2.

## Use maps and parameters

1. Put a PNG or KTX2 file next to the graph. Add Texture and select its header. Press F2, type the relative file name and press Enter. Escape cancels. An empty path uses the model's base map. The preview sphere has a white base map.
2. For a tangent-space normal map, connect Texture directly to NormalUnpack and connect the result to Normal. Use a linear texture here. NormalUnpack reads red and green and reconstructs positive Z. Use separate Texture nodes for color and normal data. Any other PNG is read as sRGB colour. For roughness, metallic or masks, use a KTX2 file with a linear (UNORM) format, which keeps its stored values. The graph normal replaces the mesh normal map and requires mesh tangents.
3. With named maps, load your material with `graph.material_with(|_id, name| load_bytes(name))?`. Supply a loader that returns `Result<Vec<u8>, String>` for project assets. The editor restricts maps to the graph directory and its children. Use up to four named Texture nodes.
4. Select a Parameter and press F2 to rename it. Use a unique name. For graphs with two or fewer live colour parameters, you can use inline overrides. For example, create `let tint = graph.payload(&[("Jade", [0.4, 0.8, 0.1])])?;` and pass it as the last argument of `scene.mesh_with_payload(id, Lod::Lod0, transform, &Look::default(), tint)`. For larger graphs, follow [Edit shader stages](shader-stages.md).
5. Press S to validate and save. Closing with edits asks you to save or close again to discard. Keep one PBR output and at most 256 nodes in version 1. The editor rejects cycles, including on disconnected branches. Unused expressions do not enter the generated code.
