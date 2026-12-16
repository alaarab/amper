# Check a material in a scene

1. Place a card above a white floor. Give it a texture with a transparent center.
   Set the material to `AlphaMode::Mask(0.5)` and enable `double_sided`.
2. Apply your visual shader with `setup.set_material_module(id, graph.material()?)`.
   Turn the card around. You should see the floor through the center from
   either side. Shine a sun through it and check for light in the shadow.
   Use `AlphaMode::Blend` for soft edges. Blended cards skip the shadow pass.
3. Put the card under a parent scaled to twice its width. Rotate the card
   45 degrees and move it past the edge of the view. The last corner should
   leave the frame before the card disappears.
4. Enable `ParticleSettings::lit` on a nearby billboard. Aim a spot at it.
   Turn the light away without moving it. The spot should stop lighting the
   billboard. Ambient light and sunlight can still reach it.
5. Follow [Reflections](reflections.md) to enable screen tracing. Compare
   two PBR tiles with roughness zero and one. The polished tile should
   reflect a sharper image. Change the texture alpha above the cutoff.
   The blur should stay the same. WebGL2 uses the probe fallback.
