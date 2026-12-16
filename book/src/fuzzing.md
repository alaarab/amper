# Fuzz the parsers

Much of what amper reads from outside the game can be malformed: network packets, account tickets, save files, models, textures, asset files and scenes from a downloaded project. Each of these parsers must return an error for bad input. It must never panic, hang or use unbounded memory. The fuzzers in `fuzz/` feed the main parsers random, mutated input to check this. Transport framing, terrain streams, UI and audio data have no target yet.

| Target | What it reads |
|---|---|
| `net` | Snapshots, keyframes, input packets, event overflow and spectator feedback |
| `ticket` | Account tickets (`apt1.…`) |
| `save` | JSON and binary save slots |
| `texture` | PNG and KTX2 textures |
| `model` | GLB models and APAK packs |
| `asset_json` | Animation sidecars, export reports, baked GI, material files and properties, and MSDF fonts |
| `scene` | Scene files, prefab branches and nested prefab variants |
| `update` | Self-update manifests and region lists |

The fuzzers need a nightly Rust toolchain, while the engine itself builds on stable. `fuzz/` is its own Cargo workspace, so the engine's builds and CI never compile it.

1. Install the tools once:

   ```sh
   rustup toolchain install nightly --profile minimal
   cargo install --locked cargo-fuzz
   ```

2. List the targets from the repository root:

   ```sh
   cd fuzz && cargo +nightly fuzz list
   ```

3. Run one target for ten minutes:

   ```sh
   cargo +nightly fuzz run -O save -- -max_total_time=600 -rss_limit_mb=2048 -timeout=10
   ```

   Run `fuzz/seed.sh` first to copy example models, textures and scenes into `fuzz/corpus/` as starting inputs. The fuzzer adds new inputs that reach new code to the same folder, which git ignores.

4. When a target finds a crash, it saves the input to `fuzz/artifacts/<target>/` and prints the panic. Reproduce it from the `fuzz/` folder with the saved file:

   ```sh
   cargo +nightly fuzz run save artifacts/save/crash-…
   ```

5. Fix the parser so it returns an error. Then add a regression test in the parser's crate that reads the same bytes, so stable CI keeps checking it.

To fuzz a new parser, add a function to `fuzz/fuzz_targets/`, list it as a `[[bin]]` in `fuzz/Cargo.toml` and add a row to the table above.
