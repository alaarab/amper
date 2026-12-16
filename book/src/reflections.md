# Reflections

Place a probe one metre above a floor at y = 0. Start with a blue sky so
you can check the probe before adding geometry. Save this scene as
`room.json`.

```json
{
  "room": {
    "transform": {"translation":[0,1,0],"rotation":[0,0,0,1],"scale":[6,3,6]},
    "components": {
      "reflection": {
        "resolution":{"kind":"px","value":{"Number":32}},
        "blend":{"kind":"m","value":{"Number":0.25}}
      },
      "sky": {
        "r":{"kind":"linear","value":{"Number":0.05}},
        "g":{"kind":"linear","value":{"Number":0.1}},
        "b":{"kind":"linear","value":{"Number":0.2}}
      }
    }
  }
}
```

Run `amper bake room.json --reflection room --out room.probe`. The entity
translation is the capture center. Its absolute scale gives the full
dimensions of the axis-aligned box, so this example has positive half-extents
of 3, 1.5 and 3 metres. Rotation has no effect. Choose a blend distance
from zero through the smallest half-extent and a power-of-two resolution
from 2 through 256.

The example captures only sky. In a populated scene, give each static
`mesh` component a `path` to its model and set its `static` boolean to true.
The baker traces those triangles with the scene's sky, point lights and
emissive materials. Use finite nonnegative linear RGB up to 65504. The
baker samples GGX directly against the scene for each rougher mip.
Use `--bounces` to set the path length (default 1, range 0 to 8).
Each reflection bake requires `--out`. Give each entity a separate file.
Draft uses 128 GGX samples per filtered texel. Use `--quality final` for 512.

Load the asset once before creating the renderer. For example, put
`room.probe` next to this source file and call `room` on your setup.

```rust
use amper_render::{ReflectionProbe, Reflections, RenderSetup};

fn room(setup: &mut RenderSetup) -> Result<(), String> {
    let probe = ReflectionProbe::decode(include_bytes!("room.probe"))?;
    let mut reflections = Reflections {
        sky: [0.01, 0.01, 0.01],
        strength: 0.35,
        roughness: 0.2,
        screen_space: true,
        ..Default::default()
    };
    reflections.add_probe(probe)?;
    setup.reflections = Some(reflections);
    Ok(())
}
```

The main view reconstructs normals from opaque depth. Screen tracing reads
roughness from stock PBR and visual shader materials automatically.
The view roughness controls probe-only rendering and serves as a fallback
for untagged surfaces. Custom opaque shaders can write roughness times
254/255 in alpha or write 1 to use the fallback. Leave `setup.reflections` at `None` to skip
the pass and its allocations. With screen tracing enabled, WebGPU marches a
ray through a minimum-depth pyramid and samples the opaque color on a hit.
Adjust `thickness` in metres if thin geometry leaks. Off-screen rays, misses
and rough surfaces use more of the local environment. WebGL2 always uses
the environment path.

The reflected ray exits the box at the point used to look up the cubemap.
The outer 25 cm of this box fade to neighboring probes or the sky. Keep
the floor inside that band’s inner boundary. Each view supports four probes total,
including nonoverlapping boxes.
Set blend to zero for a hard boundary.

## Timings

Three runs of this 32×32 example took 21.4, 20.4 and 20.4 ms on an Apple M4
with a debug build. These times include scene loading, CPU capture,
filtering, compression and file output.
The 492-byte asset expands to 65,520 bytes of RGBA16F
texels. Frame cost depends on screen size. Probe sampling takes one
fullscreen pass. Screen tracing adds an opaque color snapshot and one
depth pass per mip (11 passes at 1920×1080).

On the same M4 using Metal, a 720×720 offscreen view of the two-sided
fold in the screen-effects test took the following times per frame.
The setup used Medium, SSAO off, and the room probe above.

| Reflections | Median frame time |
| --- | ---: |
| Off | 1.30 ms |
| Probe only | 1.42 ms |
| Probe and screen tracing | 3.13 ms |

Each value is the median of three runs. Each run discarded 10 warm-up
frames and measured the median of the next 60. The debug build timed
frame encoding through GPU completion, without display or readback.
Screen tracing cost varies with ray length and how much of the screen
opaque geometry covers.
