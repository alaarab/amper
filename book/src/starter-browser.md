# Take a starter to the browser

1. Run `amper new "Saffron Station" --template top-down` outside the engine
   checkout. Run `cd "Saffron Station"`. Blank and third-person projects
   use the same steps.
2. Keep `.cargo/config.toml` in Git. It enables the browser bindings for
   wasm builds. If you set `RUSTFLAGS` or `CARGO_ENCODED_RUSTFLAGS`, unset
   them for this build so Cargo reads the project flags.
3. Run `rustup target add wasm32-unknown-unknown`. Install the
   `wasm-bindgen-cli` version that matches `wasm-bindgen` in `Cargo.lock`.
4. Run `cargo build --target wasm32-unknown-unknown` to check WebGPU.
   Run `amper export web --release` to build both WebGPU and WebGL2. The
   export also turns on SIMD for the WebGPU build.
5. Run `python3 -m http.server 8000 --bind 127.0.0.1 --directory build/web`.
   Open <http://127.0.0.1:8000/>. Check the browser console for the
   selected backend.
6. To move the game, copy the project without `.amper`, `target` or
   `build`. Run `amper new --link .` in the new directory and repeat step 4.
   In `src/main.rs`, edit `TITLE` to rename the window. Keep `SETTINGS_KEY`
   unchanged so returning players keep their preferences on the same
   device and browser origin. Give a separate game its own key.
