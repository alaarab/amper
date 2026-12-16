# Edit a material

1. Open the editor sample. Select **copper.material.json** in the file dock. Choose **PBR** for the full set of surface controls.
2. Click the orange square. Drag across the square for saturation and value. Drag down the rainbow for hue. The checkered strip changes alpha. Click a number or **Hex**, type a value and press Enter. Hex accepts six or eight digits. **Done** keeps the color as one undo step. **Cancel** restores it.
3. Click **Roughness** and type 0.25. Press Enter to apply, Escape to cancel or Tab to apply and advance. Drag horizontally to scrub. Hold Ctrl for smaller steps. **R** restores a saved value.
4. Click **Pick or drop** and choose a PNG or KTX2 from the project. You can also drag its tile from the file dock. Click **×** to clear a map.
5. Expand **Surface maps**. Separate metallic and roughness maps use red. A packed ORM map replaces both and links ambient occlusion unless you already chose a separate map. Its red channel stores occlusion, green stores roughness and blue stores metallic. Set a different occlusion texture afterward to override red.
6. Expand **Normal map** to adjust strength. Under **Emission**, choose a color above black and raise energy. Use **Ambient occlusion** to adjust shading in creases.
7. Open **Visibility**. Click the mode to cycle through Opaque, Blend and Mask. Mask has a cutoff. Disable back-face culling for a two-sided surface. Change **UV1** scale and offset to tile and move the maps.
8. Drag the bottom preview to check reflections. Try the plane for tiling. Choose **Low**, **Medium** or **High** to change preview quality. The native dock previews one mip per texture. WebGL2 omits the dock.
9. Choose **Undo** or **Redo** to review a change. **Save** writes the material file. **Revert** discards pending changes.

## Use a material in a game

1. Read the JSON bytes. Store texture paths relative to the project. Use a UV-mapped mesh with tangents for normal maps.
2. Call `amper_assets::material_file::apply(&mut model, mesh_index, primitive_index, &bytes, load)` before registering or packing the model. In `load(path, usage)`, resolve the path against your allowed asset roots. Return `Texture::from_bytes(name, usage, &data)`. Reapply to the original mesh on reload.
3. Set `shading` to `Pbr` or `Stylized`. The four `base_color` values and the `metallic`, `roughness` and `occlusion_strength` factors range from 0 to 1. Swatches show the channel values directly. The renderer multiplies texture samples by linear factors. Set `emissive` to three channels and use nonnegative `emissive_strength` and `normal_scale`.
4. Use `base_color_texture`, `normal_texture`, `emissive_texture`, `occlusion_texture` and either `metallic_roughness_texture` or the pair `metallic_texture` and `roughness_texture`. Use null to clear a path. The editor links the red channel of a packed map by writing its path to `occlusion_texture` too.
5. Set `alpha` to `"Opaque"`, `"Blend"` or `{"Mask":0.5}`. Set `double_sided` to true to disable culling. The two-element arrays `uv_scale` and `uv_offset` transform the first UV set.

## Check a texture

1. Use the filter in **Choose texture** to find an asset by path. Hover over a clipped name to see its path in the status line. If a slot says **Missing**, restore the file, pick a replacement or click **×** to remove the saved path.
2. Use matching dimensions for separate metallic and roughness images. The loader resamples roughness to the metallic resolution and builds one combined level. Supply a packed texture to keep an authored mip chain in the game.
3. Check subtle changes in the game too. The studio preview uses eight-bit channel factors, reduced UV precision and one texture level. The material file keeps the entered numeric values.
