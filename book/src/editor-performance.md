# Check editor performance

1. Run `cargo test -p amper_tools desktop_drag_budget -- --ignored --nocapture`.
2. Read the median and worst frame time for each scene. The first scene has 10,000 objects. Dragging moves one object. The second scene changes a light on an object with 200 components. Each run measures 32 updates. The CPU median must stay within 16 ms.
3. Set `AMPER_DRAG_GPU=1` and repeat to include drawing. Compare submission time with the wait for the GPU. Software rendering can make that wait long.
4. On Linux with Vulkan and lavapipe, run `MESA_SHADER_CACHE_DISABLE=true cargo test -p amper_client --features dev persistent_pipeline_timing -- --ignored --nocapture`. Compare the cold and warm medians. Each pair uses two fresh devices. Only the second device loads the file saved by the first. The counter adds time spent creating pipelines across threads. A driver can export a cache without saving any work.

## Check a material

1. Switch between Mobile, Medium and High. High uses HDR and four samples per pixel. The other presets use 8-bit colour and one sample. WebGL2 uses a texture for joint data and reduces High to Medium.
2. Check the log for the shader error if a model switches to the stock material. Browser WebGPU may show the stock material while it checks the new pipelines. Browser WebGL2 reports a rejected pipeline when the material is first drawn.
3. Fix the shader and reload it. A failed live edit keeps the previous working shader.

The editor reports the upper middle frame after sorting all 32 times. On a Linux software renderer the cold and warm Vulkan files both held only 96 bytes of headers. Check the exported size before attributing a faster run to the cache.

Watched reload requires a native development build on a backend other than GL. For a browser or GL build, rebuild the application with the corrected shader and restart it.

A failed custom shader uses the stock material. It follows the first main pass for face culling and transparency. Stock shadow masks are recognized. Custom masks, outlines and other extra passes can disappear until the shader is fixed.
