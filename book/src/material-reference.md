# Compare materials under a moving light

1. From the repository root, run `mkdir -p .scratch/materials`.
2. Use an absolute output path so the test can find the folder.

   ```sh
   AMPER_LOBE_CAPTURE="$PWD/.scratch/materials" cargo test -p amper_render --test scene_pixels animated_material_reference
   ```

3. Open `sweep0.rgba`, `sweep1.rgba` and `sweep2.rgba` as 512 by 192 images with four unsigned bytes per pixel in RGBA order. The light moves from left to right. The camera stays fixed.
4. Compare the plain sphere on the left, the clearcoat in the middle and the brushed surface on the right. All three share the same base color and roughness. Change one [material setting](material-lobes.md) in `animated_material_reference` and run the test again.
5. Use High for the reference. On Mobile and WebGL2, check the base material without the extra lobes. For indirect light on these paths, [bake the probes](bake-probes.md) first.
