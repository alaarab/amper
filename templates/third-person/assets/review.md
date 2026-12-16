# Saffron station

A round courier penguin with a swept crest, oversized flight goggles, a gold scarf and orange paddles should read from either side of the camera.

Use the front and side views in tests/art/bobbin/reference.png as the benchmark for simple contours and clear eyes. Target 1.2 m tall, two heads, 120 pixels, under 6000 triangles and eight bones. Reserve a quarter of the silhouette for scarf and team trim. Keep dark ink, turquoise, warm white and saffron across the station.

## Review record

Pip exports with 4,736 triangles, eight bones and four clips. The crest adds about 20 cm to the target height. The artist benchmark is the front and side reference above.

1. Round one failed at silhouette (6). Added a swept crest, framed lenses, two scarf tails and a separate scarf bone.
2. Round two scored silhouette 7, form 7, face 8, surface 7 and motion 6. The walk now covers 84 cm in 18 frames and the run covers about 107 cm in 10 frames. The controller advances the cycle by distance travelled.
3. Round three scored silhouette 8, form 7, face 8 and surface 6. The reviewer stopped before motion and in-game scoring. The game shader now darkens feathers, adds highlights to the lenses and gives the scarf a diffuse woven finish. These final changes have no independent pass.

The Blender workbench previews show palette colours. The game applies the final surface response in the plumage fragment shader.
