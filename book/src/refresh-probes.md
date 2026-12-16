# Refresh a reflection after an object moves

1. Set up [reflection probes](reflections.md). Keep a clone of each probe when you call `add_probe`. The clone shares updates with the renderer.
2. Find the smallest world-space box that covers the object's motion. Call `probe.invalidate(min, max)` for each probe. Only boxes that intersect the motion need new faces.
3. Before drawing, call `reflections.refresh_probes(device, 1, capture)`. Start with one face per frame across all boxes. Measure frame time before raising this budget. A zero budget keeps the last complete image. WebGL2 skips updates.
4. In `capture`, save a snapshot of the scene for that box at face zero. Render all six faces from that snapshot in +X, -X, +Y, -Y, +Z, -Z order. Return each filtered face as little-endian RGBA16F bytes. Include every mip from full size down to one pixel.
5. Move a bright object across the room. With one dirty box and one face per frame, the reflection should change after six frames. Motion during capture queues another update. The viewer keeps seeing the previous complete cube while the next one fills.
