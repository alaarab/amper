# Native executable size

Use `--profile shipping` for native client executables. A game that depends on Amper declares the profile at its
own workspace root. With `release`, developer builds keep line tables for file and line numbers in backtraces.
Shipping executables omit debug sections and the nonessential symbol table, so their crash reports can lack that
information. The browser keeps its [wasm-shipping profile](wasm-size.md).

The budget is 20–40 MB per executable. The `windows` and `linux-practice` jobs fail above 40,000,000 bytes
(`ci/size-budget.sh`).

## Reproduce the builds

Use the pinned toolchain and the workspace's normal `CARGO_TARGET_DIR`. The windowed shipping fixture omits
`practice`'s headless benchmark, screenshot CLI, and allocation-counting allocator. The feature only selects the
entry point for the example. Native developers retain those tools in ordinary builds, and the example's tests
continue to exercise them.

```bash
scripts/with-sccache cargo build --locked --release -p amper_client --features net --example practice
scripts/with-sccache cargo build --locked --profile shipping -p amper_client \
  --features net,example-window-only --example practice
```

For Windows shipping, use `bash ci/windows-build.sh`. To reproduce the Windows baseline with the Rust target,
Zig 0.17.1 and cargo-zigbuild 0.24.1 already installed, use the original CI command.

```bash
scripts/with-sccache cargo zigbuild --locked --release --target x86_64-pc-windows-gnu \
  -p amper_client -p amper_platform --lib --example practice \
  --features amper_client/net,amper_platform/steam
```

Measure the executable with `stat` and inspect its sections with `size -A` and `objdump -h`. Section counts use
on-disk bytes and exclude uninitialized data. The data column includes relocations, unwind tables and other loader
metadata. Other file bytes include headers, alignment gaps, and symbol and string tables.

On Linux, group defined code symbols from `nm -n -S --defined-only --demangle` by namespace and count
aliases at the same address once. The Windows baseline has DWARF and no COFF symbol table. Read function ranges
from `objdump -p`'s `.pdata` table, resolve the first address of each range with `addr2line`, and group byte spans
by source crate. Inlining, generics, and omitted ranges affect coverage and attribution.

## Release baseline

Local builds on the GPU test host used Rust 1.100.0 at `486a7a0`. MB means 1,000,000 bytes. The Linux executable was
192.15 MB on this host, compared with 191.4 MB in the original CI measurement.

| Target | Debug (MB) | Code (MB) | Data and loader metadata (MB) | Other file bytes (MB) | Total (MB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Linux x86-64 | 166.977 | 12.750 | 5.655 | 6.771 | 192.154 |
| Windows GNU x86-64 | 173.335 | 29.327 | 8.645 | 0.006 | 211.314 |

Largest code contributors and the Amper and fixture totals, in bytes. A dash means the attribution method did
not assign bytes to that namespace. The Linux table covers 12,561,059 bytes by symbol size. The Windows
unwind ranges cover 27,530,358 bytes, including 298,138 bytes with an unknown source location.

| Crate or namespace | Linux symbol bytes | Windows source-attributed bytes |
| --- | ---: | ---: |
| `core` | 1,983,857 | 4,072,142 |
| `alloc` | 918,653 | 1,838,292 |
| `serde_json` | 637,766 | 1,695,551 |
| `naga` | 1,337,206 | 1,506,816 |
| `rind` | — | 1,287,315 |
| `read_fonts` | 368,574 | 1,236,467 |
| `wgpu_core` | 775,523 | 919,022 |
| `pxfm` | — | 867,064 |
| `skrifa` | 381,785 | 818,379 |
| `moxcms` | — | 797,298 |
| `image` | 8,142 | 760,508 |
| `std` | 377,142 | 718,093 |
| `wgpu_hal` | 374,870 | 571,688 |
| `harfrust` | 313,531 | 379,421 |
| `taffy` | 338,381 | 341,277 |
| `winit` | 371,623 | 147,228 |
| All `amper_*` crates | 907,651 | 1,290,738 |
| `practice` | 20,769 | 23,624 |

Most of the original file was debug information. The example ships a procedural arena and a small input
manifest. A game build will also count whatever game code and assets it links into its executable.

## Shipping profile trials

| Change | Linux (MB) | Windows (MB) |
| --- | ---: | ---: |
| Release baseline | 192.154 | 211.314 |
| Strip debug sections from the release executable | 24.360 | 37.976 |
| Strip debug sections and nonessential symbols from the release executable | 18.413 | 37.976 |
| Build with debug generation off and strip symbols | 18.407 | — |
| Enable ThinLTO in the stripped profile | 18.543 | 17.834 |
| Exclude the practice tools with `example-window-only` | **18.053** | **17.246** |
| Use one codegen unit in the windowed build (Linux trial) | 16.051 | — |
| Use abort-on-panic in the windowed build (Linux trial) | 15.904 | — |

The first two stripping trials used `objcopy` on the release executables. The other rows used Cargo's
`shipping` profile. The Windows ThinLTO build was about 20 MB smaller than the stripped Windows baseline,
which still had debug generation enabled at compile time. The matched Linux builds measured a 0.135 MB increase
with ThinLTO. The shared profile uses ThinLTO for the Windows savings.

On the GPU test host without shared sccache, the ThinLTO builds with practice tools took 2m 46s on Linux and 2m 45s on
Windows. The release builds with line tables took 3m 09s and 3m 22s respectively. Switching to the windowed
entry point and rebuilding with dependencies already available took another 1m 02s on Linux and 42s on Windows.

The Linux one-codegen-unit trial took 2m 55s. The shipping profile keeps Cargo's default partitioning of
16 codegen units for non-incremental builds. The tested two-platform configuration fits the size budget and
gives the compiler more work to parallelize.

The Linux abort-on-panic trial took 2m 05s. The shipping profile retains unwinding so the native asset worker
can report a decoder panic as an asset error and continue processing queued assets.

| Shipping target | Debug (MB) | Code (MB) | Data and loader metadata (MB) | Other file bytes (MB) | Total (MB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Linux x86-64 | 0 | 13.250 | 4.799 | 0.004 | 18.053 |
| Windows GNU x86-64 | 0 | 13.821 | 3.422 | 0.003 | 17.246 |

## Native startup

The practice window exercises first present in the native shell. The engine prints
`amper:first-present <milliseconds>ms` from shell entry, along with the pipeline counts. For a cold-cache
comparison, give each binary a fresh XDG config and data directory, disable Mesa's shader cache, and run through
Xvfb with the lavapipe Vulkan ICD. Compare the first-present lines for the same window size, under one timing lock
per launch. Set `timing_lock` to the shared host lock path in [the pipeline-cache smoke test](../ci/pipeline-cache-smoke.sh).

```bash
binary="$CARGO_TARGET_DIR/shipping/examples/practice"
(
  state=$(mktemp -d)
  trap 'rm -rf -- "$state"' EXIT
  unset WAYLAND_DISPLAY WAYLAND_SOCKET
  export XDG_CONFIG_HOME="$state/config" XDG_DATA_HOME="$state/data"
  export WGPU_BACKEND=vulkan VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
  export MESA_SHADER_CACHE_DISABLE=true LP_NUM_THREADS=5
  flock "${timing_lock:?Set timing_lock to the shared host lock path}" \
    timeout 15s xvfb-run -a -s "-screen 0 1280x720x24" "$binary"
)
```

The sandbox returned `EPERM` on display socket operations, so Xvfb exited before the practice window could start.
The relative first-present time remains unverified.
