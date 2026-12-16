# Time an editor change

1. Install the Rust toolchain listed in the workspace manifest. On x86-64 Linux with GNU libc, the bundled LLD linker already works with the default configuration.
2. Start with `cargo fast-editor`. The latest five warm rebuilds had a median of 4.47 seconds with a compiler cache and incremental compilation disabled. The earlier incremental test favoured `cargo build -p amper_tools --bin amper`. Time both on your machine. Use the normal dev profile when you need source lines in backtraces.
3. Run `target/dev-fast/amper editor examples/editor/project.json studio.json` from the checkout. For the normal dev profile use `target/debug/amper`. Read the renderer and first present times in the terminal. Repeat on the same adapter and preset. A first present measures the first submitted image. Check input separately.
4. On Vulkan, compare the default of up to four workers with `AMPER_PIPELINE_THREADS=1`. Set this variable before launching the editor. Leave it unset to restore the default.
5. Save a change to a clean scene or one of its source prefabs in another editor. The native debug editor watches the project roots. It preserves the selected entity if it still exists. External replacements clear undo history. If you have local edits, undo them to accept the external version. Copy your changes first. Fix any parse errors and save again to retry.
6. To time the hierarchy alone, run `cargo test -p amper_client --features dev --lib scroll_ten_thousand_rows -- --nocapture`. The test scrolls through 10,000 entities for 30 frames.

Check the startup log for `cache-init`. A missing or rejected seed causes a cold pipeline build. A read still pending 100 ms after device initialization also falls back to an empty seed. D3D12 uses up to eight workers. GL and browser builds default to serial compilation. Compare pipeline counts at startup and after showing a new material to look for first-use compilation.
