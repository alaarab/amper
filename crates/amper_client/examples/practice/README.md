# Amper Practice

Move with **WASD**, aim with the **mouse**, **left-click** to cast, and press **Space** to dodge. A gamepad uses the left stick to move, the right stick to aim, the right trigger to cast, and the south button to dodge. The mint capsule is yours. The other three are bots driven by the same in-process authority that accepts your inputs.

## Native

```sh
cargo run --offline -p amper_client --features net --example practice
cargo run --offline --release -p amper_client --features net --example practice -- --headless
cargo run --offline --release -p amper_client --features net --example practice -- --headless --loss
```

The headless runs use scripted input at 120 frames/s and a 60 Hz authority. The impaired profile adds 50 ms of latency each way and 8% datagram loss. The report counts corrections over 5 cm by cause and measures CPU frame times and main-thread heap allocations after warm-up. The scripted run uses no GPU. To render a frame, create `.scratch/` and run the example with `--screenshot .scratch/practice.png`.

## Browser

Install the matching `wasm-bindgen` CLI (0.2.130), then build and serve the static page.

```sh
bash scripts/web practice .scratch/practice-web
python3 -m http.server 8000 --bind 127.0.0.1 --directory .scratch/practice-web
```

Open <http://localhost:8000> in a browser with WebGPU or WebGL2 and click the arena to focus it. Practice runs entirely in the browser after loading the page.
