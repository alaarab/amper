# 0.3 ownership map

This historical plan describes the 0.3 work. For current branches see [Releases](releases.md).

Work ran in parallel on `v03/<name>` branches. Each branch belongs to one area. Each area has one integrator that merges its branches into `release/0.3-<area>`, and the areas merge into `release/0.3`. A branch changes only the paths its area owns, plus the shared-file hooks below.

| Area | Integration branch | Branches | Owned paths |
|---|---|---|---|
| render | release/0.3-render | color, bakedpbr, localshadows, weblaunch, lod, particles, occlusion, lobes, post, gi, sky, reflections, scatter (shaders and MultiMesh) | crates/amper_render, crates/amper_vfx, web launcher (web/, scripts/web), render book pages |
| runtime | release/0.3-runtime | physics, physics2, hotreload, hotreload2, profiler, debugger (runtime side), nav, audiofx, save, input, video, crash, server, animdepth | crates/amper_physics, amper_dylib, amper_debug, amper_nav, amper_audio, amper_save, amper_input, amper_video, amper_crash, amper_anim, server feature gates, examples/self-host |
| editor | release/0.3-editor | editor-breadth, plugins, reuse, projman, docs, shadergraph, cinematic, blockout, scripting (editor and amper_script), debugger (panels), scatter (brush) | crates/amper_tools/src/editor/*, amper_edit, amper_plugin, amper_script, amper_blockout, the editor shell hooks |
| platform | release/0.3-platform | 2d-render, 2d-tiles, 2d-physics, xr, access, text, android, ios | crates/amper_2d, amper_xr, amper_platform, amper_ui (text and accessibility) |
| foundation | release/0.3-foundation | fast, oss | build config, Cargo profiles, docs/ policy files, CONTRIBUTING and community files, perf docs |

## Shared files: hooks only

These files belong to no area. A branch may add a one-line registration or a `mod` and `pub use` line, but must not restructure them:

- the workspace `Cargo.toml` members and `[workspace.dependencies]`;
- `crates/amper_tools/src/editor.rs` and `crates/amper_client/src/editor.rs`: panel, dock, menu and shortcut registration;
- `crates/amper_render/src/lib.rs` and `renderer.rs`: pass registration and the pass order list;
- `book/src/SUMMARY.md`: one line per page;
- `docs/third-party-crates.md`: generated, so regenerate it after merging;
- `book/src/migrating-0.2-to-0.3.md`: append-only sections, one per branch.

When two areas both need a change in a shared file beyond a hook, the second branch states it in its report, and the `release/0.3` merge resolves it.

## Merge order into release/0.3

foundation, then runtime, render, platform, editor. Each area merge runs the full gate. After all five, review the integrated engine against the acceptance criteria. Then come the security review, the licence audit and the migration guide, then the 0.3 release PR into engine, the tag, and downstream migrations.
