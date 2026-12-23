# Animation frame budget

From the repository root on Linux, with the workspace toolchain, Node.js, `flock`, and
`CARGO_TARGET_DIR` pointing at your assigned build directory, run:

```sh
bash scripts/anim-bench.sh
```

The script builds the same `amper_anim` example in native release and in release
for `wasm32-wasip1`. It runs each binary under a separate acquisition of the
shared timing lock. Node's single-threaded WASI run is the browser CPU proxy. It is scalar, like the WebGL2 build.
Build the example with `--config .cargo/simd.toml` to measure the instruction set of the WebGPU build.
The release pipeline compiles the example and leaves measurements to local runs.

The fixture generates a 59-joint humanoid in code so the workload travels with
the benchmark and requires no game assets. It includes two bent leg chains,
spine, arms, fingers, twist joints, and inverse binds for the full palette. All
36 instances use sampled walk and run clips with alternating foot contacts, a
masked upper-body guard clip, and staggered stops and starts with
inertialization. The hooks resample an arm and edit the chest. Roots move along
staggered angled tracks over supplied ground heights so foot locking, stride
warping, and two-bone IK run against changing world-space goals.

At a fixed 60 Hz simulation step, the benchmark discards 240 warm-up frames
and measures the next 1,200. Each sample covers one `Anim::update_with_hooks`
for all 36 rigs, including palette publication. Fixture setup, parameter and
root writes, and timeline bookkeeping sit outside the timer. The benchmark
reports nearest-rank p50 and p99 and checks that overlays, locomotion blends,
transitions, and foot contacts ran.

Append `--profile` to collect sample, blend, and IK stage percentiles using
`Anim::update_profiled`. Those runs include the stage timer overhead. Append
`--verify` to fingerprint the published palettes over all frames for a
before/after comparison on the same target.

## Measured on the GPU test host

Intel Core i7-12700K, Rust 1.100.0, Node.js 24.14.0. Both percentiles are
within the [architecture §7.1 budget](../architecture.md#71-frame-and-budget).

| Release target | Budget | p50 | p99 |
| --- | ---: | ---: | ---: |
| Native Linux x86-64 | 0.800 ms | 0.227 ms | 0.349 ms |
| Node WASI, `wasm32-wasip1` | 2.000 ms | 0.410 ms | 0.783 ms |
