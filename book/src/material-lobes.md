# Clearcoat, brushed metal and scattering

1. Open a PBR material in the asset browser. Select **High** to preview scattering. Rotate the sphere under a side light.
2. Click **Off** beside **Clearcoat** to enable it. Open the section. Set Strength to 1 and Roughness to 0.2. A tight reflection appears over the base finish. Drag a tangent-space normal map onto **Coat normal**. Try fine paint ripples over a smooth base. Use a flat map to remove the ripples. Try Normal X at 0.15. X and Y tilt the coat along the mesh tangent and bitangent. Zero follows the smooth mesh normal, even over a normal map.
3. For brushed metal, raise Metallic and set Roughness to 0.4. In **Anisotropy**, try Strength at 0.9. Turn Flow from 0 to 90 degrees to rotate the highlight. The mesh tangent gives the zero direction.
4. For a candle, set Metallic to 0. In **Subsurface scattering**, set Strength to 0.8. Select **Wax**. Drag **Radius (m)** to 0.06. Wax spreads all three channels. Try **Skin** to spread red farther than blue. Try **Marble** for a cooler edge. Hold Ctrl while dragging for smaller changes. Set the radius to zero to stop diffusion.
5. Light the candle from behind. Raise Transmittance to 0.6 for thin wax. For a thin closed mesh set Depth (m) just beyond the shell thickness. Sun shadows are sampled there. Check this in a sunlit scene. The studio lights cast no shadows, so Depth has no visible effect there. The default is 0.05 m. A large offset can skip nearby blockers. This control estimates backlighting without measuring thickness. Save and reopen the material.
6. To paint a mask, put white in the albedo texture’s alpha channel where light should scatter. Use black where it should stay sharp. Select **Mask** and choose **Albedo alpha**. Use opaque materials to keep black areas visible.
7. Toggle a section off and on to compare it. The switch keeps your settings. The JSON switches are `clearcoat_enabled`, `anisotropy_enabled` and `scattering_enabled`. Each defaults to true. Strengths default to zero.

A candle material can start this small.

```json
{
  "shading": "Pbr",
  "base_color": [0.9, 0.65, 0.38, 1],
  "metallic": 0,
  "roughness": 0.46,
  "lobes": { "scattering": 0.8, "transmittance": 0.6, "wax_mix": 1, "scattering_radius": 0.06 }
}
```

## Woven cloth

Give a coat or a banner threads that show when the camera is near.

```json
{
  "shading": "Pbr",
  "base_color": [0.10, 0.17, 0.36, 1],
  "metallic": 0,
  "roughness": 0.85,
  "lobes": { "weave": 0.6, "weave_threads": 190, "twill": true, "sheen": 0.5 }
}
```

`weave` is the depth of the threads from 0 to 1. `weave_threads` counts them across one UV unit and starts at 120. The pattern follows the UVs of the normal map and adds to that map. Give the model tangents. `twill` weaves diagonal ribs like denim. Without it threads cross over and under in turn. `sheen` lights the rim of the cloth. It can be used alone for velvet or wool.

The renderer stores weave and sheen at 12 bits each and keeps the full thread count.

The threads fade out while they are still about three pixels wide, so they do not shimmer in the distance. The surface gets a little rougher instead and keeps its colour. In the asset browser the same values are under **Cloth**. High and Medium draw them. Mobile and WebGL2 do not. Three draped cloths near a 1080p camera took 0.03 ms more on a desktop card.

## Soft edges on hair, leaves and fences

A material with an alpha cutoff has a hard edge. Thin strands break into dots. Switch on edges that are one pixel wide:

```rust
setup.smooth_cutouts = true;
```

Every stock material with `"alpha": { "Mask": 0.5 }` then keeps or leaves out each of the four samples of a pixel. Cards need no sorting and still write depth. Paint a short ramp in the alpha channel, not a hard step. The switch works on High, which has four samples. Medium and Mobile keep the hard edge. A game's own shader can return `cutout_samples(alpha, cutoff, uv)` as its `@builtin(sample_mask)`. Four heads of hair, two of them near, took 0.05 ms more at 1080p on a desktop card.

## Details

Set `coat_normal_texture` beside `base_color`. It takes a project-relative path. The importer stores the base and coat XY pairs together at the base resolution or higher. Both use the same UVs. Use matching dimensions to keep fine detail.

A tint-only material variant keeps both normals. If a variant replaces the normal map, the replacement material determines whether the map also supplies a coat normal.

Set `scattering_radius` from 0 to 1 metre. The default is 0.065. Set `wax_mix` to 0 for skin, 1 for wax or 2 for marble.

Other keys inside `lobes` are `clearcoat`, `coat_roughness`, `coat_x`, `coat_y`, `anisotropy` and `flow_degrees`. Set `transmission_depth` between 0 and 1 metre. Set `mask_albedo_alpha` to true to use the mask. Strengths run from 0 to 1. Normal offsets run from −1 to 1. The direct coat highlight uses at least 0.06 roughness. Use consistent mesh tangents for brushed metal. Mirrored UVs reverse the bitangent. A degenerate tangent falls back to a perpendicular axis. Turn Flow by 90 degrees for the opposite brushing direction. Omit the whole object to turn the features off.

| Preset | Direct lighting | Screen diffusion |
| --- | --- | --- |
| High | Coat, anisotropy, transmission and cloth | 16 taps on opaque and masked surfaces |
| Medium | Coat, anisotropy, transmission, cloth and wrap lighting | Off |
| Mobile and WebGL2 | Base PBR | Off |

High also reflects the environment in the coat and bends the probe reflection along the grain. Medium retains the base probe reflection. High filters direct diffuse light before ambient occlusion, fog and transparency. It keeps reflections and emission sharp. It filters horizontally and then vertically. The radius follows the camera projection up to 32 pixels. For a two-metre orthographic view at 720p, 0.05 m covers 18 pixels. The limit is reached near 0.089 m. Farther objects use fewer screen pixels in perspective. Medium softens the light boundary without sampling nearby pixels. Samples fade out across depth changes of 0.5% to 3%. Touching surfaces with the same profile can share light. The first visible scattering material allocates two RGBA16F textures (14.1 MiB at 720p). Transparent materials and separate transparent preview targets skip diffusion.
