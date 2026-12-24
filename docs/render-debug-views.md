# Render debug views

Set `Settings::debug_view` for a client session. In `Game::present`, call
`cx.set_debug_view(view)` to override it for the current frame. Render-only
callers can set it on the main `Scene`. The default is `DebugView::Off`.

In the web shell, append a mode to the URL, for example `?view=world-normal`.
The command below captures headlessly with an adapter that uses
`golden::render_command`.

```sh
amper golden <scene-dir> --game <adapter> --backend lavapipe --view shadow-map-0 --out <dir>
```

The command saves `<scene-id>-<mode>.png` for each manifest. An adapter with
its own argument parser can accept `golden-render <manifest> <output.png>
<backend> --view <mode>` and pass the selection to `golden::render_scene_view`
or set `InitCx::settings.debug_view` on its own headless client. `--view off`
runs the standard beauty comparison. A FLIP comparison of an isolated term
needs a reference capture of the same term using the same display mapping.

| Mode | Value shown |
| --- | --- |
| `albedo` | Linear base color after the material’s tint or dye |
| `world-normal` | Shading normal in world coordinates, encoded as `n * 0.5 + 0.5` |
| `shadow-factor` | Material shadow attenuation, with white fully lit |
| `direct-diffuse` | Diffuse contribution from direct lights after shadow attenuation |
| `direct-specular` | Specular contribution from direct lights after shadow attenuation |
| `ambient` | Ambient contribution, including spherical harmonics |
| `emission` | Emissive radiance |
| `ao` | Material ambient visibility, multiplied by screen-space AO when enabled |
| `shadow-map-0`, `shadow-map-1` | Near and far tiles of the live caster depth atlas. Black is clear or an unavailable cascade. Brighter pixels are nearer to the light. Depth is displayed with eight bits. |

The material views keep the opaque pass’s geometry, depth, stencil, MSAA
resolve, render scale, bilinear upscale, and output color-space conversion.
Direct diffuse, direct specular, ambient, and emission compress linear
radiance as `rgb / (1 + max(rgb))` before conversion. Albedo, normals, and
the scalar views display values in the 0–1 range directly. AO also keeps the
normal and depth work required by the configured SSAO pass. Shadow-map views
keep the caster pass and display one square atlas tile at output resolution.
Diagnostics bypass the game grade, LUT, exposure, vignette, bloom, outlines,
silhouettes, transparency, VFX, multiply effects, and UI.

Custom opaque materials can set `MaterialPass::debug_terms` to a WGSL
function with signature `fn(v: Fragment, front: bool) -> DebugTerms`.
Share the forward shader’s visibility and lighting calculations with this
function. Custom materials without a hook show magenta in the material
views. Their shadow maps still use the original caster shader. The stock
material is unlit in the main view and reports its additive point-light
diffuse contribution. Its specular, ambient, and emission contributions
are zero and material AO is one.

Material diagnostics reuse the three opaque bind groups and store the
selection in an unused lane of the existing 1,792-byte frame uniform.
They add zero uniform and texture bindings to the opaque shader. The
shadow display uses one depth texture, one comparison sampler, and one
16-byte uniform. Diagnostic pipelines are created on their first use,
after startup prewarming, and that frame waits for them. A native game whose
players can open a view calls `cx.render.warm_debug_views()` beside
`cx.render.prewarm(&[])` in its constructor. The warm-up then builds the
material ones.
