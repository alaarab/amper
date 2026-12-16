# Play Saffron Station

1. Run `amper new station --template third-person`, then `cd station` and
   `cargo run`. Move with WASD or the left stick. Hold the left mouse button
   to run. Press Space to jump. Touch the amber marker to move it.
2. Open `scenes/main.json`. Move the beacon by changing its X and Z coordinates.
   Keep each between -5 and 5. Restart the game to try the new route.
3. Open `assets/motion.json`. The pace values 0, 1, 2 and 3 select idle,
   walk, run and jump from `assets/pip.glb`. The material reads a palette
   index from the first texture coordinate. Change the colours in the
   `plumage` shader in `src/main.rs`.
4. Try `--template top-down` in a second project. Move with WASD or the
   left stick. Change the mint token to coral by selecting `teams["coral"]`
   in `src/main.rs`. Move a pine by editing its transform. The trunks block movement.
5. Try `--template platformer`. Press A and D to move and Space to jump.
   Clear the red spikes, collect the diamond above the floating bridge and
   reach the gold ledge. Edit `tilemap.json` to place ground (0), a ramp
   (1), a one-way ledge (2), rock (3) or a finish tile (4).
6. Try `--template multiplayer`. Use WASD for Rin and IJKL for Kai.
   Reach the star first and press Enter to play again.
7. Try `--template vr` with a running OpenXR runtime. Grip any of the three
   balls and release towards the target. One world unit is one metre.
8. Inspect the four cues in `assets/bank.json` and the accent in
   `assets/station.theme.json`. The arena starters play footsteps and
   pickups. The click is available for your own buttons.

## Open a browser build

1. In a blank, third-person, top-down or platformer project, install the
   `wasm32-unknown-unknown` Rust target and a wasm-bindgen CLI matching
   the version in Cargo.lock.
2. Run `cargo build --target wasm32-unknown-unknown`, then
   `wasm-bindgen --target web --out-dir . target/wasm32-unknown-unknown/debug/starter.wasm`.
   Use a hardware-accelerated WebGPU browser for the arena projects.
   For smaller native builds, run `cargo build --profile shipping`. For a
   smaller wasm file, add `--profile wasm-shipping` to the Cargo command and
   replace `debug` with `wasm-shipping` in the wasm-bindgen path. Use
   `cargo run --profile dev-fast` to skip debug information during local edits.
3. For multiplayer and VR, skip the Rust web build. The included pages run
   a two-player local race and a WebXR court. You can drag a ball to throw
   it without a headset. Use the native race to exercise QUIC.
4. Run `python3 -m http.server 8000 --bind 127.0.0.1` in the project directory
   and open `http://localhost:8000`.

## Rebuild the artwork

1. From the engine checkout run `python3 templates/shared/assets/build.py`
   to regenerate the sounds and both arena scenes.
2. Run `uv run --with pillow python templates/platformer/assets/build.py`
   to regenerate the pixel art and tile layout.
3. Run `uv run --with fonttools python templates/shared/assets/font.py` to
   regenerate the station lettering.
4. With Blender 5.3 installed run `scripts/build-courier` to rebuild Pip
   and write review poses to `.scratch/`. Create a fresh project to see the
   regenerated files.
