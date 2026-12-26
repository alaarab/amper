# GPU particles

1. Create `embers.json` in an asset root. Start with a small CPU burst.
   To scale it up, add `gpu` and raise `count`. Keep the recipe alive long
   enough for the last child to fade.

   ```json
   {
     "recipe": "embers",
     "anchor": "point",
     "clock": "world",
     "priority": "minor",
     "life": 1.6,
     "layers": [
       {"burst": {
         "count": 4096,
         "life": [0.4, 1.2],
         "speed": [0.3, 3.6],
         "velocity": [0, 1, 0],
         "gravity": -1.2,
         "drag": 0.3,
         "size": [[0, 0.08], [1, 0.01]],
         "gpu": {
           "emission": {"ring": [0.15, 0.21]},
           "colors": [[0, 1, 0.8, 0.35, 1], [1, 1, 0.05, 0.002, 0.7]],
           "turbulence": 0.1,
           "trail": 0.05,
           "collision": true,
           "death": {"count": 2, "life": 0.3, "speed": 0.7, "size": 0.04, "color": [0.2, 0.6, 1, 1]}
         }
       }}
     ]
   }
   ```

2. Press F6. Choose the file with Left or Right. Pause with Space and
   restart with R. Press B to hide the guides. GPU slots include reserved
   children. The example uses 12,288 slots. Bounds conservatively include
   all launch directions. Use 1, 2 and 3 to compare quality levels.
3. Change `emission`. Omit it for a point. Try `{"sphere": 1}` for a filled
   sphere or `{"box": [1, 2, 1]}` for box half extents. Ring radii are
   inner then outer in metres on the local XZ plane. For a surface, supply local triangles as
   `{"mesh": [[[0,0,0],[1,0,0],[0,1,0]]]}`. The emitter weights triangles
   by area. Use metres for vertex coordinates. Up to 65,536 triangles fit.
4. Set launch velocity in local metres per second. Gravity acts along world Y.
   Size keys give age fraction and width in metres. Colour keys give age
   fraction and linear RGBA multipliers. Turbulence controls displacement
   in metres. Both curves use 65 evenly spaced samples. Without a gradient,
   alpha fades with the square root of remaining life. Trail sets the length of a straight streak in seconds.
   Each parent can spawn up to 16 children once per cycle. Use `emitter`
   instead of `burst` to repeat. Each cycle gets a new seeded direction.
   Stream children restart at the next death. Particles follow their anchor.
   Set `"world_space": true` inside `gpu` to leave them where they were emitted,
   for smoke behind a vehicle or sparks from a swinging blade. A particle keeps
   the position and rotation its emitter had when it left. A stream that was
   already running at the spawn starts at the first pose. The recipe keeps 64
   poses across the longest particle life, so a quick turn during a long life is
   rounded a little. Pausing the layer freezes its recorded pose. A move of
   more than 10 metres in one update counts as a teleport. Particles born
   before the jump stay on the old path.
   Drag slows launch velocity. Gravity keeps accelerating the particle.
5. Use `"blend": "alpha"` for smoke. This sorts within a layer by depth.
   Additive sparks skip sorting. Scene transparency uses the layer origin.
   Collision stops particles at a sampled crossing of visible opaque depth.
   The sweep checks 16 fixed intervals over a lifetime. Thin surfaces,
   hidden geometry and offscreen motion can miss. Moving the camera changes
   the depth samples. Keep the whole particle family within the collision budget.
6. Load the recipe with `Vfx::load_recipes`. Pass a fixed `SpawnParams::seed`
   to `Vfx::spawn` for repeatable launches. Keep gameplay layers on CPU by
   omitting `gpu`. Major, critical, state-bound and overlay effects stay on
   CPU. WebGL2, volumes, custom shaders and textures use the CPU path too.
   Swirl, pulse, area streams and explicit silhouettes other than core or
   glow also use CPU simulation. CPU bursts and streams keep up to 64
   particles and respect `world_space`. They ignore the rest of the GPU
   block and extra velocity. CPU volumes ignore `world_space` and
   support up to 1,024 particles. Consecutive CPU particles with the same draw settings
   sort as a group and keep their submission order within the group.

Load recipes before warm-up so the renderer can build the particle pipelines
when a layer and the device support GPU simulation. Particles simulated on
the GPU ignore the lighting and soft fade settings in `Vfx::set_particle_settings`.
They appear in the scene but are missing from the green channel of the
capture mask enabled by `RenderSetup::enable_vfx_capture`.

Changing the quality preset on the same device reuses uploaded effect textures.
Keep room for their original pixels in memory so a replacement device can reload them.

The shared slot budgets are 32,768 on Mobile, 262,144 on Medium and
1,048,576 on High. The first 0, 4,096 and 16,384 collision slots respectively
can sample depth. Up to 64 GPU layers share the frame. Alpha layers round
storage up to a power of two. Check `Vfx::gpu_particle_bytes` for resident
buffers. Run `cargo test -p amper_vfx gpu::tests::benchmark -- --ignored --nocapture`
to time six additive and three sorted alpha frames after warmup at 100,000
and 1,000,000 slots. Each frame waits for submission completion. Buffers
are released after two consecutive empty frames.
