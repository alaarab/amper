# Projected decals

1. Run `cargo run -p amper_render --example decals` from the workspace root.
   Compare the two 1280 × 720 PPM files in `.scratch`. The camera stays fixed.

   ![Loading bay before projection](images/decals-before.png)

   ![Painted sign, hot scorch, wet floor, tracks, cracked paving and a striped crate corner](images/decals-after.png)

2. Register PNG or KTX2 images before creating the renderer. Use the same
   width and height for all layers. Register them in a stable order so saved
   layer numbers keep their meaning. Layer zero means no map. Register up
   to 256 layers. A missing layer or a wrong usage skips the whole stamp.
   The renderer expands compressed KTX2 images to RGBA8. It decodes sRGB
   color to linear eight-bit channels before filtering. Keep data maps linear.

   ```rust
   use amper_assets::TextureUsage;
   use amper_render::Decal;
   use glam::{Quat, Vec3};

   let bytes = std::fs::read("examples/assets/decals/sign.png")?;
   let sign = setup.decal_layer("sign", TextureUsage::Color, &bytes)?;
   ```

3. Submit the box each frame. Its local −Z axis points into the wall.
   The last argument gives the full width, height and depth in world units.

   ```rust
   let paint = Decal { albedo_map: sign, mask: 1, ..Default::default() };
   scene.decal(paint.placed(
       Vec3::new(-4., 1.53, -2.), Quat::IDENTITY, Vec3::new(1.82, 1.82, 0.28),
   ));
   ```

4. Use `TextureUsage::Color` for `albedo_map` and `emission_map`.
   Albedo alpha cuts out the whole stamp. Set `modulate` to a linear RGBA
   tint. Adjust `opacity` for all channels or `albedo_mix` for color alone.
   Raise `emission_energy` to brighten the glow. Emission adds to existing
   light. With no maps or constant channels the box has no effect.

5. On PBR surfaces, use `TextureUsage::Normal` for a tangent-space
   `normal_map` and `TextureUsage::Data` for `orm_map`. Red controls
   occlusion, green roughness and blue metalness. Use +Y tangent normals.
   The top of the image corresponds to local +Y. For a wet patch, lower
   green and keep blue near zero. Set `albedo_mix` to zero to keep the
   underlying paint. Stylized surfaces use color and emission only.

6. Set `fade` to the surface angle cosines at zero and full coverage.
   The default is `[0.1, 0.5]`. Equal values disable angle fading. Aim between two faces to wrap a corner.
   Set `upper_fade` and `lower_fade` from zero to one to soften the +Z
   and −Z ends as fractions of half the depth. Set `distance_begin` in
   world units and `distance_length` to the next stretch over which the
   mark disappears. A zero length disables distance fading. Distance is evaluated per fragment.

7. Call `scene.set_decal_receive_mask(0)` before submitting a character
   and its attachments. Restore `u8::MAX` afterwards. A receiver needs one
   bit in common with `mask`. After `set_world`, use `scene.set_world_decal_mask(index, mask)` for a static mesh by its index in `StaticWorldDesc`. Clear resets both overrides.
   Higher `order` paints last. Later submissions win ties.

8. In the live editor, choose **Decal** from the placement palette.
   Choose a nonzero map layer to see paint. The arrow points along local −Z. New boxes face down. Rotate them to
   face a wall. Move, rotate and scale the selected box. Enter layer numbers in the
   inspector. The active editor previews visible decals. The scene adapter must accept
   the Decal component. Outside the editor, call
   `editor::projected_decal(&entity)` and submit the returned stamp
   with `scene.decal` when drawing your document. Use the same layer order
   in the preview and runtime. Let the active editor submit those decals
   once. Provide a box pick mesh for entities without a model.

   The stock shaders call `project_decals` in `default_material.wgsl`.
   Custom material entry points must call the helper explicitly.
   Keep the returned alpha of your original surface. On a device with 16
   fragment texture slots, stock opaque passes have room for two extra
   textures and transparent passes have room for one.

9. Pick Mobile, Medium or High for 64, 256 or 1,024 visible boxes.
   Each of the 16 × 9 screen tiles keeps the top 39 boxes that overlap it.
   WebGL2 keeps eight boxes and uses color and emission only.
   Read `setup.decal_atlas_bytes()` for the RGBA8 array including mips.
   The nine example layers use 3,145,716 bytes. Each camera also reserves
   186,880 bytes for projector data and tile lists on WebGPU and 24,320
   bytes on WebGL2. Run `cargo test -p amper_render --test screen_effects
   decal_frame_time -- --ignored --nocapture` to compare a bare frame
   against grids of 256 and 1,024 visible textured stamps at 1280 × 720.
   Times include readback.
