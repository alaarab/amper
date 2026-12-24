# Rebuild a game and reload its assets

1. From the repository root, run `cargo fast-game`. Run the example with `cargo run --profile dev-fast -p editable-dynamic --features dynamic`. Cargo sets up the library search path. Keep the executable and its Rust libraries together.
2. Change a colour in `crates/amper_client/examples/editable.rs`. Run `cargo fast-game` again. Only the example should compile. Changing the engine or switching toolchains also rebuilds the library. Use the regular client for shipping.
3. Run `cargo fast-editor`. Start `target/dev-fast/amper editor examples/editor/project.json studio.json`. On Vulkan the first window fill can appear while shaders compile. Wait for the scene and the first present log. Close the editor normally, reopen it and look for a cache seed in the log.
4. For a game with a custom material, enable the client’s `dev` feature. In native debug builds, call `cx.watch_assets("assets")?` during setup. Register your model and its material. Save the module’s WGSL source in `assets/paint.wgsl`. Call `cx.render.watch_material_shader(id, std::path::Path::new("assets/paint.wgsl"))?`.
5. Change the fragment colour and save. The running game keeps the previous material until the replacement compiles. Check the log if nothing changes. Keep entry points, passes and bindings the same. Restart after layout changes. GL uses the startup shader. Browser builds do not watch local files.
6. To test recovery, remove a closing brace and save. The old colour should remain. Restore the brace and save a different colour. WGSL saves wait for 25 ms of quiet. Changing a file outside the watched tree has no effect.
7. If a native executable cannot find a library, run it through Cargo again. Rebuild after updating Rust. A cache seed only confirms that data reached the driver. An empty seed after changing adapters or drivers is normal.
8. Set `AMPER_RELOAD_GPU=1` and run `cargo test --profile dev-fast -p amper_client --features dev --test ui_live_reload -- --include-ignored --test-threads=1 --nocapture` on a native Vulkan machine. Compare the printed save times with 300 ms and the first changed shader frame with 16 ms.
9. Open a scene that uses a prefab outside the project. Move its directory away, then save the scene on disk with the same prefab reference. Restore the directory first and the prefab later. The editor keeps the previous scene until the prefab arrives. Finish any active edit and undo unsaved changes before checking the restored scene.

## Start a checkout from a finished build

A clean build is the slowest step for a new checkout. On Linux, copy one that is already built.

1. In a full clone, build what you work on into its own `target` folder, for example
   `scripts/with-sccache cargo build -p amper_client --features agent,net,dev --example practice`.
2. Make a copy on a new branch with `scripts/seeded-checkout new ../amper-fix my-fix`.
3. Build in the copy with `scripts/seeded-checkout run ../amper-fix scripts/with-sccache cargo build ...`.
   Use the same packages and features as in step 1. Only what you change compiles.

`run` shows the copy at the path of the original, because Cargo ties workspace crates to that path. Other programs
do not see the mount. Several copies can run at once. File paths in compiler messages name the original. Leave the
original where it is, and delete a copy like any folder. If the system does not allow the mount, build in the copy
directly. Registry crates are still reused.

| Practice example on 4 cores | Clean | Seeded |
| --- | ---: | ---: |
| New checkout to finished build | 105 s | 3 s |

`scripts/with-sccache` keeps incremental compilation for workspace crates and caches registry crates. Set
`CARGO_INCREMENTAL=0` for a build that runs once. The gates and CI do.
