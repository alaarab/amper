# Edit shader stages

1. Open the [Opal example](visual-shader.md). Click Vertex, Fragment, Light or Per light to focus its dependencies and filter the library. Choose All to return. Click the zoom percentage to return to 100%. Click the mini map to centre the view. Turn on Snap to move in steps of 16 units.
2. Drag with the middle button to select a group. Press C then V to copy and paste. D duplicates the selection. Drag a selected header to move the group. Z undoes one edit.
3. Right-click above a group and add a Frame. Move the frame header to carry nodes whose top left corners lie inside it. Add a Comment and press F2 to write a note.
4. Click + on a signal node to preview it. Leave room below the node. Previews show linear signals converted for display. Negative channels clip to black. A lighting preview shows the summed diffuse signal without stock specular or ambient light. Drag its output into empty space. Open a category or type part of a name, description or category. Use the arrow keys or wheel to move through matches. Press Enter. Press Tab before Enter to cycle through destination inputs. The first input is the default.
5. Add Texture. Select its header and click Browse textures. Choose a PNG or KTX2 from the graph directory. Use F2 for a subdirectory.
6. Add Vertex. Connect a small VectorParameter to Offset. It moves the mesh in world space. Start at zero on all three axes. Press F3 and enter `0,0.05,0`. The other sockets replace the world normal and UV. Offset disables bounds culling for the material.
7. Add Varying. Connect Normal to Value. Connect the result to a Mix input in the fragment graph. The renderer evaluates the normal at each vertex and interpolates it across the triangle. Use up to four such vectors.
8. Add Light. Connect a ScalarParameter to Diffuse or Specular to scale direct lighting. Keep PBR Output for the fragment surface. All three stages share the canvas.
9. For a custom response, add PerLight. Connect LightNormal and LightDirection to Dot. Connect Dot to the Value input of Step. Supply a ScalarParameter for Edge. Multiply Step by LightColor and LightAttenuation. Connect the result to Diffuse. This runs for each light. Unconnected lobes keep their stock response. Light still scales the sum.
10. To share a fragment result with either lighting output, add FragmentVarying. Press F2 to give it a unique name. Append `:float` to broadcast red, `:vec2` for XY with zero Z, or `:vec3` for all channels.
11. Press S to validate and save. Map timestamps are checked once a second. Reselect a file to force a reload.

## Change values while the game runs

1. Add a Parameter for colour, a VectorParameter for XYZ, a ScalarParameter for a number or a BoolParameter for a switch. Press F2 to name each one. Connect each to a stage. Press F3 to enter a number, a comma-separated triple or a linear #RRGGBB value. The sliders cover 0 to 1 for scalars and −1 to 1 for vectors.
2. Register the material as in the first tutorial. Build a set of overrides for the connected parameters. Omitted values use their saved defaults. For example, name the diffuse multiplier Strength and the offset Drift.

```rust,ignore
use amper_render::shader_graph::ParameterValue;
let values = graph.parameters(&[
    ("Jade", ParameterValue::Color([0.3, 0.9, 0.6])),
    ("Strength", ParameterValue::Scalar(0.8)),
    ("Drift", ParameterValue::Vector([0., 0.02, 0.])),
])?;
```

3. Each frame, call `let payload = values.payload(cx.scene)?;` before drawing. Pass it to `mesh_with_payload`. Reuse a payload for identical instances in the same frame. Register it again after the scene clears. The graph limit of 256 nodes still applies.

## Check the browser image

1. Install the wasm32-unknown-unknown Rust target, matching wasm-bindgen CLI and playwright-core. Set AMPER_CHROME to a Chromium executable with WebGPU support.
2. Run `bash crates/amper_render/tests/opal_parity.sh` from the checkout. It renders Opal, a staged variant and a pair of instances with separate overrides on WebGPU and WebGL2.
3. Check that mean RGB error stays at or below 2 out of 255. At most 1% of pixels may differ by more than 16 in any RGB channel.
