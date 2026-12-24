# Development loop measurements

These numbers are for this repository's own editor and examples, built from its workspace with its cache wrapper.
They do not describe the first build of a project made with `amper new`. That one compiles the engine and every
dependency once, without a shared cache, and takes minutes. Nobody has published a measurement of it.

## Round two native rebuilds and editor timing

On this shared Linux x86-64 machine, Cargo 1.100 used the dev-fast profile and the sccache wrapper. At the time, the wrapper disabled Rust incremental compilation when its daemon was available. These are warm source-touch rebuilds. Cargo elapsed times exclude the outer job queue.

| Target | Five rebuilds in seconds | Median |
| --- | --- | --- |
| Editable game linked through amper_dylib | 1.58, 1.69, 1.84, 1.69, 1.71 | 1.69 s |
| Editor binary | 5.60, 4.33, 4.32, 4.47, 4.66 | 4.47 s |

Build once with `cargo fast-game`. Touch `crates/amper_client/examples/editable.rs` and repeat the build five times, touching before each build. Repeat with `cargo fast-editor` and `crates/amper_tools/src/editor.rs`. Both series used 81e01652. The fourth game build logged completion before the outer shell stopped. The fifth ran separately on the same target.

The aliases keep the toolchain's linker selection. The editor ELF records LLD 23.1.5. Rust can retry the platform driver without LLD. The two hot packages use 256 codegen units. The profile inherits unpacked split debug info but removes line tables. Naga and SHA-2 keep their existing optimizations. No nightly generic-sharing switch is needed. The dynamic target shares the example source and moves the client link into amper_dylib.

### Separate cold and warm launches

The initial worker build used a fresh target and process with empty XDG cache, config and data directories. It took 2857 ms to first scene present. The host denied access to drop_caches, so the OS page cache was uncontrolled.

After pacing worker polling, b204e92b used a fresh process and a second set of empty XDG directories on the same build target. The project was examples/editor/project.json with studio.json, High, Vulkan llvmpipe, Xvfb. The parent clock started before spawning. The startup clear does not count. Immediately after first scene present, xdotool clicked block at (98, 113). The parent checked the selection pixel at (19, 113) every 5 ms.

| Process launch through | Empty seed | Warm 1 | Warm 2 | Warm 3 |
| --- | ---: | ---: | ---: | ---: |
| First scene present | 3625 ms | 824 ms | 785 ms | 843 ms |
| Visible selection | 4485 ms | 968 ms | 931 ms | 1066 ms |

Warm runs received a 96-byte seed. The driver does not report hit counts here. Driver and OS caches also warm up, so this comparison cannot isolate the value of those 96 bytes. With the Mesa cache warm, three additional starts without a seed took 865, 869 and 863 ms. Alternating seeded starts took 851, 998 and 755 ms. The ranges overlap. These runs show no clear benefit from the seed.

The desktop non-GL shell builds the scene renderer on a worker. The asset browser starts watching at project open and scans when first shown. Watched custom shaders compile on a worker while the last successful program stays in use. GL keeps the initial shader. Browser staging is unchanged.

### Measuring reload and interaction

Set `AMPER_RELOAD_GPU=1` on a native Vulkan machine. Run `cargo test --profile dev-fast -p amper_client --features dev --test ui_live_reload -- --include-ignored --test-threads=1 --nocapture`. Run `cargo test --profile dev-fast -p amper_tools --lib -- --include-ignored save_reaches_the_next_editor_frame save_to_pixels desktop_drag_budget --test-threads=1 --nocapture` for the desktop paths. The timing probes print elapsed times. Watcher deadlines guard hangs, so a green test alone does not certify the budget.

| Save | First observed change | ms |
| --- | --- | ---: |
| Texture | External PNG edit changes red pixels to green on the model | 37 |
| Mesh | External glTF vertex buffer narrows a triangle | 55 |
| Material | glTF colour factor turns the triangle green | 34 |
| Prefab | Changed instance scale and viewport pixels | 152 |
| Scene | New entity and changed viewport pixels | 170 |
| Audio bank | Nonzero PCM from an ALSA file sink | 113 |
| Shader | Green fragment in GPU readback | 161 |
| Animation | Changed packed clip moves a joint in the evaluated pose | 125 |
| UI | New node and green widget pixels | 45 |
| VFX | Active effect and changed pixels | 119 |

These are single samples. The three glTF tests include dependency tracking, import and readback. The actor test includes repacking. For audio, set `ALSA_CONFIG_PATH` to a private configuration whose default PCM uses the file plugin, a null slave and raw format. Set `AMPER_AUDIO_CAPTURE` to the same fresh output filename. Without it the probe stops at voice gain. No speaker latency is included.

The first green frame initially took 132 ms. Warming opaque passes alone brought it to 23 ms. After warming the depth passes too, four runs with separate empty Mesa shader cache directories took 6.16, 7.26, 7.52 and 6.92 ms from frame start through GPU completion. Save through green pixel readback took 183, 210, 214 and 188 ms respectively. This covers an existing opaque material on the Mobile preset at 96 by 96. Replacement shaders now wait for resident geometry and preview transparent passes too. On bb807f3b the first changed frames took 4.06 ms opaque and 3.34 ms transparent. Save through pixel readback took 209 ms and 91 ms respectively. Each is a single llvmpipe sample in the normal dev test profile. The reload worker now draws debug and preview-target variants for the current format before swapping programs. Rebuilding a renderer from the same setup uses the last successfully published WGSL even if a later edit fails validation. A new renderer or format can still require compilation. WGSL edits now settle for 25 ms, other assets for 100 ms.

The drag test measures 32 frames including press and release with the hierarchy, inspector and asset dock open at 1440 by 840. It verifies an active gesture and a changed transform. The second case changes Lamp0 through the scene history API for 32 frames with 200 components. It verifies undo and redo. It excludes typing and scrolling. Run again with `AMPER_DRAG_GPU=1` to include rendering and a GPU fence on every frame. The probe prints time through submission and the remaining fence wait separately. Submission includes any driver stalls. The two medians can come from different frames.

| Desktop case | CPU median / worst | GPU-inclusive median / worst | GPU bytes |
| --- | --- | --- | ---: |
| 10,000 entities | 8.71 / 9.17 ms | 60.29 / 94.91 ms | 147831084 |
| 200 components | 1.54 / 1.72 ms | 30.86 / 52.02 ms | 145852668 |

On bb807f3b a fresh High run in the normal test profile on shared Vulkan llvmpipe measured 86.99 ms median and 161.97 ms worst for the drag. The 200-component edit measured 50.14 ms median and 167.71 ms worst. GPU allocations were 147,831,084 and 145,852,668 bytes. Repeating with `AMPER_EDITOR_PRESET=low` reduced allocations to 56,059,176 bytes in both cases. Median frame times were 80.82 ms and 45.32 ms, with worst frames of 597.02 ms and 141.53 ms. The profile and host load differ from the earlier run.

A later instrumented High run measured 37.81 ms through submission and 36.71 ms waiting for the fence on the drag. The full median was 78.63 ms. Component edits measured 41.17 ms through submission, 159.46 ms waiting and 198.72 ms overall. These results vary with shared CPU load. Neither part consistently meets 16 ms.

Software rendering missed the 16 ms frame target. Repeat on a hardware adapter before drawing conclusions about interactive use.

## Round one local sample

Everything below describes the earlier implementation and its limits.

One pass on a shared Linux x86-64 host, Rust 1.100, with sccache. The baseline was ecfb787b with the hierarchy timing test added. Builds used Cargo elapsed time, excluding the outer queue. The two profiles used separate empty output directories. The example reused the editor dependencies in its profile. The incremental run touched one source timestamp in the final crate. Concurrent jobs varied throughout the run.

| Work | Before, dev | After, dev-fast |
| --- | ---: | ---: |
| Clean amper_tools editor binary | 71 s | 61 s |
| Rebuild after touching editor.rs | 6.04 s | 9.04 s |
| First editable example after editor build | 47.09 s | 56.98 s |
| Rebuild after touching editable.rs | 2.39 s | 3.54 s |
| Renderer construction | 1482.84 ms | 574.05 ms |
| Shell start to first present | 2002.31 ms | 1108.28 ms |
| Sidebar per frame, 10,000 entities, test profile for both | 29.33 ms | 0.64 ms |

Two additional dev-fast editor rebuilds at bfaed1d1 took 11.64 s and 4.74 s. Rebuilding the example after library changes took 21.33 s, then two incremental example rebuilds took 2.24 s and 2.44 s. This spread makes the incremental result inconclusive.

Keep the default dev profile for incremental builds unless local measurements favor the optional profile. Both binaries used the Rust toolchain's LLD. The opt-in profile removes line tables and optimizes Naga and SHA-2. A clean editor build benefited in this run. Repeat before drawing conclusions about other machines. The worker scope excluded whole-workspace builds. The example was built after the editor, so its isolated clean build time is unknown.

The editor used examples/editor/project.json and studio.json on Xvfb with Vulkan llvmpipe, Mesa 25.2.8, High preset. The baseline received a 96-byte cache seed. The baseline binary with four workers reached first present in 1507.86 ms. Both profile runs created 56 pipelines by first present. The shell clock starts after project loading.

A second series launched the baseline and bfaed1d1 binaries alternately three times each under Xvfb. The parent measured elapsed time from process creation through the first present log line, including project loading. Every run used a 96-byte Vulkan seed.

| Process to first present | Run 1 | Run 2 | Run 3 | Median |
| --- | ---: | ---: | ---: | ---: |
| Baseline | 7683 ms | 1950 ms | 1533 ms | 1950 ms |
| Updated | 912 ms | 871 ms | 938 ms | 912 ms |

The baseline had a large first-run outlier. The shared host varied in load and these were warm cache launches. A first presentation alone does not demonstrate input readiness or cold-cache performance.

## Input and project opening

One additional Xvfb launch at 1440 × 900 per binary used xdotool to click the block row at (98, 113) immediately after first present. The pointer settled for 25 ms and the mouse stayed down for 25 ms. A screen grab loop checked for a changed selection pixel at (19, 113) with 5 ms between grabs. The captured row visibly changed from stage to block.

| Process launch through visible selection | Before | After |
| --- | ---: | ---: |
| Sample | 2634 ms | 947 ms |
| 10,000 entities | 2505 ms | 1731 ms |

The sample met one second on this warm run. The larger fixture extended a copy of studio.json to 10,000 entities with hidden leaves in groups of 100. These input measurements include process launch, parsing, frame submission, the click and screen capture. They are single runs, not steady-state frame times or evidence for a scene with 10,000 visible meshes.

For a separate interaction check on the same 10,000-entity fixture, alternate clicks on block and upright 12 times and wait for the selection highlight each time. Median click-to-highlight latency was 271.91 ms before and 268.75 ms after. Worst samples were 350.87 ms and 350.00 ms. These include X11 input, a 25 ms button hold, capture overhead and software rendering. Whole-editor interaction still needs work.

The isolated sidebar test used the same 30 scroll offsets and test profile on both revisions. The table reports its mean after one warm frame. For a live diagnostic, set `AMPER_TIME_SIDEBAR=1` before launching the native editor. In a separate dev-fast run of the repeated clicks, the first 10,100-row layout took 28.63 ms including implicit groups. The following 37 sidebar frames averaged 1.21 ms with a 1.17 ms median and a 1.95 ms maximum. This timing covers CPU construction of the sidebar overlay. It excludes other editor work, the viewport and GPU presentation. State and component filters still rebuild on each frame.

## Scene save to visible row

In a copy of the sample with only local scene and asset roots, duplicate stage/block as stage/zzz by writing studio.json after the first present. Measure from the start of the write to the first changed pixels in the next hierarchy row. Verify the label in the screenshot. The original editor showed no new row in 350 polls spaced at least 5 ms apart. The updated editor displayed zzz in **244 ms**. A separate headless test observed the new entity in **116 ms**, without waiting for display. Both include watcher debounce.

## Reproduce

1. Build with `cargo build -p amper_tools --bin amper`. Time a rebuild after touching `crates/amper_tools/src/editor.rs`.
2. Build with `cargo build -p amper_client --features dev --example editable`. Repeat after touching `crates/amper_client/examples/editable.rs`.
3. Repeat both builds with `--profile dev-fast`. Launch the binary in each profile with `editor examples/editor/project.json studio.json`. Record cache outcome, adapter, renderer time, first present and pipeline counts.
4. Run `cargo test -p amper_client --features dev --lib scroll_ten_thousand_rows -- --nocapture`. This measures CPU work for the sidebar after one warm frame. It excludes the viewport, GPU and event processing.
5. Run `cargo test -p amper_tools --lib scene_save_reaches_the_next_editor_frame -- --nocapture`. This exercises a real file save through the watcher and checks scene state after a headless frame.

## Reload and pipeline limits

The browser already caches thumbnail pixels by content. Overwrites of indexed files now invalidate previews without walking all roots. New files, removals and directory changes still trigger a scan. In debug builds, call `watch_assets` on the relevant roots and `watch_data_inputs` with a resource and its direct inputs. Replace the input list after references change. Inputs precede their dependents in an acyclic graph. A cycle or shared input produces at most one data notification per resource within a settled batch. The quiet interval is 25 ms for WGSL and 100 ms for other files.

The desktop editor subscribes the scene to resolved prefab files. A malformed replacement leaves the previous scene intact. Reload is deferred during an active gesture or field edit. Conflicts retry on the next edit or external notification. Undoing local changes allows the external version to load. See [the reload measurements](#measuring-reload-and-interaction) for the observed endpoints. The audio probe excludes speaker latency. Data notifications require a consumer that knows how to apply each asset.

Native pipeline cache reads overlap device initialization. Vulkan warmup uses up to four workers by default. GL retains the serial default. Warmup still joins the workers before publishing the renderer. The warm-up behind a menu uses the same rule with two cores fewer. The draws that follow stay at four programs a submission, because the menu is on screen all that time and shares the GPU queue. No frame-time guarantee has been established for new material variants during play.

## Native gameplay reload

Run the editor once to warm the example's private target directory.
Change SPEED in examples/hot/src/lib.rs and save. The editor builds the
dependency-free cdylib in the background. On x86-64 Linux Rust 1.100
uses bundled LLD. The dev profile keeps Rust's default generic sharing.
The watcher enables incremental compilation even when the editor itself
was built with incremental compilation disabled. It omits debug info for
the plugin. A 10 ms scan and 6 ms stability check replace 80 and 55 ms.

Set AMPER_HOT_PROFILE=1 to print Cargo, load and migration times in
microseconds. The migration interval includes rollback preparation and
the validation tick. Layout changes resize independent byte buffers on
two threads at 4096 instances and above. Smaller updates stay serial.
The live editor capture on software rendering took 211 ms for Cargo
including link, 1.1 ms for load and 2.2 ms for migration on one warm save.

### Warm saves on Linux x86-64

Both runs changed the SPEED constant after the initial build. Before
uses 50 edits with the old build and watcher settings in the paused
test harness. After uses 200 edits with F5 play active at 1440×900 on
llvmpipe. The host was shared and load varied. These figures describe
the observed sessions. They do not isolate each change.

| Phase in milliseconds | Before median | Before p95 | Playing median | Playing p95 |
| --- | ---: | ---: | ---: | ---: |
| Watch, debounce, frame pickup and sampling | 130.88 | 139.69 | 42.20 | 66.24 |
| Cargo and rustc excluding link | 320.60 | 432.97 | 143.57 | 183.59 |
| Link | 45.51 | 88.39 | 45.62 | 66.78 |
| Shadow copy and load | 3.12 | 4.25 | 0.75 | 1.12 |
| Migration and validation | 3.09 | 4.27 | 1.67 | 2.60 |
| Save to swap | 508.58 | 637.37 | **236.19** | **305.41** |

A timed cc wrapper measured link duration. Subtract that from Cargo
time to get the compiler and driver row. The first row is residual time.
The live recorder polled the successful migration log every 8 ms after
writing the source. This includes observation delay and excludes display
scanout. The table uses the sample at floor(0.95 × count) with one-based indexing.
Nearest-rank p95 was 714.32 ms before and 305.41 ms during play.
Percentiles are independent. Medians average the middle pair.

The running editor reached revision 201. Linux VmRSS was 449552 KiB at
swap 10 and 450072 KiB at swap 200. Peak growth after warmup was 716 KiB
against a 16 MiB budget. The focused unload test also checks that old
library mappings and shadow directories disappear. Run
`cargo test -p amper_hot unloads_old_modules -- --nocapture` for the
200-save harness. Set AMPER_OLD=1 for the old 50-save settings in tests.

### Matching harness after the change

The same paused test with incremental builds enabled passed all 200
swaps. It checked the Linux RSS bound after every swap from 10 onward.
RSS rose from 9600 KiB at swap 10 to 9740 KiB at swap 200. The test
also checked the old shadow copies and loaded module paths.

| Phase in milliseconds | Median | p95 |
| --- | ---: | ---: |
| Watch, debounce, polling and frame pickup | 16.83 | 23.49 |
| Cargo and rustc excluding link | 195.77 | 250.30 |
| Link | 26.23 | 36.50 |
| Shadow copy and load | 0.45 | 0.67 |
| Migration and validation | 1.54 | 2.29 |
| Save to swap | **243.65** | **305.26** |
