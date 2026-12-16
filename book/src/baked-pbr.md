# Baked light on PBR materials

1. Start with the [static room](the-frame.md#baking-diffuse-light-for-a-static-room).
   Duplicate the floor entry as `wall`. Keep its mesh path and static flag.
   Set its translation to `[0,2,-2]` and rotation to `[0.7071068,0,0,0.7071068]`.
   This turns the square toward the lamp. Use a white sphere with a radius of
   0.3 metres. Set `shading` to `Shading::Pbr` and `metallic` to `0.0` on
   both models before registration.
2. Bake twice with the same lighting. Run
   `amper bake room.json --bounces 0 --out zero.agi` and
   `amper bake room.json --bounces 1 --out bounce.agi`.
   Zero bounces still includes visible sky and emission. Avoid adding the same sky again as ambient light.
3. Decode each file with `BakedGi::decode`. Call `layout().prepare_static` on
   the wall before registration. Use the same entity ID and placement as the bake.
4. Set `scene.baked_gi` to the first bake. Draw the wall with
   `scene.lightmapped_mesh` and the sphere with `scene.mesh`. Move the sphere
   from `[0,1,1]` to `[0,1,-1.5]` inside the room’s probe volume. Repeat with the second bake.
5. Compare the same camera frames. The wall samples the atlas. The sphere
   picks up nearby bounce light as its origin moves between probes.
   Set metallic to one on the receivers and replay the same bakes.
   The diffuse change disappears. Reflections still come from the sky and
   [reflection probes](reflections.md).

High, Medium and Mobile use the same diffuse weighting on WebGPU and WebGL2.
Material occlusion attenuates the baked light. Set `scene.baked_gi = None`
to turn it off. Keep the moving mesh origin inside the volume. Crossing
the boundary can remove the bounce abruptly. Each rigid mesh samples once
at its origin. Split long moving meshes if they span rooms with different light.
The static atlas stores color only, so a normal map cannot redirect its bounce.
