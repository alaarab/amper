# Amper client examples

Small, self-contained programs that show the `amper_client` API. Start with `hello_window`,
then read `lit_scene`; the rest are larger or test-specific.

| Example | What it shows | Run |
| --- | --- | --- |
| [`hello_window`](hello_window.rs) | The smallest program: a window, a clear colour and one line of UI text. | `cargo run -p amper_client --example hello_window` |
| [`lit_scene`](lit_scene/main.rs) | A lit 3D scene: procedural shapes, a sun with shadows, a point light and an orbiting camera. | `cargo run -p amper_client --example lit_scene` |
| [`reference`](reference/main.rs) | Compare twenty finishes, a gallery and a river valley. | `cargo run -p amper_client --example reference -- materials` |
| [`look_points`](look_points/main.rs) | One still scene per part of the picture, with GPU times. | `cargo run --release -p amper_client --example look_points -- --point outline` |
| [`skinned_character`](skinned_character/main.rs) | A skinned character built in code, with a five-bone skeleton, a looping wave clip and a camera framing it. | `cargo run -p amper_client --example skinned_character` |
| [`feature_tour`](feature_tour/main.rs) | A robot tracks a bouncing orb. Each landing drives impact effects, layer clocks and a HUD. | `cargo run -p amper_client --example feature_tour` |
| [`practice`](practice/main.rs) | A complete small game: input, prediction, bots, HUD and a headless benchmark. Needs the `net` feature. | `cargo run -p amper_client --features net --example practice` |
| [`net_game`](net_game/main.rs) | One dedicated server and two windowed clients over a real transport: prediction, replication and the join handshake. | See [`net_game`](#net_game) below |
| [`preview`](preview/main.rs) | A mesh rendered into a render target and shown by a UI image. | `cargo run -p amper_client --example preview` |
| [`ui_live`](ui_live.rs) | A HUD read from JSON files that rebuilds when one is saved, and the UI inspector on F2. Needs the `dev` feature. | `cargo run -p amper_client --features dev --example ui_live` |
| [`load_frames`](load_frames.rs) | How long frames take while many animated characters load, by stage, without a window. | `cargo run --release -p amper_client --example load_frames` |
| [`unit_crowd`](unit_crowd.rs) | Loading, memory and frame time of many animated units from real GLB or APAK files, without a window. | `cargo run --release -p amper_client --example unit_crowd -- --units 200 unit.zpak` |
| [`browser_check`](browser_check/main.rs) | The page CI drives in headless Chrome: asset streaming, audio, text entry and networking. | `ci/browser-check.sh` |

From the workspace root the same commands work without `-p amper_client`:
`cargo run --example hello_window`.

`lit_scene` can also render one frame to a PNG without opening a window. It needs a GPU adapter;
on a machine with only lavapipe, run it with `WGPU_BACKEND=vulkan`:

```sh
mkdir -p .scratch
cargo run -p amper_client --example lit_scene -- --screenshot .scratch/lit_scene.png
# On a machine whose only Vulkan adapter is lavapipe:
WGPU_BACKEND=vulkan cargo run -p amper_client --example lit_scene -- --screenshot .scratch/lit_scene.png
```

`skinned_character` takes the same `--screenshot <png>` flag, plus `--at <seconds>` to pick the
moment of the looping clip the frame is taken from:

```sh
cargo run -p amper_client --example skinned_character -- --screenshot .scratch/skinned.png --at 0.5
```

## net_game

One small networked game: each player is a coloured cube on a ground plane, moved with
**WASD** or the arrow keys. A headless dedicated server owns the positions; each client
predicts its own cube and sees the other one replicated, interpolated a few ticks behind the
newest snapshot. `net_game/main.rs` is commented as a tour of what runs on the server, what
runs on the client, and what prediction does; `net_game/rules.rs` is the deterministic game.

It needs the `net-server` feature (which turns on `net` as well), because the one binary is
both the server and the client. Run the server, then two clients in two more terminals:

```sh
cargo run -p amper_client --features net-server --example net_game -- server
cargo run -p amper_client --features net-server --example net_game -- client
cargo run -p amper_client --features net-server --example net_game -- client
```

The server listens on `127.0.0.1:4433` by default; both modes take an address, e.g.
`-- server 0.0.0.0:5000` and `-- client 192.0.2.20:5000`. The server prints its dev
certificate's SHA-256 for reference, but a client reads that pin from the server's plain
`/cert-hash` route by itself, so it needs no other setup.

`--selftest` runs the headless check instead: a real server and two real clients in one
process (the clients on threads) over the real transport on loopback. Each client holds a
direction for a while, then lets go, and the test asserts that both clients saw both seats
move and that the predicted and replicated positions agree with the server's:

```sh
cargo run -p amper_client --features net-server --example net_game -- --selftest
```

## Browser build

The browser build needs the `wasm32-unknown-unknown` target and the `wasm-bindgen` CLI matching
the version in `Cargo.lock` (0.2.130). `lit_scene` and `preview` ship a page; `hello_window` has
no page of its own, so copy `lit_scene/index.html` and change its module import to
`./hello_window.js` to run it in a browser.

Build both bundles and the launcher.

```sh
bash scripts/web lit_scene .scratch/lit_scene-web
python3 -m http.server 8000 --bind 127.0.0.1 --directory .scratch/lit_scene-web
```

Open <http://localhost:8000> and inspect `window.amper.capabilities`.
