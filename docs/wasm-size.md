# Browser wasm size

The web code budget is 6 MB after Brotli compression. Use `--profile wasm-shipping` for browser releases. Cargo
gets the profile from the workspace root. Games that depend on Amper should declare the same profile in their own
workspace root. [Architecture §7.5](architecture.md#75-shipping)

The train's `wasm` job builds the `practice` example with this profile for both backends and fails when a module is
over the budget (`ci/wasm-size-budget.sh`). It measures cargo's output with the DWARF and name sections removed
(`ci/wasm-size.py --shipping`), which is what `wasm-bindgen --remove-name-section` ships, bar its glue.

## Reproduce the report

Use the pinned Rust toolchain, `wasm32-unknown-unknown`, a `wasm-bindgen` CLI matching `Cargo.lock`, and Python 3. The
report uses the `brotli` CLI or the system `libbrotlienc` at quality 11 and window 22. Run these commands in the Amper
workspace with `CARGO_TARGET_DIR` set to the build directory.

```bash
profile=wasm-shipping  # Use release with the engine-tip checkout for the baseline.
for backend in webgpu webgl2; do
  simd=()
  if [[ $backend == webgpu ]]; then simd=(--config .cargo/simd.toml); fi  # Omit for the baselines below.
  scripts/with-sccache cargo build --locked --profile "$profile" --target wasm32-unknown-unknown \
    -p amper_client --example practice --features "net,$backend" "${simd[@]}"
  input="$CARGO_TARGET_DIR/wasm32-unknown-unknown/$profile/examples/practice.wasm"
  output="$CARGO_TARGET_DIR/wasm-size-report/$profile/$backend"
  wasm-bindgen --target web --no-typescript --out-dir "$output/named" "$input"
  python3 ci/wasm-size.py "$output/named/practice_bg.wasm"
  wasm-bindgen --target web --no-typescript --remove-name-section --out-dir "$output/shipping" "$input"
  python3 ci/wasm-size.py --summary "$output/shipping/practice_bg.wasm"
done
```

`amper_client` is a library. Its `practice` example links the browser shell, renderer, and a small local match. The
game client can link additional engine paths and instantiate more generic code. Run the same report on the game's
`*_bg.wasm` to measure its build directly.

The report reads function body sizes and symbols from the wasm code and name sections. It attributes generic and
inlined code to the resulting function's visible namespace. The crate totals exclude function-size prefixes and
other section overhead. Brotli size for the code section is measured in isolation. Whole-module Brotli size measures
the file transferred to the browser, including embedded data.

`twiggy`, `wasm-tools`, and `wasm-opt` were unavailable on the measurement host. With Binaryen installed, measure
`wasm-opt -Oz input_bg.wasm -o optimized_bg.wasm` on the stripped browser-facing module and run the report with
`--summary` on the result. Treat this as a separate size measurement, then validate the optimized artifact in the
browser before adopting it.

## SIMD

The WebGPU build uses `simd128` and the WebGL2 build does not. [Building for the browser](../book/src/browser.md)
explains the split. These are single `wasm-shipping` builds of `practice` after 0.3.13, with names removed.

| Build | Raw | Brotli |
| --- | ---: | ---: |
| WebGPU, scalar | 6,485,713 | 1,914,758 |
| WebGPU, SIMD | 6,430,406 | 1,900,589 |
| WebGL2, scalar | 8,393,583 | 2,407,106 |

The [animation benchmark](perf/anim-bench.md) ran 12 times per build under Node 22 WASI on a shared 4-core machine.
With this profile the median p50 fell from 1.56 ms to 0.94 ms and the median p99 from 2.34 ms to 1.64 ms. The machine was
busy, so compare the two builds with each other and not with the animation budget.

## Shipping settings

The shipping profile uses `opt-level = "s"`. In the opt-level-only trials, `"z"` saved another 69 kB of compressed
WebGPU code and 106 kB of compressed WebGL2 code. `"s"` leaves loop vectorization available where the compiler and
target can use vector instructions. It can still change inlining and hot-loop code generation. This assessment uses
the compiler settings, with no frame-time measurements.
[Cargo profile reference](https://doc.rust-lang.org/cargo/reference/profiles.html#opt-level)

Fat LTO optimizes across crate boundaries and one codegen unit gives the compiler a single partition per crate. The
`wasm32-unknown-unknown` target already defaults to abort-on-panic. The profile records it explicitly.
`wasm-bindgen --remove-name-section` strips symbols at packaging time, leaving the
named input available for analysis. Ordinary developer and CI builds keep their existing profiles.

Browser audio keeps Ogg Vorbis and PCM WAV. The wasm dependency drops MP3, FLAC and the native realtime-audio
features. The native dependency keeps Kira's defaults.

## Engine baseline

The release profile at `9653c10` produced an 8.50 MB WebGPU module and a 12.45 MB WebGL2 module. After Brotli, those
measure 1.65 MB and 2.38 MB respectively. The code section alone is 1.29 MB Brotli on WebGPU and 1.87 MB on WebGL2.
All MB figures use 1,000,000 bytes. Functions with an `amper_*` namespace account for 804,793 raw body bytes on
WebGPU and 818,221 on WebGL2. The small fixture itself accounts for 16,526 and 16,503 bytes respectively. The
remaining code includes engine dependencies, Rust runtime code, and generated functions.

Largest namespaces in the baseline, measured in raw function body bytes. The script lists the complete breakdown.

| Crate or namespace | WebGPU | WebGL2 |
| --- | ---: | ---: |
| `naga` | — | 958,434 |
| `core` | 637,721 | 923,138 |
| `alloc` | 625,898 | 807,746 |
| `wgpu_core` | — | 679,411 |
| `serde_json` | 573,602 | 574,902 |
| `read_fonts` | 422,724 | 422,724 |
| `skrifa` | 331,633 | 331,633 |
| `harfrust` | 324,755 | 324,755 |
| `taffy` | 309,588 | 309,562 |
| `zeno` | 187,196 | 187,196 |
| `hashbrown` | 72,314 | 177,447 |
| `amper_assets` | 158,089 | 158,112 |
| `winit` | 135,302 | 135,629 |
| `amper_client` | 127,149 | 134,541 |
| `wgpu_hal` | — | 116,863 |

Largest baseline functions in bytes, with type arguments omitted for readability.

| WebGPU | Bytes | WebGL2 | Bytes |
| --- | ---: | --- | ---: |
| `taffy::resolve_intrinsic_track_sizes` | 67,847 | `taffy::resolve_intrinsic_track_sizes` | 67,847 |
| `taffy::compute_flexbox_layout` | 41,454 | `taffy::compute_flexbox_layout` | 41,454 |
| `taffy::compute_grid_layout` | 33,507 | `naga::Parser::expression` (closure) | 33,535 |
| `skrifa::Engine::run` | 31,738 | `taffy::compute_grid_layout` | 33,507 |
| `taffy::block::compute_inner` | 27,073 | `skrifa::Engine::run` | 31,738 |
| `swash::scale::bitmap::resize` | 23,165 | `naga::Lowerer::call_builtin` | 30,029 |
| `serde_json::Deserializer::deserialize_struct` (glTF) | 18,732 | `wgpu_core::encode_render_pass` | 29,656 |
| `amper_anim::FootLocks::apply` | 17,075 | `naga::Error::as_parse_error` | 28,787 |
| `amper_client::Runtime::new_with_status` | 16,675 | `taffy::block::compute_inner` | 27,073 |
| `harfrust::preprocess_text_vowel_constraints` | 16,674 | `naga::Writer::write_expr` | 25,943 |

## Profile measurements

These are single builds on the GPU test host with Rust 1.100.0, wasm-bindgen 0.2.130 and libbrotlienc 1.1.0. All builds use the
same `practice` entry point. The `s` and `z` trials branch from the release baseline. The later rows use `s` and add
one setting at a time. `panic = "abort"` makes the target default explicit in both trials.

Whole browser wasm in MB after wasm-bindgen, before and after Brotli quality 11.

| Change | WebGPU raw | WebGPU Brotli | WebGL2 raw | WebGL2 Brotli |
| --- | ---: | ---: | ---: | ---: |
| Release baseline | 8.498 | 1.648 | 12.448 | 2.382 |
| `opt-level = "s"` | 10.936 | 1.568 | 14.637 | 2.211 |
| `opt-level = "z"` (alternative) | 13.249 | 1.589 | 17.300 | 2.227 |
| `s` + fat LTO | 5.906 | 1.394 | 8.621 | 1.974 |
| + one codegen unit | 5.775 | 1.373 | 8.368 | 1.938 |
| + browser audio feature gating | 5.620 | 1.326 | 8.218 | 1.894 |
| + strip names for shipping | 4.352 | 1.228 | 6.354 | 1.749 |

Code section on its own in MB.

| Change | WebGPU raw | WebGPU Brotli | WebGL2 raw | WebGL2 Brotli |
| --- | ---: | ---: | ---: | ---: |
| Release baseline | 5.694 | 1.289 | 8.289 | 1.869 |
| `opt-level = "s"` | 4.617 | 1.117 | 6.627 | 1.587 |
| `opt-level = "z"` (alternative) | 4.392 | 1.048 | 6.171 | 1.481 |
| `s` + fat LTO | 3.961 | 1.085 | 5.820 | 1.549 |
| + one codegen unit | 3.882 | 1.069 | 5.633 | 1.519 |
| + browser audio feature gating | 3.775 | 1.037 | 5.528 | 1.489 |
| + strip names for shipping | 3.775 | 1.037 | 5.528 | 1.489 |

The `s` and `z` trials reduce code while producing larger function names before LTO. Shipping name removal leaves
the code section byte-for-byte identical for both backends. The two stripped modules passed WebAssembly validation
in Node 24.14.0.
